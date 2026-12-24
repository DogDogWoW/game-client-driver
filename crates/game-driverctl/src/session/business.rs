//! A separate service namespace prevents an old resident CLI from replaying biz writes.
use super::*;
use std::collections::BTreeSet;

#[cfg(test)]
#[path = "stop_tests.rs"]
mod biz_stop_tests;

fn nonempty(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
}

fn write_capabilities(info: &Value) -> BTreeSet<&str> {
    info["capabilities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|name| name.starts_with("act.dnf.") || *name == "act.waitFor.accepted")
        .collect()
}

pub fn can_stop(info: &Value) -> bool {
    let Some(caps) = info["actionCapabilities"].as_array() else {
        return false;
    };
    let mut stops = caps.iter().filter(|cap| cap["kind"] == "stop_action");
    info["apiVersion"] == json!({"major":1,"minor":2})
        && stops.next().is_some_and(|cap| {
            cap["transport"] == "agent_runtime" && cap["evidence"] == "dispatch_only"
        })
        && stops.next().is_none()
}

pub(super) async fn verify(
    endpoint: &str,
    hello: &Value,
    previous: Option<&Value>,
    driver: &mut DriverWire,
) -> Result<Value, Failure> {
    if hello["apiVersion"] != json!({"major":1,"minor":2})
        || !["instanceId", "sessionId", "resumeToken"]
            .iter()
            .all(|key| nonempty(&hello[*key]))
    {
        return Err(Failure::Remote(json!({"code":"INCOMPATIBLE_API"})));
    }
    if previous.is_some_and(|prev| {
        prev["instanceId"] != hello["instanceId"] || prev["sessionId"] != hello["sessionId"]
    }) || endpoint
        .to_ascii_lowercase()
        .strip_prefix(&driver_endpoint(""))
        .and_then(|pid| pid.parse::<u32>().ok())
        .is_some_and(|pid| pid != driver.pid)
    {
        return Err(Failure::Remote(json!({"code":"INSTANCE_CHANGED"})));
    }
    let mut info = result(
        driver
            .exchange(&request("info", json!({})), Duration::from_secs(5))
            .await?
            .0,
    )?;
    if !nonempty(&info["driver"])
        || !nonempty(&info["build"])
        || !info["api"].is_object()
        || info["api"] != hello["driverApiVersion"]
        || write_capabilities(&info) != write_capabilities(hello)
        || [
            "identity",
            "extensions",
            "actionCapabilities",
            "closeAction",
            "eventKinds",
            "eventCapabilities",
        ]
        .iter()
        .any(|field| info[*field] != hello[*field])
        || ["instanceId", "sessionId", "apiVersion"]
            .iter()
            .any(|field| info.get(*field).is_some_and(|v| v != &hello[*field]))
    {
        return Err(Failure::Remote(json!({"code":"DISCOVERY_MISMATCH"})));
    }
    info.as_object_mut().unwrap().remove("resumeToken");
    for k in ["instanceId", "sessionId", "apiVersion"] {
        info[k] = hello[k].clone();
    }
    info["pid"] = json!(driver.pid);
    info["namedEvents"] = json!(hello["capabilities"]
        .as_array()
        .is_some_and(|caps| caps.iter().any(|v| v == "events.subscribe")));
    Ok(info)
}

const RECEIPT_WINDOW: Duration = Duration::from_secs(125);
const ACTIVE_GRACE: Duration = Duration::from_secs(600);
const STATUS_INTERVAL: Duration = Duration::from_secs(60);

pub fn not_executed(value: &Value) -> bool {
    value["detail"]["notExecuted"] == true
        || value["status"] == "not_dispatched"
        || [&value["code"], &value["detail"]["code"]]
            .iter()
            .any(|code| {
                code.as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("not_dispatched"))
            })
}

#[derive(PartialEq, Eq)]
enum Stage {
    Submitted,
    Active,
    Finished,
}

pub(super) struct Record {
    op: Value,
    stage: Stage,
    updated: Instant,
    unconfirmed_since: Option<Instant>,
    stop_id: Option<String>,
    close_id: Option<String>,
}

impl Record {
    fn new(op: &Value) -> Self {
        let now = Instant::now();
        Self {
            op: op.clone(),
            stage: Stage::Submitted,
            updated: now,
            // The first reply can be lost while the runtime is still executing.
            // Start the bounded recovery window before the first write.
            unconfirmed_since: Some(now),
            stop_id: None,
            close_id: None,
        }
    }

    fn retained(&self) -> bool {
        if self.stage != Stage::Finished {
            // A delayed maintenance tick is not evidence that the action ended.
            self.unconfirmed_since
                .is_none_or(|since| since.elapsed() < ACTIVE_GRACE)
        } else {
            self.updated.elapsed() < RECEIPT_WINDOW
        }
    }

    fn observe(&mut self, reply: &Value) {
        if self.stage == Stage::Finished {
            return;
        }
        let result = &reply["result"];
        if reply["ok"] == true && result["actionId"] == self.op["actionId"] {
            self.stage = match result["status"].as_str() {
                _ if not_executed(result) => Stage::Finished,
                Some("accepted" | "running") => Stage::Active,
                Some("observed" | "rejected" | "dispatched") => Stage::Finished,
                _ => return,
            };
        } else if reply["ok"] == false
            && (not_executed(&reply["error"])
                || reply["error"]["code"].as_str().is_some_and(|code| {
                    !matches!(
                        code,
                        "OUTCOME_UNKNOWN"
                            | "ACTION_UNKNOWN"
                            | "TRANSPORT_ERROR"
                            | "SESSION_EXPIRED"
                            | "INSTANCE_CHANGED"
                    )
                }))
        {
            self.stage = Stage::Finished;
        } else {
            return;
        }
        self.updated = Instant::now();
        self.unconfirmed_since = None;
    }
}

// Idle services keep the original identity until the last receipt expires.
// This future must run alongside maintenance, which may hold the session lock.
pub(super) async fn idle(shared: &Mutex<Session>, business: bool, delay: Duration) {
    sleep(delay).await;
    while business && shared.lock().await.actions.values().any(Record::retained) {
        sleep(STATUS_INTERVAL / 2).await;
    }
}

pub(super) async fn maintain(shared: &Mutex<Session>, endpoint: &str) {
    loop {
        sleep(STATUS_INTERVAL / 2).await;
        refresh_active(shared, endpoint).await;
    }
}

pub(super) async fn refresh_active(shared: &Mutex<Session>, endpoint: &str) {
    let active = {
        let mut session = shared.lock().await;
        session.actions.retain(|_, record| record.retained());
        let disconnected = session
            .wire
            .as_ref()
            .is_none_or(|w| w.state.borrow().disconnected);
        session
            .actions
            .values_mut()
            .filter(|r| {
                r.stage != Stage::Finished
                    && (disconnected || r.updated.elapsed() >= STATUS_INTERVAL)
            })
            .map(|r| {
                r.unconfirmed_since.get_or_insert_with(Instant::now);
                r.op.clone()
            })
            .collect::<Vec<_>>()
    };
    for op in active {
        // forward resumes only this session and releases its lock before the
        // reply, so a targeted stop does not have to wait for the receipt.
        let req = json!({"method":"action.status","params":{"actionId":op["actionId"]},
            "expectedInstance":op["instanceId"],"expectedSession":op["sessionId"],"operation":op});
        let _ = forward(shared, endpoint, &req).await;
    }
}

fn mismatch() -> Failure {
    Failure::Remote(json!({"code":"OPERATION_MISMATCH"}))
}
fn conflict() -> Failure {
    Failure::Remote(json!({"code":"ACTION_CONFLICT"}))
}

fn reserve_stop(session: &mut Session, req: &Value, id: &str) -> Result<(), Failure> {
    let op = &req["operation"];
    let target = op["actionId"]
        .as_str()
        .filter(|target| !target.is_empty())
        .ok_or_else(mismatch)?;
    if op["instanceId"] != req["expectedInstance"]
        || op["sessionId"] != req["expectedSession"]
        || req["params"]["action"]["targetActionId"] != target
        || session
            .actions
            .get(target)
            .is_none_or(|record| record.op != *op)
    {
        return Err(mismatch());
    }
    if !session.info.as_ref().is_some_and(can_stop) {
        return Err(Failure::Remote(json!({"code":"INCOMPATIBLE_API"})));
    }
    if req["params"]
        != json!({"actionId":id,"action":{"kind":"stop_action","targetActionId":target}})
    {
        return Err(crate::invalid("unexpected stop parameters"));
    }
    if session.actions[target].stop_id.is_some() {
        return Err(Failure::Remote(json!({"code":"STOP_ALREADY_REQUESTED"})));
    }
    if id_reserved(session, id) {
        return Err(conflict());
    }
    session.actions.get_mut(target).unwrap().stop_id = Some(id.to_owned());
    Ok(())
}

fn id_reserved(session: &Session, id: &str) -> bool {
    session.actions.contains_key(id)
        || session
            .actions
            .values()
            .any(|r| r.stop_id.as_deref() == Some(id))
}

fn authorize(session: &mut Session, req: &Value, method: &str) -> Result<(), Failure> {
    let params = &req["params"];
    if method == "extension"
        && matches!(params["name"].as_str(), Some("dnf.query" | "dnf.contracts"))
    {
        return Ok(());
    }
    if !matches!(method, "act" | "action.status") {
        return Err(crate::invalid("invalid business method"));
    }
    let id = params["actionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(mismatch)?;
    let op = &req["operation"];
    session.actions.retain(|_, record| record.retained());
    if method == "action.status" {
        return if session
            .actions
            .get(id)
            .is_some_and(|record| record.op == *op)
            && *params == json!({"actionId":id})
        {
            Ok(())
        } else {
            Err(mismatch())
        };
    }
    if params["action"]["kind"] == "stop_action" {
        return reserve_stop(session, req, id);
    }
    // Reconstruct the exact allowed request. In particular, a client must
    // not use supersedesActionId as a second way to stop an unrelated action.
    let kind = &op["binding"]["kind"];
    let mut allowed = json!({"actionId":id,"action":{"kind":kind,"contractVersion":op["contractVersion"],"args":op["args"]}});
    if params["waitFor"] == "accepted" {
        allowed["waitFor"] = json!("accepted");
    }
    if id_reserved(session, id)
        || op["actionId"] != id
        || op["instanceId"] != req["expectedInstance"]
        || op["sessionId"] != req["expectedSession"]
        || op["binding"]["method"] != "act"
        || !kind.as_str().is_some_and(|s| s.starts_with("dnf."))
        || allowed != *params
    {
        return Err(conflict());
    }
    if session.actions.len() >= 65536 {
        return Err(Failure::Remote(json!({"code":"ACTION_LIMIT"})));
    }
    // Register before the first byte. A partial write retains the reference.
    session.actions.insert(id.to_owned(), Record::new(op));
    Ok(())
}

fn before_send(method: &str, error: Failure) -> Failure {
    if method != "act" {
        return error;
    }
    let mut value = error.json();
    value["dispatch"] = json!("not_sent");
    Failure::Remote(value)
}

// Only hold the shared mutex through submission. Status and unsubscribe must
// still reach the runtime while a deferred action is awaiting its receipt.
pub(super) async fn forward(
    shared: &Mutex<Session>,
    endpoint: &str,
    req: &Value,
) -> Result<Value, Failure> {
    let method = req["method"].as_str().unwrap_or_default();
    let params = &req["params"];
    let mut session = shared.lock().await;
    let instance = req["expectedInstance"].as_str();
    let original = req["expectedSession"].as_str();
    if method != "__biz_bind" && (instance.is_none() || original.is_none()) {
        return Err(before_send(
            method,
            crate::invalid("missing business session"),
        ));
    }
    if method == "__biz_close" {
        let op = &req["operation"];
        let id = op["actionId"].as_str().ok_or_else(mismatch)?;
        let record = session
            .actions
            .get(id)
            .filter(|record| record.op == *op && record.retained())
            .ok_or_else(mismatch)?;
        if let Some(close_id) = &record.close_id {
            return Err(Failure::Remote(
                json!({"code":"CLOSE_ALREADY_REQUESTED","actionId":close_id}),
            ));
        }
        let result = session
            .close(endpoint, params.clone(), instance, original)
            .await;
        if let Ok(receipt) | Err(Failure::Remote(receipt)) = &result {
            if let Some(record) = session.actions.get_mut(id) {
                record.close_id = receipt["actionId"].as_str().map(str::to_owned);
            }
        }
        return result;
    }
    session
        .ensure_connection(endpoint, instance, original)
        .await
        .map_err(|e| before_send(method, e))?;
    if method == "__biz_bind" {
        let mut info = session.info.clone().unwrap();
        info["metrics"] = session.metrics();
        return Ok(info);
    }
    authorize(&mut session, req, method).map_err(|e| before_send(method, e))?;
    let pending = match session
        .wire
        .as_mut()
        .unwrap()
        .send(&request(method, params.clone()))
        .await
    {
        Ok(pending) => pending,
        Err(error) => {
            session.disconnected();
            return Err(error.into());
        }
    };
    drop(session);
    let (reply, _) = pending.receive(limit(method, params)).await?;
    if matches!(method, "action.status" | "act") && params["action"]["kind"] != "stop_action" {
        let id = params["actionId"].as_str().unwrap();
        let mut session = shared.lock().await;
        if let Some(record) = session
            .actions
            .get_mut(id)
            .filter(|r| r.op == req["operation"])
        {
            if reply["error"]["code"] == "ACTION_CONFLICT" {
                session.actions.remove(id);
            } else {
                record.observe(&reply);
            }
        }
    }
    result(reply)
}

pub struct Business {
    pub endpoint: String,
    pub owner: String,
    pub info: Value,
}

impl Business {
    pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
    pub async fn bind(
        endpoint: String,
        owner: String,
        instance: Option<&str>,
        session: Option<&str>,
    ) -> Result<Self, Failure> {
        let mut client = Self {
            endpoint,
            owner,
            info: json!({"instanceId":instance,"sessionId":session}),
        };
        client.info = client.call("__biz_bind", json!({}), None).await?;
        if !nonempty(&client.info["instanceId"])
            || !nonempty(&client.info["sessionId"])
            || instance.is_some_and(|id| client.info["instanceId"] != id)
            || session.is_some_and(|id| client.info["sessionId"] != id)
            || client.info["apiVersion"] != json!({"major":1,"minor":2})
        {
            return Err(Failure::Remote(json!({"code":"SESSION_MISMATCH"})));
        }
        Ok(client)
    }

    async fn exchange(
        &self,
        method: &str,
        params: Value,
        operation: Option<&Value>,
    ) -> Result<(Wire<NamedPipeClient>, Value), Failure> {
        let budget = if method == "__biz_close" {
            limit("close", &params)
        } else {
            Self::REQUEST_TIMEOUT
        };
        let mut req = request(method, params);
        req["expectedInstance"] = self.info["instanceId"].clone();
        req["expectedSession"] = self.info["sessionId"].clone();
        if let Some(operation) = operation {
            req["operation"] = operation.clone();
        }
        let pipe=connect_for(&self.endpoint,Some(&self.owner)).await.map_err(|e| {
            if method=="act" {
                Failure::Remote(json!({"code":"SERVICE_UNAVAILABLE","dispatch":"not_sent","cause":e.json()}))
            }else {e}
        })?;
        let mut wire = Wire::new(pipe);
        let reply = result(wire.exchange(&req, budget).await?)?;
        Ok((wire, reply))
    }

    pub async fn call(
        &self,
        method: &str,
        params: Value,
        operation: Option<&Value>,
    ) -> Result<Value, Failure> {
        self.exchange(method, params, operation)
            .await
            .map(|(_, reply)| reply)
    }

    pub async fn subscribe(&self, params: Value) -> Result<Watch, Failure> {
        let (wire, ack) = self
            .exchange("__watch", params.clone(), None)
            .await
            .map_err(watch_error)?;
        let cursor = subscription_cursor(
            &ack,
            &self.info["instanceId"],
            None,
            params["cursor"].as_u64(),
        )?;
        check_sampling(self, &params, &ack, None)?;
        Ok(Watch {
            wire,
            params,
            ack,
            cursor,
        })
    }
}

fn check_sampling(
    client: &Business,
    params: &Value,
    ack: &Value,
    previous: Option<u64>,
) -> Result<(), Failure> {
    let sample = params["kinds"][0]
        .as_str()
        .and_then(|kind| sample_source(&client.info, kind))
        .is_some();
    sampling_boundary(
        sample,
        params["sourceIntervalMs"].as_u64(),
        params.get("cursor").is_some(),
        previous,
        ack,
    )
    .map(|_| ())
}

fn subscription_cursor(
    ack: &Value,
    instance: &Value,
    subscription: Option<&Value>,
    cursor: Option<u64>,
) -> Result<u64, Failure> {
    ack["cursor"]
        .as_u64()
        .filter(|seq| {
            ack["instanceId"] == *instance
                && nonempty(&ack["subscriptionId"])
                && subscription.is_none_or(|id| ack["subscriptionId"] == *id)
                && cursor.is_none_or(|expected| expected == *seq)
        })
        .ok_or_else(|| Failure::Remote(json!({"code":"SUBSCRIPTION_MISMATCH"})))
}

fn watch_error(error: Failure) -> Failure {
    match error {
        Failure::Remote(cause) if cause["code"] == "event_source_gap" => {
            Failure::Remote(json!({"code":"EVENT_SOURCE_LOST","cause":cause}))
        }
        other => other,
    }
}

fn gap_error(event: &Value, cursor: u64) -> Failure {
    let lost = [&event["sourceGap"], &event["data"]["sourceGap"]]
        .into_iter()
        .any(|v| {
            *v == true || nonempty(v) || v.as_object().is_some_and(|fields| !fields.is_empty())
        });
    let code = if lost {
        "EVENT_SOURCE_LOST"
    } else {
        "CURSOR_EXPIRED"
    };
    Failure::Remote(json!({"code":code,"cursor":cursor,"detail":event}))
}

pub struct Watch {
    wire: Wire<NamedPipeClient>,
    params: Value,
    pub ack: Value,
    pub cursor: u64,
}

impl Watch {
    pub async fn next(&mut self, client: &Business) -> Result<Value, Failure> {
        loop {
            if let Some(event) = self.next_watch(client).await? {
                return Ok(event);
            }
        }
    }

    // None is a verified sampling boundary, not EOF. Expose it even when
    // the recovered source has not produced another sample yet.
    pub async fn next_watch(&mut self, client: &Business) -> Result<Option<Value>, Failure> {
        let mut recovering = false;
        loop {
            let mut event = match self.wire.read().await {
                Ok(value) => value,
                Err(error) => {
                    let failure = Failure::from(error);
                    if recovering || !failure.is_temporary_transport() {
                        return Err(failure);
                    }
                    self.params["cursor"] = json!(self.cursor);
                    let replacement = client.subscribe(self.params.clone()).await?;
                    check_sampling(
                        client,
                        &self.params,
                        &replacement.ack,
                        self.ack["samplingAfter"].as_u64(),
                    )?;
                    *self = replacement;
                    if self.ack["samplingAfter"].is_u64() {
                        return Ok(None);
                    }
                    recovering = true;
                    continue;
                }
            };
            if let Some(e) = event.get("watchError") {
                return Err(watch_error(Failure::Remote(e.clone())));
            }
            if let Some(ack) = event.get("watchAck") {
                subscription_cursor(
                    ack,
                    &client.info["instanceId"],
                    Some(&self.ack["subscriptionId"]),
                    Some(self.cursor),
                )?;
                self.params["cursor"] = json!(self.cursor);
                check_sampling(
                    client,
                    &self.params,
                    ack,
                    self.ack["samplingAfter"].as_u64(),
                )?;
                self.ack = ack.clone();
                if self.ack["samplingAfter"].is_u64() {
                    return Ok(None);
                }
                continue;
            }
            if event["kind"] == "events.gap" {
                return Err(gap_error(&event, self.cursor));
            }
            let seq = event["eventSeq"]
                .as_u64()
                .filter(|_| {
                    event["subscriptionId"] == self.ack["subscriptionId"]
                        && event["kind"].is_string()
                })
                .ok_or_else(|| crate::invalid("invalid business event"))?;
            if seq <= self.cursor {
                continue;
            }
            event["instanceId"] = client.info["instanceId"].clone();
            self.cursor = seq;
            return Ok(Some(event));
        }
    }
}
