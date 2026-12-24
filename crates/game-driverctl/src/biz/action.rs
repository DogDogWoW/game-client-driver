use super::*;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::time::timeout_at;
use uuid::Uuid;

use crate::session::not_executed;
use driver_contract::effect;

fn action_id() -> Result<String, Failure> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| invalid(e.to_string()))?;
    Ok(format!("{}:{}", stamp.as_millis(), Uuid::new_v4()))
}

fn reader<'a>(contracts: &'a Contracts<'_>, mapping: &Value) -> Result<&'a Value, Failure> {
    contracts.resolve(
        "query",
        mapping["query"]
            .as_str()
            .ok_or_else(|| problem("incompatible_contract"))?,
        mapping["contractVersion"]
            .as_str()
            .ok_or_else(|| problem("incompatible_contract"))?,
    )
}

pub(super) fn supports_wait(row: &Value, info: &Value, wait: &str) -> bool {
    if wait == "receipt" {
        return true;
    }
    row["options"]["waitFor"]
        .as_array()
        .is_some_and(|modes| modes.iter().any(|mode| mode == wait))
        && match wait {
            "accepted" => info["capabilities"]
                .as_array()
                .is_some_and(|caps| caps.iter().any(|c| c == "act.waitFor.accepted")),
            "effect" => row["effect"].is_object(),
            _ => false,
        }
}

pub(super) fn from_baseline(mapping: &Value, field: &str) -> bool {
    // A query key (e.g. skillId) must be known before reading the baseline.
    (mapping["expected"].get(field).is_some() || mapping["identity"].get(field).is_some())
        && !mapping["args"]
            .as_object()
            .is_some_and(|args| args.values().any(|source| source == field))
}

// Negotiation never reads game state. Only guards supplied by the declared
// baseline may be absent at this point.
pub(super) fn check(
    contracts: &Contracts<'_>,
    row: &Value,
    args: Option<&Value>,
    opts: &Options,
) -> Result<(), Failure> {
    let wait = opts.wait.as_deref().unwrap_or("receipt");
    if !supports_wait(row, &contracts.client.info, wait) {
        return Err(problem("missing_option"));
    }
    let Some(args) = args else {
        if let (Some(scope), Some(mapping)) = (&opts.scope, row.get("effect")) {
            if let Ok(args) = effect::query_args(mapping, scope) {
                validate(reader(contracts, mapping)?, &args)?;
            }
        }
        return Ok(());
    };
    let Some(mapping) = row.get("effect") else {
        return validate(row, args);
    };
    let read = reader(contracts, mapping)?;
    validate(read, &effect::query_args(mapping, args).map_err(problem)?)?;
    let mut initial = row.clone();
    initial["params"]["required"]
        .as_array_mut()
        .unwrap()
        .retain(|field| !from_baseline(mapping, field.as_str().unwrap()));
    validate(&initial, args)
}

fn unknown(op: &Value, cause: Value) -> Failure {
    Failure::Remote(json!({"code":"OUTCOME_UNKNOWN","reason":"outcome_unknown",
        "operation":op,"cause":cause,"phase":"unknown","dispatch":"unknown","effect":null}))
}

fn rejection(op: &Value, error: Value) -> Value {
    let code = error["code"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let reason = match code.as_str() {
        "stale_target" => "stale_target",
        "wrong_scene" | "unavailable" | "modal_open" => "unavailable",
        "missing_option" => "missing_option",
        "action_conflict" => "action_conflict",
        _ => "rejected",
    };
    let mut report = json!({"code":error["code"],"reason":reason,"cause":error,"operation":op,
        "dispatch":"unknown","phase":"rejected","effect":null});
    if reason == "action_conflict" {
        report["operation"]["recoverable"] = json!(false);
    }
    if reason == "action_conflict" || error["dispatch"] == "not_sent" || not_executed(&error) {
        report["dispatch"] = json!("not_sent");
    }
    report
}

fn receipt(op: &Value, reply: Reply) -> Value {
    let value = match reply {
        Ok(value)
            if value["actionId"] == op["actionId"]
                && (op.get("result").is_none() || driver_contract::valid_result(op, &value))
                && matches!(
                    value["status"].as_str(),
                    Some(
                        "accepted"
                            | "running"
                            | "dispatched"
                            | "observed"
                            | "rejected"
                            | "not_dispatched"
                    )
                ) =>
        {
            value
        }
        Ok(value) => return unknown(op, json!({"code":"INVALID_RECEIPT","receipt":value})).json(),
        Err(error) => {
            let cause = error.json();
            // A transport failure of status itself is not proof that the
            // original action was never sent.
            if not_executed(&cause) {
                return rejection(op, cause);
            }
            return match cause["code"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "stale_target" | "modal_open" | "wrong_scene" | "missing_option"
                | "unavailable" | "invalid_params" | "unsupported" | "action_rejected"
                | "action_conflict" | "action_busy" | "busy" => rejection(op, cause),
                _ => unknown(op, cause).json(),
            };
        }
    };
    let detail = &value["detail"];
    // Delivery and acceptance are independent. A callback may reject the
    // operation after it was invoked, or return an unrecognised code.
    let sent = value["status"] == "dispatched" || detail["dispatched"] == true;
    let conflicting = sent && (not_executed(&value) || detail["dispatched"] == false);
    let mut report = json!({"operation":op,"phase":value["status"],"receipt":value,"effect":null,
        "dispatch":if sent && !conflicting {"sent"}else{"unknown"}});
    let cancelled = detail["code"] == "ACTION_CANCELLED" && value["status"] == "rejected";
    report["stopRequested"] = json!(detail["stopRequested"].as_bool());
    if in_progress(&report) && !not_executed(&value) {
        report["stopped"] = Value::Null;
        report["released"] = Value::Null;
        return report;
    }
    report["stopped"] = if cancelled {
        json!(true)
    } else {
        json!(detail["stopped"].as_bool())
    };
    report["released"] = json!(detail["released"].as_bool());
    if conflicting || detail["partial"] == true || detail["code"] == "OUTCOME_UNKNOWN" {
        report["code"] = json!("OUTCOME_UNKNOWN");
        report["reason"] = json!("outcome_unknown");
        return report;
    }
    if not_executed(&value) {
        report["phase"] = json!("rejected");
        report["dispatch"] = json!("not_sent");
    }
    if report["phase"] == "rejected" {
        report["code"] = json!("ACTION_REJECTED");
        report["reason"] = json!("rejected");
    }
    report
}

fn finish(report: Value) -> Reply {
    if report.get("code").is_some() {
        Err(Failure::Remote(report))
    } else {
        Ok(report)
    }
}

fn original_lost(cause: &Value) -> bool {
    matches!(
        cause["code"].as_str(),
        Some(
            "INSTANCE_CHANGED"
                | "SESSION_EXPIRED"
                | "INVALID_RESUME_TOKEN"
                | "SESSION_MISMATCH"
                | "DISCOVERY_MISMATCH"
                | "OPERATION_MISMATCH"
                | "ACTION_CONFLICT"
        )
    )
}

fn may_read_effect(report: &Value) -> bool {
    !original_lost(&report["cause"])
        && !in_progress(report)
        && report["phase"] != "rejected"
        && report["dispatch"] != "not_sent"
        && !(report["receipt"].is_object() && report["code"] == "OUTCOME_UNKNOWN")
}

async fn lookup(client: &Business, op: &Value) -> Value {
    let status = || {
        client.call(
            "action.status",
            json!({"actionId":op["actionId"]}),
            Some(op),
        )
    };
    let mut reply = status().await;
    if reply.as_ref().is_err_and(Failure::is_temporary_transport) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        reply = status().await;
    }
    receipt(op, reply)
}

async fn resolve_outcome(client: &Business, op: &Value, outcome: Reply) -> Value {
    match outcome {
        Ok(reply) => receipt(op, Ok(reply)),
        Err(Failure::Remote(error))
            if error["dispatch"] == "not_sent"
                || not_executed(&error)
                || !matches!(
                    error["code"].as_str(),
                    Some(
                        "TRANSPORT_ERROR"
                            | "ACCESS_DENIED"
                            | "OUTCOME_UNKNOWN"
                            | "ACTION_UNKNOWN"
                            | "ACTION_EXPIRED"
                    )
                ) =>
        {
            rejection(op, error)
        }
        Err(error) => {
            let mut recovered = lookup(client, op).await;
            recovered["interruption"] = error.json();
            recovered
        }
    }
}

fn in_progress(report: &Value) -> bool {
    matches!(report["phase"].as_str(), Some("accepted" | "running"))
}

// Lost replies can leave a valid but intermediate status. Keep the last known
// stage and original operation if the remaining receipt budget runs out.
async fn wait_for_receipt<F: std::future::Future<Output = Value>>(
    mut report: Value,
    deadline: Instant,
    mut status: impl FnMut() -> F,
) -> Value {
    let interruption = report.get("interruption").cloned();
    while in_progress(&report) {
        let next = timeout_at(deadline, async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            status().await
        })
        .await;
        match next {
            Ok(update) if update["phase"] != "unknown" => report = update,
            other => {
                report["code"] = json!("OUTCOME_UNKNOWN");
                report["reason"] = json!("outcome_unknown");
                report["cause"] = other.map_or_else(
                    |_| json!({"code":"DEADLINE_EXCEEDED"}),
                    |update| update["cause"].clone(),
                );
                break;
            }
        }
    }
    if let Some(cause) = interruption {
        report["interruption"] = cause;
    }
    report
}

// Only status accepts a complete CLI reply. Never guess between two operations.
fn status_operation(input: &Value) -> Result<&Value, Failure> {
    let ambiguous = || invalid("status needs one original operation matching the reply");
    let direct = input.get("actionId").is_some();
    let nested = input.get("operation");
    let op = if let Some(ok) = input.get("ok") {
        if direct || nested.is_some() {
            return Err(ambiguous());
        }
        match ok.as_bool() {
            Some(true) if input.get("error").is_none() => &input["result"]["operation"],
            Some(false) if input.get("result").is_none() => &input["error"]["operation"],
            _ => return Err(ambiguous()),
        }
    } else {
        if (direct && nested.is_some())
            || input["result"].get("operation").is_some()
            || input["error"].get("operation").is_some()
        {
            return Err(ambiguous());
        }
        nested.unwrap_or(input)
    };
    op.is_object().then_some(op).ok_or_else(ambiguous)
}

pub(super) async fn resume(
    endpoint: String,
    owner: String,
    expected: Option<&str>,
    input: Value,
    pinned: &mut Option<String>,
    dir: &std::path::Path,
    stop: bool,
) -> Reply {
    let op = if stop {
        input.get("operation").unwrap_or(&input)
    } else {
        status_operation(&input)?
    };
    let unbound = |cause: Value| {
        if stop {
            stop_rejection(op, None, cause)
        } else {
            unknown(op, cause)
        }
    };
    if op["recoverable"] == false {
        if stop {
            return Err(unbound(json!({"code":"ACTION_CONFLICT"})));
        }
        return Err(Failure::Remote(rejection(
            op,
            json!({"code":"ACTION_CONFLICT"}),
        )));
    }
    let (Some(instance), Some(session)) = (op["instanceId"].as_str(), op["sessionId"].as_str())
    else {
        let error = invalid("status and stop need an original operation");
        return Err(if stop { unbound(error.json()) } else { error });
    };
    if !op["actionId"].is_string()
        || op["endpoint"] != endpoint
        || op["owner"] != owner
        || expected.is_some_and(|v| v != instance)
    {
        return Err(unbound(json!({"code":"OPERATION_MISMATCH"})));
    }
    let client = Business::bind(endpoint, owner, Some(instance), Some(session))
        .await
        .map_err(|e| unbound(e.json()))?;
    *pinned = Some(instance.to_owned());
    if stop {
        return request_stop(&client, op).await;
    }
    let mut report = lookup(&client, op).await;
    if op["effect"].is_object() && may_read_effect(&report) {
        let sample = async {
            let mapping = &op["effect"];
            let module = op["readModule"]
                .as_str()
                .ok_or_else(|| problem("incompatible_contract"))?;
            let (online, _) = discover(&client, Some(module)).await?;
            let local = catalog::load(dir, Some(module)).map_err(invalid)?;
            let mut contracts = Contracts {
                client: &client,
                online,
                local,
            };
            if let Some(query) = mapping["query"].as_str() {
                contracts
                    .dependencies(
                        dir,
                        module,
                        Some(("query", query)),
                        mapping["contractVersion"].as_str(),
                    )
                    .await?;
            }
            let row = reader(&contracts, mapping)?;
            if !same_reader(op, row) {
                return Err(problem("incompatible_contract"));
            }
            query(
                &client,
                row,
                effect::query_args(mapping, &op["args"]).map_err(problem)?,
            )
            .await
        }
        .await;
        record_sample(&mut report, op, sample);
    }
    finish(report)
}

fn same_reader(op: &Value, row: &Value) -> bool {
    row["binding"] == op["readBinding"]
        && row["module"] == op["readModule"]
        && row["requires"] == op["readRequires"]
        && driver_contract::compatible_params(&op["readParams"], &row["params"])
        && driver_contract::compatible_result(&op["readResult"], &row["result"])
}

fn record_sample(report: &mut Value, op: &Value, sample: Reply) {
    report["effect"] = Value::Null;
    match sample {
        Err(error) => report["readError"] = error.json(),
        Ok(value) => {
            match effect::observed(&op["effect"], &op["args"], &value) {
                Ok(reached) => report["effect"] = json!(reached),
                Err(reason) => report["readError"] = problem(reason).json(),
            }
            report["readback"] = value;
        }
    }
}

fn stop_rejection(op: &Value, id: Option<&str>, error: Value) -> Failure {
    let unsent = id.is_none() || error["dispatch"] == "not_sent" || not_executed(&error);
    let reason = error["reason"].as_str().unwrap_or(if unsent {
        "stop_not_sent"
    } else {
        "stop_rejected"
    });
    Failure::Remote(
        json!({"operation":op,"stopActionId":id,"code":error["code"],"cause":error,
        "reason":reason,"phase":if unsent {"not_sent"} else {"rejected"},
        "dispatch":if unsent {"not_sent"} else {"unknown"},
        "stopRequested":null,"stopped":null,"released":null}),
    )
}

fn stop_response(op: &Value, id: &str, response: Reply) -> Reply {
    let mut report = json!({"operation":op,"stopActionId":id,"phase":"unknown","stopRequested":null,
        "dispatch":"unknown","stopped":null,"released":null});
    match response {
        Ok(receipt)
            if receipt["actionId"] == id
                && receipt["status"] == "dispatched"
                && receipt["detail"]["targetActionId"] == op["actionId"]
                && receipt["detail"]["stopRequested"] == true =>
        {
            report["phase"] = json!("stop_requested");
            report["stopRequested"] = json!(true);
            report["dispatch"] = json!("sent");
            report["receipt"] = receipt;
        }
        Err(Failure::Remote(error))
            if error["dispatch"] == "not_sent"
                || not_executed(&error)
                || matches!(
                    error["code"].as_str(),
                    Some(
                        "ACTION_NOT_PENDING"
                            | "ACTION_NOT_CANCELLABLE"
                            | "ACTION_CONFLICT"
                            | "ACTION_LIMIT"
                            | "INVALID_PARAMS"
                            | "INCOMPATIBLE_API"
                            | "OPERATION_MISMATCH"
                            | "STOP_ALREADY_REQUESTED"
                    )
                ) =>
        {
            return Err(stop_rejection(op, Some(id), error));
        }
        other => {
            report["interruption"] = other.map_or_else(
                Failure::json,
                |r| json!({"code":"INVALID_RECEIPT","receipt":r}),
            );
        }
    }
    Ok(report)
}

fn stop_result(mut report: Value, original: Value) -> Reply {
    if original["stopRequested"] == true {
        report["stopRequested"] = json!(true);
    }
    report["stopped"] = original["stopped"].clone();
    report["released"] = original["released"].clone();
    if report["stopped"] == true {
        report["phase"] = json!("stopped");
    } else if report["phase"] == "unknown" {
        report["code"] = json!("OUTCOME_UNKNOWN");
        report["reason"] = json!("outcome_unknown");
        report["cause"] = report["interruption"].take();
    }
    report["original"] = original;
    finish(report)
}

async fn request_stop(client: &Business, op: &Value) -> Reply {
    if !crate::session::can_stop(&client.info) {
        return Err(stop_rejection(op, None, problem("missing_option").json()));
    }
    let id = action_id().map_err(|e| stop_rejection(op, None, e.json()))?;
    let params =
        json!({"actionId":id,"action":{"kind":"stop_action","targetActionId":op["actionId"]}});
    // Acknowledgment of the single control request does not prove release.
    let response = client.call("act", params, Some(op)).await;
    let report = stop_response(op, &id, response)?;
    stop_result(report, lookup(client, op).await)
}

pub(super) async fn submit(
    contracts: &Contracts<'_>,
    row: &Value,
    mut args: Value,
    opts: &Options,
    dir: &std::path::Path,
) -> Reply {
    let client = contracts.client;
    let wait = opts.wait.as_deref().unwrap_or("receipt");
    let mapping = &row["effect"];
    let mut baseline = Value::Null;
    let mut read = None;
    let mut filter = Value::Null;
    let mut already = false;
    if mapping.is_object() {
        let query_row = reader(contracts, mapping)?;
        filter = effect::query_args(mapping, &args).map_err(problem)?;
        baseline = query(client, query_row, filter.clone()).await?;
        already = effect::guard(mapping, &mut args, &baseline).map_err(problem)?;
        read = Some(query_row);
    }
    validate(row, &args)?;
    if already {
        return Ok(
            json!({"instanceId":client.info["instanceId"],"id":row["id"],"contractVersion":row["contractVersion"],
            "phase":"already_satisfied","operation":null,"dispatch":"not_sent","effect":true,"readback":baseline}),
        );
    }
    let deadline = Instant::now() + Duration::from_millis(opts.timeout_ms.unwrap_or(5000));
    let mut observation = Value::Null;
    let mut watch = None;
    if wait == "effect" {
        if let Some(wake) = effect::observation(mapping, &args).map_err(problem)? {
            let subscribe = async {
                let event = contracts.observer(dir, &wake).await?;
                let Ok(filter) = watch_filter(&event, json!({"data":wake["data"]})) else {
                    return Ok(None);
                };
                let params = json!({"kinds":[event["binding"]["kind"]],"data":wake["data"]});
                let stream = client.subscribe(params).await?;
                Ok::<_, Failure>(Some((event, filter, stream)))
            };
            match timeout_at(deadline, subscribe)
                .await
                .unwrap_or_else(|_| Err(problem("subscription_timeout")))
            {
                Ok(None) => (),
                Ok(Some((event, filter, stream))) => {
                    observation = json!({"subscription":stream.ack,"samplingReady":null});
                    watch = Some((event, filter, stream));
                }
                Err(e) => {
                    let mut error = e.json();
                    if error["reason"] == "subscription_timeout"
                        || error["code"] == "EVENT_SOURCE_LOST"
                        || original_lost(&error)
                    {
                        error["dispatch"] = json!("not_sent");
                        return Err(Failure::Remote(error));
                    }
                    observation = json!({"error":error});
                }
            }
        }
    }
    let id = action_id()?;
    let mut op = json!({"endpoint":client.endpoint,"owner":client.owner,"instanceId":client.info["instanceId"],
        "sessionId":client.info["sessionId"],"actionId":id,"id":row["id"],"contractVersion":row["contractVersion"],
        "binding":row["binding"],"args":args,"baseline":baseline,"result":row["result"],"effect":mapping,
        "readBinding":read.map(|r|&r["binding"]),"readModule":read.map(|r|&r["module"]),"readResult":read.map(|r|&r["result"]),
        "readParams":read.map(|r|&r["params"]),"readRequires":read.map(|r|&r["requires"])});
    if let Some(route) = client.info.get("closeAction") {
        if route["kind"] == op["binding"]["kind"]
            && route["contractVersion"] == op["contractVersion"]
        {
            op["closeRequest"] = json!(true);
        }
    }
    if let Some(file) = &opts.save_operation {
        let mut file = std::fs::File::create_new(file)?;
        writeln!(file, "{op}")?;
        file.sync_all()?;
    }
    let mut params = json!({"actionId":id,"action":{"kind":row["binding"]["kind"],"contractVersion":row["contractVersion"],"args":args}});
    if wait == "accepted" {
        params["waitFor"] = json!("accepted");
    }
    let deadline = if wait == "effect" {
        deadline
    } else {
        Instant::now() + Business::REQUEST_TIMEOUT
    };
    // Keep one observer alive across the reply and readback ticks. Timing out
    // a wake-up never interrupts an in-progress subscription recovery.
    let wake = tokio::sync::Notify::new();
    let observe = async {
        if let Some((spec, filter, mut stream)) = watch {
            loop {
                let event = stream.next(client).await;
                match event.and_then(|e| checked_watch_event(&spec, e, &stream.ack, &filter)) {
                    Ok(value) => {
                        observation["event"] = value;
                        wake.notify_one();
                    }
                    Err(error) => {
                        observation["error"] = error.json();
                        break;
                    }
                }
            }
        }
    };
    let perform = async {
        if Instant::now() >= deadline {
            return json!({"code":"BIZ_ERROR","reason":"deadline_exceeded","operation":op,
                "phase":"not_sent","dispatch":"not_sent","effect":null});
        }
        // The only write. Every subsequent request is a read.
        let initial = async {
            let outcome = client.call("act", params, Some(&op)).await;
            resolve_outcome(client, &op, outcome).await
        };
        let Ok(mut report) = timeout_at(deadline, initial).await else {
            return unknown(&op, json!({"code":"DEADLINE_EXCEEDED"})).json();
        };
        if wait != "accepted" && in_progress(&report) {
            report = wait_for_receipt(report, deadline, || lookup(client, &op)).await;
        }
        let Some(reader) = read else { return report };
        if !may_read_effect(&report) {
            return report;
        }
        while Instant::now() < deadline {
            let read = query(client, reader, filter.clone());
            let Ok(sample) = timeout_at(deadline, read).await else {
                break;
            };
            record_sample(&mut report, &op, sample);
            if wait != "effect" || report["effect"] != false || report.get("code").is_some() {
                break;
            }
            let next = (Instant::now() + Duration::from_millis(100)).min(deadline);
            let _ = timeout_at(next, wake.notified()).await;
        }
        report
    };
    tokio::pin!(perform);
    let mut report = tokio::select! {
        report = &mut perform => report,
        () = observe => perform.await,
    };
    if wait == "effect" {
        report["observation"] = observation;
        if report["effect"] != true && report.get("code").is_none() {
            report["code"] = json!("EFFECT_UNCONFIRMED");
            report["reason"] = json!("outcome_unknown");
        }
    }
    finish(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_accepts_only_one_operation_in_the_expected_reply_branch() {
        let op = json!({"actionId":"original","result":{"type":"object"}});
        for input in [
            op.clone(),
            json!({"operation":op}),
            json!({"ok":true,"result":{"operation":op}}),
            json!({"ok":false,"error":{"operation":op}}),
        ] {
            assert_eq!(status_operation(&input).unwrap(), &op);
        }
        for input in [
            json!({"ok":true,"result":{"operation":null}}),
            json!({"ok":false,"result":{"operation":op}}),
            json!({"ok":true,"error":{"operation":op}}),
            json!({"ok":true,"operation":op,"result":{"operation":op}}),
            json!({"ok":true,"result":{"operation":op},"error":{"operation":op}}),
            json!({"operation":op,"actionId":"another"}),
            json!({"result":{"operation":op}}),
        ] {
            assert!(status_operation(&input).is_err(), "{input}");
        }
    }

    #[test]
    fn biz_partial_preserves_sent_receipt_without_confirming_effect() {
        let op = json!({"actionId":"original"});
        for released in [json!(false), Value::Null, json!(true)] {
            let value = json!({"actionId":"original","status":"dispatched","detail":{
                "partial":true,"pending":true,"dispatched":true,"released":released,"stage":"input"}});
            let report = receipt(&op, Ok(value.clone()));
            assert_eq!(report["code"], "OUTCOME_UNKNOWN");
            assert_eq!(report["reason"], "outcome_unknown");
            assert_eq!(report["dispatch"], "sent");
            assert_eq!(report["released"], released);
            assert_eq!(report["receipt"], value);
            assert!(report["effect"].is_null());
            assert!(!may_read_effect(&report));
            assert!(finish(report).is_err());
        }
        for stage in ["accepted", "running", "dispatched"] {
            let report = receipt(
                &op,
                Ok(json!({"actionId":"original","status":stage,"detail":{"released":false}})),
            );
            assert!(report.get("code").is_none());
            assert_eq!(may_read_effect(&report), stage == "dispatched");
        }
    }

    #[test]
    fn biz_callback_delivery_is_distinct_from_acceptance() {
        let op = json!({"actionId":"original"});
        for (phase, detail, dispatch, code, read) in [
            (
                "rejected",
                json!({"dispatched":true,"accepted":false}),
                "sent",
                json!("ACTION_REJECTED"),
                false,
            ),
            (
                "observed",
                json!({"dispatched":true,"released":true}),
                "sent",
                Value::Null,
                true,
            ),
            (
                "dispatched",
                json!({"dispatched":true,"accepted":null,"pending":true,"code":"OUTCOME_UNKNOWN"}),
                "sent",
                json!("OUTCOME_UNKNOWN"),
                false,
            ),
            (
                "dispatched",
                json!({"dispatched":true,"pending":true}),
                "sent",
                Value::Null,
                true,
            ),
            (
                "rejected",
                json!({"dispatched":true,"notExecuted":true}),
                "unknown",
                json!("OUTCOME_UNKNOWN"),
                false,
            ),
            (
                "dispatched",
                json!({"notExecuted":true}),
                "unknown",
                json!("OUTCOME_UNKNOWN"),
                false,
            ),
            (
                "dispatched",
                json!({"dispatched":false}),
                "unknown",
                json!("OUTCOME_UNKNOWN"),
                false,
            ),
        ] {
            let reply = json!({"actionId":"original","status":phase,"detail":detail});
            let report = receipt(&op, Ok(reply.clone()));
            assert_eq!(report["receipt"], reply);
            assert_eq!(report["dispatch"], dispatch);
            assert_eq!(report["code"], code);
            assert_eq!(may_read_effect(&report), read);
        }
    }

    #[test]
    fn biz_explicit_non_execution_is_terminal_but_lookup_failure_is_not() {
        let op = json!({"actionId":"original"});
        for reply in [
            Err(Failure::Remote(json!({"code":"not_dispatched"}))),
            Err(Failure::Remote(
                json!({"code":"ACTION_REJECTED","detail":{"notExecuted":true}}),
            )),
            Ok(json!({"actionId":"original","status":"not_dispatched"})),
            Ok(
                json!({"actionId":"original","status":"rejected","detail":{"code":"NOT_DISPATCHED"}}),
            ),
            Ok(json!({"actionId":"original","status":"rejected","detail":{"notExecuted":true}})),
        ] {
            let report = receipt(&op, reply);
            assert_eq!(report["phase"], "rejected");
            assert_eq!(report["dispatch"], "not_sent");
            assert!(!may_read_effect(&report));
            assert!(finish(report).is_err());
        }
        let unavailable = receipt(
            &op,
            Err(Failure::Remote(
                json!({"code":"SESSION_MISMATCH","dispatch":"not_sent"}),
            )),
        );
        assert_eq!(unavailable["dispatch"], "unknown");
        assert!(!may_read_effect(&unavailable));
    }

    #[test]
    fn biz_original_reader_allows_optional_output_only_and_pins_dependencies() {
        let op = json!({"readBinding":{"method":"extension","name":"dnf.query"},"readModule":"demo",
            "readParams":{"type":"object","properties":{},"additionalProperties":false,"required":[]},
            "readResult":{"type":"object","properties":{"old":{"type":"integer","minimum":0}},"required":["old"]}});
        let mut row = json!({"binding":op["readBinding"],"module":"demo","params":op["readParams"],"result":op["readResult"]});
        row["result"]["properties"]["added"] = json!({"type":"boolean"});
        row["params"]["description"] = json!("changed");
        assert!(same_reader(&op, &row));
        for (key, new) in [
            ("module", json!("other")),
            ("binding", json!({})),
            ("requires", json!([])),
            ("params", json!({})),
        ] {
            let mut changed = row.clone();
            changed[key] = new;
            assert!(!same_reader(&op, &changed));
        }
        row["result"]["properties"]["old"]["minimum"] = json!(1);
        assert!(!same_reader(&op, &row));
    }

    #[tokio::test]
    async fn biz_recovered_receipt_needs_a_terminal_stage_within_the_original_deadline() {
        let op = json!({"actionId":"original"});
        let stage = |name: &str| receipt(&op, Ok(json!({"actionId":"original","status":name})));
        let mut accepted = stage("accepted");
        accepted["interruption"] = json!({"code":"TRANSPORT_ERROR"});
        let mut replies = [stage("running"), stage("dispatched")].into_iter();
        let completed = wait_for_receipt(accepted, Instant::now() + Duration::from_secs(3), || {
            std::future::ready(replies.next().unwrap())
        })
        .await;
        assert_eq!(completed["phase"], "dispatched");
        assert_eq!(completed["interruption"]["code"], "TRANSPORT_ERROR");
        let timed_out = wait_for_receipt(stage("running"), Instant::now(), || {
            std::future::ready(stage("dispatched"))
        })
        .await;
        let error = finish(timed_out).unwrap_err().json();
        assert_eq!(error["phase"], "running");
        assert_eq!(error["operation"], op);
        assert_eq!(error["code"], "OUTCOME_UNKNOWN");
        assert_eq!(error["cause"]["code"], "DEADLINE_EXCEEDED");
    }

    #[test]
    fn biz_stop_distinguishes_unsent_rejected_and_unconfirmed_controls() {
        let op = json!({"actionId":"original"});
        let unsent = json!({"code":"SERVICE_UNAVAILABLE","dispatch":"not_sent"});
        assert_eq!(rejection(&op, unsent.clone())["dispatch"], "not_sent");
        let reject = |error| {
            stop_response(&op, "stop", Err(Failure::Remote(error)))
                .unwrap_err()
                .json()
        };
        assert_eq!(reject(unsent)["phase"], "not_sent");
        assert_eq!(
            reject(json!({"code":"ACTION_NOT_CANCELLABLE"}))["phase"],
            "rejected"
        );
        let lost = stop_response(&op, "stop", Err(Failure::Transport("lost".into()))).unwrap();
        let pending = receipt(
            &op,
            Ok(json!({"actionId":"original","status":"accepted",
            "detail":{"stopRequested":true,"stopped":true,"released":true}})),
        );
        let pending = stop_result(lost.clone(), pending).unwrap_err().json();
        assert_eq!(pending["code"], "OUTCOME_UNKNOWN");
        assert_eq!(pending["stopRequested"], true);
        assert!(pending["stopped"].is_null());
        assert!(pending["released"].is_null());
        let confirmed = stop_result(
            lost,
            json!({"stopRequested":true,"stopped":true,"released":false}),
        )
        .unwrap();
        assert_eq!(confirmed["phase"], "stopped");
        assert_eq!(confirmed["dispatch"], "unknown");
        assert_eq!(confirmed["released"], false);
    }

    #[test]
    fn status_preserves_recorded_rejections_and_missing_receipts_stay_unknown() {
        let op = json!({"actionId":"test"});
        for code in [
            "stale_target",
            "modal_open",
            "wrong_scene",
            "ACTION_CONFLICT",
            "ACTION_EXPIRED",
            "ACTION_UNKNOWN",
            "INSTANCE_CHANGED",
            "EVENT_SOURCE_LOST",
        ] {
            let report = receipt(&op, Err(Failure::Remote(json!({"code":code}))));
            let rejected = matches!(
                code,
                "stale_target" | "modal_open" | "wrong_scene" | "ACTION_CONFLICT"
            );
            assert_eq!(
                report["phase"],
                if rejected { "rejected" } else { "unknown" }
            );
            assert_eq!(report["cause"]["code"], code);
        }
    }

    #[test]
    fn instance_limits_reject_before_submission() {
        let row = json!({"params":{"type":"object","additionalProperties":false,"required":["slot","part"],"properties":{"slot":{"type":"integer","minimum":1,"maximum":64},"part":{"type":"string"}}},
            "options":{"limits":{"slot":{"minimum":9,"maximum":40},"part":{"enum":["weapon"]}}}});
        for slot in [9, 40] {
            assert!(validate(&row, &json!({"slot":slot,"part":"weapon"})).is_ok());
        }
        for args in [
            json!({"slot":8,"part":"weapon"}),
            json!({"slot":41,"part":"weapon"}),
            json!({"slot":40,"part":"top"}),
        ] {
            assert_eq!(
                validate(&row, &args).unwrap_err().json()["reason"],
                "missing_option"
            );
        }
    }

    #[test]
    fn panel_preserves_caller_guards_and_rejects_unknown_state() {
        let defs: Value =
            serde_json::from_str(include_str!("../../../../contracts/ui.json")).unwrap();
        let mapping = &defs["contracts"][1]["effect"];
        let sample = json!({"complete":true,"scope":{"character":"A","scene":"town"},"value":{"open":false,"windowRef":null}});
        for key in ["expectedOpen", "character"] {
            let mut args = json!({"open":true});
            args[key] = if key == "character" {
                json!("B")
            } else {
                json!(true)
            };
            let original = args.clone();
            assert_eq!(
                effect::guard(mapping, &mut args, &sample).unwrap_err(),
                "stale_target"
            );
            assert_eq!(args, original);
        }
        for path in [
            "/complete",
            "/scope/character",
            "/value/open",
            "/scope/scene",
        ] {
            let mut unknown = sample.clone();
            *unknown.pointer_mut(path).unwrap() = Value::Null;
            assert!(effect::guard(mapping, &mut json!({"open":true}), &unknown).is_err());
        }
        let mut changed = sample;
        changed["scope"]["character"] = json!("B");
        let mut report = json!({});
        record_sample(
            &mut report,
            &json!({"args":{"character":"A","open":false},"effect":mapping}),
            Ok(changed),
        );
        assert_eq!(report["effect"], Value::Null);
        assert_eq!(report["readError"]["reason"], "stale_target");
    }
}
