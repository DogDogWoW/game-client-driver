mod business;
pub use business::{can_stop, not_executed, Business};
#[cfg(test)]
mod tests;

use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{hash_map::DefaultHasher, HashMap, VecDeque},
    hash::{Hash, Hasher},
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, WriteHalf},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, ServerOptions},
    sync::{mpsc, oneshot, Mutex},
    time::{sleep, timeout, Instant},
};
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
};

pub const PREFIX: &str = r"\\.\pipe\";
const PIPE_BUSY: i32 = 231;
const CREATE_NO_WINDOW: u32 = 0x08000000;
const DIAGNOSTICS_SUBSCRIPTION: &str = "game-driverctl-diagnostics";
// Leave time within the server's 120-second receipt window for the final exchange.
const ACTION_RECOVERY: Duration = Duration::from_secs(100);

pub fn driver_endpoint(instance: &str) -> String {
    format!("{PREFIX}game-driver-{instance}")
}

fn service_endpoint(endpoint: &str, owner: Option<&str>) -> String {
    let mut hasher = DefaultHasher::new();
    endpoint.to_ascii_lowercase().hash(&mut hasher);
    if let Some(owner) = owner {
        owner.hash(&mut hasher);
        return format!(
            "{PREFIX}game-driverctl-session-biz4-{:016x}",
            hasher.finish()
        );
    }
    format!("{PREFIX}game-driverctl-session-v7-{:016x}", hasher.finish())
}

fn request(method: &str, params: Value) -> Value {
    json!({"requestId": Uuid::new_v4().to_string(), "method": method, "params": params})
}

async fn connect(endpoint: &str, limit: Duration) -> io::Result<NamedPipeClient> {
    let deadline = Instant::now() + limit;
    loop {
        match ClientOptions::new().open(endpoint) {
            Ok(pipe) => return Ok(pipe),
            Err(error)
                if Instant::now() < deadline
                    && (error.kind() == io::ErrorKind::NotFound
                        || error.raw_os_error() == Some(PIPE_BUSY)) =>
            {
                sleep(Duration::from_millis(30)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

struct Wire<T> {
    pipe: BufReader<T>,
    line: Vec<u8>,
    event_cursor: u64,
    recent_events: VecDeque<Value>,
    response_bytes: usize,
    push_bytes: u64,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Wire<T> {
    fn new(pipe: T) -> Self {
        Self {
            pipe: BufReader::new(pipe),
            line: Vec::new(),
            event_cursor: 0,
            recent_events: VecDeque::new(),
            response_bytes: 0,
            push_bytes: 0,
        }
    }

    async fn read(&mut self) -> io::Result<Value> {
        if self.pipe.read_until(b'\n', &mut self.line).await? == 0 || !self.line.ends_with(b"\n") {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.response_bytes = self.line.strip_suffix(b"\n").unwrap_or(&self.line).len();
        let result = serde_json::from_slice(&self.line)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
        self.line.clear();
        let value: Value = result?;
        if let Some(cursor) = value["eventSeq"].as_u64() {
            self.push_bytes += self.response_bytes as u64;
            self.event_cursor = self.event_cursor.max(cursor);
            if self.recent_events.len() == 8 {
                self.recent_events.pop_front();
            }
            self.recent_events.push_back(value.clone());
        }
        Ok(value)
    }

    async fn write(&mut self, value: &Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(value)?;
        bytes.push(b'\n');
        self.pipe.get_mut().write_all(&bytes).await
    }

    async fn exchange(&mut self, request: &Value, limit: Duration) -> io::Result<Value> {
        timeout(limit, async {
            self.write(request).await?;
            loop {
                let response = self.read().await?;
                if response.get("eventSeq").is_some() {
                    continue;
                }
                if response.get("requestId") == request.get("requestId") {
                    return Ok(response);
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected response ID",
                ));
            }
        })
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }
}

#[derive(Debug)]
pub enum Failure {
    Transport(String),
    TemporaryTransport(String),
    Remote(Value),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(740) {
            return Self::Remote(json!({
                "code":"ACCESS_DENIED",
                "message":"Windows denied access. Check that game-driverctl and the client run under the intended account and integrity level.",
                "osError":error.raw_os_error()
            }));
        }
        if matches!(
            error.kind(),
            io::ErrorKind::TimedOut
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::NotFound
                | io::ErrorKind::ConnectionReset
        ) || matches!(error.raw_os_error(), Some(109 | 231 | 232 | 233))
        {
            return Self::TemporaryTransport(error.to_string());
        }
        Self::Transport(error.to_string())
    }
}

impl Failure {
    pub fn json(self) -> Value {
        match self {
            Self::Transport(message) => json!({"code":"TRANSPORT_ERROR","message":message}),
            Self::TemporaryTransport(message) => {
                json!({"code":"TRANSPORT_ERROR","message":message,"retryable":true})
            }
            Self::Remote(error) => error,
        }
    }

    pub fn is_temporary_transport(&self) -> bool {
        matches!(self, Self::TemporaryTransport(_))
            || matches!(self, Self::Remote(error) if error["code"] == "TRANSPORT_ERROR" && error["retryable"] == true)
    }
}

fn result(response: Value) -> Result<Value, Failure> {
    match response["ok"].as_bool() {
        Some(true) if response.get("result").is_some() => Ok(response["result"].clone()),
        Some(false) if response["error"]["code"].is_string() => {
            Err(Failure::Remote(response["error"].clone()))
        }
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "invalid protocol response").into()),
    }
}

fn limit(method: &str, params: &Value) -> Duration {
    let timeout_ms = if matches!(
        method,
        "wait"
            | "ui.wait"
            | "ui.wait_change"
            | "panel.wait"
            | "state.wait"
            | "__wait_state_event"
            | "close"
    ) {
        params["timeoutMs"].as_u64().unwrap_or(30_000).min(300_000)
    } else {
        0
    };
    Duration::from_millis(timeout_ms + 8_000)
}

pub async fn invoke(endpoint: &str, method: &str, params: Value) -> Result<Value, Failure> {
    invoke_measured(endpoint, method, params).await?.0
}

pub async fn invoke_measured(
    endpoint: &str,
    method: &str,
    params: Value,
) -> Result<(Result<Value, Failure>, u64), Failure> {
    let (value, bytes, _) = invoke_with_instance(endpoint, method, params, None).await?;
    Ok((value, bytes))
}

pub async fn invoke_with_instance(
    endpoint: &str,
    method: &str,
    params: Value,
    expected_instance: Option<&str>,
) -> Result<(Result<Value, Failure>, u64, Option<String>), Failure> {
    // Do not let a caller feed a new contract envelope to a pre-upgrade
    // service that can retransmit an act. Legacy action kinds are unchanged.
    if matches!(method, "act" | "action") && is_contract_action(&params) {
        return Err(crate::invalid("use biz act for a DNF contract action"));
    }
    let pipe = connect_service(endpoint).await?;
    let mut duration = limit(method, &params) * 2 + Duration::from_secs(12);
    if matches!(method, "act" | "action") {
        duration += ACTION_RECOVERY;
    }
    let mut req = request(method, params);
    if let Some(instance) = expected_instance {
        req["expectedInstance"] = json!(instance);
    }
    let response = Wire::new(pipe).exchange(&req, duration).await?;
    let bytes = response["responseBytes"].as_u64().unwrap_or_default();
    let instance = response["instanceId"].as_str().map(str::to_owned);
    Ok((result(response), bytes, instance))
}

async fn connect_service(endpoint: &str) -> Result<NamedPipeClient, Failure> {
    connect_for(endpoint, None).await
}

async fn connect_for(endpoint: &str, owner: Option<&str>) -> Result<NamedPipeClient, Failure> {
    let service = service_endpoint(endpoint, owner);
    let pipe = match ClientOptions::new().open(&service) {
        Ok(pipe) => pipe,
        Err(error) => {
            if error.kind() == io::ErrorKind::NotFound {
                Command::new(std::env::current_exe()?)
                    .args([
                        if owner.is_some() {
                            "__serve_biz"
                        } else {
                            "__serve"
                        },
                        endpoint,
                    ])
                    .args(owner)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()?;
            } else if error.raw_os_error() != Some(PIPE_BUSY) {
                return Err(error.into());
            }
            connect(&service, Duration::from_secs(10)).await?
        }
    };
    Ok(pipe)
}

#[derive(Default)]
struct Session {
    business: bool,
    info: Option<Value>,
    actions: HashMap<String, business::Record>,
    wire: Option<DriverWire>,
    identity: Option<Value>,
    cursor: u64,
    replay_cursor: u64,
    response_bytes: usize,
    last_state: Option<Value>,
    recent_events: VecDeque<Value>,
    handshakes: u64,
    completed_push_bytes: u64,
}

impl Session {
    fn instance(&self) -> Option<&str> {
        self.identity.as_ref()?.get("instanceId")?.as_str()
    }

    fn check_instance(&self, expected: Option<&str>) -> Result<(), Failure> {
        if expected.is_some() && self.instance() != expected {
            return Err(Failure::Remote(json!({"code":"INSTANCE_CHANGED",
                "message":"Scenario target changed","expected":expected,"actual":self.instance()})));
        }
        Ok(())
    }

    fn disconnected(&mut self) {
        if let Some(wire) = self.wire.take() {
            let state = wire.state.borrow();
            self.replay_cursor = state.event_cursor;
            self.completed_push_bytes += state.push_bytes;
            if !state.recent_events.is_empty() {
                self.recent_events = state.recent_events.clone();
            }
        }
    }

    fn metrics(&self) -> Value {
        let active_push_bytes = self
            .wire
            .as_ref()
            .map_or(0, |wire| wire.state.borrow().push_bytes);
        json!({"handshakes":self.handshakes,"pushBytes":self.completed_push_bytes + active_push_bytes})
    }

    async fn attach(&mut self, endpoint: &str, resync: bool) -> Result<(), Failure> {
        let pipe = connect(endpoint, Duration::from_secs(2)).await?;
        let mut wire = Wire::new(pipe);
        let (method, params) = match &self.identity {
            Some(identity) => (
                "session.resume",
                json!({"sessionId":identity["sessionId"],"instanceId":identity["instanceId"],"resumeToken":identity["resumeToken"],"cursor":self.replay_cursor,"resync":resync}),
            ),
            None => (
                "session.open",
                json!({"apiVersions":[{"major":1,"minor":2}]}),
            ),
        };
        let identity = result(
            wire.exchange(&request(method, params), Duration::from_secs(3))
                .await?,
        )?;
        self.handshakes += 1;
        let handshake_cursor = identity["cursor"].as_u64().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "session reply missing cursor")
        })?;
        wire.event_cursor = wire.event_cursor.max(handshake_cursor);
        if self.identity.is_none() || resync {
            self.cursor = handshake_cursor;
        }
        let diagnostics_cursor = if self.identity.is_some() && !resync {
            self.replay_cursor
        } else {
            handshake_cursor
        };
        let mut driver = DriverWire::new(wire)?;
        if self.business {
            let info =
                business::verify(endpoint, &identity, self.identity.as_ref(), &mut driver).await?;
            if self.identity.is_some() && self.info.as_ref() != Some(&info) {
                return Err(Failure::Remote(json!({"code":"DISCOVERY_MISMATCH"})));
            }
            self.info = Some(info);
        } else if identity["apiVersion"]["minor"].as_u64().unwrap_or(0) >= 2
            && !identity["capabilities"]
                .as_array()
                .is_some_and(|capabilities| {
                    capabilities
                        .iter()
                        .any(|capability| capability == "events.recent")
                })
            && identity["eventKinds"]
                .as_array()
                .is_some_and(|kinds| !kinds.is_empty())
        {
            let mut params = json!({"subscriptionId":DIAGNOSTICS_SUBSCRIPTION,
                "kinds":identity["eventKinds"],"cursor":diagnostics_cursor});
            let (reply, _) = driver
                .exchange(
                    &request("events.subscribe", params.clone()),
                    Duration::from_secs(5),
                )
                .await?;
            if matches!(result(reply), Err(Failure::Remote(error)) if error["code"] == "CURSOR_EXPIRED")
            {
                params.as_object_mut().unwrap().remove("cursor");
                let _ = driver
                    .exchange(&request("events.subscribe", params), Duration::from_secs(5))
                    .await?;
            }
        }
        self.identity = Some(identity);
        self.wire = Some(driver);
        Ok(())
    }

    async fn ensure_connection(
        &mut self,
        endpoint: &str,
        expected_instance: Option<&str>,
        expected_session: Option<&str>,
    ) -> Result<(), Failure> {
        if self
            .wire
            .as_ref()
            .is_some_and(|wire| wire.state.borrow().disconnected)
        {
            self.disconnected();
        }
        if self.wire.is_none() {
            if self.business && expected_session.is_some() && self.identity.is_none() {
                return Err(Failure::Remote(json!({"code":"SESSION_EXPIRED"})));
            }
            let mut attached = self.attach(endpoint, false).await;
            if matches!(&attached, Err(Failure::Remote(error)) if error["code"] == "CURSOR_EXPIRED")
            {
                attached = self.attach(endpoint, true).await;
            }
            if let Err(error) = attached {
                if self.business
                    && matches!(&error,Failure::Remote(e) if matches!(e["code"].as_str(),
                    Some("SESSION_EXPIRED"|"INSTANCE_CHANGED"|"INVALID_RESUME_TOKEN")))
                {
                    self.actions.clear();
                }
                let fresh_target = expected_instance.is_none()
                    || (self.business
                        && self.identity.is_some()
                        && self.instance() != expected_instance);
                if expected_session.is_some()
                    || !matches!(&error, Failure::Remote(error) if error["code"] == "SESSION_EXPIRED"
                        || (error["code"] == "INSTANCE_CHANGED" && fresh_target))
                {
                    return Err(error);
                }
                self.identity = None;
                self.actions.clear();
                self.attach(endpoint, false).await?;
                self.last_state = None;
                self.recent_events.clear();
            }
        }
        self.check_instance(expected_instance)?;
        if expected_session.is_some()
            && self
                .identity
                .as_ref()
                .and_then(|identity| identity["sessionId"].as_str())
                != expected_session
        {
            return Err(Failure::Remote(
                json!({"code":"SESSION_EXPIRED","message":"Original session could not be resumed"}),
            ));
        }
        Ok(())
    }

    async fn invoke(
        &mut self,
        endpoint: &str,
        method: &str,
        params: Value,
        expected_instance: Option<&str>,
    ) -> Result<Value, Failure> {
        let strict_state = method == "__wait_state";
        if !params.is_object() {
            return Err(Failure::Remote(
                json!({"code":"INVALID_PARAMS","message":"params must be an object"}),
            ));
        }
        for attempted in [false, true] {
            self.ensure_connection(endpoint, expected_instance, None)
                .await?;
            let duration = limit(method, &params);
            let driver_request = if strict_state {
                request("state", json!({}))
            } else {
                request(method, params.clone())
            };
            let response = self
                .wire
                .as_mut()
                .unwrap()
                .exchange(&driver_request, duration)
                .await;
            match response {
                Ok((response, bytes)) => {
                    self.response_bytes = bytes;
                    let value = result(response)?;
                    if method == "state" || strict_state {
                        self.last_state = value.get("snapshot").cloned();
                    } else if method == "snapshot" {
                        self.last_state = Some(value.clone());
                    }
                    return Ok(value);
                }
                Err(error) => {
                    self.disconnected();
                    if strict_state
                        && !matches!(
                            error.kind(),
                            io::ErrorKind::BrokenPipe
                                | io::ErrorKind::UnexpectedEof
                                | io::ErrorKind::ConnectionReset
                        )
                    {
                        return Err(error.into());
                    }
                    if method == "extension" {
                        return Err(Failure::Remote(
                            json!({"code":"OUTCOME_UNKNOWN","actionId":params["actionId"],"cause":error.to_string()}),
                        ));
                    }
                    if attempted {
                        return Err(error.into());
                    }
                }
            }
        }
        unreachable!()
    }

    async fn diagnostics(&mut self, endpoint: &str, expected_instance: Option<&str>) -> Value {
        if let Err(error) = self.check_instance(expected_instance) {
            return json!({"lastStateError":error.json(),"recentEvents":[]});
        }
        let previous_state = self.last_state.clone();
        let previous_events = self
            .wire
            .as_ref()
            .map(|wire| wire.state.borrow().recent_events.clone())
            .filter(|events| !events.is_empty())
            .unwrap_or_else(|| self.recent_events.clone());
        let state = self
            .invoke(endpoint, "state", json!({}), expected_instance)
            .await;
        let mut events = self
            .wire
            .as_ref()
            .map(|wire| wire.state.borrow().recent_events.clone())
            .filter(|events| !events.is_empty())
            .unwrap_or(previous_events);
        if self
            .identity
            .as_ref()
            .and_then(|identity| identity["capabilities"].as_array())
            .is_some_and(|capabilities| {
                capabilities
                    .iter()
                    .any(|capability| capability == "events.recent")
            })
        {
            if let Ok(recent) = self
                .invoke(endpoint, "events.recent", json!({}), expected_instance)
                .await
            {
                if let Some(recent) = recent["events"].as_array() {
                    events = recent.iter().cloned().collect();
                    self.recent_events = events.clone();
                }
            }
        }
        match state {
            Ok(state) => json!({"lastState":state["snapshot"],"recentEvents":events}),
            Err(error) => {
                json!({"lastState":previous_state,"lastStateError":error.json(),"recentEvents":events})
            }
        }
    }

    async fn close(
        &mut self,
        endpoint: &str,
        params: Value,
        expected_instance: Option<&str>,
        expected_session: Option<&str>,
    ) -> Result<Value, Failure> {
        let timeout_ms = match params.get("timeoutMs") {
            None if params.is_object() => 30_000,
            Some(value) if value.as_u64().is_some_and(|ms| (1..=300_000).contains(&ms)) => {
                value.as_u64().unwrap()
            }
            _ => {
                return Err(Failure::Remote(
                    json!({"code":"INVALID_PARAMS","message":"close timeoutMs must be 1..300000"}),
                ))
            }
        };
        self.ensure_connection(endpoint, expected_instance, expected_session)
            .await?;
        let wire = self.wire.as_mut().unwrap();
        let pid = wire.pid;
        if params
            .get("expectedPid")
            .is_some_and(|expected| *expected != pid)
            || endpoint
                .to_ascii_lowercase()
                .strip_prefix(&driver_endpoint(""))
                .and_then(|value| value.parse::<u32>().ok())
                .is_some_and(|expected| expected != pid)
        {
            return Err(Failure::Remote(
                json!({"code":"INSTANCE_CHANGED","message":"pipe owner PID differs from target PID"}),
            ));
        }
        let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if raw.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        // The action is sent on this already authenticated pipe. After a process
        // exit that pipe cannot deliver a close request to a replacement process.
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| Failure::Transport(error.to_string()))?;
        let action_id = format!("{}:{}", stamp.as_millis(), Uuid::new_v4());
        let body = close_request(
            self.identity
                .as_ref()
                .ok_or_else(|| Failure::Remote(json!({"code":"DISCOVERY_MISMATCH"})))?,
            pid,
        )?;
        let negotiated = body.get("contractVersion").is_some();
        if negotiated && !self.business {
            // The ordinary command channel has no cached business discovery.
            business::verify(endpoint, self.identity.as_ref().unwrap(), None, wire).await?;
        }
        let action = request("act", json!({"actionId":action_id,"action":body}));
        if unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return Err(Failure::Remote(
                json!({"code":"INSTANCE_CHANGED","message":"target process ended before close"}),
            ));
        }
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let exited = async {
            loop {
                match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
                    WAIT_OBJECT_0 => return Ok(()),
                    WAIT_TIMEOUT => sleep(Duration::from_millis(25)).await,
                    _ => return Err(io::Error::last_os_error()),
                }
            }
        };
        tokio::pin!(exited);
        // Ensure that the close request is submitted before observing an exit.
        let pending = match wire.send(&action).await {
            Ok(pending) => pending,
            Err(error) => {
                self.disconnected();
                return Err(Failure::Remote(
                    json!({"code":"OUTCOME_UNKNOWN","actionId":action_id,
                    "pid":pid,"cause":error.to_string()}),
                ));
            }
        };
        let mut close_status = "outcome_unknown";
        let exchanged = tokio::select! {
            biased;
            response = pending.receive(deadline.saturating_duration_since(Instant::now())) => Some(response),
            observed = &mut exited => { observed?; None },
        };
        let observed = exchanged.is_none();
        if let Some(Ok((response, bytes))) = exchanged {
            self.response_bytes = bytes;
            let outcome = result(response).map_err(|error| {
                let mut receipt = error.json();
                receipt["actionId"] = json!(action_id);
                Failure::Remote(receipt)
            })?;
            if outcome["status"] == "rejected" {
                return Err(Failure::Remote(
                    json!({"code":"CLOSE_REJECTED","actionId":action_id,"outcome":outcome}),
                ));
            }
            if !negotiated
                || (outcome["actionId"] == action_id
                    && matches!(outcome["status"].as_str(), Some("dispatched" | "observed"))
                    && outcome["detail"]["partial"] != true
                    && outcome["detail"]["code"] != "OUTCOME_UNKNOWN")
            {
                close_status = "dispatched";
            }
        } else {
            self.disconnected();
        }
        if !observed {
            match tokio::time::timeout_at(deadline, exited).await {
                Ok(observed) => observed?,
                Err(_) => {
                    return Err(Failure::Remote(
                        json!({"code":"CLOSE_TIMEOUT","pid":pid,"status":close_status,"actionId":action_id}),
                    ))
                }
            }
        }
        Ok(json!({"pid":pid,"status":"observed","actionId":action_id,"requestStatus":close_status}))
    }
}

// Pick a single advertised route before sending on the authenticated pipe.
// Never retry a close through a different entry after an uncertain dispatch.
fn close_request(identity: &Value, pid: u32) -> Result<Value, Failure> {
    let declared = |kind: &str| {
        identity["actionCapabilities"]
            .as_array()
            .is_some_and(|rows| rows.iter().filter(|item| item["kind"] == kind).count() == 1)
    };
    let mismatch =
        || Failure::Remote(json!({"code":"DISCOVERY_MISMATCH","message":"No usable close action"}));
    match identity.get("closeAction") {
        Some(route) => {
            let kind = route["kind"]
                .as_str()
                .filter(|kind| {
                    !kind.is_empty()
                        && declared(kind)
                        && !matches!(*kind, "close" | "stop_action")
                        && identity["apiVersion"] == json!({"major":1,"minor":2})
                        && identity["capabilities"]
                            .as_array()
                            .is_some_and(|caps| caps.contains(&json!(format!("act.{kind}"))))
                })
                .ok_or_else(mismatch)?;
            let version = route["contractVersion"]
                .as_str()
                .filter(|v| {
                    v.split_once('.').is_some_and(|(major, minor)| {
                        [major, minor]
                            .iter()
                            .all(|part| part.parse::<u32>().is_ok_and(|n| n.to_string() == *part))
                    })
                })
                .ok_or_else(mismatch)?;
            Ok(json!({"kind":kind,"contractVersion":version,"args":{"pid":pid,"confirm":true}}))
        }
        None if declared("close") || identity.get("actionCapabilities").is_none() => {
            Ok(json!({"kind":"close"}))
        }
        None => Err(mismatch()),
    }
}

pub async fn serve(endpoint: &str, owner: Option<&str>) -> io::Result<()> {
    let path = service_endpoint(endpoint, owner);
    let server = match ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(&path)
    {
        Ok(server) => server,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Ok(()),
        Err(error) => return Err(error),
    };
    let business = owner.is_some();
    let shared = Rc::new(Mutex::new(Session {
        business,
        ..Session::default()
    }));
    let mut server = server;
    let mut clients = tokio::task::JoinSet::new();
    // The maintenance future never completes and never resets service idle time.
    let maintenance = business::maintain(&shared, endpoint);
    tokio::pin!(maintenance);
    loop {
        tokio::select! {
            _=&mut maintenance, if business=>unreachable!(),
            connected = server.connect() => {
                connected?;
                let next = ServerOptions::new().reject_remote_clients(true).create(&path)?;
                let connected = std::mem::replace(&mut server, next);
                let shared = shared.clone();
                let endpoint = endpoint.to_owned();
                clients.spawn_local(async move { serve_client(connected, &endpoint, &shared, business).await });
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
            _ = business::idle(&shared, business, Duration::from_secs(600)), if clients.is_empty() => return Ok(()),
        }
    }
}

async fn serve_client(
    server: tokio::net::windows::named_pipe::NamedPipeServer,
    endpoint: &str,
    shared: &Mutex<Session>,
    business: bool,
) {
    let mut wire = Wire::new(server);
    let Ok(Ok(mut req)) = timeout(Duration::from_secs(3), wire.read()).await else {
        return;
    };
    let method = req["method"].as_str().unwrap_or_default();
    let params = req["params"].clone();
    let expected_instance = req["expectedInstance"].as_str();
    if method == "__watch"
        && (!business || (expected_instance.is_some() && req["expectedSession"].is_string()))
    {
        if !business {
            req.as_object_mut().unwrap().remove("expectedSession");
        }
        serve_watch(wire, endpoint, shared, req).await;
        return;
    }
    let (response, bytes, instance) = if business {
        (business::forward(shared, endpoint, &req).await, 0, None)
    } else if matches!(method, "act" | "action") {
        parallel_act(shared, endpoint, method, params, expected_instance).await
    } else if matches!(
        method,
        "wait" | "ui.wait" | "ui.wait_change" | "panel.wait" | "state.wait" | "__wait_state_event"
    ) {
        let (wait_method, strict_instance) = match method {
            "__wait_state_event" => ("wait", true),
            method => (method, false),
        };
        parallel_wait(
            shared,
            endpoint,
            wait_method,
            params,
            strict_instance,
            expected_instance,
        )
        .await
    } else {
        let mut session = shared.lock().await;
        session.response_bytes = 0;
        let response = match method {
            "__metrics" => Ok(session.metrics()),
            "__diagnostics" => Ok(session.diagnostics(endpoint, expected_instance).await),
            "close" => {
                session
                    .close(endpoint, params, expected_instance, None)
                    .await
            }
            _ => {
                session
                    .invoke(endpoint, method, params, expected_instance)
                    .await
            }
        };
        let instance = session.instance().map(str::to_owned);
        (response, session.response_bytes, instance)
    };
    let mut response = match response {
        Ok(value) => {
            json!({"requestId":req["requestId"],"ok":true,"result":value,"responseBytes":bytes})
        }
        Err(error) => {
            json!({"requestId":req["requestId"],"ok":false,"error":error.json(),"responseBytes":bytes})
        }
    };
    if let Some(instance) = instance {
        response["instanceId"] = json!(instance);
    }
    if timeout(Duration::from_secs(3), wire.write(&response))
        .await
        .is_ok_and(|result| result.is_ok())
    {
        // Windows may discard unread bytes on disconnect. Wait for the CLI to read and close.
        let _ = timeout(Duration::from_secs(1), wire.read()).await;
    }
}

fn is_contract_action(params: &Value) -> bool {
    params["action"]["kind"]
        .as_str()
        .is_some_and(|kind| kind.starts_with("dnf."))
        && params["action"].get("contractVersion").is_some()
}

async fn parallel_act(
    shared: &Mutex<Session>,
    endpoint: &str,
    method: &str,
    mut params: Value,
    expected_instance: Option<&str>,
) -> (Result<Value, Failure>, usize, Option<String>) {
    if is_contract_action(&params) {
        return (
            Err(crate::invalid("use biz act for a DNF contract action")),
            0,
            None,
        );
    }
    if !params.is_object() {
        return (
            Err(Failure::Remote(
                json!({"code":"INVALID_PARAMS","message":"params must be an object"}),
            )),
            0,
            None,
        );
    }
    if params.get("actionId").is_none() {
        let stamp = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(stamp) => stamp,
            Err(error) => return (Err(Failure::Transport(error.to_string())), 0, None),
        };
        params["actionId"] = json!(format!("{}:{}", stamp.as_millis(), Uuid::new_v4()));
    }
    let unknown = |cause| {
        Failure::Remote(json!({"code":"OUTCOME_UNKNOWN",
        "actionId":params["actionId"],"cause":cause}))
    };
    let mut pinned = expected_instance.map(str::to_owned);
    let mut original_session = None;
    let mut original_process = None;
    let deadline = Instant::now() + ACTION_RECOVERY;
    let mut backoff = Duration::from_millis(100);
    let mut replay = false;
    loop {
        let opened = {
            let mut session = shared.lock().await;
            match session
                .ensure_connection(endpoint, pinned.as_deref(), original_session.as_deref())
                .await
            {
                Ok(()) => {
                    if !replay {
                        pinned = session.instance().map(str::to_owned);
                        original_session = session
                            .identity
                            .as_ref()
                            .and_then(|identity| identity["sessionId"].as_str())
                            .map(str::to_owned);
                    }
                    let driver = session.wire.as_mut().unwrap();
                    if !replay {
                        let pid = driver.pid;
                        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
                        if !handle.is_null() {
                            original_process =
                                Some((pid, unsafe { OwnedHandle::from_raw_handle(handle) }));
                        }
                    }
                    let connection = driver.state.clone();
                    let pending = driver.send(&request(method, params.clone())).await;
                    Ok((pending, connection))
                }
                Err(error) => Err(error),
            }
        };
        let failure = match opened {
            Err(error) if !replay => return (Err(error), 0, pinned),
            Err(error) => error,
            Ok((pending, connection)) => match match pending {
                Ok(pending) => pending.receive(limit(method, &params)).await,
                Err(error) => Err(error),
            } {
                Ok((response, bytes)) => {
                    let reply = result(response).map_err(|error| match &error {
                        Failure::Remote(value) if replay && value["code"] == "ACTION_EXPIRED" => {
                            unknown(error.json())
                        }
                        _ => error,
                    });
                    return (reply, bytes, pinned);
                }
                Err(error) => {
                    let mut session = shared.lock().await;
                    if session
                        .wire
                        .as_ref()
                        .is_some_and(|wire| Rc::ptr_eq(&wire.state, &connection))
                    {
                        session.disconnected();
                    }
                    error.into()
                }
            },
        };
        if let Some((pid, process)) = &original_process {
            if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
                let cause = json!({"code":"INSTANCE_EXITED","pid":pid});
                return (Err(unknown(cause)), 0, pinned);
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !failure.is_temporary_transport() || remaining.is_zero() || original_session.is_none() {
            return (Err(unknown(failure.json())), 0, pinned);
        }
        replay = true;
        sleep(backoff.min(remaining)).await;
        backoff = (backoff * 2).min(Duration::from_secs(2));
    }
}

async fn parallel_wait(
    shared: &Mutex<Session>,
    endpoint: &str,
    method: &str,
    mut params: Value,
    strict_instance: bool,
    expected_instance: Option<&str>,
) -> (Result<Value, Failure>, usize, Option<String>) {
    if !params.is_object()
        || params
            .get("timeoutMs")
            .is_some_and(|value| value.as_u64().is_none_or(|timeout| timeout > 300_000))
    {
        return (
            Err(Failure::Remote(
                json!({"code":"INVALID_PARAMS","message":"wait requires object params and timeoutMs between 0 and 300000"}),
            )),
            0,
            None,
        );
    }
    let default_cursor = method == "wait" && params.get("cursor").is_none();
    let mut pinned = expected_instance.map(str::to_owned);
    let wait_for = Duration::from_millis(params["timeoutMs"].as_u64().unwrap_or(30_000));
    let mut deadline = None;
    let mut backoff = Duration::from_millis(100);
    let interrupted = || {
        Failure::Remote(json!({"code":"WAIT_INTERRUPTED",
            "message":"Connection was interrupted before the wait could be recovered"}))
    };
    loop {
        let (pending, connection, request_limit, deadline) = {
            let mut session = shared.lock().await;
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return (Err(interrupted()), 0, pinned);
            }
            if session
                .wire
                .as_ref()
                .is_some_and(|wire| wire.state.borrow().disconnected)
            {
                session.disconnected();
            }
            if session.wire.is_none() {
                if strict_instance {
                    return (
                        Err(io::Error::from(io::ErrorKind::BrokenPipe).into()),
                        0,
                        pinned,
                    );
                }
                let attached = if let Some(deadline) = deadline {
                    let attached = tokio::time::timeout_at(
                        deadline,
                        session.ensure_connection(endpoint, pinned.as_deref(), None),
                    )
                    .await;
                    match attached {
                        Ok(result) => result,
                        Err(_) => return (Err(interrupted()), 0, pinned),
                    }
                } else {
                    session
                        .ensure_connection(endpoint, pinned.as_deref(), None)
                        .await
                };
                if let Err(error) = attached {
                    if let Some(deadline) = deadline.filter(|_| error.is_temporary_transport()) {
                        drop(session);
                        tokio::time::sleep_until((Instant::now() + backoff).min(deadline)).await;
                        backoff = (backoff * 2).min(Duration::from_secs(2));
                        continue;
                    }
                    return (Err(error), 0, pinned);
                }
            }
            if let Err(error) = session.check_instance(pinned.as_deref()) {
                return (Err(error), 0, pinned);
            }
            if pinned.is_none() {
                pinned = session.instance().map(str::to_owned);
            }
            if default_cursor && deadline.is_none() {
                params["cursor"] = json!(session.cursor);
            }
            let now = Instant::now();
            if deadline.is_some_and(|deadline| now >= deadline) {
                return (Err(interrupted()), 0, pinned);
            }
            let deadline = *deadline.get_or_insert(now + wait_for);
            let remaining = deadline.saturating_duration_since(now);
            params["timeoutMs"] = json!(remaining.as_millis() as u64);
            let driver = session.wire.as_mut().unwrap();
            let connection = driver.state.clone();
            let sent = driver.send(&request(method, params.clone())).await;
            (
                sent,
                connection,
                remaining + Duration::from_secs(8),
                deadline,
            )
        };
        let response = match pending {
            Ok(pending) => pending.receive(request_limit).await,
            Err(error) => Err(error),
        };
        let mut session = shared.lock().await;
        let same_connection = session
            .wire
            .as_ref()
            .is_some_and(|wire| Rc::ptr_eq(&wire.state, &connection));
        match response {
            Ok((response, bytes)) => {
                let value = result(response);
                if same_connection && !strict_instance {
                    if let Ok(value) = &value {
                        let cursor = value["event"]["eventSeq"].as_u64().or_else(|| {
                            (method == "wait"
                                && params.get("sequence").is_some()
                                && value["matched"] == true)
                                .then(|| value["cursor"].as_u64())
                                .flatten()
                        });
                        if let Some(cursor) = cursor {
                            session.cursor = session.cursor.max(cursor);
                        }
                    } else if matches!(&value, Err(Failure::Remote(error)) if error["code"] == "CURSOR_EXPIRED")
                        && default_cursor
                    {
                        session.cursor = connection.borrow().event_cursor;
                    }
                }
                return (value, bytes, pinned);
            }
            Err(error) => {
                if same_connection {
                    session.disconnected();
                }
                let timed_out = error.kind() == io::ErrorKind::TimedOut;
                let failure = Failure::from(error);
                if strict_instance || !failure.is_temporary_transport() {
                    return (Err(failure), 0, pinned);
                }
                if timed_out {
                    return (Err(interrupted()), 0, pinned);
                }
                drop(session);
                tokio::time::sleep_until((Instant::now() + backoff).min(deadline)).await;
                backoff = (backoff * 2).min(Duration::from_secs(2));
            }
        }
    }
}
pub fn sessions() -> io::Result<Vec<String>> {
    let mut endpoints = Vec::new();
    for entry in std::fs::read_dir(PREFIX)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.to_ascii_lowercase().starts_with("game-driver-") {
            endpoints.push(format!("{PREFIX}{name}"));
        }
    }
    endpoints.sort_unstable();
    Ok(endpoints)
}

pub async fn ready(endpoint: &str, duration: Duration) -> io::Result<u32> {
    let pipe = connect(endpoint, duration).await?;
    pipe_owner(&pipe)
}

fn pipe_owner(pipe: &NamedPipeClient) -> io::Result<u32> {
    let mut pid = 0;
    if unsafe {
        windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(
            pipe.as_raw_handle(),
            &mut pid,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

type Response = (Value, usize);

#[derive(Default)]
struct DriverState {
    event_cursor: u64,
    recent_events: VecDeque<Value>,
    requests: HashMap<String, oneshot::Sender<Response>>,
    watchers: HashMap<String, mpsc::Sender<Value>>,
    subscribing: HashMap<String, (String, mpsc::Sender<Value>)>,
    disconnected: bool,
    invalid_response: bool,
    push_bytes: u64,
}

struct DriverWire {
    writer: WriteHalf<BufReader<NamedPipeClient>>,
    reader: tokio::task::JoinHandle<()>,
    state: Rc<RefCell<DriverState>>,
    pid: u32,
}

impl DriverWire {
    fn new(wire: Wire<NamedPipeClient>) -> io::Result<Self> {
        let pid = pipe_owner(wire.pipe.get_ref())?;
        let state = Rc::new(RefCell::new(DriverState {
            event_cursor: wire.event_cursor,
            recent_events: wire.recent_events,
            push_bytes: wire.push_bytes,
            ..Default::default()
        }));
        // Split the buffered stream so replay prefetched during the handshake remains readable.
        let (reader, writer) = tokio::io::split(wire.pipe);
        let process_state = state.clone();
        let reader = tokio::task::spawn_local(async move {
            let mut lines = BufReader::new(reader);
            let mut line = Vec::new();
            while lines
                .read_until(b'\n', &mut line)
                .await
                .is_ok_and(|size| size != 0)
            {
                if !line.ends_with(b"\n") {
                    break;
                }
                let parsed = serde_json::from_slice::<Value>(&line);
                let bytes = line.strip_suffix(b"\n").unwrap_or(&line).len();
                line.clear();
                let Ok(value) = parsed else {
                    process_state.borrow_mut().invalid_response = true;
                    break;
                };
                let mut state = process_state.borrow_mut();
                if let Some(cursor) = value["eventSeq"].as_u64() {
                    state.push_bytes += bytes as u64;
                    let mut value = value;
                    if let Some(id) = value["subscriptionId"]
                        .as_str()
                        .filter(|id| *id != DIAGNOSTICS_SUBSCRIPTION)
                        .map(str::to_owned)
                    {
                        if state
                            .watchers
                            .get(&id)
                            .is_some_and(|watcher| watcher.try_send(value).is_err())
                        {
                            state.watchers.remove(&id);
                        }
                    } else {
                        state.event_cursor = state.event_cursor.max(cursor);
                        if state.recent_events.len() == 8 {
                            state.recent_events.pop_front();
                        }
                        value.as_object_mut().unwrap().remove("subscriptionId");
                        state.recent_events.push_back(value);
                    }
                } else if let Some(request_id) = value["requestId"].as_str() {
                    // Old frames for a full queue can still be in flight. Activate
                    // this generation exactly at the ACK, before reading replay.
                    if let Some((id, sender)) = state.subscribing.remove(request_id) {
                        if value["ok"] == true {
                            state.watchers.insert(id, sender);
                        }
                    }
                    if let Some(waiter) = state.requests.remove(request_id) {
                        let _ = waiter.send((value, bytes));
                    }
                } else {
                    state.invalid_response = true;
                    break;
                }
            }
            let mut state = process_state.borrow_mut();
            state.disconnected = true;
            state.requests.clear();
            state.watchers.clear();
        });
        Ok(Self {
            writer,
            reader,
            state,
            pid,
        })
    }

    async fn send(&mut self, request: &Value) -> io::Result<Pending> {
        let id = request["requestId"].as_str().unwrap().to_owned();
        let (tx, rx) = oneshot::channel();
        if self.state.borrow().disconnected {
            return Err(disconnected_error(&self.state.borrow()));
        }
        self.state.borrow_mut().requests.insert(id.clone(), tx);
        let pending = Pending {
            id,
            rx,
            state: self.state.clone(),
        };
        let mut bytes = serde_json::to_vec(request)?;
        bytes.push(b'\n');
        timeout(Duration::from_secs(3), self.writer.write_all(&bytes))
            .await
            .map_err(|_| io::ErrorKind::TimedOut)??;
        Ok(pending)
    }

    async fn exchange(&mut self, request: &Value, limit: Duration) -> io::Result<Response> {
        self.send(request).await?.receive(limit).await
    }
}

impl Drop for DriverWire {
    fn drop(&mut self) {
        self.reader.abort();
        let mut state = self.state.borrow_mut();
        state.requests.clear();
        state.watchers.clear();
    }
}

struct Pending {
    id: String,
    rx: oneshot::Receiver<Response>,
    state: Rc<RefCell<DriverState>>,
}

impl Pending {
    async fn receive(mut self, limit: Duration) -> io::Result<Response> {
        timeout(limit, &mut self.rx)
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?
            .map_err(|_| disconnected_error(&self.state.borrow()))
    }
}

fn disconnected_error(state: &DriverState) -> io::Error {
    if state.invalid_response {
        io::Error::new(io::ErrorKind::InvalidData, "invalid driver response")
    } else {
        io::ErrorKind::BrokenPipe.into()
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let mut state = self.state.borrow_mut();
        state.requests.remove(&self.id);
        state.subscribing.remove(&self.id);
    }
}

pub(crate) fn event_capability<'a>(info: &'a Value, kind: &str) -> Option<&'a Value> {
    let mut matches = info["eventCapabilities"]
        .as_array()?
        .iter()
        .filter(|cap| cap["kind"] == kind);
    let cap = matches.next()?;
    matches.next().is_none().then_some(cap)
}

pub(crate) fn sample_source<'a>(info: &'a Value, kind: &str) -> Option<&'a Value> {
    event_capability(info, kind).filter(|c| c["delivery"] == "sample")
}

pub(crate) fn source_interval_range(info: &Value, kind: &str) -> Option<(u64, u64)> {
    let range = &sample_source(info, kind)?["sourceIntervalMs"];
    let min = range["minimum"].as_u64()?.max(1);
    let max = range["maximum"].as_u64()?.min(60_000);
    (min <= max).then_some((min, max))
}

fn sampling_boundary(
    sample: bool,
    requested: Option<u64>,
    replay: bool,
    previous: Option<u64>,
    ack: &Value,
) -> Result<Option<u64>, Failure> {
    let mismatch = || {
        Failure::Remote(
            json!({"code":"SUBSCRIPTION_MISMATCH","message":"Invalid sampling acknowledgement"}),
        )
    };
    if ack.get("sourceIntervalMs") != requested.map(Value::from).as_ref() {
        return Err(mismatch());
    }
    if !sample {
        if requested.is_some()
            || ack.get("samplingReady").is_some()
            || ack.get("samplingAfter").is_some()
        {
            return Err(mismatch());
        }
        return Ok(None);
    }
    let cursor = ack["cursor"].as_u64().ok_or_else(mismatch)?;
    let after = ack["samplingAfter"].as_u64().ok_or_else(mismatch)?;
    if ack["samplingReady"] != false
        || after < cursor
        || (!replay && after != cursor)
        || previous.is_some_and(|v| v > after)
    {
        return Err(mismatch());
    }
    Ok(Some(after))
}

struct WatchBinding {
    state: Rc<RefCell<DriverState>>,
    events: mpsc::Receiver<Value>,
    cursor: u64,
    sampling_after: Option<u64>,
    source_interval_ms: Option<u64>,
    instance: String,
    session: String,
}

impl WatchBinding {
    fn ack(&self, id: &str) -> Value {
        let mut ack = json!({"instanceId":self.instance,"cursor":self.cursor,"subscriptionId":id});
        if let Some(seq) = self.sampling_after {
            ack["samplingReady"] = json!(false);
            ack["samplingAfter"] = json!(seq);
        }
        if let Some(ms) = self.source_interval_ms {
            ack["sourceIntervalMs"] = json!(ms);
        }
        ack
    }
}

async fn subscribe_watch(
    shared: &Mutex<Session>,
    endpoint: &str,
    id: &str,
    mut params: Value,
    expected_instance: Option<&str>,
    expected_session: Option<&str>,
) -> Result<WatchBinding, Failure> {
    if !params.is_object() {
        return Err(Failure::Remote(
            json!({"code":"INVALID_PARAMS","message":"watch requires object params"}),
        ));
    }
    let requested_cursor = params.get("cursor").cloned();
    let requested_kinds = params["kinds"].clone();
    let requested_data = params.get("data").cloned();
    let source_interval_ms = params["sourceIntervalMs"].as_u64();
    let (pending, state, events, instance, session_id, business, sample) = {
        let mut session = shared.lock().await;
        session
            .ensure_connection(endpoint, expected_instance, expected_session)
            .await?;
        let business = session.business;
        if business
            && params["kinds"]
                .as_array()
                .is_none_or(|kinds| kinds.len() != 1 || !kinds[0].is_string())
        {
            return Err(crate::invalid("biz watch requires a single event kind"));
        }
        let kind = params["kinds"][0].as_str().unwrap_or_default();
        let sample = business
            && session
                .info
                .as_ref()
                .and_then(|i| sample_source(i, kind))
                .is_some();
        if business
            && params.get("sourceIntervalMs").is_some()
            && !session
                .info
                .as_ref()
                .and_then(|i| source_interval_range(i, kind))
                .is_some_and(|(lo, hi)| {
                    source_interval_ms.is_some_and(|ms| (lo..=hi).contains(&ms))
                })
        {
            return Err(crate::invalid("unsupported source interval"));
        }
        let identity = session.identity.as_ref().unwrap();
        let minor = identity["apiVersion"]["minor"].as_u64().unwrap_or(0);
        if minor < 2 {
            return Err(Failure::Remote(
                json!({"code":"INCOMPATIBLE_API","message":"Shared watch requires Agent API 1.2","negotiatedMinor":minor}),
            ));
        }
        let instance = identity["instanceId"]
            .as_str()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "watch reply missing instance ID",
                )
            })?
            .to_owned();
        let session_id = identity["sessionId"]
            .as_str()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "watch reply missing session ID")
            })?
            .to_owned();
        let driver = session.wire.as_mut().unwrap();
        let state = driver.state.clone();
        let (sender, events) = mpsc::channel(128);
        params["subscriptionId"] = json!(id);
        let req = request("events.subscribe", params);
        if business {
            state.borrow_mut().subscribing.insert(
                req["requestId"].as_str().unwrap().to_owned(),
                (id.to_owned(), sender),
            );
        } else {
            state.borrow_mut().watchers.insert(id.to_owned(), sender);
        }
        let pending = driver.send(&req).await;
        (
            pending, state, events, instance, session_id, business, sample,
        )
    };
    let response = match pending {
        Ok(pending) => pending.receive(Duration::from_secs(5)).await,
        Err(error) => Err(error),
    };
    let subscribed = response
        .as_ref()
        .is_ok_and(|(reply, _)| reply["ok"] == true);
    let mut sampling_after = None;
    let cursor = match response {
        Ok((response, _)) => result(response).and_then(|value| {
            if business {
                sampling_after = sampling_boundary(
                    sample,
                    source_interval_ms,
                    requested_cursor.is_some(),
                    None,
                    &value,
                )?;
            }
            if business
                && (value["subscriptionId"] != id
                    || value
                        .get("kinds")
                        .is_some_and(|kinds| *kinds != requested_kinds)
                    || value
                        .get("data")
                        .is_some_and(|data| Some(data) != requested_data.as_ref())
                    || requested_cursor.is_some_and(|cursor| cursor != value["cursor"]))
            {
                return Err(Failure::Remote(json!({"code":"SUBSCRIPTION_MISMATCH"})));
            }
            value["cursor"].as_u64().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "watch subscription missing cursor",
                )
                .into()
            })
        }),
        Err(error) => {
            let mut session = shared.lock().await;
            if session
                .wire
                .as_ref()
                .is_some_and(|wire| Rc::ptr_eq(&wire.state, &state))
            {
                session.disconnected();
            }
            Err(error.into())
        }
    };
    match cursor {
        Ok(cursor) => Ok(WatchBinding {
            state,
            events,
            cursor,
            sampling_after,
            source_interval_ms,
            instance,
            session: session_id,
        }),
        Err(error) => {
            if business && subscribed {
                remove_watch(shared, id, &state).await;
            } else {
                state.borrow_mut().watchers.remove(id);
            }
            Err(error)
        }
    }
}
async fn unsubscribe_watch(shared: &Mutex<Session>, id: &str, binding: &WatchBinding) {
    remove_watch(shared, id, &binding.state).await;
}

async fn remove_watch(shared: &Mutex<Session>, id: &str, state: &Rc<RefCell<DriverState>>) {
    state.borrow_mut().watchers.remove(id);
    let mut session = shared.lock().await;
    let business = session.business;
    let Some(driver) = session
        .wire
        .as_mut()
        .filter(|driver| Rc::ptr_eq(&driver.state, state))
    else {
        return;
    };
    let pending = driver
        .send(&request("events.unsubscribe", json!({"subscriptionId":id})))
        .await;
    if !business {
        return;
    }
    drop(session);
    let ack = match pending {
        Ok(sent) => sent.receive(Duration::from_secs(3)).await,
        Err(error) => Err(error),
    };
    if !ack.is_ok_and(|(reply, _)| reply["ok"] == true && reply["result"]["subscriptionId"] == id) {
        // An unconfirmed unsubscribe leaves an ambiguous filter upstream.
        // Discard only that wire. Other observers resume at their own cursors.
        let mut session = shared.lock().await;
        if session
            .wire
            .as_ref()
            .is_some_and(|driver| Rc::ptr_eq(&driver.state, state))
        {
            session.disconnected();
        }
    }
}

async fn recover_watch(
    shared: &Mutex<Session>,
    endpoint: &str,
    id: &str,
    params: Value,
    binding: &WatchBinding,
    mut closed: std::pin::Pin<&mut impl std::future::Future<Output = io::Result<usize>>>,
) -> Option<Result<WatchBinding, Failure>> {
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut backoff = Duration::from_millis(100);
    loop {
        if Instant::now() >= deadline {
            return Some(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "watch recovery window elapsed",
            )
            .into()));
        }
        match subscribe_watch(
            shared,
            endpoint,
            id,
            params.clone(),
            Some(&binding.instance),
            Some(&binding.session),
        )
        .await
        {
            Err(error) if error.is_temporary_transport() => {}
            result => return Some(result),
        }
        tokio::select! {
            _ = &mut closed => return None,
            _ = sleep(backoff.min(deadline.saturating_duration_since(Instant::now()))) => {}
        }
        backoff = (backoff * 2).min(Duration::from_secs(2));
    }
}
async fn write_watch(writer: &mut (impl AsyncWrite + Unpin), value: &Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    timeout(Duration::from_secs(5), writer.write_all(&bytes))
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
}

async fn serve_watch(
    wire: Wire<tokio::net::windows::named_pipe::NamedPipeServer>,
    endpoint: &str,
    shared: &Mutex<Session>,
    req: Value,
) {
    let (mut reader, mut writer) = tokio::io::split(wire.pipe);
    let mut closed = Box::pin(async {
        use tokio::io::AsyncReadExt;
        reader.read(&mut [0; 1]).await
    });
    let id = Uuid::new_v4().to_string();
    let mut params = req["params"].clone();
    let mut binding = match subscribe_watch(
        shared,
        endpoint,
        &id,
        params.clone(),
        req["expectedInstance"].as_str(),
        req["expectedSession"].as_str(),
    )
    .await
    {
        Ok(binding) => binding,
        Err(error) => {
            let _ = write_watch(
                &mut writer,
                &json!({"requestId":req["requestId"],"ok":false,"error":error.json()}),
            )
            .await;
            let _ = timeout(Duration::from_secs(1), &mut closed).await;
            return;
        }
    };
    let mut ack = json!({"requestId":req["requestId"],"ok":true,"result":{"cursor":binding.cursor,"instanceId":binding.instance}});
    if req["expectedSession"].is_string() {
        ack["result"] = binding.ack(&id);
    }
    if write_watch(&mut writer, &ack).await.is_err() {
        unsubscribe_watch(shared, &id, &binding).await;
        return;
    }
    loop {
        let event = tokio::select! {
            _ = &mut closed => break,
            event = binding.events.recv() => event,
        };
        if let Some(mut event) = event {
            if !req["expectedSession"].is_string() {
                if let Some(object) = event.as_object_mut() {
                    object.remove("subscriptionId");
                }
            }
            let gap = event["kind"] == "events.gap";
            let Some(sequence) = event["eventSeq"].as_u64() else {
                break;
            };
            if sequence <= binding.cursor && !gap {
                continue;
            }
            if write_watch(&mut writer, &event).await.is_err() {
                break;
            }
            if gap {
                let _ = timeout(Duration::from_secs(1), &mut closed).await;
                break;
            }
            binding.cursor = sequence;
        } else {
            params["cursor"] = json!(binding.cursor);
            let Some(next) = recover_watch(
                shared,
                endpoint,
                &id,
                params.clone(),
                &binding,
                closed.as_mut(),
            )
            .await
            else {
                break;
            };
            match next {
                Ok(new_binding) => {
                    binding = new_binding;
                    if req["expectedSession"].is_string()
                        && write_watch(&mut writer, &json!({"watchAck":binding.ack(&id)}))
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                Err(error) => {
                    let _ = write_watch(&mut writer, &json!({"watchError":error.json()})).await;
                    let _ = timeout(Duration::from_secs(1), &mut closed).await;
                    break;
                }
            }
        }
    }
    unsubscribe_watch(shared, &id, &binding).await;
}

pub async fn watch(endpoint: &str, mut params: Value) -> Result<(), Failure> {
    use std::io::Write;
    let object = params
        .as_object_mut()
        .ok_or_else(|| crate::invalid("watch requires a JSON object"))?;
    let limit = object
        .remove("limit")
        .map(|value| {
            value
                .as_u64()
                .filter(|number| *number > 0)
                .ok_or_else(|| crate::invalid("watch limit must be a positive integer"))
        })
        .transpose()?;
    let mut cursor = None;
    let mut instance = None;
    let mut legacy = None;
    let mut count = 0;
    let mut recovery = None;
    let mut backoff = Duration::from_millis(100);
    loop {
        let opened = match &legacy {
            Some(identity) => {
                open_legacy_watch(endpoint, &params, Some((identity, cursor.unwrap())))
                    .await
                    .map(|(wire, start, identity)| {
                        (
                            wire,
                            start,
                            identity["instanceId"].as_str().unwrap().to_owned(),
                        )
                    })
            }
            None => match open_watch(endpoint, &params, cursor, instance.as_deref()).await {
                Err(Failure::Remote(error))
                    if instance.is_none()
                        && error["code"] == "INCOMPATIBLE_API"
                        && error["negotiatedMinor"] == 1 =>
                {
                    open_legacy_watch(endpoint, &params, None).await.map(
                        |(wire, cursor, identity)| {
                            let instance = identity["instanceId"].as_str().unwrap().to_owned();
                            legacy = Some(identity);
                            (wire, cursor, instance)
                        },
                    )
                }
                result => result,
            },
        };
        let mut wire = match opened {
            Ok((wire, start, attached)) => {
                cursor = Some(start);
                instance = Some(attached);
                backoff = Duration::from_millis(100);
                wire
            }
            Err(error) if recovery.is_some() && error.is_temporary_transport() => {
                let deadline: Instant = recovery.unwrap();
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "watch recovery window elapsed",
                    )
                    .into());
                }
                sleep(backoff.min(deadline.saturating_duration_since(Instant::now()))).await;
                backoff = (backoff * 2).min(Duration::from_secs(2));
                continue;
            }
            Err(error) => return Err(error),
        };
        loop {
            let event = match wire.read().await {
                Ok(event) => event,
                Err(error) => {
                    let error = Failure::from(error);
                    if !error.is_temporary_transport() {
                        return Err(error);
                    }
                    recovery = Some(Instant::now() + Duration::from_secs(120));
                    break;
                }
            };
            if let Some(error) = event.get("watchError") {
                return Err(Failure::Remote(error.clone()));
            }
            if event["kind"] == "events.gap" {
                return Err(Failure::Remote(
                    json!({"code":"CURSOR_EXPIRED","cursor":cursor,"detail":event["data"]}),
                ));
            }
            let sequence = event["eventSeq"]
                .as_u64()
                .filter(|_| event["kind"].is_string())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid watch event"))?;
            if cursor.is_some_and(|cursor| sequence <= cursor) {
                continue;
            }
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{event}")?;
            stdout.flush()?;
            cursor = Some(sequence);
            count += 1;
            if limit == Some(count) {
                return Ok(());
            }
        }
    }
}

async fn open_watch(
    endpoint: &str,
    params: &Value,
    cursor: Option<u64>,
    expected_instance: Option<&str>,
) -> Result<(Wire<NamedPipeClient>, u64, String), Failure> {
    let mut wire = Wire::new(connect_service(endpoint).await?);
    let mut req = request("__watch", params.clone());
    if let Some(cursor) = cursor {
        req["params"]["cursor"] = json!(cursor);
    }
    if let Some(instance) = expected_instance {
        req["expectedInstance"] = json!(instance);
    }
    let ack = result(wire.exchange(&req, Duration::from_secs(15)).await?)?;
    let cursor = ack["cursor"]
        .as_u64()
        .ok_or_else(|| crate::invalid("missing subscription cursor"))?;
    let instance = ack["instanceId"]
        .as_str()
        .ok_or_else(|| crate::invalid("missing subscription instance"))?;
    Ok((wire, cursor, instance.to_owned()))
}

async fn open_legacy_watch(
    endpoint: &str,
    params: &Value,
    resume: Option<(&Value, u64)>,
) -> Result<(Wire<NamedPipeClient>, u64, Value), Failure> {
    if params.get("categories").is_some() {
        return Err(Failure::Remote(
            json!({"code":"INCOMPATIBLE_API","message":"Watch categories require Agent API 1.2"}),
        ));
    }
    let mut wire = Wire::new(ClientOptions::new().open(endpoint)?);
    let exchange_limit = Duration::from_secs(5);
    let (cursor, identity) = if let Some((identity, cursor)) = resume {
        let request = request(
            "session.resume",
            json!({
                "sessionId":identity["sessionId"],"instanceId":identity["instanceId"],
                "resumeToken":identity["resumeToken"],"cursor":cursor,
            }),
        );
        let resumed = result(wire.exchange(&request, exchange_limit).await?)?;
        if resumed["instanceId"] != identity["instanceId"] {
            return Err(Failure::Remote(
                json!({"code":"INSTANCE_CHANGED","cursor":cursor}),
            ));
        }
        if resumed["sessionId"] != identity["sessionId"]
            || resumed["cursor"].as_u64() != Some(cursor)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "watch resumed with a different session or cursor",
            )
            .into());
        }
        (cursor, resumed)
    } else {
        let open = request(
            "session.open",
            json!({"apiVersions":[{"major":1,"minor":1}]}),
        );
        let identity = result(wire.exchange(&open, exchange_limit).await?)?;
        let subscribed = result(
            wire.exchange(&request("events.subscribe", params.clone()), exchange_limit)
                .await?,
        )?;
        let cursor = subscribed["cursor"]
            .as_u64()
            .ok_or_else(|| crate::invalid("missing subscription cursor"))?;
        (cursor, identity)
    };
    if !identity["instanceId"].is_string() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "missing subscription instance").into(),
        );
    }
    Ok((wire, cursor, identity))
}
