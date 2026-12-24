use driver_api::{
    ActionCapability, ActionEvidence, ActionOutcome, ApiVersion, DriverError, DriverV1,
    EventDemand, UiNode,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::PathBuf,
    sync::{Arc, Weak},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(all(windows, feature = "windows-pipe"))]
use tokio::net::windows::named_pipe::ServerOptions;
use tokio::sync::{watch, Mutex, Notify};
use tokio::task::JoinSet;
use uuid::Uuid;

const RETENTION: Duration = Duration::from_secs(120);
const MAX_EVENTS: usize = 1024;
const MAX_ACTIONS: usize = 65_536;
const MAX_PENDING_REPLIES: usize = 128;
// At most one executing action and one queued replacement can need a stop.
const STOP_RESERVE: usize = 2;
const REPLAY_BATCH: usize = 16;
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SOURCE_INTERVAL_MS: u64 = 60_000;
use driver_api::AGENT_API_VERSION;
const RUNTIME_EVENTS: &[&str] = &[
    "state.changed",
    "action.accepted",
    "action.started",
    "action.dispatched",
    "action.observed",
    "action.rejected",
    "action.failed",
    "events.gap",
    "ui.modal_opened",
    "ui.modal_closed",
];

type Reply = Result<Value, DriverError>;

// Keep contradictory delivery evidence intact for the caller and status replay.
fn conflicting_dispatch(receipt: &Value) -> bool {
    let detail = &receipt["detail"];
    (receipt["status"] == "dispatched" || detail["dispatched"] == true)
        && (detail["notExecuted"] == true
            || detail["dispatched"] == false
            || detail["code"]
                .as_str()
                .is_some_and(|code| code.eq_ignore_ascii_case("not_dispatched")))
}

struct PendingAction {
    id: String,
    action: Value,
    immediate: bool,
    context: Value,
    accepted_cursor: u64,
    stop_requested: bool,
    outcome: watch::Sender<Option<Reply>>,
}

struct QueuedAction {
    pending: PendingAction,
    armed: bool,
    predecessor: Option<String>,
    expected_scope: Option<Value>,
}

impl QueuedAction {
    // The old connection can no longer finish this accepted reply.
    fn release_ack(&mut self, session_id: &str, ready: &Notify) {
        if !self.armed && self.pending.context["sessionId"] == session_id {
            self.armed = true;
            ready.notify_one();
        }
    }
}

struct ActionRecord {
    issued: u128,
    body: Value,
    supersedes: Option<String>,
    reply: Reply,
    // Only a driver-polled action gets an owner-only status window after completion.
    deferred_receipt: Option<(String, Instant)>,
}

impl ActionRecord {
    fn deferred_owner(&self) -> Option<&str> {
        self.deferred_receipt
            .as_ref()
            .filter(|(_, completed)| completed.elapsed() < RETENTION)
            .map(|(owner, _)| owner.as_str())
    }
}

enum ActionResponse {
    Ready(Reply),
    Pending {
        outcome: watch::Receiver<Option<Reply>>,
        replay_context: Option<Value>,
    },
}

impl ActionResponse {
    #[cfg(test)]
    fn ready(self) -> Reply {
        match self {
            Self::Ready(result) => result,
            Self::Pending { .. } => panic!("Expected an immediate action response"),
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    event_seq: u64,
    kind: String,
    #[serde(skip)]
    category: Option<String>,
    data: Value,
}

impl Event {
    fn visible(
        &self,
        driver: &impl DriverV1,
        api: ApiVersion,
        filter: Option<&Subscription>,
    ) -> bool {
        if RUNTIME_EVENTS.contains(&self.kind.as_str()) {
            return true;
        }
        let target = filter
            .filter(|_| api.minor >= 2)
            .and_then(|filter| filter.target(&self.kind));
        driver.capability_supported(&self.kind, api)
            && event_filter_allowed(driver, &self.kind, target)
            && driver.event_data_allowed(&self.kind, &self.data)
    }
}

fn event_filter_allowed(driver: &impl DriverV1, kind: &str, target: Option<&Value>) -> bool {
    if driver.event_is_sample(kind)
        && target
            .and_then(Value::as_object)
            .is_none_or(|fields| fields.is_empty())
    {
        return false;
    }
    driver.event_filter_allowed(kind, target)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    request_id: String,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    offset: u32,
    limit: u32,
}

impl Page {
    fn parse(value: &Value) -> Result<Self, DriverError> {
        let page: Self = serde_json::from_value(value.clone())
            .map_err(|_| error("INVALID_PARAMS", "Expected a page with offset and limit"))?;
        if !(1..=32).contains(&page.limit) || page.offset > i32::MAX as u32 {
            return Err(error(
                "INVALID_PARAMS",
                "Expected non-negative offset and limit between 1 and 32",
            ));
        }
        Ok(page)
    }
}

struct UiReadQuery<'a> {
    node: &'a str,
    page: Option<Page>,
    paths: Option<Vec<String>>,
}

#[derive(Debug)]
struct UiMatch {
    node: UiNode,
    values: Option<serde_json::Map<String, Value>>,
}

impl<'a> UiReadQuery<'a> {
    fn parse(params: &'a Value) -> Result<Self, DriverError> {
        Ok(Self {
            node: text(params, "nodeId")?,
            page: params.get("entries").map(Page::parse).transpose()?,
            paths: params
                .get("paths")
                .map(|_| read_paths(params))
                .transpose()?,
        })
    }
}

struct PanelQuery<'a> {
    panel: &'a str,
    slots: Option<Vec<String>>,
    fields: Option<Vec<String>>,
    selection: Option<&'a Value>,
    page: Option<Page>,
}

impl<'a> PanelQuery<'a> {
    fn parse(params: &'a Value, driver: &impl DriverV1) -> Result<Self, DriverError> {
        let panel = params["panel"]
            .as_str()
            .filter(|panel| driver.panel_known(panel))
            .ok_or_else(|| error("INVALID_PARAMS", "Expected a supported panel name"))?;
        let slots = string_list(params, "slots", false)?;
        let fields = string_list(params, "fields", false)?;
        if fields
            .iter()
            .any(|field| !driver.panel_field_known(panel, field))
        {
            return Err(error("INVALID_PARAMS", "Unknown panel slot field"));
        }
        let selection = params.get("match");
        if selection.is_some_and(|selection| !valid_panel_match(selection, panel, driver)) {
            return Err(error(
                "INVALID_PARAMS",
                "Expected match object with known panel slot fields and scalar values",
            ));
        }
        Ok(Self {
            panel,
            slots: params.get("slots").map(|_| slots),
            fields: params.get("fields").map(|_| fields),
            selection,
            page: params.get("page").map(Page::parse).transpose()?,
        })
    }
}

fn valid_panel_match(selection: &Value, panel: &str, driver: &impl DriverV1) -> bool {
    selection.as_object().is_some_and(|fields| {
        fields.iter().all(|(field, value)| {
            driver.panel_field_known(panel, field) && !value.is_object() && !value.is_array()
        })
    })
}

#[derive(Default, Serialize)]
struct Subscription {
    kinds: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    categories: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    #[serde(rename = "sourceIntervalMs", skip_serializing_if = "Option::is_none")]
    source_interval_ms: Option<u64>,
}

impl Subscription {
    fn samples<'a>(
        &'a self,
        driver: &'a impl DriverV1,
        api: ApiVersion,
    ) -> impl Iterator<Item = &'a str> {
        self.kinds.iter().map(String::as_str).filter(move |kind| {
            api.minor >= 2
                && !RUNTIME_EVENTS.contains(kind)
                && driver.event_is_sample(kind)
                && driver.instance_event_kinds().contains(kind)
                && driver.capability_supported(kind, api)
        })
    }

    // A replay cursor is not evidence that any sample was published since
    // registration. Mixed filters use this boundary for sample kinds only.
    fn sample_ack(
        &self,
        driver: &impl DriverV1,
        api: ApiVersion,
        cursor: u64,
        latest: u64,
    ) -> Option<Value> {
        self.samples(driver, api).next()?;
        let mut ack = json!(self);
        ack["cursor"] = json!(cursor);
        ack["samplingReady"] = json!(false);
        ack["samplingAfter"] = json!(latest);
        Some(ack)
    }

    fn reject_source_interval(params: &Value) -> Result<(), DriverError> {
        if params.get("sourceIntervalMs").is_some() {
            return Err(error(
                "INVALID_PARAMS",
                "sourceIntervalMs is only valid on events.subscribe",
            ));
        }
        Ok(())
    }

    fn target(&self, kind: &str) -> Option<&Value> {
        self.data
            .as_ref()
            .filter(|_| self.kinds.iter().any(|name| name == kind))
    }

    fn matches(&self, event: &Event) -> bool {
        (self.kinds.contains(&event.kind)
            || event
                .category
                .as_deref()
                .is_some_and(|category| self.categories.iter().any(|name| name == category)))
            && self.matches_data(event)
    }

    fn matches_data(&self, event: &Event) -> bool {
        self.data
            .as_ref()
            .is_none_or(|data| matches_data(data, &event.data))
    }

    fn matches_read(&self, event: &Event) -> bool {
        if self.is_empty() {
            self.matches_data(event)
        } else {
            self.matches(event)
        }
    }

    fn matches_push(&self, event: &Event, api: ApiVersion) -> bool {
        if api.minor >= 2 {
            self.matches_read(event)
        } else {
            self.matches(event)
        }
    }

    fn is_empty(&self) -> bool {
        self.kinds.is_empty() && self.categories.is_empty()
    }

    fn parse(params: &Value, kind_required: bool) -> Result<Self, DriverError> {
        if !kind_required && !params.is_null() && !params.is_object() {
            return Err(error("INVALID_PARAMS", "Expected an event filter object"));
        }
        let mut filter = Self {
            kinds: string_list(params, "kinds", kind_required)?,
            categories: if kind_required {
                Vec::new()
            } else {
                string_list(params, "categories", false)?
            },
            data: params.get("data").cloned(),
            source_interval_ms: None,
        };
        if !kind_required && params.get("kind").is_some() {
            filter.kinds.push(text(params, "kind")?.to_owned());
        }
        filter.kinds.sort_unstable();
        filter.kinds.dedup();
        filter.categories.sort_unstable();
        filter.categories.dedup();
        Ok(filter)
    }
}

struct Session {
    resume_token: String,
    api_version: ApiVersion,
    subscription: Option<Subscription>,
    named_subscriptions: BTreeMap<String, (Subscription, u64)>,
    owner: Option<watch::Sender<bool>>,
    disconnected: Option<Instant>,
}

impl Session {
    fn retained(&self) -> bool {
        self.disconnected
            .is_none_or(|when| when.elapsed() < RETENTION)
    }
}

type SamplingTargets<'a> = HashMap<&'a str, HashMap<&'a Value, Option<u64>>>;

struct WaitDemand {
    // The waiting future owns the only strong reference. An abort, including
    // connection revocation, therefore needs no asynchronous cleanup task.
    alive: Weak<()>,
    filters: Vec<Subscription>,
}

struct SessionDemand<'a> {
    sessions: Option<&'a HashMap<String, Session>>,
    waits: &'a [WaitDemand],
    targets: OnceCell<SamplingTargets<'a>>,
}

impl<'a> SessionDemand<'a> {
    // Drivers that never ask for sampling skip the subscription scan entirely.
    fn by_kind(&self, kind: &str) -> Option<&HashMap<&'a Value, Option<u64>>> {
        let sessions = self.sessions?;
        self.targets
            .get_or_init(|| Self::collect(sessions, self.waits))
            .get(kind)
    }

    fn collect(
        sessions: &'a HashMap<String, Session>,
        waits: &'a [WaitDemand],
    ) -> SamplingTargets<'a> {
        let mut demand = SamplingTargets::new();
        let permanent = sessions
            .values()
            .filter(|s| s.api_version.minor >= 2 && s.retained())
            .flat_map(|session| {
                let named = session
                    .named_subscriptions
                    .values()
                    .map(|(filter, _)| filter);
                session.subscription.iter().chain(named)
            });
        let temporary = waits.iter().flat_map(|wait| &wait.filters);
        for filter in permanent.chain(temporary) {
            let Some(data @ Value::Object(fields)) = &filter.data else {
                continue;
            };
            if fields.is_empty() {
                continue;
            }
            for kind in &filter.kinds {
                // None (normal cadence) sorts before any throttled rate.
                let requested = filter.source_interval_ms;
                demand
                    .entry(kind)
                    .or_default()
                    .entry(data)
                    .and_modify(|ms| *ms = (*ms).min(requested))
                    .or_insert(requested);
            }
        }
        demand
    }
}

impl EventDemand for SessionDemand<'_> {
    fn targets(&self, kind: &str) -> Vec<&Value> {
        self.by_kind(kind)
            .map(|targets| targets.keys().copied().collect())
            .unwrap_or_default()
    }

    fn source_interval_ms(&self, kind: &str, target: &Value) -> Option<u64> {
        *self.by_kind(kind)?.get(target)?
    }
}

struct Runtime<D> {
    driver: D,
    backend: Option<BackendIdentity>,
    instance: String,
    events: VecDeque<(Instant, Event)>,
    source_gap: Option<Event>,
    changed: watch::Sender<u64>,
    sessions: HashMap<String, Session>,
    wait_demands: Vec<WaitDemand>,
    actions: HashMap<String, ActionRecord>,
    pending_action: Option<PendingAction>,
    queued_action: Option<QueuedAction>,
    action_ready: Arc<Notify>,
    snapshot: Option<Value>,
    snapshot_cursor: u64,
    logging_enabled: bool,
    operation_file: Option<PathBuf>,
    action_clock_floor: u128,
}

fn error(code: &str, message: &str) -> DriverError {
    DriverError {
        code: code.into(),
        message: message.into(),
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, DriverError> {
    value[key]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| error("INVALID_PARAMS", &format!("Expected nonempty {key}")))
}

fn field_pointer(path: &str) -> bool {
    path.starts_with('/')
        && path
            .match_indices('~')
            .all(|(index, _)| matches!(path.as_bytes().get(index + 1), Some(b'0' | b'1')))
}

fn optional_bool(params: &Value, key: &str) -> Result<bool, DriverError> {
    match params.get(key) {
        Some(value) => value
            .as_bool()
            .ok_or_else(|| error("INVALID_PARAMS", &format!("Expected boolean {key}"))),
        None => Ok(false),
    }
}

fn read_paths(params: &Value) -> Result<Vec<String>, DriverError> {
    let paths = string_list(params, "paths", true)?;
    if !(1..=32).contains(&paths.len()) || !paths.iter().all(|path| field_pointer(path)) {
        return Err(error(
            "INVALID_PARAMS",
            "Expected one to 32 JSON pointers to response fields",
        ));
    }
    Ok(paths)
}

fn field_values<'a>(
    content: &Value,
    paths: impl Iterator<Item = &'a String>,
) -> serde_json::Map<String, Value> {
    paths
        .filter_map(|path| {
            content
                .pointer(path)
                .cloned()
                .map(|value| (path.clone(), value))
        })
        .collect()
}

fn string_list(params: &Value, key: &str, required: bool) -> Result<Vec<String>, DriverError> {
    match params.get(key) {
        None if !required => Ok(Vec::new()),
        Some(value) => serde_json::from_value::<Vec<String>>(value.clone())
            .ok()
            .filter(|items| items.iter().all(|item| !item.is_empty()))
            .ok_or_else(|| {
                error(
                    "INVALID_PARAMS",
                    &format!("Expected {key} array of nonempty strings"),
                )
            }),
        None => Err(error("INVALID_PARAMS", &format!("Expected {key} array"))),
    }
}

fn event_value(event: &Event, api: ApiVersion, subscription_id: Option<&str>) -> Value {
    let category = if api.minor >= 2 {
        event.category.as_deref()
    } else {
        None
    };
    let mut value = json!(event);
    if let Some(category) = category {
        value["category"] = json!(category);
    }
    if let Some(id) = subscription_id {
        value["subscriptionId"] = json!(id);
    }
    value
}

fn cursor(params: &Value) -> Result<u64, DriverError> {
    params["cursor"]
        .as_u64()
        .ok_or_else(|| error("INVALID_PARAMS", "Expected cursor"))
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn action_time(id: &str, now: u128) -> Result<u128, DriverError> {
    let (stamp, random) = id.split_once(':').ok_or_else(|| {
        error(
            "INVALID_PARAMS",
            "Expected action ID with timestamp and UUID",
        )
    })?;
    let issued = stamp
        .parse::<u128>()
        .map_err(|_| error("INVALID_PARAMS", "Invalid action timestamp"))?;
    if Uuid::parse_str(random).is_err() || issued > now {
        return Err(error("INVALID_PARAMS", "Invalid action ID"));
    }
    if now.saturating_sub(issued) >= RETENTION.as_millis() {
        return Err(error(
            "ACTION_EXPIRED",
            "Action result is outside the recovery window",
        ));
    }
    Ok(issued)
}

fn response(id: &str, reply: Reply) -> Value {
    match reply {
        Ok(result) => json!({"requestId":id,"ok":true,"result":result}),
        Err(error) => {
            json!({"requestId":id,"ok":false,"error":{"code":error.code,"message":error.message}})
        }
    }
}

fn event_gap_data(cursor: u64, earliest: u64, latest: u64) -> Value {
    json!({"code":"CURSOR_EXPIRED","cursor":cursor,"earliestCursor":earliest,"latestCursor":latest})
}

impl<D: DriverV1> Runtime<D> {
    fn prune_events(&mut self) {
        while self.events.len() > MAX_EVENTS
            || self
                .events
                .front()
                .is_some_and(|(when, _)| when.elapsed() >= RETENTION)
        {
            self.events.pop_front();
        }
    }

    fn action_now(&mut self, wall_time: u128) -> u128 {
        // An expired ID must stay expired after an OS clock correction.
        self.action_clock_floor = self.action_clock_floor.max(wall_time);
        self.action_clock_floor
    }

    fn prune(&mut self) {
        self.prune_events();
        let active_owner = self
            .pending_action
            .as_ref()
            .and_then(|pending| pending.context["sessionId"].as_str());
        let completed_owners = OnceCell::new();
        self.sessions.retain(|id, session| {
            // A host may abort serve_connection before its async cleanup runs.
            if session.owner.as_ref().is_some_and(watch::Sender::is_closed) {
                session.owner = None;
                session.disconnected.get_or_insert_with(Instant::now);
                if let Some(queued) = &mut self.queued_action {
                    queued.release_ack(id, &self.action_ready);
                }
            }
            // Keep the original credentials through execution and the terminal
            // receipt window. This does not extend disconnected sampling demand.
            session.retained()
                || active_owner == Some(id.as_str())
                || completed_owners
                    .get_or_init(|| {
                        self.actions
                            .values()
                            .filter_map(ActionRecord::deferred_owner)
                            .collect::<HashSet<_>>()
                    })
                    .contains(id.as_str())
        });
        let now = self.action_now(unix_millis());
        self.actions.retain(|id, record| {
            self.pending_action
                .as_ref()
                .is_some_and(|pending| &pending.id == id)
                || self
                    .queued_action
                    .as_ref()
                    .is_some_and(|queued| &queued.pending.id == id)
                || now.saturating_sub(record.issued) < RETENTION.as_millis()
                || record.deferred_owner().is_some()
        });
    }

    fn publish(&mut self, kind: impl Into<String>, data: Value) {
        let event_seq = *self.changed.borrow() + 1;
        let kind = kind.into();
        if kind == "events.gap" && data["sourceGap"] == true {
            // A broken producer cannot be repaired by replaying the IPC journal.
            // Retain the terminal marker independently of the bounded journal.
            if self.source_gap.is_none() {
                self.source_gap = Some(Event {
                    event_seq,
                    kind,
                    data,
                    category: Some("events".into()),
                });
                self.changed.send_replace(event_seq);
            }
            return;
        }
        let category = self.driver.event_category(&kind).map(str::to_owned);
        self.events.push_back((
            Instant::now(),
            Event {
                event_seq,
                category,
                kind,
                data,
            },
        ));
        self.prune_events();
        self.changed.send_replace(event_seq);
    }

    fn check_event_source(&self) -> Result<(), DriverError> {
        if self.source_gap.is_some() {
            return Err(error(
                "event_source_gap",
                "Event source lost; retire this instance",
            ));
        }
        Ok(())
    }

    fn validate_cursor(&mut self, after: u64) -> Result<u64, DriverError> {
        self.prune_events();
        let (earliest, latest) = self.event_bounds();
        if after > latest {
            return Err(error(
                "INVALID_CURSOR",
                "Cursor is ahead of the event stream",
            ));
        }
        if after < earliest {
            return Err(error(
                "CURSOR_EXPIRED",
                "Cursor is outside the replay window",
            ));
        }
        Ok(latest)
    }

    fn event_bounds(&self) -> (u64, u64) {
        let latest = *self.changed.borrow();
        let earliest = self
            .events
            .front()
            .map_or(latest, |(_, event)| event.event_seq - 1);
        (earliest, latest)
    }

    fn next(
        &mut self,
        after: u64,
        filter: &Subscription,
        api: ApiVersion,
    ) -> Result<Option<Event>, DriverError> {
        self.check_event_source()?;
        self.validate_cursor(after)?;
        Ok(self
            .events
            .iter()
            .map(|(_, event)| event)
            .find(|event| {
                event.event_seq > after
                    && filter.matches_read(event)
                    && event.visible(&self.driver, api, Some(filter))
            })
            .cloned())
    }

    fn session_info(&self, api: ApiVersion) -> driver_api::DriverInfo {
        let mut info = self.driver.info();
        agent_capabilities(&mut info.capabilities, api);
        info.capabilities
            .retain(|name| self.driver.capability_supported(name, api));
        info.extensions
            .retain(|ext| self.driver.capability_supported(&ext.name, api));
        if api.minor >= 2 && self.driver.supports_state_sample_times() {
            info.capabilities.push(driver_api::STATE_SAMPLE_AGE.into());
        }
        if api.minor > 0 {
            info.capabilities.push("events.subscribe".into());
        }
        info
    }

    fn event_kinds(&self, api: ApiVersion) -> Vec<&'static str> {
        let mut kinds = RUNTIME_EVENTS.to_vec();
        kinds.extend(
            self.driver
                .instance_event_kinds()
                .iter()
                .copied()
                .filter(|kind| self.driver.capability_supported(kind, api)),
        );
        kinds.sort_unstable();
        kinds.dedup();
        kinds
    }

    fn handshake(
        &mut self,
        request: &Request,
        binding: &mut Option<(String, u64)>,
        owner: &watch::Sender<bool>,
    ) -> Reply {
        if binding.is_some() {
            return Err(error("SESSION_BOUND", "Connection already has a session"));
        }
        let mut snapshot = None;
        let mut resumed_subscriptions = None;
        let (id, after) = if request.method == "session.open" {
            let api_version = if let Some(versions) = request.params.get("apiVersions") {
                let versions: Vec<ApiVersion> = serde_json::from_value(versions.clone())
                    .map_err(|_| error("INVALID_PARAMS", "Expected apiVersions array"))?;
                versions
                    .into_iter()
                    .filter(|version| version.major == AGENT_API_VERSION.major)
                    .map(|version| ApiVersion {
                        major: version.major,
                        minor: version.minor.min(AGENT_API_VERSION.minor),
                    })
                    .max_by_key(|version| version.minor)
                    .ok_or_else(|| error("INCOMPATIBLE_API", "No compatible API major version"))?
            } else {
                ApiVersion::V1
            };
            let id = Uuid::new_v4().to_string();
            self.sessions.insert(
                id.clone(),
                Session {
                    resume_token: Uuid::new_v4().to_string(),
                    api_version,
                    subscription: None,
                    named_subscriptions: BTreeMap::new(),
                    owner: None,
                    disconnected: None,
                },
            );
            (id, *self.changed.borrow())
        } else {
            let params = &request.params;
            if text(params, "instanceId")? != self.instance {
                return Err(error("INSTANCE_CHANGED", "Server instance changed"));
            }
            self.prune();
            let id = text(params, "sessionId")?;
            if !self.sessions.contains_key(id) {
                return Err(error(
                    "SESSION_EXPIRED",
                    "Session is outside the recovery window",
                ));
            }
            if text(params, "resumeToken")? != self.sessions[id].resume_token {
                return Err(error(
                    "INVALID_RESUME_TOKEN",
                    "Session credentials are invalid",
                ));
            }
            let after = cursor(params)?;
            let after = if params["resync"] == true {
                let state = self.read_state()?;
                snapshot = Some(state["snapshot"].clone());
                *self.changed.borrow()
            } else {
                let session = &self.sessions[id];
                if session.api_version.minor > 0 && session.subscription.is_none() {
                    *self.changed.borrow()
                } else {
                    self.validate_cursor(after)?;
                    after
                }
            };
            if self.sessions[id].api_version.minor >= 2 {
                if let Some(value) = params.get("subscriptionCursors") {
                    let cursors: BTreeMap<String, u64> = serde_json::from_value(value.clone())
                        .map_err(|_| {
                            error("INVALID_PARAMS", "Expected subscriptionCursors object")
                        })?;
                    let retained = &self.sessions[id].named_subscriptions;
                    if cursors.keys().any(|name| !retained.contains_key(name)) {
                        return Err(error("INVALID_PARAMS", "Unknown subscription ID"));
                    }
                    if cursors
                        .values()
                        .any(|cursor| *cursor > *self.changed.borrow())
                    {
                        return Err(error(
                            "INVALID_CURSOR",
                            "Cursor is ahead of the event stream",
                        ));
                    }
                    resumed_subscriptions = Some(cursors);
                }
            }
            (id.to_owned(), after)
        };
        let api = self.sessions[&id].api_version;
        let info = self.session_info(api);
        let event_kinds = self.event_kinds(api);
        let mut discovery = json!({});
        if api.minor >= 2 {
            self.add_discovery(&mut discovery, &event_kinds, api);
        }
        let session = self.sessions.get_mut(&id).unwrap();
        if let Some(old) = session.owner.replace(owner.clone()) {
            old.send_replace(true);
            if let Some(queued) = &mut self.queued_action {
                queued.release_ack(&id, &self.action_ready);
            }
        }
        session.disconnected = None;
        if let Some(cursors) = &resumed_subscriptions {
            session.named_subscriptions.retain(|id, (_, cursor)| {
                if let Some(resume_from) = cursors.get(id) {
                    *cursor = *resume_from;
                    true
                } else {
                    false
                }
            });
        } else {
            session.named_subscriptions.clear();
        }
        *binding = Some((id.clone(), after));
        let mut result = json!({"sessionId":id,"instanceId":self.instance,"cursor":after,
            "resumeToken":session.resume_token,"apiVersion":session.api_version,
            "driverApiVersion":info.api,"capabilities":info.capabilities,"extensions":info.extensions,"eventKinds":event_kinds});
        if session.api_version.minor > 0 {
            result["subscription"] = session.subscription.as_ref().map_or_else(
                || json!({"kinds":[]}),
                |filter| {
                    filter
                        .sample_ack(&self.driver, api, after, *self.changed.borrow())
                        .unwrap_or_else(|| json!(filter))
                },
            );
        }
        if resumed_subscriptions.is_some() {
            let latest = *self.changed.borrow();
            for (name, (filter, cursor)) in &session.named_subscriptions {
                if let Some(mut ack) = filter.sample_ack(&self.driver, api, *cursor, latest) {
                    ack["subscriptionId"] = json!(name);
                    result["subscriptionAcks"][name] = ack;
                }
            }
        }
        if let Some(snapshot) = snapshot {
            result["snapshot"] = snapshot;
        }
        if api.minor >= 2 {
            self.add_identity(&mut result);
            result["panels"] = discovery["panels"].take();
            result["eventCategories"] = discovery["eventCategories"].take();
            result["eventCapabilities"] = discovery["eventCapabilities"].take();
            result["actionCapabilities"] = discovery["actionCapabilities"].take();
            if let Some(close) = discovery.get_mut("closeAction") {
                result["closeAction"] = close.take();
            }
            result["uiReadCapabilities"] = discovery["uiReadCapabilities"].take();
            if let Some(cursors) = resumed_subscriptions {
                result["subscriptionCursors"] = json!(cursors);
            }
        }
        Ok(result)
    }

    fn add_discovery(&self, result: &mut Value, event_kinds: &[&str], api: ApiVersion) {
        let mut actions = self.driver.instance_action_capabilities().to_vec();
        actions.retain(|action| {
            self.driver
                .capability_supported(&format!("act.{}", action.kind), api)
        });
        if !actions.iter().any(|action| action.kind == "stop_action") {
            actions.push(ActionCapability {
                kind: "stop_action",
                evidence: ActionEvidence::DispatchOnly,
                transport: "agent_runtime",
                scenes: &[],
            });
        }
        if let Some((kind, version)) = self.driver.close_action() {
            if actions.iter().any(|action| action.kind == kind) {
                result["closeAction"] = json!({"kind":kind,"contractVersion":version});
            }
        }
        result["actionCapabilities"] = json!(actions);
        result["uiReadCapabilities"] = json!(self.driver.ui_read_capabilities());
        let categories: std::collections::BTreeSet<_> = event_kinds
            .iter()
            .filter_map(|kind| self.driver.event_category(kind))
            .collect();
        let panels: Vec<_> = self
            .driver
            .panels()
            .into_iter()
            .map(|panel| {
                let field_scenes: std::collections::BTreeMap<_, _> = panel
                    .fields
                    .iter()
                    .filter_map(|field| {
                        self.driver
                            .panel_field_scenes(&panel.panel, field)
                            .map(|scenes| (field, scenes))
                    })
                    .collect();
                let mut value = json!(panel);
                if !field_scenes.is_empty() {
                    value["fieldScenes"] = json!(field_scenes);
                }
                value
            })
            .collect();
        result["panels"] = json!(panels);
        result["eventCategories"] = json!(categories);
        let event_capabilities: Vec<_> = event_kinds
            .iter()
            .map(|kind| {
                let mut capability = json!({
                    "kind":kind,
                    "category":self.driver.event_category(kind),
                    "scenes":self.driver.event_scenes(kind),
                });
                if !RUNTIME_EVENTS.contains(kind) && self.driver.event_is_sample(kind) {
                    capability["delivery"] = json!("sample");
                    if self.driver.source_interval_supported(kind) {
                        capability["sourceIntervalMs"] =
                            json!({"minimum":1,"maximum":MAX_SOURCE_INTERVAL_MS});
                    }
                }
                capability
            })
            .collect();
        result["eventCapabilities"] = json!(event_capabilities);
    }

    fn add_identity(&self, result: &mut Value) {
        if let (Some(driver), Some(backend)) = (self.driver.identity(), &self.backend) {
            result["identity"] = json!({
                "gameId":driver.game_id,"gameVersion":driver.game_version,
                "driverId":driver.driver_id,"driverVersion":driver.driver_version,
                "backendId":backend.id,"backendVersion":backend.version,
            });
        }
    }

    fn next_push(
        &mut self,
        session_id: &str,
        after: &mut u64,
    ) -> Result<Option<Value>, DriverError> {
        self.prune_events();
        let (earliest, latest) = self.event_bounds();
        let session = self.sessions.get_mut(session_id).unwrap();
        let api = session.api_version;
        if let Some(gap) = &self.source_gap {
            // Deliver once per subscription regardless of its kind, data, or cursor.
            // Keep the connection for action.status and release of held inputs.
            let (id, cursor) =
                if let Some((id, (_, cursor))) = session.named_subscriptions.pop_first() {
                    (Some(id), cursor)
                } else if session.subscription.take().is_some()
                    || (api.minor == 0 && *after < gap.event_seq)
                {
                    (None, std::mem::replace(after, latest))
                } else {
                    return Ok(None);
                };
            let mut event = event_value(gap, api, id.as_deref());
            event["data"]["cursor"] = json!(cursor);
            event["data"]["earliestCursor"] = json!(earliest);
            event["data"]["latestCursor"] = json!(latest);
            return Ok(Some(event));
        }
        let mut selected = None;
        if api.minor == 0 || session.subscription.is_some() {
            self.validate_cursor(*after)?;
            let subscription = &self.sessions[session_id].subscription;
            selected = self.events.iter().map(|(_, event)| event).find(|event| {
                event.event_seq > *after
                    && (api.minor == 0
                        || subscription
                            .as_ref()
                            .is_some_and(|filter| filter.matches_push(event, api)))
                    && event.visible(&self.driver, api, subscription.as_ref())
            });
        }
        // A busy named subscription must not make an idle default filter expire.
        if selected.is_none() {
            *after = latest;
        }
        let subscriptions = &mut self
            .sessions
            .get_mut(session_id)
            .unwrap()
            .named_subscriptions;
        let mut selected_id = None;
        let mut expired = None;
        for (id, (subscription, cursor)) in subscriptions.iter_mut() {
            if *cursor < earliest {
                expired = Some((id.clone(), *cursor));
                break;
            }
            let next = self.events.iter().map(|(_, event)| event).find(|event| {
                event.event_seq > *cursor
                    && subscription.matches_push(event, api)
                    && event.visible(&self.driver, api, Some(subscription))
            });
            if let Some(next) = next {
                if selected.is_none_or(|current| next.event_seq < current.event_seq) {
                    selected = Some(next);
                    selected_id = Some(id.clone());
                }
            } else {
                *cursor = latest;
            }
        }
        if let Some((id, cursor)) = expired {
            subscriptions.remove(&id);
            let event = Event {
                event_seq: cursor,
                kind: "events.gap".into(),
                category: Some("events".into()),
                data: event_gap_data(cursor, earliest, latest),
            };
            return Ok(Some(event_value(&event, api, Some(&id))));
        }
        if let Some(event) = selected {
            if let Some(id) = &selected_id {
                subscriptions.get_mut(id).unwrap().1 = event.event_seq;
            } else {
                *after = event.event_seq;
            }
            Ok(Some(event_value(event, api, selected_id.as_deref())))
        } else {
            Ok(None)
        }
    }

    fn subscribe(&mut self, session_id: &str, after: &mut u64, request: &Request) -> Reply {
        let api = self.sessions[session_id].api_version;
        if api.minor == 0 {
            return Err(error(
                "INCOMPATIBLE_API",
                "Event subscriptions require Agent API 1.1",
            ));
        }
        let subscription_id = if api.minor >= 2 && request.params.get("subscriptionId").is_some() {
            Some(text(&request.params, "subscriptionId")?)
        } else {
            None
        };
        let latest = *self.changed.borrow();
        let mut cursor = latest;
        let unsubscribe = request.method == "events.unsubscribe";
        let mut subscription = Subscription::default();
        if unsubscribe {
            Subscription::reject_source_interval(&request.params)?;
        } else {
            self.check_event_source()?;
            subscription = Subscription::parse(&request.params, api.minor == 1)?;
            if api.minor >= 2
                && subscription.kinds.iter().any(|kind| {
                    !RUNTIME_EVENTS.contains(&kind.as_str())
                        && !event_filter_allowed(&self.driver, kind, subscription.data.as_ref())
                })
            {
                return Err(error(
                    "INVALID_PARAMS",
                    "Event requires a valid explicit target",
                ));
            }
            if let Some(interval) = request.params.get("sourceIntervalMs") {
                if api.minor < 2 {
                    return Err(error(
                        "INCOMPATIBLE_API",
                        "sourceIntervalMs requires Agent API 1.2",
                    ));
                }
                if subscription.kinds.len() != 1
                    || !subscription.categories.is_empty()
                    || !subscription
                        .samples(&self.driver, api)
                        .any(|kind| self.driver.source_interval_supported(kind))
                {
                    return Err(error(
                        "INVALID_PARAMS",
                        "sourceIntervalMs requires one supported sample kind and explicit target",
                    ));
                }
                subscription.source_interval_ms = Some(
                    interval
                        .as_u64()
                        .filter(|ms| (1..=MAX_SOURCE_INTERVAL_MS).contains(ms))
                        .ok_or_else(|| error("INVALID_PARAMS", "Invalid sourceIntervalMs"))?,
                );
            }
            if request.params.get("cursor").is_some() {
                cursor = crate::cursor(&request.params)?;
                self.validate_cursor(cursor)?;
            }
        }
        let mut result = subscription
            .sample_ack(&self.driver, api, cursor, latest)
            .unwrap_or_else(|| json!(subscription));
        result["cursor"] = json!(cursor);
        let session = self.sessions.get_mut(session_id).unwrap();
        if let Some(id) = subscription_id {
            if unsubscribe {
                session.named_subscriptions.remove(id);
            } else {
                session
                    .named_subscriptions
                    .insert(id.into(), (subscription, cursor));
            }
            result["subscriptionId"] = json!(id);
        } else {
            session.subscription = (!unsubscribe && (api.minor >= 2 || !subscription.is_empty()))
                .then_some(subscription);
            *after = cursor;
        }
        Ok(result)
    }

    fn read_state(&mut self) -> Reply {
        self.check_event_source()?;
        let state = self.driver.state()?;
        Ok(self.record_state(state))
    }

    fn record_state(&mut self, snapshot: Value) -> Value {
        let previous = self.snapshot.as_ref();
        let previous_modal = previous.and_then(|snapshot| snapshot["modal"].as_str());
        if previous_modal != snapshot["modal"].as_str() {
            if let Some((snapshot, node)) = previous.zip(previous_modal) {
                let data = json!({"nodeId":node,"scene":snapshot["scene"],"character":snapshot["character"]});
                self.publish("ui.modal_closed", data);
            }
            if let Some(node) = snapshot["modal"].as_str() {
                let data = json!({"nodeId":node,"scene":snapshot["scene"],"character":snapshot["character"]});
                self.publish("ui.modal_opened", data);
            }
        }
        if self.snapshot.as_ref().is_some_and(|old| *old != snapshot) {
            self.publish("state.changed", snapshot.clone());
        }
        let cursor = *self.changed.borrow();
        self.snapshot = Some(snapshot.clone());
        self.snapshot_cursor = cursor;
        json!({"snapshot":snapshot,"cursor":cursor})
    }

    fn prepare_wait(
        &mut self,
        filters: &[Subscription],
        api: ApiVersion,
        after: u64,
    ) -> Result<(watch::Receiver<u64>, Option<Arc<()>>), DriverError> {
        self.check_event_source()?;
        self.validate_cursor(after)?;
        let updates = self.changed.subscribe();
        let mut samples = Vec::new();
        for filter in filters {
            let kinds: Vec<_> = filter
                .samples(&self.driver, api)
                .map(str::to_owned)
                .collect();
            if kinds.is_empty() {
                continue;
            }
            if kinds
                .iter()
                .any(|kind| !event_filter_allowed(&self.driver, kind, filter.data.as_ref()))
            {
                return Err(error(
                    "INVALID_PARAMS",
                    "Sample waits require a valid explicit target",
                ));
            }
            samples.push(Subscription {
                kinds,
                data: filter.data.clone(),
                ..Subscription::default()
            });
        }
        if samples.is_empty() {
            return Ok((updates, None));
        }
        let alive = Arc::new(());
        self.wait_demands.retain(|w| w.alive.strong_count() > 0);
        self.wait_demands.push(WaitDemand {
            alive: Arc::downgrade(&alive),
            filters: samples,
        });
        Ok((updates, Some(alive)))
    }

    fn poll_driver(&mut self) {
        self.wait_demands.retain(|w| w.alive.strong_count() > 0);
        let demand = SessionDemand {
            sessions: self.source_gap.is_none().then_some(&self.sessions),
            waits: &self.wait_demands,
            targets: OnceCell::new(),
        };
        for event in self.driver.poll_with_demand(&demand) {
            self.publish(event.kind, event.data);
        }
    }

    fn poll_action(&mut self) {
        for event in self.driver.take_native_events() {
            self.publish(event.kind, event.data);
        }
        if self.pending_action.is_some() {
            for mut event in self.driver.take_action_events() {
                if let Some(data) = event.data.as_object_mut() {
                    let pending = self.pending_action.as_ref().unwrap();
                    data.insert("actionId".into(), json!(pending.id));
                    self.publish(event.kind, event.data);
                }
            }
            if let Some(outcome) = self.driver.poll_action() {
                let pending = self.pending_action.take().unwrap();
                let result = self.finish_action(&pending.id, outcome);
                if let Some(owner) = pending.context["sessionId"].as_str() {
                    self.actions.get_mut(&pending.id).unwrap().deferred_receipt =
                        Some((owner.into(), Instant::now()));
                }
                self.operation_receipt(&pending.context, &result, false);
                self.resolve_predecessor(&pending, &result);
                pending.outcome.send_replace(Some(result));
            }
        }
        for event in self.driver.take_completed_action_events() {
            if event.data["actionId"].as_str().is_some_and(|id| {
                self.actions.get(id).is_some_and(|record| {
                    record.reply.as_ref().is_ok_and(|receipt| {
                        receipt["detail"]["notExecuted"] != true && !conflicting_dispatch(receipt)
                    })
                })
            }) {
                self.publish(event.kind, event.data);
            }
        }
        self.start_queued_action();
    }

    fn read_panel(&mut self, params: &Value) -> Reply {
        let query = PanelQuery::parse(params, &self.driver)?;
        self.poll_driver();
        let cursor = *self.changed.borrow();
        let result = self.read_panel_query(&query, cursor)?;
        self.poll_driver();
        Ok(result)
    }

    fn read_panel_query(&mut self, query: &PanelQuery<'_>, cursor: u64) -> Reply {
        let snapshot = self.sample_panel(query)?;
        Ok(Self::format_panel(query, json!(snapshot), cursor))
    }

    fn sample_panel(
        &mut self,
        query: &PanelQuery<'_>,
    ) -> Result<driver_api::PanelSnapshot, DriverError> {
        let snapshot = if let Some(slots) = &query.slots {
            let mut snapshot = self.driver.panel_read_slots(query.panel, slots)?;
            snapshot.slots.retain(|row| {
                row.get("slot")
                    .and_then(Value::as_str)
                    .is_some_and(|slot| slots.iter().any(|name| name == slot))
            });
            snapshot
        } else {
            self.driver.panel_read(query.panel)?
        };
        Ok(snapshot)
    }

    fn format_panel(query: &PanelQuery<'_>, mut result: Value, cursor: u64) -> Value {
        let rows = result["slots"].as_array_mut().unwrap();
        if let Some(selection) = query.selection {
            rows.retain(|row| matches_data(selection, row));
        }
        let page = query.page.as_ref().map(|page| {
            let total = rows.len();
            let start = (page.offset as usize).min(total);
            let end = (start + page.limit as usize).min(total);
            rows.truncate(end);
            rows.drain(..start);
            json!({"offset":page.offset,"limit":page.limit,"total":total,
                "nextOffset":(end < total).then_some(end)})
        });
        if let Some(fields) = &query.fields {
            for row in rows {
                row.as_object_mut().unwrap().retain(|key, _| {
                    matches!(key.as_str(), "slot" | "occupancy") || fields.contains(key)
                });
            }
        }
        // A game-thread change concurrent with the read may already be visible
        // in the snapshot. Replay it from this cursor rather than skip it.
        result["cursor"] = json!(cursor);
        if let Some(page) = page {
            result["page"] = page;
        }
        result
    }

    fn read_panels(&mut self, params: &Value) -> Reply {
        let requests = params["panels"]
            .as_array()
            .filter(|panels| (1..=4).contains(&panels.len()))
            .ok_or_else(|| error("INVALID_PARAMS", "Expected one to four panel queries"))?;
        let queries: Vec<_> = requests
            .iter()
            .map(|params| PanelQuery::parse(params, &self.driver))
            .collect::<Result<_, _>>()?;
        let paired = match params.get("sameFrame") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| error("INVALID_PARAMS", "Expected boolean sameFrame"))?,
        };
        if paired {
            return self.read_panels_same_frame(&queries);
        }
        self.poll_driver();
        let cursor = *self.changed.borrow();
        let panels: Vec<_> = queries
            .iter()
            .map(|query| match self.read_panel_query(query, cursor) {
                Ok(snapshot) => json!({"panel":query.panel,"ok":true,"snapshot":snapshot}),
                Err(error) => json!({"panel":query.panel,"ok":false,"error":error}),
            })
            .collect();
        self.poll_driver();
        Ok(json!({"cursor":cursor,"panels":panels}))
    }

    fn read_panels_same_frame(&mut self, queries: &[PanelQuery<'_>]) -> Reply {
        let mut requested = Vec::with_capacity(queries.len());
        for query in queries {
            let slots = query
                .slots
                .as_ref()
                .filter(|slots| (1..=32).contains(&slots.len()));
            let Some(slots) =
                slots.filter(|_| !requested.iter().any(|(panel, _)| *panel == query.panel))
            else {
                return Err(error(
                    "INVALID_PARAMS",
                    "sameFrame requires distinct panels with 1 to 32 slots each",
                ));
            };
            requested.push((query.panel.to_owned(), slots.clone()));
        }
        self.poll_driver();
        let cursor = *self.changed.borrow();
        let snapshots = self.driver.panel_sample(&requested)?;
        if snapshots.len() != queries.len() {
            return Err(error(
                "INVALID_PANEL_SAMPLE",
                "Expected one snapshot per requested panel",
            ));
        }
        let character = &snapshots[0].character;
        if snapshots.iter().zip(queries).any(|(snapshot, query)| {
            snapshot.panel != query.panel || &snapshot.character != character
        }) {
            return Err(error(
                "INVALID_PANEL_SAMPLE",
                "Same-frame snapshots must describe the same character and the requested panels",
            ));
        }
        let same_frame = character.is_some()
            && snapshots
                .iter()
                .all(|snapshot| snapshot.status == driver_api::PanelStatus::Loaded);
        let panels: Vec<_> = queries
            .iter()
            .zip(snapshots)
            .map(|(query, mut snapshot)| {
                snapshot.slots.retain(|row| {
                    query.slots.as_ref().is_some_and(|slots| {
                        row.get("slot")
                            .and_then(Value::as_str)
                            .is_some_and(|slot| slots.iter().any(|name| name == slot))
                    })
                });
                let snapshot = Self::format_panel(query, json!(snapshot), cursor);
                json!({"panel":query.panel,"ok":true,"snapshot":snapshot})
            })
            .collect();
        self.poll_driver();
        Ok(json!({"cursor":cursor,"sameFrame":same_frame,"panels":panels}))
    }

    fn read_ui(&mut self, query: &UiReadQuery<'_>) -> Reply {
        let content = if let Some(page) = &query.page {
            self.driver
                .ui_read_entries(query.node, page.offset, page.limit)?
        } else {
            self.driver.ui_read(query.node)?
        };
        let content = json!(content);
        Ok(match &query.paths {
            Some(paths) => {
                json!({"nodeId":query.node,"values":field_values(&content, paths.iter())})
            }
            None => content,
        })
    }

    fn read_ui_batch(&mut self, params: &Value) -> Reply {
        let requests = params["nodes"]
            .as_array()
            .filter(|nodes| (1..=8).contains(&nodes.len()))
            .ok_or_else(|| error("INVALID_PARAMS", "Expected one to eight control queries"))?;
        let queries: Vec<_> = requests
            .iter()
            .map(UiReadQuery::parse)
            .collect::<Result<_, _>>()?;
        let nodes: Vec<_> = queries
            .iter()
            .map(|query| match self.read_ui(query) {
                Ok(content) => json!({"nodeId":query.node,"ok":true,"content":content}),
                Err(error) => json!({"nodeId":query.node,"ok":false,"error":error}),
            })
            .collect();
        Ok(json!({"nodes":nodes}))
    }

    fn operation_log(&mut self, context: &Value, stage: &str, fields: Value) {
        if !self.logging_enabled {
            return;
        }
        let mut record = context.clone();
        record["stage"] = json!(stage);
        record["timeUnixMs"] = json!(unix_millis());
        record
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        if let Some(path) = &self.operation_file {
            if path
                .parent()
                .is_some_and(|directory| fs::create_dir_all(directory).is_ok())
            {
                if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
                    let _ = file.write_all(format!("{record}\n").as_bytes());
                }
            }
        }
        self.driver.operation_log(&record);
    }

    fn operation_context(&self, session_id: Option<&str>, request: &Request) -> Value {
        let params = &request.params;
        let action_id = params["actionId"].as_str().filter(|id| {
            id.split_once(':').is_some_and(|(issued, uuid)| {
                issued.parse::<u128>().is_ok() && Uuid::parse_str(uuid).is_ok()
            })
        });
        let original = session_id
            .and_then(|_| self.actions.get(action_id?))
            .map(|record| &record.body);
        let action = if request.method == "action.status" {
            original.unwrap_or(&Value::Null)
        } else {
            &params["action"]
        };
        // Allowlist the typed intent. Never copy extension arguments, recovery credentials or error messages.
        let (kind, target) = if request.method == "extension" {
            (
                "extension",
                params["name"]
                    .as_str()
                    .map_or(Value::Null, |name| json!(name)),
            )
        } else if action["kind"] == "stop_action" {
            (
                "stop_action",
                action["targetActionId"]
                    .as_str()
                    .map_or(Value::Null, |id| json!(id)),
            )
        } else {
            self.driver
                .action_log_target(action)
                .unwrap_or(("unknown", Value::Null))
        };
        json!({"requestId":request.request_id,"sessionId":session_id,"instanceId":self.instance,"actionId":action_id,
            "method":request.method,"kind":kind,"target":target})
    }

    fn operation_receipt(&mut self, context: &Value, result: &Reply, replayed: bool) {
        let fields = match result {
            Ok(outcome) => {
                json!({"replayed":replayed,"status":outcome["status"].as_str().unwrap_or("completed")})
            }
            Err(error) => json!({"replayed":replayed,"status":"error","error":{"code":error.code}}),
        };
        self.operation_log(context, "receipt", fields);
    }

    fn operation(&mut self, id: &str, request: &Request) -> Reply {
        let context = self.operation_context(Some(id), request);
        let params = &request.params;
        self.operation_log(&context, "received", json!({"replayed":false}));
        let result = match request.method.as_str() {
            "extension" => text(params, "name").and_then(|name| {
                self.check_event_source()?;
                let api = self.sessions[id].api_version;
                if !self.driver.capability_supported(name, api) {
                    return Err(error(
                        "INCOMPATIBLE_API",
                        "Extension unavailable for this API",
                    ));
                }
                let args = &params["args"];
                if self.driver.extension_is_write(name, args, api)?
                    && (self.pending_action.is_some() || self.queued_action.is_some())
                {
                    return Err(error("ACTION_BUSY", "Another action is still pending"));
                }
                self.operation_log(&context, "started", json!({}));
                self.driver.extension_for_api(name, args.clone(), api)
            }),
            "action.status" => text(params, "actionId").and_then(|action_id| {
                // Always advance the replay floor, even on an extended status lookup.
                let now = self.action_now(unix_millis());
                let api12 = self.sessions[id].api_version.minor >= 2;
                let record = self.actions.get(action_id);
                let owns_deferred = api12
                    && (self.pending_action.as_ref().is_some_and(|pending| {
                        pending.id == action_id && pending.context["sessionId"] == id
                    }) || record.and_then(ActionRecord::deferred_owner) == Some(id));
                if !owns_deferred {
                    action_time(action_id, now)?;
                }
                if api12 {
                    if let Some((pending, stage)) = self.active_action(action_id) {
                        return Ok(self.accepted_action(pending, stage));
                    }
                }
                record
                    .map(|record| record.reply.clone())
                    .unwrap_or_else(|| {
                        Err(error("ACTION_UNKNOWN", "Action receipt is not recorded"))
                    })
            }),
            _ => unreachable!(),
        };
        self.operation_receipt(&context, &result, false);
        result
    }

    fn begin_action(&mut self, id: &str, request: &Request) -> ActionResponse {
        let context = self.operation_context(Some(id), request);
        let params = &request.params;
        let replayed = params["actionId"]
            .as_str()
            .and_then(|action_id| self.actions.get(action_id))
            .is_some_and(|record| {
                record.body == params["action"]
                    && record.supersedes.as_deref() == params["supersedesActionId"].as_str()
            });
        self.operation_log(&context, "received", json!({"replayed":replayed}));
        let api = self.sessions[id].api_version;
        let accept_only = match params.get("waitFor") {
            None => false,
            Some(_) if api.minor < 2 => {
                let reply = Err(error("INCOMPATIBLE_API", "waitFor requires Agent API 1.2"));
                self.operation_receipt(&context, &reply, replayed);
                return ActionResponse::Ready(reply);
            }
            Some(value) if value == "accepted" => true,
            Some(_) => {
                let reply = Err(error("INVALID_PARAMS", "Expected waitFor to be accepted"));
                self.operation_receipt(&context, &reply, replayed);
                return ActionResponse::Ready(reply);
            }
        };
        match self.action(params, &context, api) {
            ActionResponse::Ready(result) => {
                self.operation_receipt(&context, &result, replayed);
                ActionResponse::Ready(result)
            }
            ActionResponse::Pending { .. } if accept_only => {
                let (pending, stage) = self
                    .active_action(params["actionId"].as_str().unwrap())
                    .unwrap();
                let reply = Ok(self.accepted_action(pending, stage));
                self.operation_receipt(&context, &reply, replayed);
                ActionResponse::Ready(reply)
            }
            ActionResponse::Pending { outcome, .. } => ActionResponse::Pending {
                outcome,
                replay_context: replayed.then_some(context),
            },
        }
    }

    fn read_tree(
        &mut self,
        parent: Option<&str>,
        api: ApiVersion,
    ) -> Result<Vec<UiNode>, DriverError> {
        if api.minor >= 2 {
            return self.driver.tree_with_control_roles(parent);
        }
        let mut nodes = self.driver.tree(parent)?;
        for node in &mut nodes {
            node.paged_children = None;
        }
        Ok(nodes)
    }

    fn find_ui(
        &mut self,
        params: &Value,
        api: ApiVersion,
        first_only: bool,
    ) -> Result<Vec<UiMatch>, DriverError> {
        let content_filter = params.get("match");
        let paths = if params.get("paths").is_some() {
            if api.minor < 2 {
                return Err(error(
                    "INCOMPATIBLE_API",
                    "Control result fields require Agent API 1.2",
                ));
            }
            Some(read_paths(params)?)
        } else {
            None
        };
        let read_content = content_filter.is_some() || paths.is_some();
        if let Some(filter) = content_filter {
            if api.minor < 2 {
                return Err(error(
                    "INCOMPATIBLE_API",
                    "Control content searches require Agent API 1.2",
                ));
            }
            if !filter.as_object().is_some_and(|fields| {
                !fields.is_empty()
                    && fields.keys().all(|key| {
                        matches!(
                            key.as_str(),
                            "value" | "checked" | "range" | "panel" | "slot"
                        )
                    })
            }) {
                return Err(error(
                    "INVALID_PARAMS",
                    "Expected match object with control content fields",
                ));
            }
        }
        let name = params["name"].as_str();
        let node_id = params["id"].as_str();
        let role = params["role"].as_str();
        let visible = params["visible"].as_bool();
        let enabled = params["enabled"].as_bool();
        let selected = params["selected"].as_bool();
        let page = params.get("entries").map(Page::parse).transpose()?;
        let parent = if page.is_some() || (api.minor >= 2 && params.get("parent").is_some()) {
            Some(text(params, "parent")?.to_owned())
        } else {
            None
        };
        let mut parents = VecDeque::from([parent]);
        let mut visited = std::collections::HashSet::new();
        let mut found = Vec::new();
        while let Some(parent) = parents.pop_front() {
            if visited.len() >= 4096 {
                break;
            }
            let sampled = if let (Some(page), Some(parent), true) = (&page, &parent, read_content) {
                self.driver
                    .ui_read_children_page(parent, page.offset, page.limit)
                    .transpose()?
            } else {
                None
            };
            let candidates: Vec<_> = if let Some(sampled) = sampled {
                sampled
                    .into_iter()
                    .map(|content| (content.node.clone(), Some(content)))
                    .collect()
            } else {
                let nodes = if let (Some(page), Some(parent)) = (&page, &parent) {
                    self.driver.tree_page(parent, page.offset, page.limit)?
                } else {
                    self.read_tree(parent.as_deref(), api)?
                };
                nodes.into_iter().map(|node| (node, None)).collect()
            };
            for (node, sampled) in candidates {
                if !visited.insert(node.id.clone()) {
                    continue;
                }
                if node.has_children && page.is_none() {
                    parents.push_back(Some(node.id.clone()));
                }
                let matches_node = |node: &UiNode| {
                    name.is_none_or(|name| node.text.as_deref() == Some(name))
                        && node_id.is_none_or(|id| node.id == id)
                        && role.is_none_or(|role| node.role == role)
                        && visible.is_none_or(|visible| node.visible == Some(visible))
                        && enabled.is_none_or(|enabled| node.enabled == Some(enabled))
                        && selected.is_none_or(|selected| node.selected == Some(selected))
                };
                if !matches_node(&node) {
                    continue;
                }
                let matched = if read_content {
                    match sampled.map_or_else(|| self.driver.ui_read(&node.id), Ok) {
                        Ok(content) if matches_node(&content.node) => {
                            let value = json!(&content);
                            if content_filter.is_some_and(|filter| !matches_data(filter, &value)) {
                                continue;
                            }
                            UiMatch {
                                node: content.node,
                                values: paths
                                    .as_ref()
                                    .map(|paths| field_values(&value, paths.iter())),
                            }
                        }
                        Ok(_) => continue,
                        Err(error)
                            if matches!(error.code.as_str(), "stale_node" | "unsupported") =>
                        {
                            continue
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    UiMatch { node, values: None }
                };
                found.push(matched);
                if first_only {
                    return Ok(found);
                }
            }
        }
        Ok(found)
    }

    fn request(&mut self, id: &str, request: &Request) -> Reply {
        let params = &request.params;
        let api = self
            .sessions
            .get(id)
            .map_or(ApiVersion::V1, |session| session.api_version);
        match request.method.as_str() {
            "ping" => Ok(json!({"instanceId": self.instance})),
            "info" => {
                let info = self.session_info(api);
                let mut result = json!(info);
                let event_kinds = self.event_kinds(api);
                if api.minor >= 2 {
                    self.add_discovery(&mut result, &event_kinds, api);
                    self.add_identity(&mut result);
                }
                result["eventKinds"] = json!(event_kinds);
                Ok(result)
            }
            "snapshot" => self.read_state().map(|state| state["snapshot"].clone()),
            "state" => self.read_state(),
            "state.read" if api.minor < 2 => Err(error(
                "INCOMPATIBLE_API",
                "This method requires Agent API 1.2",
            )),
            "state.read" => {
                self.check_event_source()?;
                let paths = read_paths(params)?;
                let started = std::time::Instant::now();
                let include_age = optional_bool(params, "includeSampleAge")?;
                let require_fresh = optional_bool(params, "requireFreshSample")?;
                let supported = include_age && self.driver.supports_state_sample_times();
                let (state, times) = if supported {
                    let (snapshot, times) = self
                        .driver
                        .state_with_sample_times(require_fresh.then_some(started))?;
                    (self.record_state(snapshot), times)
                } else {
                    (self.read_state()?, Default::default())
                };
                let values = field_values(&state["snapshot"], paths.iter());
                let mut result = json!({"values":values,"cursor":state["cursor"]});
                if supported {
                    let now = std::time::Instant::now();
                    let mut ages = serde_json::Map::new();
                    let mut fresh = Vec::new();
                    for path in &paths {
                        let Some(at) = times
                            .get(path)
                            .copied()
                            .filter(|_| values.get(path).is_some_and(|value| !value.is_null()))
                        else {
                            continue;
                        };
                        let Some(age) = now.checked_duration_since(at) else {
                            continue;
                        };
                        let milliseconds = age.as_nanos().div_ceil(1_000_000);
                        if let Ok(milliseconds) = u64::try_from(milliseconds) {
                            ages.insert(path.clone(), json!(milliseconds));
                            if at >= started {
                                fresh.push(path);
                            }
                        }
                    }
                    result["captureAgeUpperBoundMs"] = Value::Object(ages);
                    result["sampledDuringRead"] = json!(fresh);
                }
                Ok(result)
            }
            "events.recent" if api.minor < 2 => Err(error(
                "INCOMPATIBLE_API",
                "This method requires Agent API 1.2",
            )),
            "events.recent" => {
                Subscription::reject_source_interval(params)?;
                let filter = Subscription::parse(params, false)?;
                self.poll_driver();
                self.check_event_source()?;
                let mut events: Vec<_> = self
                    .events
                    .iter()
                    .rev()
                    .filter(|(_, event)| filter.matches_read(event))
                    .filter(|(_, event)| event.visible(&self.driver, api, Some(&filter)))
                    .take(8)
                    .map(|(_, event)| event_value(event, api, None))
                    .collect();
                events.reverse();
                Ok(json!({"events":events,"cursor":*self.changed.borrow()}))
            }
            "events" => {
                self.check_event_source()?;
                Subscription::reject_source_interval(params)?;
                let after = cursor(params)?;
                let current = self.validate_cursor(after)?;
                let filter = if api.minor >= 2 {
                    Subscription::parse(params, false)?
                } else {
                    Subscription::default()
                };
                let events: Vec<_> = self
                    .events
                    .iter()
                    .filter(|(_, event)| event.event_seq > after)
                    .filter(|(_, event)| filter.matches_read(event))
                    .filter(|(_, event)| event.visible(&self.driver, api, Some(&filter)))
                    .map(|(_, event)| event_value(event, api, None))
                    .collect();
                Ok(json!({"events":events,"cursor":current}))
            }
            "ui.read" | "ui.read.batch" | "panel.read" | "panels.read" if api.minor < 2 => Err(
                error("INCOMPATIBLE_API", "This method requires Agent API 1.2"),
            ),
            "ui.read" => self.read_ui(&UiReadQuery::parse(params)?),
            "ui.read.batch" => self.read_ui_batch(params),
            "panel.read" => self.read_panel(params),
            "panels.read" => self.read_panels(params),
            "ui.tree" if api.minor >= 2 && params.get("entries").is_some() => {
                let parent = text(params, "parent")?;
                let page = Page::parse(&params["entries"])?;
                self.driver
                    .tree_page(parent, page.offset, page.limit)
                    .map(|nodes| json!(nodes))
            }
            "tree" | "ui.tree" => self
                .read_tree(params["parent"].as_str(), api)
                .map(|nodes| json!(nodes)),
            "find" | "ui.find" if api.minor < 2 && params.get("entries").is_some() => Err(error(
                "INCOMPATIBLE_API",
                "Paged control searches require Agent API 1.2",
            )),
            "find" | "ui.find" => self.find_ui(params, api, false).map(|matches| {
                Value::Array(
                    matches
                        .into_iter()
                        .map(|matched| match matched.values {
                            Some(values) => json!({"node":matched.node,"values":values}),
                            None => json!(matched.node),
                        })
                        .collect(),
                )
            }),
            "action.status" | "extension" => self.operation(id, request),
            #[cfg(test)]
            "action" | "act" => self.begin_action(id, request).ready(),
            "logging.get" => Ok(json!({"enabled":self.logging_enabled})),
            "logging.set" => {
                self.logging_enabled = params["enabled"]
                    .as_bool()
                    .ok_or_else(|| error("INVALID_PARAMS", "Expected boolean enabled"))?;
                Ok(json!({"enabled":self.logging_enabled}))
            }
            _ => Err(error("UNKNOWN_METHOD", "Method is unavailable")),
        }
    }

    fn action(&mut self, params: &Value, context: &Value, api: ApiVersion) -> ActionResponse {
        let result = self.dispatch_action(params, context, api);
        result.unwrap_or_else(|failure| ActionResponse::Ready(Err(failure)))
    }

    fn active_action(&self, id: &str) -> Option<(&PendingAction, &'static str)> {
        if let Some(item) = self.pending_action.as_ref().filter(|item| item.id == id) {
            return Some((item, "executing"));
        }
        self.queued_action
            .as_ref()
            .filter(|item| item.pending.id == id)
            .map(|item| (&item.pending, "queued"))
    }

    fn accepted_action(&self, pending: &PendingAction, stage: &str) -> Value {
        let state = self.snapshot.as_ref().map(|snapshot| {
            json!({
                "scene":snapshot["scene"], "character":snapshot["character"],
                "modal":snapshot["modal"], "currentAction":snapshot["currentAction"]
            })
        });
        let predecessor = self
            .queued_action
            .as_ref()
            .filter(|item| item.pending.id == pending.id)
            .and_then(|item| item.predecessor.as_deref());
        let mut receipt = json!({"actionId":pending.id, "status":"accepted", "cursor":pending.accepted_cursor,
            "detail":{"stage":stage,"stopRequested":pending.stop_requested,
                      "state":state,"stateCursor":self.snapshot_cursor,"waitingForActionId":predecessor}});
        if stage == "executing" {
            if let Some(progress) = self.driver.action_progress() {
                receipt["detail"]["progress"] = progress;
            }
        }
        receipt
    }

    fn owned_active(
        &self,
        target: &str,
        session: &Value,
    ) -> Result<(&PendingAction, &'static str), DriverError> {
        self.active_action(target)
            .filter(|(item, _)| session.is_string() && &item.context["sessionId"] == session)
            .ok_or_else(|| {
                error(
                    "ACTION_NOT_PENDING",
                    "The session does not own the pending target action",
                )
            })
    }

    fn stop_target(&mut self, target: &str, session: &Value) -> Result<ActionOutcome, DriverError> {
        let (item, stage) = self.owned_active(target, session)?;
        if stage == "queued" {
            let queued = self.queued_action.take().unwrap();
            self.finish_unstarted(queued.pending, "ACTION_CANCELLED");
        } else if !item.stop_requested {
            let action = item.action.clone();
            if !self.driver.request_action_stop(&action) {
                return Err(error(
                    "ACTION_NOT_CANCELLABLE",
                    "The target action has no available stop point",
                ));
            }
            self.pending_action.as_mut().unwrap().stop_requested = true;
        }
        Ok(ActionOutcome {
            status: driver_api::ActionPhase::Dispatched,
            detail: json!({
                "targetActionId":target,"stopRequested":true,"stage":if stage == "queued" { "cancelled" } else { "pending" }
            }),
        })
    }

    fn finish_unstarted(&mut self, pending: PendingAction, code: &str) {
        let result = self.store_action_result(&pending.id, Ok(json!({"actionId":pending.id,"status":"rejected",
            "detail":{"code":code,"notExecuted":true,"stopRequested":code == "ACTION_CANCELLED","released":true}})));
        self.operation_receipt(&pending.context, &result, false);
        pending.outcome.send_replace(Some(result));
    }

    fn resolve_predecessor(&mut self, pending: &PendingAction, result: &Reply) {
        let Some(queued) = self
            .queued_action
            .as_mut()
            .filter(|queued| queued.predecessor.as_ref() == Some(&pending.id))
        else {
            return;
        };
        let holds_input = self.driver.action_holds_input(&pending.action);
        if result.as_ref().is_ok_and(|receipt| {
            let detail = &receipt["detail"];
            !conflicting_dispatch(receipt)
                && (!holds_input || detail["released"] == true)
                && (!self.driver.guard_queued_actions()
                    || (detail["released"] != false
                        && (queued.pending.immediate || detail["code"] != "OUTCOME_UNKNOWN")))
        }) {
            queued.predecessor = None;
        } else {
            let queued = self.queued_action.take().unwrap();
            self.finish_unstarted(queued.pending, "PREDECESSOR_UNCONFIRMED");
        }
    }

    fn start_queued_action(&mut self) {
        if self.pending_action.is_some()
            || !self
                .queued_action
                .as_ref()
                .is_some_and(|task| task.armed && task.predecessor.is_none())
        {
            return;
        }
        let queued = self.queued_action.take().unwrap();
        if self.source_gap.is_some() {
            self.finish_unstarted(queued.pending, "event_source_gap");
            return;
        }
        if action_time(&queued.pending.id, self.action_now(unix_millis())).is_err() {
            self.finish_unstarted(queued.pending, "ACTION_EXPIRED");
            return;
        }
        if let Some(scope) = queued.expected_scope {
            if !self
                .read_state()
                .is_ok_and(|current| self.driver.control_scope(&current["snapshot"]) == scope)
            {
                self.finish_unstarted(queued.pending, "ACTION_CONTEXT_CHANGED");
                return;
            }
        }
        self.start_native_action(queued.pending, true, true);
    }

    fn arm_queued_action(&mut self, id: &str) {
        if let Some(queued) = self
            .queued_action
            .as_mut()
            .filter(|queued| queued.pending.id == id)
        {
            queued.armed = true;
            self.action_ready.notify_one();
        }
    }

    fn dispatch_action(
        &mut self,
        params: &Value,
        context: &Value,
        api: ApiVersion,
    ) -> Result<ActionResponse, DriverError> {
        let defer = api.minor >= 2;
        let id = text(params, "actionId")?;
        let issued = action_time(id, self.action_now(unix_millis()))?;
        let body = &params["action"];
        let asynchronous = defer && params["waitFor"] == "accepted";
        let supersedes = params
            .get("supersedesActionId")
            .map(|_| text(params, "supersedesActionId"))
            .transpose()?;
        if supersedes.is_some() && (!asynchronous || supersedes == Some(id)) {
            return Err(error(
                "INVALID_PARAMS",
                "A replacement needs waitFor accepted and a different action ID",
            ));
        }
        let kind = text(body, "kind")?;
        let runtime_stop = kind == "stop_action";
        if runtime_stop && !defer {
            return Err(error(
                "INCOMPATIBLE_API",
                "stop_action requires Agent API 1.2",
            ));
        }
        if runtime_stop {
            text(body, "targetActionId")?;
            if body.as_object().is_none_or(|fields| fields.len() != 2) {
                return Err(error(
                    "INVALID_PARAMS",
                    "stop_action accepts only kind and targetActionId",
                ));
            }
        } else {
            if !self
                .driver
                .capability_supported(&format!("act.{kind}"), api)
            {
                return Err(error("INCOMPATIBLE_API", "Action unavailable for this API"));
            }
            self.driver.validate_action(body, api)?;
        }
        if let Some(record) = self.actions.get(id) {
            if &record.body != body || record.supersedes.as_deref() != supersedes {
                return Err(error(
                    "ACTION_CONFLICT",
                    "Action ID already has a different request",
                ));
            }
            if let Some((pending, _)) = self.active_action(id) {
                if defer {
                    return Ok(ActionResponse::Pending {
                        outcome: pending.outcome.subscribe(),
                        replay_context: None,
                    });
                }
            }
            return Ok(ActionResponse::Ready(record.reply.clone()));
        }
        let lifecycle = self
            .driver
            .close_action()
            .is_some_and(|(name, version)| kind == name && body["contractVersion"] == version);
        // Never cancel another operation for a malformed or unconfirmed close.
        if lifecycle
            && (!defer
                || body["args"]["pid"] != std::process::id()
                || body["args"]["confirm"] != true
                || supersedes.is_some())
        {
            return Err(error(
                "INVALID_PARAMS",
                "Expected a confirmed close for this process",
            ));
        }
        let targeted = self.driver.targeted_control(kind);
        if !runtime_stop && targeted.is_none() {
            self.check_event_source()?;
        }
        if let Some((expected, code)) = targeted {
            let target = text(body, "targetActionId")?;
            let target_pending = self.pending_action.as_ref().is_some_and(|pending| {
                pending.id == target
                    && pending.action["kind"] == expected
                    && context["sessionId"].is_string()
                    && context["sessionId"] == pending.context["sessionId"]
            });
            if !target_pending {
                return Err(error(code, "The target action kind is not pending"));
            }
        }
        if self.actions.len() >= MAX_ACTIONS {
            // Never evict a replay guard to admit a stop. Only the owner of an
            // actual pending target may spend a reserved control receipt.
            let admitted = if runtime_stop {
                let (item, stage) =
                    self.owned_active(text(body, "targetActionId")?, &context["sessionId"])?;
                // A refused stop must not spend the queued replacement's last
                // slot. The replacement may start as soon as its predecessor ends.
                let reserve = usize::from(stage == "executing" && self.queued_action.is_some());
                !item.stop_requested && self.actions.len() < MAX_ACTIONS + STOP_RESERVE - reserve
            } else {
                false
            };
            if !admitted {
                return Err(error(
                    "ACTION_LIMIT",
                    "Wait for older action receipts to expire",
                ));
            }
        }
        let control = runtime_stop || targeted.is_some();
        let mut predecessor = None;
        let mut expected_scope = None;
        if !control {
            self.driver.action_ready()?;
        }
        if !control
            && self
                .queued_action
                .as_ref()
                .is_some_and(|q| q.pending.immediate)
        {
            return Err(error(
                "ACTION_BUSY",
                "A close is waiting for the active operation",
            ));
        }
        if lifecycle {
            let session = &context["sessionId"];
            // Establish ownership of both slots before touching either one.
            if let Some(active) = &self.pending_action {
                self.owned_active(&active.id, session)?;
                predecessor = Some(active.id.clone());
            }
            let queued = self.queued_action.as_ref().map(|q| q.pending.id.clone());
            if let Some(id) = &queued {
                self.owned_active(id, session)?;
            }
            if let Some(id) = &predecessor {
                self.stop_target(id, session)?;
            }
            if let Some(id) = queued {
                self.stop_target(&id, session)?;
            }
        } else if let Some(target) = supersedes {
            if control {
                return Err(error(
                    "INVALID_PARAMS",
                    "A stop command cannot replace another action",
                ));
            }
            let session = &context["sessionId"];
            let (_, stage) = self.owned_active(target, session)?;
            if stage == "executing" && self.queued_action.is_some() {
                return Err(error(
                    "ACTION_BUSY",
                    "An action replacement is already queued",
                ));
            }
            expected_scope = Some(
                self.snapshot
                    .as_ref()
                    .map(|snapshot| self.driver.control_scope(snapshot))
                    .ok_or_else(|| {
                        error(
                            "ACTION_CONTEXT_UNKNOWN",
                            "Read the current state before replacing an action",
                        )
                    })?,
            );
            if stage == "queued" {
                predecessor = self.queued_action.as_ref().unwrap().predecessor.clone();
                self.stop_target(target, session)?;
            } else {
                predecessor = Some(target.into());
                if let Err(err) = self.stop_target(target, session) {
                    if err.code != "ACTION_NOT_CANCELLABLE" {
                        return Err(err);
                    }
                }
            }
        } else if !control
            && (self.queued_action.is_some()
                || (self.pending_action.is_some() && (asynchronous || kind != "close")))
        {
            return Err(error("ACTION_BUSY", "Another action is still pending"));
        } else if asynchronous && !control && self.driver.guard_queued_actions() {
            if self.snapshot.is_none() {
                self.read_state()?;
            }
            expected_scope = self
                .snapshot
                .as_ref()
                .map(|state| self.driver.control_scope(state));
        }
        self.actions.insert(
            id.into(),
            ActionRecord {
                issued,
                body: body.clone(),
                supersedes: supersedes.map(str::to_owned),
                reply: Err(error("OUTCOME_UNKNOWN", "Action dispatch has not returned")),
                deferred_receipt: None,
            },
        );
        self.publish("action.accepted", json!({"actionId": id}));
        let (sender, outcome) = watch::channel(None);
        let pending = PendingAction {
            id: id.into(),
            action: body.clone(),
            immediate: control || lifecycle || kind == "close",
            context: context.clone(),
            accepted_cursor: *self.changed.borrow(),
            stop_requested: false,
            outcome: sender,
        };
        if (asynchronous && !control) || (lifecycle && predecessor.is_some()) {
            self.queued_action = Some(QueuedAction {
                pending,
                // Ordinary accepted actions are armed after their ACK is sent.
                // Synchronous close waits here for the owner's release evidence.
                armed: !asynchronous,
                predecessor,
                expected_scope,
            });
            return Ok(ActionResponse::Pending {
                outcome,
                replay_context: None,
            });
        }
        Ok(match self.start_native_action(pending, defer, false) {
            Some(result) => ActionResponse::Ready(result),
            None => ActionResponse::Pending {
                outcome,
                replay_context: None,
            },
        })
    }

    fn start_native_action(
        &mut self,
        pending: PendingAction,
        defer: bool,
        queued: bool,
    ) -> Option<Reply> {
        if queued {
            self.publish(
                "action.started",
                json!({"actionId":pending.id,"status":"running","detail":{"stage":"executing"}}),
            );
        }
        if !pending.context.is_null() {
            self.operation_log(&pending.context, "started", json!({}));
        }
        let outcome = match (defer && !pending.immediate)
            .then(|| self.driver.defer_action(&pending.action))
            .flatten()
        {
            Some(Ok(())) => {
                self.pending_action = Some(pending);
                return None;
            }
            Some(Err(failure)) => Err(failure),
            None if pending.action["kind"] == "stop_action" => self.stop_target(
                pending.action["targetActionId"].as_str().unwrap(),
                &pending.context["sessionId"],
            ),
            None => self.driver.act(pending.action),
        };
        let result = self.finish_action(&pending.id, outcome);
        if queued {
            self.operation_receipt(&pending.context, &result, false);
        }
        pending.outcome.send_replace(Some(result.clone()));
        Some(result)
    }

    fn finish_action(&mut self, id: &str, outcome: Result<ActionOutcome, DriverError>) -> Reply {
        let result = outcome.map(|outcome| {
            let mut value = json!(outcome);
            if !conflicting_dispatch(&value) {
                if outcome.detail["notExecuted"] == true {
                    value["status"] = json!(driver_api::ActionPhase::Rejected);
                } else {
                    self.driver.action_completed(id, &outcome);
                }
            }
            value["actionId"] = json!(id);
            value
        });
        self.store_action_result(id, result)
    }

    fn store_action_result(&mut self, id: &str, result: Reply) -> Reply {
        self.actions.get_mut(id).unwrap().reply = result.clone();
        match &result {
            Ok(receipt) if conflicting_dispatch(receipt) => self.publish(
                "action.failed",
                json!({"actionId":id,"code":"OUTCOME_UNKNOWN",
                    "message":"Conflicting dispatch evidence","receipt":receipt}),
            ),
            Ok(outcome) if outcome["status"] != "accepted" => {
                let status = outcome["status"].as_str().unwrap_or("completed");
                self.publish(format!("action.{status}"), outcome.clone());
            }
            Ok(_) => {}
            Err(failure) if failure.code.eq_ignore_ascii_case("not_dispatched") => self.publish(
                "action.rejected",
                json!({"actionId":id,"status":"rejected","code":failure.code,"message":failure.message,
                    "detail":{"code":failure.code,"notExecuted":true}}),
            ),
            Err(failure) => self.publish(
                "action.failed",
                json!({"actionId":id,"code":failure.code,"message":failure.message}),
            ),
        }
        result
    }
}

fn matches_data(expected: &Value, actual: &Value) -> bool {
    match expected.as_object() {
        Some(fields) => actual.as_object().is_some_and(|values| {
            fields.iter().all(|(key, expected)| {
                values
                    .get(key)
                    .is_some_and(|actual| matches_data(expected, actual))
            })
        }),
        None => expected == actual,
    }
}

fn agent_capabilities(capabilities: &mut Vec<String>, api: ApiVersion) {
    if api.minor >= 2 {
        capabilities.push("act.waitFor.accepted".into());
        capabilities.push("act.async".into());
        capabilities.push("act.supersedes".into());
        if capabilities
            .iter()
            .any(|capability| capability == "panel.read")
        {
            capabilities.push("panel.read.match".into());
            capabilities.push("panel.read.page".into());
            capabilities.push("panel.wait".into());
            capabilities.push("panel.wait.matchSlots".into());
            capabilities.push("panels.read".into());
        }
        capabilities.push("ui.wait".into());
        capabilities.push("state.read".into());
        capabilities.push("state.wait".into());
        capabilities.push("events.recent".into());
        capabilities.push("wait.sequence".into());
        if capabilities
            .iter()
            .any(|capability| capability == "ui.read")
        {
            capabilities.push("ui.find.match".into());
            capabilities.push("ui.wait.match".into());
            capabilities.push("ui.find.paths".into());
            capabilities.push("ui.wait.paths".into());
            capabilities.push("ui.read.batch".into());
            capabilities.push("ui.read.paths".into());
            capabilities.push("ui.wait_change".into());
        }
    } else {
        capabilities.retain(|capability| {
            !matches!(
                capability.as_str(),
                "ui.read"
                    | "panel.read"
                    | "ui.tree.entries"
                    | "ui.find.entries"
                    | "panels.read.sameFrame"
            )
        });
    }
}

async fn wait_ui<D: DriverV1>(state: &Mutex<Runtime<D>>, params: &Value, api: ApiVersion) -> Reply {
    if api.minor < 2 {
        return Err(error(
            "INCOMPATIBLE_API",
            "This method requires Agent API 1.2",
        ));
    }
    let selector_text = ["id", "name", "role"];
    let selector_flags = ["visible", "enabled", "selected"];
    if selector_text.iter().any(|field| {
        params
            .get(field)
            .is_some_and(|value| value.as_str().is_none_or(str::is_empty))
    }) || selector_flags
        .iter()
        .any(|field| params.get(field).is_some_and(|value| !value.is_boolean()))
        || !selector_text
            .iter()
            .chain(&selector_flags)
            .any(|field| params.get(field).is_some())
            && params.get("match").is_none()
    {
        return Err(error(
            "INVALID_PARAMS",
            "Expected at least one valid control selector",
        ));
    }
    let deadline = wait_deadline(params)?;
    loop {
        let nodes = state.lock().await.find_ui(params, api, true)?;
        if let Some(matched) = nodes.into_iter().next() {
            let mut result = json!({"node":matched.node});
            if let Some(values) = matched.values {
                result["values"] = json!(values);
            }
            return Ok(result);
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(json!({"node":null}));
        }
        tokio::time::sleep_until((now + Duration::from_millis(200)).min(deadline)).await;
    }
}

fn wait_deadline(params: &Value) -> Result<tokio::time::Instant, DriverError> {
    let timeout_ms = match params.get("timeoutMs") {
        Some(timeout) => timeout
            .as_u64()
            .filter(|timeout| *timeout <= 300_000)
            .ok_or_else(|| error("INVALID_PARAMS", "Expected timeoutMs between 0 and 300000"))?,
        None => 30_000,
    };
    Ok(tokio::time::Instant::now() + Duration::from_millis(timeout_ms))
}

async fn wait_state<D: DriverV1>(
    state: &Mutex<Runtime<D>>,
    params: &Value,
    api: ApiVersion,
) -> Reply {
    if api.minor < 2 {
        return Err(error(
            "INCOMPATIBLE_API",
            "This method requires Agent API 1.2",
        ));
    }
    let conditions = params["match"]
        .as_object()
        .filter(|fields| {
            (1..=32).contains(&fields.len()) && fields.keys().all(|path| field_pointer(path))
        })
        .ok_or_else(|| {
            error(
                "INVALID_PARAMS",
                "Expected match with one to 32 JSON pointer keys",
            )
        })?;
    let paths = params
        .get("paths")
        .map(|_| read_paths(params))
        .transpose()?;
    let deadline = wait_deadline(params)?;
    let (mut updates, mut sample) = {
        let mut runtime = state.lock().await;
        let sample = runtime.read_state()?;
        (runtime.changed.subscribe(), sample)
    };
    loop {
        let snapshot = &sample["snapshot"];
        let matched = conditions
            .iter()
            .all(|(path, expected)| snapshot.pointer(path) == Some(expected));
        let now = tokio::time::Instant::now();
        if matched || now >= deadline {
            let values = field_values(
                snapshot,
                paths
                    .as_ref()
                    .into_iter()
                    .flatten()
                    .chain(conditions.keys()),
            );
            return Ok(json!({"matched":matched,"values":values,"cursor":sample["cursor"]}));
        }
        if matches!(
            tokio::time::timeout_at(deadline, updates.changed()).await,
            Ok(Err(_))
        ) {
            return Err(error("DISCONNECTED", "State stream closed"));
        }
        let runtime = state.lock().await;
        if let Some(snapshot) = &runtime.snapshot {
            sample = json!({"snapshot":snapshot,"cursor":runtime.snapshot_cursor});
        }
    }
}

async fn wait_ui_change<D: DriverV1>(
    state: &Mutex<Runtime<D>>,
    params: &Value,
    api: ApiVersion,
) -> Reply {
    if api.minor < 2 {
        return Err(error(
            "INCOMPATIBLE_API",
            "This method requires Agent API 1.2",
        ));
    }
    let query = UiReadQuery::parse(params)?;
    let path = text(params, "path")?;
    if !field_pointer(path) {
        return Err(error(
            "INVALID_PARAMS",
            "Expected a JSON pointer to a control field",
        ));
    }
    let before = params
        .get("before")
        .filter(|value| !value.is_null())
        .ok_or_else(|| error("INVALID_PARAMS", "Expected a known value in before"))?;
    let deadline = wait_deadline(params)?;
    loop {
        let content = state.lock().await.read_ui(&query)?;
        let after = content.pointer(path).filter(|value| !value.is_null());
        let changed = after.is_some_and(|after| before != after);
        let now = tokio::time::Instant::now();
        if changed || now >= deadline {
            return Ok(json!({"nodeId":query.node,"path":path,"changed":changed,"after":after}));
        }
        tokio::time::sleep_until((now + Duration::from_millis(200)).min(deadline)).await;
    }
}

async fn wait_panel<D: DriverV1>(
    state: &Mutex<Runtime<D>>,
    params: &Value,
    api: ApiVersion,
) -> Reply {
    if api.minor < 2 {
        return Err(error(
            "INCOMPATIBLE_API",
            "This method requires Agent API 1.2",
        ));
    }
    let driver = state.lock().await;
    let mut query = PanelQuery::parse(params, &driver.driver)?;
    let slot_match = if let Some(value) = params.get("matchSlots") {
        if query.slots.is_some() || query.selection.is_some() {
            return Err(error(
                "INVALID_PARAMS",
                "Use matchSlots without slots or match",
            ));
        }
        let conditions = value
            .as_object()
            .filter(|slots| {
                (1..=32).contains(&slots.len())
                    && slots.iter().all(|(slot, fields)| {
                        !slot.is_empty()
                            && valid_panel_match(fields, query.panel, &driver.driver)
                            && fields.as_object().is_some_and(|fields| !fields.is_empty())
                    })
            })
            .ok_or_else(|| {
                error(
                    "INVALID_PARAMS",
                    "Expected 1 to 32 slot names with panel field conditions",
                )
            })?;
        query.slots = Some(conditions.keys().cloned().collect());
        Some(conditions)
    } else {
        None
    };
    if !query.slots.as_ref().is_some_and(|slots| !slots.is_empty())
        && !query
            .selection
            .and_then(Value::as_object)
            .is_some_and(|fields| !fields.is_empty())
    {
        return Err(error(
            "INVALID_PARAMS",
            "Expected at least one slot or match condition",
        ));
    }
    drop(driver);
    let character = params
        .get("character")
        .map(|_| text(params, "character"))
        .transpose()?;
    let deadline = wait_deadline(params)?;
    loop {
        let (snapshot, has_matches) = {
            let mut runtime = state.lock().await;
            runtime.poll_driver();
            let cursor = *runtime.changed.borrow();
            let raw = json!(runtime.sample_panel(&query)?);
            let rows = raw["slots"].as_array().unwrap();
            let has_matches = if let Some(conditions) = slot_match {
                conditions.iter().all(|(slot, fields)| {
                    rows.iter()
                        .any(|row| row["slot"].as_str() == Some(slot) && matches_data(fields, row))
                })
            } else {
                rows.iter().any(|row| {
                    query
                        .selection
                        .is_none_or(|filter| matches_data(filter, row))
                })
            };
            let snapshot = Runtime::<D>::format_panel(&query, raw, cursor);
            runtime.poll_driver();
            (snapshot, has_matches)
        };
        let matched = snapshot["status"] == "loaded"
            && has_matches
            && character.is_none_or(|name| snapshot["character"].as_str() == Some(name));
        let now = tokio::time::Instant::now();
        if matched || now >= deadline {
            return Ok(json!({"matched":matched,"snapshot":snapshot}));
        }
        tokio::time::sleep_until((now + Duration::from_millis(300)).min(deadline)).await;
    }
}

async fn wait<D: DriverV1>(state: Arc<Mutex<Runtime<D>>>, params: Value, api: ApiVersion) -> Reply {
    Subscription::reject_source_interval(&params)?;
    if params.get("sequence").is_some() {
        return wait_sequence(&state, &params, api).await;
    }
    let mut after = cursor(&params)?;
    let filter = if api.minor >= 2 {
        Subscription::parse(&params, false)?
    } else {
        Subscription {
            kinds: params["kind"]
                .as_str()
                .map(str::to_owned)
                .into_iter()
                .collect(),
            data: params.get("data").cloned(),
            ..Subscription::default()
        }
    };
    let timeout = Duration::from_millis(params["timeoutMs"].as_u64().unwrap_or(30000));
    let (mut updates, _demand) =
        state
            .lock()
            .await
            .prepare_wait(std::slice::from_ref(&filter), api, after)?;
    let result = tokio::time::timeout(timeout, async {
        loop {
            {
                let mut runtime = state.lock().await;
                if let Some(event) = runtime.next(after, &filter, api)? {
                    return Ok(json!({"event":event_value(&event, api, None)}));
                }
                after = *runtime.changed.borrow();
            }
            if updates.changed().await.is_err() {
                return Err(error("DISCONNECTED", "Event stream closed"));
            }
        }
    })
    .await;
    result.unwrap_or_else(|_| Ok(json!({"event":null})))
}

async fn wait_sequence<D: DriverV1>(
    state: &Mutex<Runtime<D>>,
    params: &Value,
    api: ApiVersion,
) -> Reply {
    if api.minor < 2 {
        return Err(error(
            "INCOMPATIBLE_API",
            "Event sequences require Agent API 1.2",
        ));
    }
    if ["kind", "kinds", "categories"]
        .iter()
        .any(|key| params.get(key).is_some())
    {
        return Err(error(
            "INVALID_PARAMS",
            "Put event kinds or categories in each sequence step",
        ));
    }
    let steps = params["sequence"]
        .as_array()
        .filter(|steps| (1..=8).contains(&steps.len()))
        .ok_or_else(|| {
            error(
                "INVALID_PARAMS",
                "Expected one to eight event sequence steps",
            )
        })?;
    let filters = steps
        .iter()
        .map(|step| {
            Subscription::reject_source_interval(step)?;
            let mut filter = Subscription::parse(step, false)?;
            if filter.data.is_none() {
                filter.data = params.get("data").cloned();
            }
            if filter.is_empty() {
                return Err(error(
                    "INVALID_PARAMS",
                    "Each sequence step needs an event kind or category",
                ));
            }
            Ok(filter)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let shared = params.get("data");
    let mut after = cursor(params)?;
    let deadline = wait_deadline(params)?;
    let (mut updates, _demand) = state.lock().await.prepare_wait(&filters, api, after)?;
    let mut matched = Vec::with_capacity(filters.len());
    loop {
        {
            let mut runtime = state.lock().await;
            runtime.check_event_source()?;
            let latest = runtime.validate_cursor(after)?;
            for (_, event) in &runtime.events {
                if event.event_seq <= after
                    || shared.is_some_and(|data| !matches_data(data, &event.data))
                {
                    continue;
                }
                let filter = &filters[matched.len()];
                if filter.matches(event) && event.visible(&runtime.driver, api, Some(filter)) {
                    matched.push(event_value(event, api, None));
                    if matched.len() == filters.len() {
                        return Ok(
                            json!({"matched":true,"events":matched,"cursor":event.event_seq}),
                        );
                    }
                }
            }
            after = latest;
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(json!({"matched":false,"events":matched,"nextStep":matched.len()}));
        }
        if let Ok(Err(_)) = tokio::time::timeout_at(deadline, updates.changed()).await {
            return Err(error("DISCONNECTED", "Event stream closed"));
        }
    }
}

async fn send(writer: &mut (impl AsyncWriteExt + Unpin), value: Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    // A partial frame cannot be retried. Close this stream and leave recovery
    // to the consumer's last confirmed cursor and the original action ID.
    tokio::time::timeout(WRITE_TIMEOUT, writer.write_all(&bytes))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Agent write timed out"))?
}

async fn event_response<D: DriverV1>(
    state: &Mutex<Runtime<D>>,
    request_id: &str,
    requested_cursor: Option<u64>,
    reply: Reply,
    api: ApiVersion,
) -> Value {
    let gap_cursor = requested_cursor.filter(|_| {
        api.minor >= 2 && matches!(&reply, Err(error) if error.code == "CURSOR_EXPIRED")
    });
    let mut result = response(request_id, reply);
    if let Some(cursor) = gap_cursor {
        let (earliest, latest) = state.lock().await.event_bounds();
        result["error"]["gap"] = event_gap_data(cursor, earliest, latest);
    }
    result
}

async fn connection<D: DriverV1>(
    pipe: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    state: Arc<Mutex<Runtime<D>>>,
) -> io::Result<()> {
    let (reader, mut writer) = tokio::io::split(pipe);
    let mut lines = BufReader::new(reader).lines();
    let mut binding = None::<(String, u64)>;
    let (owner, revoked) = watch::channel(false);
    let mut cancelled = revoked.clone();
    let mut pending = JoinSet::new();
    let mut updates = state.lock().await.changed.subscribe();
    let active = async {
        loop {
            // Preserve event order, but give replies and requests a turn between batches.
            let mut sent = 0;
            let mut watching = false;
            while sent < REPLAY_BATCH {
                let Some((id, after)) = &mut binding else {
                    break;
                };
                let next = {
                    let mut runtime = state.lock().await;
                    if *revoked.borrow() {
                        return Ok(());
                    }
                    let session = &runtime.sessions[id];
                    watching = session.api_version.minor == 0
                        || session.subscription.is_some()
                        || !session.named_subscriptions.is_empty();
                    if !watching {
                        break;
                    }
                    runtime.next_push(id, after)
                };
                match next {
                    Ok(Some(event)) => {
                        send(&mut writer, event).await?;
                        sent += 1;
                    }
                    Ok(None) => break,
                    Err(failure) => {
                        let runtime = state.lock().await;
                        let api = runtime.sessions[id].api_version;
                        let (earliest, latest) = runtime.event_bounds();
                        drop(runtime);
                        let data = if api.minor >= 2 && failure.code == "CURSOR_EXPIRED" {
                            event_gap_data(*after, earliest, latest)
                        } else {
                            json!({"code":failure.code,"cursor":*after})
                        };
                        let event = Event {
                            event_seq: *after,
                            kind: "events.gap".into(),
                            category: Some("events".into()),
                            data,
                        };
                        send(&mut writer, event_value(&event, api, None)).await?;
                        return Ok(());
                    }
                }
            }
            tokio::select! {
                biased;
                Some(Ok(reply)) = pending.join_next(), if !pending.is_empty() => {
                    send(&mut writer, reply).await?;
                }
                line = lines.next_line() => {
                    let Some(line) = line? else { return Ok(()); };
                    let request = match serde_json::from_str::<Request>(&line) {
                        Ok(request) => request,
                        Err(failure) => {
                            send(&mut writer, response("", Err(error("INVALID_REQUEST", &failure.to_string())))).await?;
                            continue;
                        }
                    };
                    let reply = match request.method.as_str() {
                        "session.open" | "session.resume" => state.lock().await.handshake(&request, &mut binding, &owner),
                        method if binding.is_none() => {
                            let reply = Err(error("SESSION_REQUIRED", "Open or resume a session first"));
                            if matches!(method, "action" | "act" | "action.status" | "extension") {
                                let mut runtime = state.lock().await;
                                let context = runtime.operation_context(None, &request);
                                runtime.operation_log(&context, "received", json!({"replayed":false}));
                                runtime.operation_receipt(&context, &reply, false);
                            }
                            reply
                        }
                        "events.subscribe" | "events.unsubscribe" => {
                            let mut runtime = state.lock().await;
                            if *revoked.borrow() { return Ok(()); }
                            let (id, after) = binding.as_mut().unwrap();
                            runtime.subscribe(id, after, &request)
                        }
                        "wait" | "ui.wait" | "ui.wait_change" | "panel.wait" | "state.wait" if pending.len() < 64 => {
                            let api = state.lock().await.sessions[&binding.as_ref().unwrap().0].api_version;
                            let state = state.clone();
                            pending.spawn(async move {
                                let reply = match request.method.as_str() {
                                    "ui.wait" => wait_ui(&state, &request.params, api).await,
                                    "ui.wait_change" => wait_ui_change(&state, &request.params, api).await,
                                    "panel.wait" => wait_panel(&state, &request.params, api).await,
                                    "state.wait" => wait_state(&state, &request.params, api).await,
                                    _ => {
                                        let cursor = cursor(&request.params).ok();
                                        let reply = wait(state.clone(), request.params, api).await;
                                        return event_response(&state, &request.request_id, cursor, reply, api).await;
                                    }
                                };
                                response(&request.request_id, reply)
                            });
                            continue;
                        }
                        "wait" | "ui.wait" | "ui.wait_change" | "panel.wait" | "state.wait" => Err(error("WAIT_LIMIT", "Too many pending waits")),
                        "act" | "action" => {
                            let mut runtime = state.lock().await;
                            if *revoked.borrow() { return Ok(()); }
                            let id = &binding.as_ref().unwrap().0;
                            // stop_action is synchronous and never adds a task to pending.
                            if pending.len() >= MAX_PENDING_REPLIES
                                && request.params["action"]["kind"] != "stop_action" {
                                Err(error("ACTION_LIMIT", "Too many pending replies"))
                            } else {
                                match runtime.begin_action(id, &request) {
                                    ActionResponse::Ready(result) => result,
                                    ActionResponse::Pending { mut outcome, replay_context } => {
                                        let state = state.clone();
                                        pending.spawn(async move {
                                            let result = outcome.wait_for(Option::is_some).await
                                                .map(|result| result.as_ref().unwrap().clone())
                                                .unwrap_or_else(|_| Err(error("OUTCOME_UNKNOWN", "Action dispatch has not returned")));
                                            if let Some(context) = replay_context {
                                                state.lock().await.operation_receipt(&context, &result, true);
                                            }
                                            response(&request.request_id, result)
                                        });
                                        continue;
                                    }
                                }
                            }
                        }
                        _ => {
                            let mut runtime = state.lock().await;
                            if *revoked.borrow() { return Ok(()); }
                            runtime.request(&binding.as_ref().unwrap().0, &request)
                        }
                    };
                    let session_id = match request.method.as_str() {
                        "session.resume" => request.params["sessionId"].as_str(),
                        "events" | "events.subscribe" => binding.as_ref().map(|(id, _)| id.as_str()),
                        _ => None,
                    };
                    let arm = reply.as_ref().ok().filter(|value| value["status"] == "accepted"
                        && value["detail"]["stage"] == "queued" && matches!(request.method.as_str(), "act" | "action"))
                        .and_then(|value| value["actionId"].as_str()).map(str::to_owned);
                    let reply = if let Some(id) = session_id.filter(|_| matches!(&reply, Err(error) if error.code == "CURSOR_EXPIRED")) {
                        let api = state.lock().await.sessions.get(id).map_or(ApiVersion::V1, |session| session.api_version);
                        event_response(&state, &request.request_id, cursor(&request.params).ok(), reply, api).await
                    } else {
                        response(&request.request_id, reply)
                    };
                    let sent = send(&mut writer, reply).await;
                    if let Some(id) = arm {
                        // Dispatch after the acknowledgment write, even if the caller lost the reply.
                        state.lock().await.arm_queued_action(&id);
                    }
                    sent?;
                }
                _ = updates.changed(), if watching => {}
                _ = std::future::ready(()), if sent == REPLAY_BATCH => {}
            }
        }
    };
    let result = tokio::select! {
        biased;
        _ = cancelled.changed() => Ok(()),
        result = active => result,
    };
    pending.shutdown().await;
    if let Some((id, _)) = binding {
        let mut runtime = state.lock().await;
        if let Some(session) = runtime.sessions.get_mut(&id) {
            if session
                .owner
                .as_ref()
                .is_some_and(|current| current.same_channel(&owner))
            {
                session.owner = None;
                session.disconnected = Some(Instant::now());
            }
        }
    }
    result
}

/// Instance-owned Agent API state shared by all connections from a backend.
/// Create a new runtime when the client instance changes.
pub struct DriverRuntime<D>(Arc<Mutex<Runtime<D>>>);

/// Identity of the adapter that connects this instance to Agent clients.
pub struct BackendIdentity {
    pub id: String,
    pub version: String,
}

impl<D: DriverV1> Clone for DriverRuntime<D> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<D: DriverV1> DriverRuntime<D> {
    /// Start observation and action polling on the current Tokio runtime.
    pub fn start(driver: D) -> Self {
        Self::start_inner(driver, None)
    }

    pub fn start_with_backend(driver: D, backend: BackendIdentity) -> Self {
        Self::start_inner(driver, Some(backend))
    }

    fn start_inner(mut driver: D, backend: Option<BackendIdentity>) -> Self {
        let action_ready = Arc::new(Notify::new());
        let wake = action_ready.clone();
        driver.set_action_waker(Arc::new(move || wake.notify_one()));
        let instance = Uuid::new_v4().to_string();
        let operation_file = std::env::var_os("GAME_DRIVER_LOG_DIR")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .map(|directory| {
                directory.join(format!(
                    "operations-{}-{instance}.jsonl",
                    std::process::id()
                ))
            });
        let state = Arc::new(Mutex::new(Runtime {
            driver,
            backend,
            instance,
            events: VecDeque::new(),
            source_gap: None,
            changed: watch::channel(0).0,
            sessions: HashMap::new(),
            wait_demands: Vec::new(),
            actions: HashMap::new(),
            pending_action: None,
            queued_action: None,
            action_ready: action_ready.clone(),
            snapshot: None,
            snapshot_cursor: 0,
            action_clock_floor: 0,
            logging_enabled: std::env::var_os("GAME_DRIVER_LOG").is_none_or(|value| value != "0"),
            operation_file,
        }));
        let polling = Arc::downgrade(&state);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(200));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let Some(polling) = polling.upgrade() else { return; };
                        let mut runtime = polling.lock().await;
                        runtime.prune();
                        runtime.poll_driver();
                        runtime.poll_action();
                        let _ = runtime.read_state();
                    }
                    _ = action_ready.notified() => {
                        let Some(polling) = polling.upgrade() else { return; };
                        polling.lock().await.poll_action();
                    }
                }
            }
        });
        Self(state)
    }

    /// Serve newline-delimited JSON on one established stream.
    pub async fn serve_connection(
        &self,
        stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    ) -> io::Result<()> {
        connection(stream, self.0.clone()).await
    }
}

#[cfg(all(windows, feature = "windows-pipe"))]
pub fn serve<D: DriverV1>(endpoint: &str, driver: D) -> io::Result<()> {
    if !endpoint.to_ascii_lowercase().starts_with(r"\\.\pipe\") || endpoint.len() <= 9 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a local named pipe path",
        ));
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut listener = ServerOptions::new()
                .reject_remote_clients(true)
                .first_pipe_instance(true)
                .create(endpoint)?;
            let state = DriverRuntime::start_with_backend(
                driver,
                BackendIdentity {
                    id: "named-pipe".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                },
            );
            loop {
                listener.connect().await?;
                let next = ServerOptions::new()
                    .reject_remote_clients(true)
                    .create(endpoint)?;
                let connected = std::mem::replace(&mut listener, next);
                let state = state.clone();
                tokio::spawn(async move { state.serve_connection(connected).await });
            }
        })
}

#[cfg(test)]
mod instance_tests;

#[cfg(all(test, windows, feature = "windows-pipe"))]
mod tests {
    use super::*;
    use driver_api::{
        ActionPhase, DriverEvent, DriverInfo, DriverResult, PanelCapability, PanelSnapshot,
        PanelStatus, UiContent, UiReadCapability,
    };
    use tokio::net::windows::named_pipe::ClientOptions;

    #[derive(Default)]
    struct Mock {
        writes: Vec<Value>,
        logs: Vec<Value>,
        events: Vec<DriverEvent>,
        finish_deferred: bool,
        completed: Vec<String>,
        sample: Option<Vec<PanelSnapshot>>,
        sample_queries: Vec<(String, Vec<String>)>,
        api12_action: Option<Value>,
        api12_capability: Option<&'static str>,
    }

    fn snapshot() -> Value {
        json!({
            "scene":"", "character":null, "position":null, "currentAction":null,
            "windows":[], "modal":null, "details":null
        })
    }

    fn fields(value: Value) -> serde_json::Map<String, Value> {
        let Value::Object(fields) = value else {
            panic!("Expected a fixture object")
        };
        fields
    }

    impl DriverV1 for Mock {
        fn ui_read_capabilities(&self) -> &'static [UiReadCapability] {
            &[UiReadCapability {
                role: "tab",
                fields: &["node.selected"],
            }]
        }
        fn action_capabilities(&self) -> &'static [ActionCapability] {
            &[ActionCapability {
                kind: "cast",
                evidence: ActionEvidence::DispatchOnly,
                transport: "fixture",
                scenes: &["dungeon"],
            }]
        }
        fn action_completed(&mut self, id: &str, _: &ActionOutcome) {
            self.completed.push(id.into());
        }
        fn operation_log(&mut self, record: &Value) {
            self.logs.push(record.clone());
        }
        fn event_kinds(&self) -> &'static [&'static str] {
            &["inventory.changed", "scene.changed", "state.changed"]
        }
        fn event_scenes(&self, kind: &str) -> &'static [&'static str] {
            match kind {
                "inventory.changed" => &["town"],
                _ => &[],
            }
        }
        fn event_category<'a>(&self, kind: &'a str) -> Option<&'a str> {
            let (category, _) = kind.split_once('.')?;
            matches!(
                category,
                "action"
                    | "events"
                    | "ui"
                    | "state"
                    | "scene"
                    | "inventory"
                    | "equipment"
                    | "skill"
            )
            .then_some(category)
        }
        fn info(&self) -> DriverInfo {
            let mut capabilities = vec!["ui.read".into(), "panel.read".into()];
            if let Some(capability) = self.api12_capability {
                capabilities.push(capability.into());
            }
            DriverInfo {
                driver: "test".into(),
                build: "test".into(),
                api: ApiVersion { major: 1, minor: 7 },
                capabilities,
                extensions: vec![],
            }
        }
        fn capability_supported(&self, capability: &str, api: ApiVersion) -> bool {
            api.minor >= 2 || self.api12_capability != Some(capability)
        }
        fn state(&mut self) -> DriverResult<Value> {
            Ok(snapshot())
        }
        fn tree(&mut self, _: Option<&str>) -> DriverResult<Vec<UiNode>> {
            Ok(vec![
                UiNode {
                    id: "one".into(),
                    role: "tab".into(),
                    paged_children: Some(350),
                    text: Some("Bag".into()),
                    visible: Some(true),
                    enabled: Some(false),
                    selected: Some(true),
                    ..Default::default()
                },
                UiNode {
                    id: "two".into(),
                    role: "tab".into(),
                    text: Some("Bag".into()),
                    visible: Some(true),
                    selected: Some(true),
                    ..Default::default()
                },
            ])
        }
        fn tree_with_control_roles(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
            let mut nodes = self.tree(parent)?;
            nodes[0].role = "progress".into();
            Ok(nodes)
        }
        fn ui_read_children_page(
            &mut self,
            parent: &str,
            offset: u32,
            limit: u32,
        ) -> Option<DriverResult<Vec<UiContent>>> {
            if parent != "batched" {
                return None;
            }
            assert_eq!((offset, limit), (1, 2));
            Some(Ok([123, 456]
                .into_iter()
                .map(|item_id| UiContent {
                    node: UiNode {
                        id: format!("batched/{item_id}"),
                        role: "slot".into(),
                        ..Default::default()
                    },
                    fields: fields(json!({
                        "value":{"itemId":item_id,"locked":false},
                        "panel":"inventory", "checked":null, "range":null, "slot":null
                    })),
                })
                .collect()))
        }
        fn validate_action(&self, action: &Value, api: ApiVersion) -> DriverResult<()> {
            if let Some(expected) = &self.api12_action {
                if api.minor < 2 {
                    return Err(error("INCOMPATIBLE_API", "Fixture action requires API 1.2"));
                }
                if action != expected {
                    return Err(error("INVALID_PARAMS", "Unexpected fixture action payload"));
                }
            }
            Ok(())
        }
        fn action_log_target(&self, action: &Value) -> Option<(&'static str, Value)> {
            let key = action["key"].as_str()?;
            (action["kind"] == "key").then(|| ("key", json!(key)))
        }
        fn action_holds_input(&self, action: &Value) -> bool {
            matches!(action["kind"].as_str(), Some("move" | "key"))
        }
        fn act(&mut self, action: Value) -> DriverResult<ActionOutcome> {
            self.writes.push(action);
            Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: json!(self.writes.len()),
            })
        }
        fn defer_action(&mut self, action: &Value) -> Option<DriverResult<()>> {
            if (action["kind"] == "key" && action["key"] == "defer") || action["kind"] == "move" {
                self.writes.push(action.clone());
                Some(Ok(()))
            } else {
                None
            }
        }
        fn poll_action(&mut self) -> Option<DriverResult<ActionOutcome>> {
            std::mem::take(&mut self.finish_deferred).then(|| {
                Ok(ActionOutcome {
                    status: ActionPhase::Dispatched,
                    detail: json!(self.writes.len()),
                })
            })
        }
        fn ui_read(&mut self, node_id: &str) -> DriverResult<UiContent> {
            assert!(
                !node_id.starts_with("batched/"),
                "A batched node must reuse its sampled content"
            );
            if node_id == "old" {
                return Err(error("stale_node", "Fixture control closed"));
            }
            let node = self
                .tree_with_control_roles(None)?
                .into_iter()
                .find(|node| node.id == node_id)
                .unwrap_or_else(|| UiNode {
                    id: node_id.into(),
                    ..Default::default()
                });
            Ok(UiContent {
                node,
                fields: fields(json!({
                    "value": (node_id == "two").then(|| json!({"selectedIndex":1,"itemCount":3})),
                    "checked": (node_id == "one").then_some(false),
                    "range":null, "panel":null, "slot":null
                })),
            })
        }
        fn panels(&self) -> Vec<PanelCapability> {
            vec![PanelCapability {
                panel: "inventory".into(),
                fields: vec!["itemId".into()],
                scenes: vec!["town".into(), "dungeon".into()],
            }]
        }
        fn panel_known(&self, panel: &str) -> bool {
            matches!(panel, "inventory" | "avatar" | "equipment" | "skillbar")
        }
        fn panel_field_known(&self, _: &str, field: &str) -> bool {
            matches!(
                field,
                "slot" | "occupancy" | "itemId" | "count" | "locked" | "skillId"
            )
        }
        fn panel_field_scenes(&self, panel: &str, field: &str) -> Option<&'static [&'static str]> {
            (panel == "inventory" && field == "itemId").then_some(&["town"])
        }
        fn panel_read(&mut self, panel: &str) -> DriverResult<PanelSnapshot> {
            if panel == "avatar" {
                return Err(error("unsupported", "Fixture avatar is unavailable"));
            }
            self.events.push(DriverEvent {
                kind: "inventory.changed".into(),
                data: json!({"slot":"one","state":{"loaded":true,"extra":1}}),
            });
            Ok(PanelSnapshot {
                panel: panel.into(),
                character: Some("character".into()),
                status: PanelStatus::Loaded,
                source: Some("mock".into()),
                containers: Default::default(),
                slots: vec![
                    fields(json!({
                        "slot":"one", "occupancy":"occupied", "itemId":123, "count":2, "locked":false
                    })),
                    fields(json!({
                        "slot":"two", "occupancy":"empty", "itemId":null, "count":null, "locked":null
                    })),
                ],
            })
        }
        fn panel_sample(
            &mut self,
            queries: &[(String, Vec<String>)],
        ) -> DriverResult<Vec<PanelSnapshot>> {
            self.sample_queries.extend_from_slice(queries);
            self.sample
                .take()
                .ok_or_else(|| error("unsupported", "Same-frame sample unavailable"))
        }
        fn poll(&mut self) -> Vec<DriverEvent> {
            std::mem::take(&mut self.events)
        }
    }

    fn runtime() -> Runtime<Mock> {
        Runtime {
            backend: None,
            driver: Mock::default(),
            instance: "instance".into(),
            events: VecDeque::new(),
            source_gap: None,
            changed: watch::channel(0).0,
            sessions: HashMap::new(),
            wait_demands: Vec::new(),
            actions: HashMap::new(),
            pending_action: None,
            queued_action: None,
            action_ready: Arc::new(Notify::new()),
            snapshot: None,
            snapshot_cursor: 0,
            action_clock_floor: 0,
            logging_enabled: true,
            operation_file: None,
        }
    }

    #[test]
    fn action_acceptance_returns_cursor_without_finishing_or_dispatching_twice() {
        let mut runtime = runtime();
        let mut binding = None;
        let owner = watch::channel(false).0;
        runtime
            .handshake(
                &Request {
                    request_id: "open".into(),
                    method: "session.open".into(),
                    params: json!({"apiVersions":[{"major":1,"minor":2}]}),
                },
                &mut binding,
                &owner,
            )
            .unwrap();
        let (id, _) = binding.unwrap();
        let action_id = format!("{}:{}", unix_millis(), Uuid::new_v4());
        let mut request = Request {
            request_id: "queued".into(),
            method: "act".into(),
            params: json!({"actionId":action_id,"waitFor":"accepted","action":{"kind":"key","key":"defer"}}),
        };
        let first = runtime.begin_action(&id, &request).ready().unwrap();
        assert_eq!(first["status"], "accepted");
        assert_eq!(first["detail"]["stage"], "queued");
        assert_eq!(first["cursor"], 1);
        assert_eq!(runtime.begin_action(&id, &request).ready().unwrap(), first);
        runtime.poll_action();
        assert_eq!(runtime.driver.writes.len(), 0);
        assert_eq!(runtime.events.len(), 1);
        runtime.arm_queued_action(&action_id);
        runtime.poll_action();
        assert_eq!(runtime.driver.writes.len(), 1);
        assert_eq!(runtime.events[1].1.kind, "action.started");
        runtime.driver.finish_deferred = true;
        runtime.poll_action();
        let finished = runtime.begin_action(&id, &request).ready().unwrap();
        assert_eq!(finished["status"], "dispatched");
        assert_eq!(finished["actionId"], action_id);
        assert_eq!(runtime.driver.writes.len(), 1);
        assert_eq!(runtime.events[2].1.kind, "action.dispatched");
        request.params["waitFor"] = json!("other");
        assert_eq!(
            runtime
                .begin_action(&id, &request)
                .ready()
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
    }

    #[test]
    fn queued_panel_stop_and_replacement_use_exact_session_and_never_dispatch_cancelled_actions() {
        let mut runtime = runtime();
        runtime.read_state().unwrap();
        let request = |body, replaces: Option<&str>| {
            let mut params = json!({"actionId": format!("{}:{}", unix_millis(), Uuid::new_v4()),
                "waitFor":"accepted","action":body});
            if let Some(replaces) = replaces {
                params["supersedesActionId"] = json!(replaces);
            }
            params
        };
        let owner = json!({"sessionId":"owner"});
        let other = json!({"sessionId":"other"});
        let panel = request(
            json!({"kind":"set_panel_open","panel":"inventory","open":true}),
            None,
        );
        let panel_id = panel["actionId"].as_str().unwrap();
        assert!(matches!(
            runtime.action(&panel, &owner, AGENT_API_VERSION),
            ActionResponse::Pending { .. }
        ));
        for key in ["step", "action", "args", "contractVersion"] {
            let mut invalid = request(
                json!({"kind":"stop_action","targetActionId":panel_id}),
                None,
            );
            invalid["action"][key] = json!("legacy");
            assert_eq!(
                runtime
                    .action(&invalid, &owner, AGENT_API_VERSION)
                    .ready()
                    .unwrap_err()
                    .code,
                "INVALID_PARAMS"
            );
        }
        let stop = request(
            json!({"kind":"stop_action","targetActionId":panel_id}),
            None,
        );
        assert_eq!(
            runtime
                .action(&stop, &other, AGENT_API_VERSION)
                .ready()
                .unwrap_err()
                .code,
            "ACTION_NOT_PENDING"
        );
        let replacement = request(
            json!({"kind":"set_panel_open","panel":"inventory","open":false}),
            Some(panel_id),
        );
        let replacement_id = replacement["actionId"].as_str().unwrap();
        runtime.driver.api12_action = Some(panel["action"].clone());
        assert_eq!(
            runtime
                .action(&replacement, &owner, AGENT_API_VERSION)
                .ready()
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
        assert_eq!(runtime.queued_action.as_ref().unwrap().pending.id, panel_id);
        assert!(!runtime.actions.contains_key(replacement_id));
        assert!(runtime.driver.writes.is_empty());
        runtime.driver.api12_action = None;
        assert!(matches!(
            runtime.action(&replacement, &owner, AGENT_API_VERSION),
            ActionResponse::Pending { .. }
        ));
        let cancelled = runtime
            .action(&panel, &owner, AGENT_API_VERSION)
            .ready()
            .unwrap();
        assert_eq!(cancelled["detail"]["notExecuted"], true);
        assert_eq!(cancelled["detail"]["code"], "ACTION_CANCELLED");
        runtime.arm_queued_action(panel_id);
        runtime.poll_action();
        assert_eq!(runtime.driver.writes.len(), 0);
        runtime.arm_queued_action(replacement_id);
        runtime.poll_action();
        assert_eq!(runtime.driver.writes.len(), 1);
        assert_eq!(runtime.driver.completed, vec![replacement_id]);
    }

    #[test]
    fn replacement_cannot_start_on_an_original_held_input_receipt_without_release() {
        let mut runtime = runtime();
        runtime.read_state().unwrap();
        let owner = json!({"sessionId":"owner"});
        let original_id = format!("{}:{}", unix_millis(), Uuid::new_v4());
        let original = json!({"actionId":original_id,"waitFor":"accepted",
            "action":{"kind":"move","direction":"right","durationMs":1337}});
        assert!(matches!(
            runtime.action(&original, &owner, AGENT_API_VERSION),
            ActionResponse::Pending { .. }
        ));
        runtime.arm_queued_action(&original_id);
        runtime.poll_action();
        let next_id = format!("{}:{}", unix_millis(), Uuid::new_v4());
        let next = json!({"actionId":next_id,"waitFor":"accepted","supersedesActionId":original_id,
            "action":{"kind":"set_panel_open","panel":"inventory","open":true}});
        assert!(matches!(
            runtime.action(&next, &owner, AGENT_API_VERSION),
            ActionResponse::Pending { .. }
        ));
        runtime.arm_queued_action(&next_id);
        runtime.poll_action();
        assert_eq!(runtime.driver.writes.len(), 1);
        runtime.driver.finish_deferred = true;
        runtime.poll_action();
        let result = runtime
            .action(&next, &owner, AGENT_API_VERSION)
            .ready()
            .unwrap();
        assert_eq!(result["detail"]["code"], "PREDECESSOR_UNCONFIRMED");
        assert_eq!(runtime.driver.writes.len(), 1);
    }

    #[test]
    fn native_press_actions_require_api12() {
        for body in [
            json!({"kind":"press_key","engineKeyIndex":1,"durationMs":80}),
            json!({"kind":"press_binding","bindingId":"I04","durationMs":80}),
            json!({"kind":"press_binding_chord","bindingIds":["I04","I05"],"durationMs":80}),
            json!({"kind":"press_binding_chord","bindingIds":["I01","I07"],"durationMs":160,"leadFrames":2}),
            json!({"kind":"use_item_shortcut","slot":"3","expectedItemId":100003}),
            json!({"kind":"equip_inventory_item","slot":"18","expectedItemId":117010186,"expectedReinforcement":10,"expectedRefinement":5}),
            json!({"kind":"unequip_weapon","expectedItemId":117010186,"expectedReinforcement":10,"expectedRefinement":5}),
            json!({"kind":"abandon_dungeon","expectedRunId":15}),
            json!({"kind":"confirm_abandon_dungeon","expectedRunId":15}),
            json!({"kind":"select_clear_card","expectedRunId":15,"cardIndex":0}),
            json!({"kind":"return_to_town","expectedRunId":15}),
            json!({"kind":"retry_dungeon","expectedRunId":15}),
            json!({"kind":"return_to_dungeon_selection","expectedRunId":15}),
            json!({"kind":"select_dungeon","dungeonId":3,"difficultyIndex":0}),
            json!({"kind":"enter_selected_dungeon","dungeonId":3,"difficultyIndex":0}),
            json!({"kind":"return_to_character_selection","expectedCharacter":"Driver QA"}),
        ] {
            let mut runtime = runtime();
            // The runtime passes opaque action bodies and the negotiated API to this driver.
            runtime.driver.api12_action = Some(body.clone());
            let action = Request {
                request_id: "press".into(),
                method: "act".into(),
                params: json!({"actionId":format!("{}:{}",unix_millis(),Uuid::new_v4()),"action":body}),
            };
            for minor in 0..=2 {
                let mut binding = None;
                runtime
                    .handshake(
                        &Request {
                            request_id: "open".into(),
                            method: "session.open".into(),
                            params: json!({"apiVersions":[{"major":1,"minor":minor}]}),
                        },
                        &mut binding,
                        &watch::channel(false).0,
                    )
                    .unwrap();
                let (session, _) = binding.unwrap();
                if minor == 2 {
                    let mut invalid = Request {
                        request_id: "invalid".into(),
                        method: action.method.clone(),
                        params: action.params.clone(),
                    };
                    invalid.params["action"]["unexpected"] = json!(true);
                    assert_eq!(
                        runtime.request(&session, &invalid).unwrap_err().code,
                        "INVALID_PARAMS"
                    );
                    assert!(runtime.actions.is_empty());
                    assert!(runtime.driver.writes.is_empty());
                }
                let reply = runtime.request(&session, &action);
                if minor < 2 {
                    assert_eq!(reply.unwrap_err().code, "INCOMPATIBLE_API");
                    assert_eq!(runtime.driver.writes.len(), 0);
                    assert!(runtime.actions.is_empty());
                } else {
                    assert_eq!(reply.unwrap()["status"], "dispatched");
                    assert_eq!(runtime.driver.writes.len(), 1);
                    assert_eq!(runtime.driver.writes[0], body);
                }
            }
        }
    }

    #[test]
    fn logs_control_stages_receipt_replay_and_switch() {
        let mut runtime = runtime();
        let path = std::env::temp_dir().join(format!("driver-operations-{}.jsonl", Uuid::new_v4()));
        runtime.operation_file = Some(path.clone());
        let mut binding = None;
        let request = |request_id: &str, method: &str, params| Request {
            request_id: request_id.into(),
            method: method.into(),
            params,
        };
        let owner = watch::channel(false).0;
        runtime
            .handshake(
                &request("open", "session.open", json!({})),
                &mut binding,
                &owner,
            )
            .unwrap();
        let session = binding.unwrap().0;
        let action_id = format!("{}:{}", unix_millis(), Uuid::new_v4());
        let params = json!({"actionId":action_id,"action":{"kind":"key","key":"X"},"resumeToken":"redacted"});
        runtime
            .request(&session, &request("first", "act", params.clone()))
            .unwrap();
        runtime
            .request(&session, &request("retry", "act", params))
            .unwrap();
        runtime
            .request(
                &session,
                &request("status", "action.status", json!({"actionId":action_id})),
            )
            .unwrap();
        runtime
            .request(
                &session,
                &request(
                    "extension",
                    "extension",
                    json!({"name":"missing","args":{"token":"redacted"}}),
                ),
            )
            .unwrap_err();
        let logs = &runtime.driver.logs;
        let stages: Vec<_> = logs
            .iter()
            .map(|record| record["stage"].as_str().unwrap())
            .collect();
        assert_eq!(
            stages,
            [
                "received", "started", "receipt", "received", "receipt", "received", "receipt",
                "received", "started", "receipt"
            ]
        );
        assert_eq!(logs[2]["status"], "dispatched");
        assert_eq!(logs[4]["replayed"], true);
        assert_eq!(logs[6]["actionId"], action_id);
        assert_eq!(logs[6]["kind"], "key");
        assert_eq!(logs[6]["target"], "X");
        assert_eq!(logs[6]["sessionId"], session);
        assert_eq!(logs[9]["error"]["code"], "unsupported");
        assert!(!json!(logs).to_string().contains("redacted"));
        assert_eq!(runtime.driver.writes.len(), 1);
        assert_eq!(
            runtime
                .request(
                    &session,
                    &request("switch", "logging.set", json!({"enabled":false}))
                )
                .unwrap(),
            json!({"enabled":false})
        );
        assert_eq!(
            runtime
                .request(&session, &request("get", "logging.get", json!({})))
                .unwrap(),
            json!({"enabled":false})
        );
        runtime
            .request(
                &session,
                &request("quiet", "action.status", json!({"actionId":action_id})),
            )
            .unwrap();
        assert_eq!(runtime.driver.logs.len(), 10);
        let written: Vec<Value> = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        fs::remove_file(path).unwrap();
        assert_eq!(written, runtime.driver.logs);
    }

    #[test]
    fn expired_action_cannot_be_replayed_after_the_wall_clock_moves_back() {
        let mut runtime = runtime();
        let mut binding = None;
        runtime
            .handshake(
                &Request {
                    request_id: "open".into(),
                    method: "session.open".into(),
                    params: json!({}),
                },
                &mut binding,
                &watch::channel(false).0,
            )
            .unwrap();
        let session = binding.unwrap().0;
        let issued = unix_millis();
        let action_id = format!("{issued}:{}", Uuid::new_v4());
        let request = Request {
            request_id: "first".into(),
            method: "act".into(),
            params: json!({"actionId":action_id,"action":{"kind":"key","key":"x"}}),
        };
        assert_eq!(
            runtime.request(&session, &request).unwrap()["status"],
            "dispatched"
        );
        runtime.action_now(issued + RETENTION.as_millis());
        runtime.prune();
        assert!(runtime.actions.is_empty());
        assert_eq!(
            runtime.request(&session, &request).unwrap_err().code,
            "ACTION_EXPIRED"
        );
        let status = Request {
            request_id: "status".into(),
            method: "action.status".into(),
            params: json!({"actionId":action_id}),
        };
        assert_eq!(
            runtime.request(&session, &status).unwrap_err().code,
            "ACTION_EXPIRED"
        );
        assert_eq!(runtime.driver.writes.len(), 1);
    }

    #[test]
    fn finds_nodes_by_combined_filters() {
        let mut runtime = runtime();
        let mut request = Request {
            request_id: "find".into(),
            method: "ui.find".into(),
            params: json!({"name":"Bag","role":"tab","visible":true,"enabled":false,"selected":true}),
        };
        let nodes = runtime.request("", &request).unwrap();
        assert_eq!(nodes.as_array().unwrap().len(), 1);
        assert_eq!(nodes[0]["id"], "one");
        for field in ["visible", "enabled", "selected"] {
            let original = request.params[field].as_bool().unwrap();
            request.params[field] = json!(!original);
            assert_eq!(runtime.request("", &request).unwrap(), json!([]));
            request.params[field] = json!(original);
        }
        request.params["role"] = json!("button");
        assert_eq!(runtime.request("", &request).unwrap(), json!([]));
    }

    #[test]
    fn typed_control_roles_are_used_for_api12_discovery() {
        let mut runtime = runtime();
        let request = |method: &str, params| Request {
            request_id: method.into(),
            method: method.into(),
            params,
        };
        for minor in 0..=2 {
            let mut binding = None;
            runtime
                .handshake(
                    &request(
                        "session.open",
                        json!({"apiVersions":[{"major":1,"minor":minor}]}),
                    ),
                    &mut binding,
                    &watch::channel(false).0,
                )
                .unwrap();
            let (id, _) = binding.unwrap();
            let tree = runtime
                .request(&id, &request("ui.tree", json!({})))
                .unwrap();
            let find = runtime
                .request(&id, &request("ui.find", json!({"role":"progress"})))
                .unwrap();
            assert_eq!(
                tree.as_array()
                    .unwrap()
                    .iter()
                    .any(|node| node["role"] == "progress"),
                minor == 2
            );
            assert_eq!(find.as_array().unwrap().len(), usize::from(minor == 2));
            if minor == 2 {
                let paged_find = request(
                    "ui.find",
                    json!({"role":"progress","parent":"root","entries":{"offset":0,"limit":1}}),
                );
                let page = runtime.request(&id, &paged_find).unwrap();
                assert_eq!(page, find);
                assert_eq!(find[0]["id"], "one");
            } else {
                assert_eq!(tree[0]["role"], "tab");
            }
        }
    }

    #[tokio::test]
    async fn filters_typed_children_using_one_page_of_content() {
        let mut runtime = runtime();
        let mut binding = None;
        let open = Request {
            request_id: "open".into(),
            method: "session.open".into(),
            params: json!({"apiVersions":[{"major":1,"minor":2}]}),
        };
        runtime
            .handshake(&open, &mut binding, &watch::channel(false).0)
            .unwrap();
        let (id, _) = binding.unwrap();
        let result = runtime.request(&id, &Request {
            request_id: "find".into(), method: "ui.find".into(),
            params: json!({"parent":"batched","role":"slot","entries":{"offset":1,"limit":2},
                "match":{"panel":"inventory","value":{"itemId":456,"locked":false}}}),
        }).unwrap();
        assert_eq!(result.as_array().unwrap().len(), 1);
        assert_eq!(result[0]["id"], "batched/456");
    }

    #[tokio::test]
    async fn event_sequence_requires_distinct_ordered_events_and_keeps_prefix() {
        let mut runtime = runtime();
        for (kind, action) in [
            ("skill.cooldown_ended", "wanted"),
            ("skill.cast", "wanted"),
            ("skill.cooldown_started", "other"),
            ("skill.cooldown_ended", "wanted"),
            ("skill.cooldown_started", "wanted"),
        ] {
            runtime.publish(kind, json!({"actionId":action,"cooldownMs":0}));
        }
        let state = Mutex::new(runtime);
        let params = json!({"cursor":0,"timeoutMs":0,"data":{"actionId":"wanted"},"sequence":[
            {"kind":"skill.cast"},{"kinds":["skill.cooldown_started"]},{"kind":"skill.cooldown_ended","data":{"cooldownMs":0}}
        ]});
        let prefix = wait_sequence(&state, &params, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(prefix["matched"], false);
        assert_eq!(prefix["nextStep"], 2);
        assert_eq!(prefix["events"][0]["eventSeq"], 2);
        assert_eq!(prefix["events"][1]["eventSeq"], 5);
        state.lock().await.publish(
            "skill.cooldown_ended",
            json!({"actionId":"wanted","cooldownMs":0}),
        );
        let complete = wait_sequence(&state, &params, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(complete["matched"], true);
        assert_eq!(complete["cursor"], 6);
        assert_eq!(complete["events"][2]["eventSeq"], 6);
        assert_eq!(
            wait_sequence(&state, &params, ApiVersion::V1)
                .await
                .unwrap_err()
                .code,
            "INCOMPATIBLE_API"
        );
        let repeated = json!({"cursor":4,"timeoutMs":0,"sequence":[{"categories":["skill"]},{"categories":["skill"]}]});
        let result = wait_sequence(&state, &repeated, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(result["events"][0]["eventSeq"], 5);
        assert_eq!(result["events"][1]["eventSeq"], 6);
    }

    #[tokio::test]
    async fn public_agent_api_negotiates_without_pinning_driver_release() {
        let open = |versions| {
            runtime().handshake(
                &Request {
                    request_id: "open".into(),
                    method: "session.open".into(),
                    params: json!({"apiVersions": versions}),
                },
                &mut None,
                &watch::channel(false).0,
            )
        };
        let stable = json!({"major": 1, "minor": 2});
        let older = json!({"major": 1, "minor": 1});
        let future = json!({"major": 1, "minor": 99});
        let other = json!({"major": 2, "minor": 0});
        let reply = open(json!([other, older, stable])).unwrap();
        assert_eq!(reply["apiVersion"], stable);
        assert!(reply["instanceId"].is_string());
        assert!(reply["driverApiVersion"].is_object());
        assert!(reply["capabilities"].is_array());
        assert_eq!(open(json!([older])).unwrap()["apiVersion"], older);
        assert_eq!(
            open(json!([future])).unwrap()["apiVersion"],
            json!(AGENT_API_VERSION)
        );
        assert_eq!(open(json!([other])).unwrap_err().code, "INCOMPATIBLE_API");
    }

    #[tokio::test]
    async fn api12_rejects_malformed_event_selectors() {
        let request = |method: &str, params| Request {
            request_id: method.into(),
            method: method.into(),
            params,
        };
        let api = ApiVersion { major: 1, minor: 2 };
        let mut runtime = runtime();
        let mut binding = None;
        runtime
            .handshake(
                &request("session.open", json!({"apiVersions":[api]})),
                &mut binding,
                &watch::channel(false).0,
            )
            .unwrap();
        let (id, mut after) = binding.unwrap();
        runtime.publish("equipment.changed", json!({"slot":"weapon"}));
        let state = Arc::new(Mutex::new(runtime));
        for invalid_kind in [json!(true), json!(null), json!("")] {
            let params = json!({"cursor":0,"kind":invalid_kind,"timeoutMs":1});
            let mut runtime = state.lock().await;
            let replay = runtime.request(&id, &request("events", params.clone()));
            assert_eq!(replay.unwrap_err().code, "INVALID_PARAMS");
            let subscription = runtime.subscribe(
                &id,
                &mut after,
                &request("events.subscribe", params.clone()),
            );
            assert_eq!(subscription.unwrap_err().code, "INVALID_PARAMS");
            assert!(runtime.next_push(&id, &mut after).unwrap().is_none());
            drop(runtime);
            assert_eq!(
                wait(state.clone(), params, api).await.unwrap_err().code,
                "INVALID_PARAMS"
            );
        }
        let invalid_subscription = state.lock().await.subscribe(
            &id,
            &mut after,
            &request("events.subscribe", json!(["equipment"])),
        );
        assert_eq!(invalid_subscription.unwrap_err().code, "INVALID_PARAMS");
        let result = wait(state, json!({"cursor":0,"kind":"equipment.changed"}), api)
            .await
            .unwrap();
        assert_eq!(result["event"]["data"]["slot"], "weapon");
    }

    #[tokio::test]
    async fn api12_reads_panels_and_filters_event_replay() {
        let mut runtime = runtime();
        let request = |method: &str, params| Request {
            request_id: method.into(),
            method: method.into(),
            params,
        };
        let owner = watch::channel(false).0;
        let mut binding = None;
        let identity = runtime
            .handshake(
                &request(
                    "session.open",
                    json!({"apiVersions":[{"major":1,"minor":2}]}),
                ),
                &mut binding,
                &owner,
            )
            .unwrap();
        let (id, mut after) = binding.unwrap();
        let info = runtime.request(&id, &request("info", json!({}))).unwrap();
        assert_eq!(identity["panels"], info["panels"]);
        assert!(info["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("panel.read.match")));
        assert_eq!(identity["panels"][0]["panel"], "inventory");
        assert_eq!(
            identity["panels"][0]["fieldScenes"],
            json!({"itemId":["town"]})
        );
        assert_eq!(identity["eventCategories"], info["eventCategories"]);
        assert_eq!(identity["eventCapabilities"], info["eventCapabilities"]);
        assert_eq!(identity["uiReadCapabilities"], info["uiReadCapabilities"]);
        assert_eq!(
            info["uiReadCapabilities"],
            json!([{"role":"tab","fields":["node.selected"]}])
        );
        assert_eq!(identity["actionCapabilities"], info["actionCapabilities"]);
        assert_eq!(
            identity["actionCapabilities"],
            json!([{
                "kind":"cast","evidence":"dispatch_only","transport":"fixture","scenes":["dungeon"],
            },{"kind":"stop_action","evidence":"dispatch_only","transport":"agent_runtime","scenes":[]}])
        );
        let capabilities = info["eventCapabilities"].as_array().unwrap();
        assert!(capabilities.contains(&json!({
            "kind":"inventory.changed","category":"inventory","scenes":["town"],
        })));
        assert!(capabilities.contains(&json!({
            "kind":"action.observed","category":"action","scenes":[],
        })));
        for minor in [0, 1] {
            let mut legacy = None;
            let identity = runtime
                .handshake(
                    &request(
                        "session.open",
                        json!({"apiVersions":[{"major":1,"minor":minor}]}),
                    ),
                    &mut legacy,
                    &watch::channel(false).0,
                )
                .unwrap();
            let (legacy_id, _) = legacy.unwrap();
            assert!(identity.get("eventCapabilities").is_none());
            assert!(identity.get("actionCapabilities").is_none());
            assert!(identity.get("uiReadCapabilities").is_none());
            assert!(runtime
                .request(&legacy_id, &request("info", json!({})))
                .unwrap()
                .get("eventCapabilities")
                .is_none());
        }
        assert!(info["eventCategories"]
            .as_array()
            .unwrap()
            .contains(&json!("inventory")));
        let ui = request("ui.read", json!({"nodeId":"one"}));
        assert_eq!(runtime.request(&id, &ui).unwrap()["node"]["id"], "one");
        let page = request(
            "ui.tree",
            json!({"parent":"root","entries":{"offset":1,"limit":1}}),
        );
        let nodes = runtime.request(&id, &page).unwrap();
        assert_eq!(nodes.as_array().unwrap().len(), 1);
        assert_eq!(nodes[0]["id"], "two");
        assert_eq!(runtime.request("", &page).unwrap()[0]["id"], "one");
        let paged_find = request(
            "ui.find",
            json!({"parent":"root","id":"two","entries":{"offset":1,"limit":1}}),
        );
        assert_eq!(runtime.request(&id, &paged_find).unwrap(), nodes);
        assert_eq!(
            runtime.request("", &paged_find).unwrap_err().code,
            "INCOMPATIBLE_API"
        );
        let missing_parent = request("ui.find", json!({"entries":{"offset":1,"limit":1}}));
        assert_eq!(
            runtime.request(&id, &missing_parent).unwrap_err().code,
            "INVALID_PARAMS"
        );
        let tree = request("ui.tree", json!({"parent":"root"}));
        assert_eq!(
            runtime.request(&id, &tree).unwrap()[0]["pagedChildren"],
            350
        );
        assert!(runtime.request("", &tree).unwrap()[0]
            .get("pagedChildren")
            .is_none());
        let invalid_page = request(
            "ui.tree",
            json!({"parent":"root","entries":{"offset":0,"limit":33}}),
        );
        assert_eq!(
            runtime.request(&id, &invalid_page).unwrap_err().code,
            "INVALID_PARAMS"
        );
        for (params, expected) in [
            (
                json!({"nodeId":"one","entries":{"offset":0,"limit":2}}),
                "unsupported",
            ),
            (
                json!({"nodeId":"one","entries":{"offset":0,"limit":33}}),
                "INVALID_PARAMS",
            ),
            (
                json!({"nodeId":"one","entries":{"offset":-1,"limit":2}}),
                "INVALID_PARAMS",
            ),
        ] {
            assert_eq!(
                runtime
                    .request(&id, &request("ui.read", params))
                    .unwrap_err()
                    .code,
                expected
            );
        }
        let panel = request(
            "panel.read",
            json!({"panel":"inventory","slots":["one"],"fields":["itemId"]}),
        );
        let snapshot = runtime.request(&id, &panel).unwrap();
        assert_eq!(snapshot["cursor"], 0);
        assert_eq!(
            snapshot["slots"],
            json!([{"slot":"one","occupancy":"occupied","itemId":123}])
        );
        assert_eq!(
            runtime.request("", &panel).unwrap_err().code,
            "INCOMPATIBLE_API"
        );
        assert_eq!(
            runtime.request("", &ui).unwrap_err().code,
            "INCOMPATIBLE_API"
        );

        runtime.publish("ui.changed", json!({"state":{"loaded":true}}));
        runtime.publish("inventory.changed", json!({"state":{"loaded":false}}));
        runtime.publish("private.kind", json!({"state":{"loaded":true}}));
        let selectors = json!({
            "cursor":snapshot["cursor"],"kinds":["private.kind"],"categories":["inventory"],
            "data":{"state":{"loaded":true}}
        });
        let replay = runtime
            .request(&id, &request("events", selectors.clone()))
            .unwrap();
        assert_eq!(replay["cursor"], 4);
        assert_eq!(replay["events"].as_array().unwrap().len(), 2);
        assert_eq!(replay["events"][0]["category"], "inventory");
        assert_eq!(replay["events"][1]["eventSeq"], 4);
        assert!(replay["events"][1].get("category").is_none());
        let legacy = runtime
            .request("", &request("events", selectors.clone()))
            .unwrap();
        assert_eq!(legacy["events"].as_array().unwrap().len(), 4);
        assert!(legacy["events"][0].get("category").is_none());
        runtime
            .subscribe(
                &id,
                &mut after,
                &request("events.subscribe", selectors.clone()),
            )
            .unwrap();
        assert_eq!(
            runtime.next_push(&id, &mut after).unwrap().unwrap()["eventSeq"],
            1
        );
        assert_eq!(
            runtime.next_push(&id, &mut after).unwrap().unwrap()["eventSeq"],
            4
        );
        let state = Arc::new(Mutex::new(runtime));
        assert_eq!(
            wait(state.clone(), selectors, AGENT_API_VERSION)
                .await
                .unwrap()["event"]["eventSeq"],
            1
        );
        assert_eq!(wait(state.clone(), json!({"cursor":1,"categories":["inventory"],"kinds":["private.kind"],"data":{"state":{"loaded":true}}}), AGENT_API_VERSION).await.unwrap()["event"]["eventSeq"], 4);
        let data_filter = json!({"cursor":1,"data":{"state":{"loaded":true}}});
        assert_eq!(
            wait(state.clone(), data_filter.clone(), AGENT_API_VERSION)
                .await
                .unwrap()["event"]["eventSeq"],
            2
        );
        let mut runtime = state.lock().await;
        let replay = runtime
            .request(&id, &request("events", data_filter.clone()))
            .unwrap();
        assert_eq!(replay["events"].as_array().unwrap().len(), 2);
        for subscription_id in [None, Some("data-only")] {
            let mut filter = data_filter.clone();
            if let Some(name) = subscription_id {
                filter["subscriptionId"] = json!(name);
            }
            runtime
                .subscribe(&id, &mut after, &request("events.subscribe", filter))
                .unwrap();
            for expected in [2, 4] {
                let event = runtime.next_push(&id, &mut after).unwrap().unwrap();
                assert_eq!(event["eventSeq"], expected);
                assert_eq!(event["subscriptionId"].as_str(), subscription_id);
            }
            assert!(runtime.next_push(&id, &mut after).unwrap().is_none());
        }
    }

    #[test]
    fn panel_match_combines_filters_before_field_projection() {
        let mut runtime = runtime();
        let occupied = json!([{"slot":"one","occupancy":"occupied"}]);
        let empty = json!([{"slot":"two","occupancy":"empty"}]);
        for (slots, filter, expected) in [
            (
                json!(["one", "two"]),
                json!({"itemId":123,"locked":false}),
                occupied,
            ),
            (json!(["one", "two"]), json!({"locked":null}), empty),
            (json!(["two"]), json!({"locked":false}), json!([])),
            (json!(["one"]), json!({"itemId":"123"}), json!([])),
        ] {
            let result = runtime
                .read_panel(&json!({
                    "panel":"inventory","slots":slots,"match":filter,"fields":[]
                }))
                .unwrap();
            assert_eq!(result["status"], "loaded");
            assert_eq!(result["slots"], expected);
            assert!(result["cursor"].is_u64());
        }
        for invalid in [json!([]), json!({"lock":false}), json!({"locked":[false]})] {
            let error = runtime
                .read_panel(&json!({"panel":"inventory","match":invalid}))
                .unwrap_err();
            assert_eq!(error.code, "INVALID_PARAMS");
        }
    }

    #[tokio::test]
    async fn panel_paging_applies_after_filtering_and_preserves_match_count() {
        let state = Mutex::new(runtime());
        let mut params = json!({"panel":"inventory","fields":[],
            "page":{"offset":0,"limit":1}});
        let first = state.lock().await.read_panel(&params).unwrap();
        assert_eq!(first["slots"][0]["slot"], "one");
        assert_eq!(
            first["page"],
            json!({"offset":0,"limit":1,"total":2,"nextOffset":1})
        );
        params["match"] = json!({"locked":null});
        let filtered = state.lock().await.read_panel(&params).unwrap();
        assert_eq!(
            filtered["slots"],
            json!([{"slot":"two","occupancy":"empty"}])
        );
        assert_eq!(
            filtered["page"],
            json!({"offset":0,"limit":1,"total":1,"nextOffset":null})
        );
        params["page"]["offset"] = json!(10);
        params["timeoutMs"] = json!(0);
        let status = wait_panel(&state, &params, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(status["matched"], true);
        assert_eq!(status["snapshot"]["slots"], json!([]));
        assert_eq!(status["snapshot"]["page"]["total"], 1);
        params["page"]["limit"] = json!(33);
        assert_eq!(
            state.lock().await.read_panel(&params).unwrap_err().code,
            "INVALID_PARAMS"
        );
    }

    #[tokio::test]
    async fn panel_wait_matches_different_slots_in_the_same_sample() {
        let state = Mutex::new(runtime());
        let mut params = json!({"panel":"inventory","character":"character","timeoutMs":0,
            "matchSlots":{"one":{"itemId":123,"locked":false},"two":{"occupancy":"empty","itemId":null}},
            "fields":["itemId"],"page":{"offset":1,"limit":1}});
        let matched = wait_panel(&state, &params, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(matched["matched"], true);
        assert_eq!(
            matched["snapshot"]["slots"],
            json!([{"slot":"two","occupancy":"empty","itemId":null}])
        );
        assert_eq!(matched["snapshot"]["page"]["total"], 2);
        params["matchSlots"]["two"]["itemId"] = json!(123);
        let unmatched = wait_panel(&state, &params, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(unmatched["matched"], false);
        assert_eq!(unmatched["snapshot"]["slots"][0]["itemId"], Value::Null);
        params["matchSlots"]["missing"] = json!({"occupancy":"empty"});
        assert_eq!(
            wait_panel(&state, &params, AGENT_API_VERSION)
                .await
                .unwrap()["matched"],
            false
        );
        params["slots"] = json!(["one"]);
        assert_eq!(
            wait_panel(&state, &params, AGENT_API_VERSION)
                .await
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
        let invalid =
            json!({"panel":"inventory","matchSlots":{"one":{"unknown":false}},"timeoutMs":0});
        assert_eq!(
            wait_panel(&state, &invalid, AGENT_API_VERSION)
                .await
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
    }

    #[tokio::test]
    async fn panel_wait_returns_sample_and_applies_character_guard() {
        let state = Mutex::new(runtime());
        let mut params = json!({"panel":"inventory","slots":["one"],
            "match":{"itemId":123,"locked":false},"fields":["itemId"],
            "character":"character","timeoutMs":0});
        let result = wait_panel(&state, &params, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(result["matched"], true);
        assert_eq!(
            result["snapshot"]["slots"],
            json!([{"slot":"one","occupancy":"occupied","itemId":123}])
        );
        assert!(result["snapshot"]["cursor"].is_u64());
        params["character"] = json!("Different");
        assert_eq!(
            wait_panel(&state, &params, AGENT_API_VERSION)
                .await
                .unwrap()["matched"],
            false
        );
        params["character"] = json!("character");
        params["match"]["locked"] = json!(null);
        let result = wait_panel(&state, &params, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(result["matched"], false);
        assert_eq!(result["snapshot"]["slots"], json!([]));
        assert_eq!(
            wait_panel(&state, &params, ApiVersion::V1)
                .await
                .unwrap_err()
                .code,
            "INCOMPATIBLE_API"
        );
        assert_eq!(
            wait_panel(
                &state,
                &json!({"panel":"inventory","match":{}}),
                AGENT_API_VERSION
            )
            .await
            .unwrap_err()
            .code,
            "INVALID_PARAMS"
        );
    }

    #[test]
    fn state_read_returns_requested_values_without_replacing_cached_snapshot() {
        let mut runtime = runtime();
        let mut binding = None;
        let owner = watch::channel(false).0;
        runtime
            .handshake(
                &Request {
                    request_id: "open".into(),
                    method: "session.open".into(),
                    params: json!({"apiVersions":[{"major":1,"minor":2}]}),
                },
                &mut binding,
                &owner,
            )
            .unwrap();
        let (id, _) = binding.unwrap();
        let mut request = Request {
            request_id: "state".into(),
            method: "state.read".into(),
            params: json!({"paths":["/scene","/character","/details/missing","/windows"]}),
        };
        assert_eq!(
            runtime.request(&id, &request).unwrap(),
            json!({"values":{"/scene":"","/character":null,"/windows":[]},"cursor":0})
        );
        let full = runtime.snapshot.as_ref().unwrap();
        assert!(full.get("position").is_some());
        assert!(full.get("details").is_some());
        assert_eq!(
            runtime.request("", &request).unwrap_err().code,
            "INCOMPATIBLE_API"
        );
        request.params["paths"] = json!(["/details/key~2"]);
        assert_eq!(
            runtime.request(&id, &request).unwrap_err().code,
            "INVALID_PARAMS"
        );
        request.params["paths"] = json!(vec!["/scene"; 33]);
        assert_eq!(
            runtime.request(&id, &request).unwrap_err().code,
            "INVALID_PARAMS"
        );
    }

    #[tokio::test]
    async fn state_wait_requires_all_conditions_in_one_snapshot() {
        let state = Mutex::new(runtime());
        let mut params =
            json!({"match":{"/scene":"","/character":null},"paths":["/windows"],"timeoutMs":0});
        assert_eq!(
            wait_state(&state, &params, AGENT_API_VERSION)
                .await
                .unwrap(),
            json!({"matched":true,"values":{"/scene":"","/character":null,"/windows":[]},"cursor":0})
        );
        params["match"] = json!({"/scene":"","/details/missing":null});
        let result = wait_state(&state, &params, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(result["matched"], false);
        assert!(result["values"].get("/details/missing").is_none());
        params["match"] = json!({"/details/~wrong":true});
        assert_eq!(
            wait_state(&state, &params, AGENT_API_VERSION)
                .await
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
        assert_eq!(
            wait_state(&state, &params, ApiVersion::V1)
                .await
                .unwrap_err()
                .code,
            "INCOMPATIBLE_API"
        );
    }

    #[test]
    fn legacy_poll_still_delivers_events_without_demand() {
        let mut runtime = runtime();
        runtime.driver.events.push(DriverEvent {
            kind: "legacy.changed".into(),
            data: json!({"count":1}),
        });
        runtime.poll_driver();
        assert_eq!(runtime.events.len(), 1);
        assert_eq!(runtime.events[0].1.kind, "legacy.changed");
        assert_eq!(runtime.events[0].1.data, json!({"count":1}));
    }

    #[test]
    fn recent_event_reads_limit_matching_events_and_preserve_order() {
        let mut runtime = runtime();
        let mut binding = None;
        let owner = watch::channel(false).0;
        runtime
            .handshake(
                &Request {
                    request_id: "open".into(),
                    method: "session.open".into(),
                    params: json!({"apiVersions":[{"major":1,"minor":2}]}),
                },
                &mut binding,
                &owner,
            )
            .unwrap();
        let (id, _) = binding.unwrap();
        for index in 0..12 {
            runtime.publish("ui.fixture", json!({"index":index}));
            runtime.publish("state.changed", json!({"index":index}));
        }
        let recent = runtime
            .request(
                &id,
                &Request {
                    request_id: "recent".into(),
                    method: "events.recent".into(),
                    params: json!({"categories":["ui"]}),
                },
            )
            .unwrap();
        assert_eq!(recent["cursor"], 24);
        let events = recent["events"].as_array().unwrap();
        assert_eq!(events.len(), 8);
        assert_eq!(events.first().unwrap()["data"]["index"], 4);
        assert_eq!(events.last().unwrap()["data"]["index"], 11);
        assert!(events
            .windows(2)
            .all(|rows| rows[0]["eventSeq"].as_u64() < rows[1]["eventSeq"].as_u64()));
    }

    #[test]
    fn projects_single_and_batched_control_fields_with_null_and_unknown_paths() {
        let mut runtime = runtime();
        let request =
            json!({"nodeId":"one","paths":["/node/id","/checked","/range","/value/missing"]});
        let result = runtime
            .read_ui(&UiReadQuery::parse(&request).unwrap())
            .unwrap();
        assert_eq!(
            result,
            json!({"nodeId":"one","values":{"/node/id":"one","/checked":false,"/range":null}})
        );
        let batch =
            json!({"nodes":[request, {"nodeId":"two"},{"nodeId":"old","paths":["/value"]}]});
        let result = runtime.read_ui_batch(&batch).unwrap();
        assert_eq!(result["nodes"][0]["content"]["values"]["/checked"], false);
        assert_eq!(result["nodes"][1]["content"]["value"]["selectedIndex"], 1);
        assert_eq!(result["nodes"][2]["error"]["code"], "stale_node");
        for paths in [
            json!([]),
            json!(["/node/name~2"]),
            json!(vec!["/value"; 33]),
        ] {
            let mut invalid = batch.clone();
            invalid["nodes"][1]["paths"] = paths;
            assert_eq!(
                runtime.read_ui_batch(&invalid).unwrap_err().code,
                "INVALID_PARAMS"
            );
        }
    }

    #[test]
    fn batch_control_reads_keep_order_and_isolate_stale_or_unpaged_nodes() {
        let mut runtime = runtime();
        let request = json!({"nodes":[
            {"nodeId":"old"},
            {"nodeId":"one","entries":{"offset":0,"limit":2}},
            {"nodeId":"two"}
        ]});
        let result = runtime.read_ui_batch(&request).unwrap();
        assert_eq!(result["nodes"][0]["nodeId"], "old");
        assert_eq!(result["nodes"][0]["ok"], false);
        assert_eq!(result["nodes"][0]["error"]["code"], "stale_node");
        assert_eq!(result["nodes"][1]["error"]["code"], "unsupported");
        assert_eq!(result["nodes"][2]["nodeId"], "two");
        assert_eq!(result["nodes"][2]["content"]["value"]["selectedIndex"], 1);
        let mut invalid = request.clone();
        invalid["nodes"][1]["entries"]["limit"] = json!(33);
        assert_eq!(
            runtime.read_ui_batch(&invalid).unwrap_err().code,
            "INVALID_PARAMS"
        );
        assert_eq!(
            runtime
                .request(
                    "",
                    &Request {
                        request_id: "legacy".into(),
                        method: "ui.read.batch".into(),
                        params: request
                    }
                )
                .unwrap_err()
                .code,
            "INCOMPATIBLE_API"
        );
    }

    #[test]
    fn same_frame_panel_request_rejects_invalid_slots_duplicates_and_no_adapter_support() {
        let mut runtime = runtime();
        let mut params = json!({"sameFrame":true,"panels":[{"panel":"equipment","slots":["weapon"]},{"panel":"inventory","slots":["1"]}]});
        assert_eq!(
            runtime.read_panels(&params).unwrap_err().code,
            "unsupported"
        );
        params["panels"][1]["slots"] = json!([]);
        assert_eq!(
            runtime.read_panels(&params).unwrap_err().code,
            "INVALID_PARAMS"
        );
        params["panels"][1]["slots"] = json!(["1"]);
        params["panels"]
            .as_array_mut()
            .unwrap()
            .push(json!({"panel":"avatar","slots":["bag:0"]}));
        assert_eq!(
            runtime.read_panels(&params).unwrap_err().code,
            "unsupported"
        );
        params["panels"][2]["panel"] = json!("inventory");
        assert_eq!(
            runtime.read_panels(&params).unwrap_err().code,
            "INVALID_PARAMS"
        );
    }

    #[test]
    fn same_frame_panel_batch_validates_order_role_and_loading() {
        let mut runtime = runtime();
        let params = json!({"sameFrame":true,"panels":[
            {"panel":"skillbar","slots":["one"],"fields":["skillId"],"match":{"occupancy":"occupied"}},
            {"panel":"inventory","slots":["two"],"fields":[]},
            {"panel":"equipment","slots":["one"],"fields":["itemId"]}
        ]});
        let mut snapshots: Vec<_> = ["skillbar", "inventory", "equipment"]
            .map(|panel| runtime.driver.panel_read(panel).unwrap())
            .into();
        snapshots[0].slots[0].insert("skillId".into(), json!(258));
        runtime.driver.sample = Some(snapshots.clone());
        let result = runtime.read_panels(&params).unwrap();
        assert_eq!(result["sameFrame"], true);
        assert_eq!(
            runtime.driver.sample_queries,
            [
                ("skillbar".to_owned(), vec!["one".to_owned()]),
                ("inventory".to_owned(), vec!["two".to_owned()]),
                ("equipment".to_owned(), vec!["one".to_owned()]),
            ]
        );
        assert_eq!(
            result["panels"][0]["snapshot"]["slots"],
            json!([{"slot":"one","occupancy":"occupied","skillId":258}])
        );
        assert_eq!(
            result["panels"][1]["snapshot"]["slots"],
            json!([{"slot":"two","occupancy":"empty"}])
        );
        assert_eq!(result["panels"][2]["snapshot"]["cursor"], result["cursor"]);

        runtime.driver.sample = Some(snapshots[..2].to_vec());
        assert_eq!(
            runtime.read_panels(&params).unwrap_err().code,
            "INVALID_PANEL_SAMPLE"
        );
        snapshots.swap(0, 1);
        runtime.driver.sample = Some(snapshots.clone());
        assert_eq!(
            runtime.read_panels(&params).unwrap_err().code,
            "INVALID_PANEL_SAMPLE"
        );
        snapshots.swap(0, 1);
        snapshots[1].character = Some("other".into());
        runtime.driver.sample = Some(snapshots.clone());
        assert_eq!(
            runtime.read_panels(&params).unwrap_err().code,
            "INVALID_PANEL_SAMPLE"
        );
        snapshots[1].character = Some("character".into());
        snapshots[1].status = PanelStatus::NotLoaded;
        snapshots[1].slots.clear();
        runtime.driver.sample = Some(snapshots);
        let partial = runtime.read_panels(&params).unwrap();
        assert_eq!(partial["sameFrame"], false);
        assert_eq!(partial["panels"][1]["snapshot"]["status"], "not_loaded");
    }

    #[test]
    fn batch_panel_reads_keep_order_and_isolate_driver_failures() {
        let mut runtime = runtime();
        let request = json!({"panels":[
            {"panel":"inventory","match":{"locked":false},"fields":["itemId"]},
            {"panel":"avatar"},
            {"panel":"equipment","slots":["two"],"fields":[]}
        ]});
        let mut invalid = request.clone();
        invalid["panels"][2]["fields"] = json!(["typo"]);
        assert_eq!(
            runtime.read_panels(&invalid).unwrap_err().code,
            "INVALID_PARAMS"
        );
        assert!(runtime.events.is_empty());
        assert!(runtime.driver.events.is_empty());
        let result = runtime.read_panels(&request).unwrap();
        assert_eq!(result["cursor"], 0);
        assert_eq!(result["panels"][0]["snapshot"]["cursor"], 0);
        assert_eq!(
            result["panels"][0]["snapshot"]["slots"],
            json!([{"slot":"one","occupancy":"occupied","itemId":123}])
        );
        assert_eq!(result["panels"][1]["panel"], "avatar");
        assert_eq!(result["panels"][1]["ok"], false);
        assert_eq!(result["panels"][1]["error"]["code"], "unsupported");
        assert_eq!(result["panels"][2]["snapshot"]["cursor"], 0);
        assert_eq!(
            result["panels"][2]["snapshot"]["slots"],
            json!([{"slot":"two","occupancy":"empty"}])
        );
        assert_eq!(runtime.events.len(), 2);
        assert_eq!(
            runtime
                .request(
                    "",
                    &Request {
                        request_id: "batch".into(),
                        method: "panels.read".into(),
                        params: request
                    }
                )
                .unwrap_err()
                .code,
            "INCOMPATIBLE_API"
        );
    }

    #[tokio::test]
    async fn ui_search_matches_content_fields_by_value_and_checks_api_version() {
        let mut runtime = runtime();
        let params = json!({"name":"Bag","match":{"value":{"selectedIndex":1}}});
        let found = runtime.find_ui(&params, AGENT_API_VERSION, false).unwrap();
        assert_eq!(
            found
                .iter()
                .map(|matched| matched.node.id.as_str())
                .collect::<Vec<_>>(),
            ["two"]
        );
        assert_eq!(
            runtime
                .find_ui(&params, ApiVersion::V1, false)
                .unwrap_err()
                .code,
            "INCOMPATIBLE_API"
        );
        assert_eq!(
            runtime
                .find_ui(
                    &json!({"match":{"checked":false}}),
                    AGENT_API_VERSION,
                    false
                )
                .unwrap()[0]
                .node
                .id,
            "one"
        );
        assert_eq!(
            runtime
                .find_ui(&json!({"match":{"checked":null}}), AGENT_API_VERSION, false)
                .unwrap()[0]
                .node
                .id,
            "two"
        );
        assert_eq!(
            runtime
                .find_ui(
                    &json!({"match":{"enabled":false}}),
                    AGENT_API_VERSION,
                    false
                )
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
        let runtime = Mutex::new(runtime);
        assert_eq!(
            wait_ui(
                &runtime,
                &json!({"match":{"value":{"selectedIndex":1}},"timeoutMs":0}),
                AGENT_API_VERSION
            )
            .await
            .unwrap()["node"]["id"],
            "two"
        );
    }

    #[tokio::test]
    async fn projects_control_matches_from_the_same_sample() {
        let mut runtime = runtime();
        let params = json!({"parent":"batched","role":"slot","entries":{"offset":1,"limit":2},
            "match":{"value":{"itemId":456}},"paths":["/panel","/value/itemId","/checked","/value/missing"]});
        let mut binding = None;
        runtime
            .handshake(
                &Request {
                    request_id: "open".into(),
                    method: "session.open".into(),
                    params: json!({"apiVersions":[{"major":1,"minor":2}]}),
                },
                &mut binding,
                &watch::channel(false).0,
            )
            .unwrap();
        let (id, _) = binding.unwrap();
        let result = runtime
            .request(
                &id,
                &Request {
                    request_id: "find".into(),
                    method: "ui.find".into(),
                    params: params.clone(),
                },
            )
            .unwrap();
        assert_eq!(result[0]["node"]["id"], "batched/456");
        let expected = json!({"/panel":"inventory","/value/itemId":456,"/checked":null});
        assert_eq!(result[0]["values"], expected);
        assert_eq!(
            runtime
                .find_ui(&params, ApiVersion::V1, false)
                .err()
                .unwrap()
                .code,
            "INCOMPATIBLE_API"
        );
        let runtime = Mutex::new(runtime);
        let mut params = params;
        params["timeoutMs"] = json!(0);
        let matched = wait_ui(&runtime, &params, AGENT_API_VERSION).await.unwrap();
        assert_eq!(matched["values"], expected);
        params["match"]["value"]["itemId"] = json!(999);
        assert_eq!(
            wait_ui(&runtime, &params, AGENT_API_VERSION).await.unwrap(),
            json!({"node":null})
        );
    }

    #[tokio::test]
    async fn ui_wait_change_requires_known_distinct_values_on_the_same_node() {
        let state = Mutex::new(runtime());
        let mut params =
            json!({"nodeId":"two","path":"/value/selectedIndex","before":0,"timeoutMs":0});
        assert_eq!(
            wait_ui_change(&state, &params, AGENT_API_VERSION)
                .await
                .unwrap(),
            json!({"nodeId":"two","path":"/value/selectedIndex","changed":true,"after":1})
        );
        params["before"] = json!(1);
        assert_eq!(
            wait_ui_change(&state, &params, AGENT_API_VERSION)
                .await
                .unwrap()["changed"],
            false
        );
        params["path"] = json!("/checked");
        let unreadable = wait_ui_change(&state, &params, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(unreadable["changed"], false);
        assert!(unreadable["after"].is_null());
        params["path"] = json!("/value/~5");
        assert_eq!(
            wait_ui_change(&state, &params, AGENT_API_VERSION)
                .await
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
        params["path"] = json!("/checked");
        params["before"] = Value::Null;
        assert_eq!(
            wait_ui_change(&state, &params, AGENT_API_VERSION)
                .await
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
        params["before"] = json!(false);
        params["nodeId"] = json!("old");
        assert_eq!(
            wait_ui_change(&state, &params, AGENT_API_VERSION)
                .await
                .unwrap_err()
                .code,
            "stale_node"
        );
    }

    #[tokio::test]
    async fn ui_wait_returns_first_match_or_null_and_requires_api_12() {
        let runtime = Mutex::new(runtime());
        let params = json!({"name":"Bag","selected":true,"timeoutMs":0});
        assert_eq!(
            wait_ui(&runtime, &params, AGENT_API_VERSION).await.unwrap()["node"]["id"],
            "one"
        );
        assert_eq!(
            wait_ui(
                &runtime,
                &json!({"name":"Missing","timeoutMs":10}),
                AGENT_API_VERSION
            )
            .await
            .unwrap(),
            json!({"node":null})
        );
        assert_eq!(
            wait_ui(&runtime, &params, ApiVersion::V1)
                .await
                .unwrap_err()
                .code,
            "INCOMPATIBLE_API"
        );
        for params in [
            json!({}),
            json!({"selected":"true"}),
            json!({"role":"tab","timeoutMs":-1}),
        ] {
            assert_eq!(
                wait_ui(&runtime, &params, AGENT_API_VERSION)
                    .await
                    .unwrap_err()
                    .code,
                "INVALID_PARAMS"
            );
        }
    }

    #[test]
    fn terminal_source_gap_ends_all_filters_and_preserves_original_status() {
        let mut runtime = runtime();
        let mut binding = None;
        runtime
            .handshake(
                &Request {
                    request_id: "open".into(),
                    method: "session.open".into(),
                    params: json!({"apiVersions":[{"major":1,"minor":2}]}),
                },
                &mut binding,
                &watch::channel(false).0,
            )
            .unwrap();
        let (id, mut after) = binding.unwrap();
        let mut request = Request {
            request_id: "filter".into(),
            method: "events.subscribe".into(),
            params: json!({"kinds":["a"],"data":{"runId":1}}),
        };
        runtime.subscribe(&id, &mut after, &request).unwrap();
        for name in ["first", "second"] {
            request.params["subscriptionId"] = json!(name);
            runtime.subscribe(&id, &mut after, &request).unwrap();
        }
        runtime.publish("events.gap", json!({"sourceGap":true,"afterCursor":23}));
        for expected in [json!("first"), json!("second"), Value::Null] {
            let gap = runtime.next_push(&id, &mut after).unwrap().unwrap();
            assert_eq!(gap["subscriptionId"], expected);
            assert_eq!(gap["kind"], "events.gap");
            assert_eq!(gap["data"]["sourceGap"], true);
            assert_eq!(gap["data"]["afterCursor"], 23);
            assert_eq!(gap["data"]["latestCursor"], 1);
        }
        assert!(runtime.next_push(&id, &mut after).unwrap().is_none());
        assert_eq!(
            runtime
                .subscribe(&id, &mut after, &request)
                .unwrap_err()
                .code,
            "event_source_gap"
        );
        assert_eq!(runtime.read_state().unwrap_err().code, "event_source_gap");
        assert_eq!(
            runtime
                .next(0, &Subscription::default(), AGENT_API_VERSION)
                .err()
                .unwrap()
                .code,
            "event_source_gap"
        );
        request.method = "extension".into();
        request.params = json!({"name":"test","args":{}});
        assert_eq!(
            runtime.operation(&id, &request).unwrap_err().code,
            "event_source_gap"
        );
        request.method = "action.status".into();
        request.params = json!({"actionId":format!("{}:{}", unix_millis(), Uuid::new_v4())});
        assert_eq!(
            runtime.operation(&id, &request).unwrap_err().code,
            "ACTION_UNKNOWN"
        );
    }

    #[test]
    fn named_subscription_gap_does_not_close_the_other_subscription() {
        let mut runtime = runtime();
        let mut binding = None;
        runtime
            .handshake(
                &Request {
                    request_id: "open".into(),
                    method: "session.open".into(),
                    params: json!({"apiVersions":[{"major":1,"minor":2}]}),
                },
                &mut binding,
                &watch::channel(false).0,
            )
            .unwrap();
        let (id, mut after) = binding.unwrap();
        let subscription = |name: &str| Request {
            request_id: name.into(),
            method: "events.subscribe".into(),
            params: json!({"subscriptionId":name,"categories":["inventory"]}),
        };
        runtime
            .subscribe(&id, &mut after, &subscription("old"))
            .unwrap();
        for _ in 0..MAX_EVENTS + 1 {
            runtime.publish("inventory.changed", Value::Null);
        }
        runtime
            .subscribe(&id, &mut after, &subscription("live"))
            .unwrap();
        runtime.publish("inventory.changed", Value::Null);
        let gap = runtime.next_push(&id, &mut after).unwrap().unwrap();
        assert_eq!(gap["subscriptionId"], "old");
        assert_eq!(gap["kind"], "events.gap");
        assert_eq!(gap["data"]["code"], "CURSOR_EXPIRED");
        assert_eq!(gap["data"]["earliestCursor"], 2);
        assert_eq!(gap["data"]["latestCursor"], (MAX_EVENTS + 2) as u64);
        let event = runtime.next_push(&id, &mut after).unwrap().unwrap();
        assert_eq!(event["subscriptionId"], "live");
        assert_eq!(event["category"], "inventory");
        assert_eq!(event["eventSeq"], (MAX_EVENTS + 2) as u64);
        assert!(runtime.next_push(&id, &mut after).unwrap().is_none());
    }

    #[test]
    fn resumes_named_filters_from_the_consumers_independent_cursors() {
        let request = |method: &str, params| Request {
            request_id: method.into(),
            method: method.into(),
            params,
        };
        let mut runtime = runtime();
        let owner = watch::channel(false).0;
        let mut original = None;
        let mut identity = runtime
            .handshake(
                &request(
                    "session.open",
                    json!({"apiVersions":[{"major":1,"minor":2}]}),
                ),
                &mut original,
                &owner,
            )
            .unwrap();
        let (id, mut after) = original.unwrap();
        for (name, category) in [
            ("bag", "inventory"),
            ("scene", "scene"),
            ("removed", "inventory"),
        ] {
            runtime
                .subscribe(
                    &id,
                    &mut after,
                    &request(
                        "events.subscribe",
                        json!({
                            "subscriptionId":name,"categories":[category]
                        }),
                    ),
                )
                .unwrap();
        }
        for kind in ["inventory.changed", "scene.changed", "inventory.changed"] {
            runtime.publish(kind, Value::Null);
        }
        assert_eq!(
            runtime.next_push(&id, &mut after).unwrap().unwrap()["eventSeq"],
            1
        );
        identity["subscriptionCursors"] = json!({"bag":9});
        let mut resumed = None;
        assert_eq!(
            runtime
                .handshake(
                    &request("session.resume", identity.clone()),
                    &mut resumed,
                    &owner
                )
                .unwrap_err()
                .code,
            "INVALID_CURSOR"
        );
        assert!(resumed.is_none());
        identity["subscriptionCursors"] = json!({"bag":0,"scene":2});
        let reply = runtime
            .handshake(&request("session.resume", identity), &mut resumed, &owner)
            .unwrap();
        assert_eq!(reply["subscriptionCursors"], json!({"bag":0,"scene":2}));
        let (_, mut after) = resumed.unwrap();
        for seq in [1, 3] {
            let event = runtime.next_push(&id, &mut after).unwrap().unwrap();
            assert_eq!(event["subscriptionId"], "bag");
            assert_eq!(event["eventSeq"], seq);
        }
        assert!(runtime.next_push(&id, &mut after).unwrap().is_none());
    }

    #[tokio::test]
    async fn deferred_action_serves_waits_and_survives_its_owner() {
        use tokio::net::windows::named_pipe::NamedPipeClient;

        async fn connect(
            state: &Arc<Mutex<Runtime<Mock>>>,
            endpoint: &str,
        ) -> (
            BufReader<NamedPipeClient>,
            tokio::task::JoinHandle<io::Result<()>>,
        ) {
            let server = ServerOptions::new().create(endpoint).unwrap();
            let client = BufReader::new(ClientOptions::new().open(endpoint).unwrap());
            server.connect().await.unwrap();
            (client, tokio::spawn(connection(server, state.clone())))
        }

        async fn write(
            client: &mut BufReader<NamedPipeClient>,
            id: &str,
            method: &str,
            params: Value,
        ) {
            send(
                client.get_mut(),
                json!({"requestId":id,"method":method,"params":params}),
            )
            .await
            .unwrap();
        }

        async fn read(client: &mut BufReader<NamedPipeClient>) -> Value {
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_line(&mut line))
                .await
                .unwrap()
                .unwrap();
            serde_json::from_str(&line).unwrap()
        }

        let state = Arc::new(Mutex::new(runtime()));
        let endpoint = format!(r"\\.\pipe\game-driver-test-{}", Uuid::new_v4());
        let (mut client, serving) = connect(&state, &endpoint).await;
        write(
            &mut client,
            "open",
            "session.open",
            json!({"apiVersions":[{"major":1,"minor":2}]}),
        )
        .await;
        let mut identity = read(&mut client).await["result"].clone();
        let action_id = format!("{}:{}", unix_millis(), Uuid::new_v4());
        let action = json!({"actionId":action_id,"action":{"kind":"key","key":"defer"}});
        write(&mut client, "act", "act", action.clone()).await;
        for kind in ["inventory.changed", "scene.changed"] {
            write(&mut client, kind, "wait", json!({"cursor":0,"kind":kind})).await;
        }
        write(
            &mut client,
            "status",
            "action.status",
            json!({"actionId":action_id}),
        )
        .await;
        let status = read(&mut client).await;
        assert_eq!(status["requestId"], "status");
        assert_eq!(status["result"]["status"], "accepted");
        write(&mut client, "state", "state", json!({})).await;
        assert_eq!(read(&mut client).await["requestId"], "state");
        let other_id = format!("{}:{}", unix_millis(), Uuid::new_v4());
        write(
            &mut client,
            "other",
            "act",
            json!({"actionId":other_id,"action":{"kind":"key","key":"a"}}),
        )
        .await;
        assert_eq!(read(&mut client).await["error"]["code"], "ACTION_BUSY");
        let close_id = format!("{}:{}", unix_millis(), Uuid::new_v4());
        let close = json!({"actionId":close_id,"action":{"kind":"close"}});
        write(&mut client, "close", "act", close.clone()).await;
        let closed = read(&mut client).await;
        assert_eq!(closed["result"]["status"], "dispatched");
        assert_eq!(closed["result"]["actionId"], close_id);
        write(&mut client, "close_retry", "act", close).await;
        assert_eq!(read(&mut client).await["result"], closed["result"]);
        {
            let mut runtime = state.lock().await;
            runtime.poll_action();
            assert_eq!(runtime.driver.writes.len(), 2);
            runtime.publish("inventory.changed", json!({"slot":"one"}));
            runtime.publish("scene.changed", json!({"scene":"town"}));
        }
        let mut matched = vec![read(&mut client).await, read(&mut client).await];
        matched.sort_by(|left, right| left["requestId"].as_str().cmp(&right["requestId"].as_str()));
        for (reply, kind) in matched.iter().zip(["inventory.changed", "scene.changed"]) {
            assert_eq!(reply["requestId"], kind);
            assert_eq!(reply["result"]["event"]["kind"], kind);
        }
        drop(client);
        tokio::time::timeout(Duration::from_secs(2), serving)
            .await
            .unwrap()
            .unwrap()
            .unwrap();

        let (mut recovered, _) = connect(&state, &endpoint).await;
        identity["cursor"] = json!(5);
        write(&mut recovered, "resume", "session.resume", identity).await;
        assert_eq!(read(&mut recovered).await["ok"], true);
        write(&mut recovered, "retry", "act", action.clone()).await;
        write(
            &mut recovered,
            "status",
            "action.status",
            json!({"actionId":action_id}),
        )
        .await;
        assert_eq!(read(&mut recovered).await["result"]["status"], "accepted");
        {
            let mut runtime = state.lock().await;
            runtime.driver.finish_deferred = true;
            runtime.poll_action();
        }
        let completed = read(&mut recovered).await;
        assert_eq!(completed["requestId"], "retry");
        assert_eq!(completed["result"]["status"], "dispatched");
        write(&mut recovered, "again", "act", action).await;
        assert_eq!(read(&mut recovered).await["result"], completed["result"]);
        let runtime = state.lock().await;
        assert_eq!(runtime.driver.writes.len(), 2);
        assert_eq!(
            runtime
                .events
                .iter()
                .filter(|(_, event)| event.kind == "action.dispatched"
                    && event.data["actionId"] == action_id)
                .count(),
            1
        );
    }

    #[test]
    fn distinguishes_expired_cursors_and_actions() {
        let mut state = runtime();
        for _ in 0..1025 {
            state.publish("test", Value::Null);
        }
        assert_eq!(
            state.validate_cursor(0).err().unwrap().code,
            "CURSOR_EXPIRED"
        );
        assert_eq!(
            state
                .next(1, &Subscription::default(), ApiVersion::V1)
                .unwrap()
                .unwrap()
                .event_seq,
            2
        );
        state.events.front_mut().unwrap().0 -= RETENTION;
        assert_eq!(
            state.validate_cursor(1).err().unwrap().code,
            "CURSOR_EXPIRED"
        );
        state.sessions.insert(
            "session".into(),
            Session {
                resume_token: Uuid::new_v4().to_string(),
                api_version: ApiVersion::V1,
                subscription: None,
                named_subscriptions: BTreeMap::new(),
                owner: None,
                disconnected: None,
            },
        );
        let id = format!("{}:{}", unix_millis(), Uuid::new_v4());
        let params = json!({"actionId":id,"action":{"kind":"key","key":"a"}});
        assert_eq!(
            state
                .action(&params, &Value::Null, ApiVersion::V1)
                .ready()
                .unwrap()["detail"],
            1
        );
        assert_eq!(
            state
                .action(&params, &Value::Null, ApiVersion::V1)
                .ready()
                .unwrap()["detail"],
            1
        );
        assert_eq!(
            state
                .action(
                    &json!({"actionId":id,"action":{"kind":"key","key":"b"}}),
                    &Value::Null,
                    ApiVersion::V1
                )
                .ready()
                .unwrap_err()
                .code,
            "ACTION_CONFLICT"
        );
        let expired_id = format!(
            "{}:{}",
            unix_millis() - RETENTION.as_millis(),
            Uuid::new_v4()
        );
        let actions = &mut state.actions;
        let mut record = actions.remove(&id).unwrap();
        record.issued = unix_millis() - RETENTION.as_millis();
        actions.insert(expired_id.clone(), record);
        state.prune();
        assert!(state.actions.is_empty());
        assert_eq!(
            state
                .action(
                    &json!({"actionId":expired_id,"action":{"kind":"key","key":"a"}}),
                    &Value::Null,
                    ApiVersion::V1
                )
                .ready()
                .unwrap_err()
                .code,
            "ACTION_EXPIRED"
        );
        assert_eq!(state.driver.writes.len(), 1);
    }

    #[test]
    fn inventory_shortcut_capability_requires_agent_api_12() {
        let capability = "panel.read.inventoryShortcuts";
        let mut runtime = runtime();
        runtime.driver.api12_capability = Some(capability);
        for minor in [0, 1, 2] {
            let info = runtime.session_info(ApiVersion { major: 1, minor });
            assert_eq!(
                info.capabilities.iter().any(|name| name == capability),
                minor == 2
            );
        }
    }

    #[test]
    fn negotiates_api_and_resyncs_state_at_event_cursor() {
        let mut state = runtime();
        let (owner, _) = watch::channel(false);
        let mut binding = None;
        let mut open = Request {
            request_id: "open".into(),
            method: "session.open".into(),
            params: json!({"apiVersions":[{"major":2,"minor":0}]}),
        };
        assert_eq!(
            state
                .handshake(&open, &mut binding, &owner)
                .unwrap_err()
                .code,
            "INCOMPATIBLE_API"
        );
        open.params["apiVersions"] = json!([{"major":2,"minor":0},{"major":1,"minor":9}]);
        let identity = state.handshake(&open, &mut binding, &owner).unwrap();
        assert_eq!(identity["apiVersion"], json!({"major":1,"minor":2}));
        assert_eq!(identity["driverApiVersion"], json!({"major":1,"minor":7}));
        assert_eq!(
            identity["capabilities"],
            json!([
                "ui.read",
                "panel.read",
                "act.waitFor.accepted",
                "act.async",
                "act.supersedes",
                "panel.read.match",
                "panel.read.page",
                "panel.wait",
                "panel.wait.matchSlots",
                "panels.read",
                "ui.wait",
                "state.read",
                "state.wait",
                "events.recent",
                "wait.sequence",
                "ui.find.match",
                "ui.wait.match",
                "ui.find.paths",
                "ui.wait.paths",
                "ui.read.batch",
                "ui.read.paths",
                "ui.wait_change",
                "events.subscribe"
            ])
        );
        assert_eq!(
            identity["eventKinds"],
            json!([
                "action.accepted",
                "action.dispatched",
                "action.failed",
                "action.observed",
                "action.rejected",
                "action.started",
                "events.gap",
                "inventory.changed",
                "scene.changed",
                "state.changed",
                "ui.modal_closed",
                "ui.modal_opened"
            ])
        );
        let info = Request {
            request_id: "info".into(),
            method: "info".into(),
            params: json!({}),
        };
        assert_eq!(
            state.request("", &info).unwrap()["eventKinds"],
            identity["eventKinds"]
        );
        assert_eq!(identity["extensions"], json!([]));
        let (id, after) = binding.as_mut().unwrap();
        state
            .subscribe(
                id,
                after,
                &Request {
                    request_id: "subscribe".into(),
                    method: "events.subscribe".into(),
                    params: json!({"kinds":["test"]}),
                },
            )
            .unwrap();
        for _ in 0..1025 {
            state.publish("test", Value::Null);
        }
        let mut resume = Request {
            request_id: "resume".into(),
            method: "session.resume".into(),
            params: identity,
        };
        let mut resumed = None;
        assert_eq!(
            state
                .handshake(&resume, &mut resumed, &owner)
                .unwrap_err()
                .code,
            "CURSOR_EXPIRED"
        );
        resume.params["resync"] = json!(true);
        let recovered = state
            .handshake(&resume, &mut resumed, &watch::channel(false).0)
            .unwrap();
        assert_eq!(recovered["sessionId"], resume.params["sessionId"]);
        assert_eq!(recovered["cursor"], 1025);
        assert_eq!(recovered["snapshot"], snapshot());
        let id = resumed.unwrap().0;
        let get_state = Request {
            request_id: "state".into(),
            method: "state".into(),
            params: json!({}),
        };
        let snapshot = state.request(&id, &get_state).unwrap();
        assert_eq!(snapshot["cursor"], recovered["cursor"]);
        assert_eq!(snapshot["snapshot"], recovered["snapshot"]);
        state.publish("test", Value::Null);
        let get_events = Request {
            request_id: "events".into(),
            method: "events".into(),
            params: json!({"cursor":1025}),
        };
        let events = state.request(&id, &get_events).unwrap();
        assert_eq!(events["cursor"], 1026);
        assert_eq!(events["events"][0]["eventSeq"], 1026);

        state.sessions.get_mut(&id).unwrap().disconnected = Some(Instant::now() - RETENTION);
        resume.params["resync"] = json!(false);
        let mut expired = None;
        assert_eq!(
            state
                .handshake(&resume, &mut expired, &owner)
                .unwrap_err()
                .code,
            "SESSION_EXPIRED"
        );
        assert!(expired.is_none());
        assert!(!state.sessions.contains_key(&id));
    }

    #[tokio::test]
    async fn expired_event_requests_report_replay_bounds_only_in_api12() {
        let state = Arc::new(Mutex::new(runtime()));
        for _ in 0..MAX_EVENTS + 1 {
            state.lock().await.publish("inventory.changed", Value::Null);
        }
        for minor in [1, 2] {
            let endpoint = format!(r"\\.\pipe\game-driver-test-{}", Uuid::new_v4());
            let server = ServerOptions::new().create(&endpoint).unwrap();
            let mut client = BufReader::new(ClientOptions::new().open(&endpoint).unwrap());
            server.connect().await.unwrap();
            let serving = tokio::spawn(connection(server, state.clone()));
            let mut identity = Value::Null;
            for method in ["session.open", "events", "events.subscribe", "wait"] {
                send(client.get_mut(), json!({"requestId":method,"method":method,
                    "params":{"apiVersions":[{"major":1,"minor":minor}],"cursor":0,"kinds":["inventory.changed"]}}))
                    .await
                    .unwrap();
                let mut line = String::new();
                tokio::time::timeout(Duration::from_secs(2), client.read_line(&mut line))
                    .await
                    .unwrap()
                    .unwrap();
                let result: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(result["requestId"], method);
                if method == "session.open" {
                    assert_eq!(result["ok"], true);
                    identity = result["result"].clone();
                } else {
                    assert_eq!(result["error"]["code"], "CURSOR_EXPIRED");
                    if minor == 2 {
                        assert_eq!(result["error"]["gap"], event_gap_data(0, 1, 1025));
                    } else {
                        assert!(result["error"].get("gap").is_none());
                    }
                }
            }
            send(
                client.get_mut(),
                json!({"requestId":"subscribe","method":"events.subscribe",
                "params":{"kinds":["inventory.changed"]}}),
            )
            .await
            .unwrap();
            let mut line = String::new();
            client.read_line(&mut line).await.unwrap();
            assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["ok"], true);
            drop(client);
            serving.await.unwrap().unwrap();

            let server = ServerOptions::new().create(&endpoint).unwrap();
            let mut client = BufReader::new(ClientOptions::new().open(&endpoint).unwrap());
            server.connect().await.unwrap();
            let serving = tokio::spawn(connection(server, state.clone()));
            identity["cursor"] = json!(0);
            send(
                client.get_mut(),
                json!({"requestId":"resume","method":"session.resume",
                "params":identity}),
            )
            .await
            .unwrap();
            line.clear();
            client.read_line(&mut line).await.unwrap();
            let error = serde_json::from_str::<Value>(&line).unwrap()["error"].clone();
            assert_eq!(error["code"], "CURSOR_EXPIRED");
            if minor == 2 {
                assert_eq!(error["gap"], event_gap_data(0, 1, 1025));
            } else {
                assert!(error.get("gap").is_none());
            }
            drop(client);
            serving.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn named_pipe_replays_after_disconnect_and_wait_does_not_block_ping() {
        let state = Arc::new(Mutex::new(runtime()));
        let endpoint = format!(r"\\.\pipe\game-driver-test-{}", Uuid::new_v4());
        let server = ServerOptions::new().create(&endpoint).unwrap();
        let mut client = BufReader::new(ClientOptions::new().open(&endpoint).unwrap());
        server.connect().await.unwrap();
        let serving = tokio::spawn(connection(server, state.clone()));
        send(
            client.get_mut(),
            json!({"requestId":"open","method":"session.open"}),
        )
        .await
        .unwrap();
        async fn read(
            client: &mut BufReader<tokio::net::windows::named_pipe::NamedPipeClient>,
        ) -> Value {
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_line(&mut line))
                .await
                .unwrap()
                .unwrap();
            serde_json::from_str(&line).unwrap()
        }
        let identity = read(&mut client).await["result"].clone();
        send(
            client.get_mut(),
            json!({"requestId":"wait","method":"wait","params":{"cursor":0,"timeoutMs":10000,"kind":"action.dispatched","data":{"detail":1}}}),
        )
        .await
        .unwrap();
        send(
            client.get_mut(),
            json!({"requestId":"ping","method":"ping"}),
        )
        .await
        .unwrap();
        assert_eq!(read(&mut client).await["requestId"], "ping");
        let id = format!("{}:{}", unix_millis(), Uuid::new_v4());
        let action = json!({"requestId":"act","method":"action","params":{"actionId":id,"action":{"kind":"key","key":"a"}}});
        send(client.get_mut(), action.clone()).await.unwrap();
        let result = read(&mut client).await;
        assert_eq!(result["result"]["detail"], 1);
        assert_eq!(read(&mut client).await["eventSeq"], 1);
        assert_eq!(read(&mut client).await["eventSeq"], 2);
        assert_eq!(read(&mut client).await["result"]["event"]["eventSeq"], 2);
        drop(client);
        let _ = serving.await.unwrap();

        let server = ServerOptions::new().create(&endpoint).unwrap();
        let mut client = BufReader::new(ClientOptions::new().open(&endpoint).unwrap());
        server.connect().await.unwrap();
        let serving = tokio::spawn(connection(server, state.clone()));
        send(
            client.get_mut(),
            json!({"requestId":"resume","method":"session.resume","params":identity}),
        )
        .await
        .unwrap();
        assert_eq!(read(&mut client).await["ok"], true);
        assert_eq!(read(&mut client).await["eventSeq"], 1);
        assert_eq!(read(&mut client).await["eventSeq"], 2);
        send(client.get_mut(), action).await.unwrap();
        assert_eq!(read(&mut client).await, result);
        assert_eq!(state.lock().await.driver.writes.len(), 1);
        drop(client);
        let _ = serving.await.unwrap();
    }

    #[tokio::test]
    async fn resume_revokes_old_waits_and_recovers_unread_action_receipt() {
        use tokio::net::windows::named_pipe::NamedPipeClient;
        async fn connect(
            state: &Arc<Mutex<Runtime<Mock>>>,
            endpoint: &str,
        ) -> (
            BufReader<NamedPipeClient>,
            tokio::task::JoinHandle<io::Result<()>>,
        ) {
            let server = ServerOptions::new().create(endpoint).unwrap();
            let client = BufReader::new(ClientOptions::new().open(endpoint).unwrap());
            server.connect().await.unwrap();
            (client, tokio::spawn(connection(server, state.clone())))
        }
        async fn read(client: &mut BufReader<NamedPipeClient>) -> Value {
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_line(&mut line))
                .await
                .unwrap()
                .unwrap();
            serde_json::from_str(&line).unwrap()
        }
        let state = Arc::new(Mutex::new(runtime()));
        let endpoint = format!(r"\\.\pipe\game-driver-test-{}", Uuid::new_v4());
        let (mut original, serving) = connect(&state, &endpoint).await;
        send(
            original.get_mut(),
            json!({"requestId":"open","method":"session.open"}),
        )
        .await
        .unwrap();
        let identity = read(&mut original).await["result"].clone();
        send(
            original.get_mut(),
            json!({"requestId":"wait","method":"wait","params":{"cursor":0,"kind":"missing"}}),
        )
        .await
        .unwrap();
        let mut events = state.lock().await.changed.subscribe();
        tokio::time::timeout(Duration::from_secs(2), async {
            while state.lock().await.changed.receiver_count() < 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let (mut resumed, replacement) = connect(&state, &endpoint).await;
        let mut invalid = identity.clone();
        invalid["resumeToken"] = json!("wrong");
        send(
            resumed.get_mut(),
            json!({"requestId":"bad","method":"session.resume","params":invalid}),
        )
        .await
        .unwrap();
        assert_eq!(
            read(&mut resumed).await["error"]["code"],
            "INVALID_RESUME_TOKEN"
        );
        send(
            resumed.get_mut(),
            json!({"requestId":"resume","method":"session.resume","params":identity}),
        )
        .await
        .unwrap();
        assert_eq!(read(&mut resumed).await["ok"], true);
        tokio::time::timeout(Duration::from_secs(2), serving)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(state.lock().await.changed.receiver_count(), 2);
        let id = format!("{}:{}", unix_millis(), Uuid::new_v4());
        let action = json!({"requestId":"act","method":"action","params":{"actionId":id,"action":{"kind":"key","key":"a"}}});
        send(resumed.get_mut(), action.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), events.changed())
            .await
            .unwrap()
            .unwrap();
        drop(resumed);
        let _ = replacement.await.unwrap();
        let (mut recovered, _) = connect(&state, &endpoint).await;
        send(
            recovered.get_mut(),
            json!({"requestId":"reconnect","method":"session.resume","params":identity}),
        )
        .await
        .unwrap();
        assert_eq!(read(&mut recovered).await["ok"], true);
        assert_eq!(read(&mut recovered).await["eventSeq"], 1);
        assert_eq!(read(&mut recovered).await["eventSeq"], 2);
        send(
            recovered.get_mut(),
            json!({"requestId":"status","method":"action.status","params":{"actionId":id}}),
        )
        .await
        .unwrap();
        assert_eq!(read(&mut recovered).await["result"]["detail"], 1);
        send(recovered.get_mut(), action.clone()).await.unwrap();
        let original = read(&mut recovered).await["result"].clone();
        assert_eq!(original["detail"], 1);

        let (mut fresh, _) = connect(&state, &endpoint).await;
        send(
            fresh.get_mut(),
            json!({"requestId":"fresh","method":"session.open"}),
        )
        .await
        .unwrap();
        let fresh_identity = read(&mut fresh).await["result"].clone();
        assert_eq!(fresh_identity["instanceId"], identity["instanceId"]);
        assert_ne!(fresh_identity["sessionId"], identity["sessionId"]);
        send(
            fresh.get_mut(),
            json!({"requestId":"fresh-status","method":"action.status","params":{"actionId":id}}),
        )
        .await
        .unwrap();
        assert_eq!(read(&mut fresh).await["result"], original);
        send(fresh.get_mut(), action.clone()).await.unwrap();
        assert_eq!(read(&mut fresh).await["result"], original);
        let mut conflict = action;
        conflict["params"]["action"]["key"] = json!("b");
        send(fresh.get_mut(), conflict).await.unwrap();
        assert_eq!(read(&mut fresh).await["error"]["code"], "ACTION_CONFLICT");
        let state = state.lock().await;
        assert_eq!(state.driver.writes.len(), 1);
        assert_eq!(state.driver.completed, [id]);
    }

    #[tokio::test]
    async fn named_pipe_subscriptions_are_isolated_and_resume_replays_matches() {
        use tokio::net::windows::named_pipe::NamedPipeClient;
        async fn connect(
            state: &Arc<Mutex<Runtime<Mock>>>,
            endpoint: &str,
        ) -> (
            BufReader<NamedPipeClient>,
            tokio::task::JoinHandle<io::Result<()>>,
        ) {
            let server = ServerOptions::new().create(endpoint).unwrap();
            let client = BufReader::new(ClientOptions::new().open(endpoint).unwrap());
            server.connect().await.unwrap();
            (client, tokio::spawn(connection(server, state.clone())))
        }
        async fn read(client: &mut BufReader<NamedPipeClient>) -> Value {
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_line(&mut line))
                .await
                .unwrap()
                .unwrap();
            serde_json::from_str(&line).unwrap()
        }
        async fn ask(
            client: &mut BufReader<NamedPipeClient>,
            method: &str,
            params: Value,
        ) -> Value {
            send(
                client.get_mut(),
                json!({"requestId":method,"method":method,"params":params}),
            )
            .await
            .unwrap();
            let response = read(client).await;
            assert_eq!(response["requestId"], method);
            assert_eq!(response["ok"], true);
            response["result"].clone()
        }
        let state = Arc::new(Mutex::new(runtime()));
        let endpoint = format!(r"\\.\pipe\game-driver-test-{}", Uuid::new_v4());
        let (mut left, left_server) = connect(&state, &endpoint).await;
        let (mut right, _) = connect(&state, &endpoint).await;
        let versions = json!({"apiVersions":[{"major":1,"minor":1}]});
        let mut identity = ask(&mut left, "session.open", versions.clone()).await;
        ask(&mut right, "session.open", versions).await;
        ask(
            &mut left,
            "events.subscribe",
            json!({"kinds":["left"],"data":{"ok":true}}),
        )
        .await;
        ask(&mut right, "events.subscribe", json!({"kinds":["right"]})).await;
        {
            let mut runtime = state.lock().await;
            runtime.publish("left", json!({"ok":false}));
            runtime.publish("right", Value::Null);
            runtime.publish("left", json!({"ok":true}));
        }
        assert_eq!(read(&mut right).await["eventSeq"], 2);
        assert_eq!(read(&mut left).await["eventSeq"], 3);
        // A reply next on each wire confirms no unrelated event was queued.
        ask(&mut left, "ping", json!({})).await;
        ask(&mut right, "ping", json!({})).await;
        identity["cursor"] = json!(3);
        drop(left);
        let _ = left_server.await.unwrap();
        {
            let mut runtime = state.lock().await;
            runtime.publish("right", Value::Null);
            runtime.publish("left", json!({"ok":true,"extra":1}));
        }
        let (mut resumed, _) = connect(&state, &endpoint).await;
        let current = ask(&mut resumed, "session.resume", identity).await;
        assert_eq!(
            current["subscription"],
            json!({"kinds":["left"],"data":{"ok":true}})
        );
        assert_eq!(read(&mut resumed).await["eventSeq"], 5);
        assert_eq!(read(&mut right).await["eventSeq"], 4);
        let empty = ask(&mut resumed, "events.unsubscribe", json!({})).await;
        assert_eq!(empty, json!({"kinds":[],"cursor":5}));
        state.lock().await.publish("left", json!({"ok":true}));
        ask(&mut resumed, "ping", json!({})).await;
        ask(&mut right, "ping", json!({})).await;
        ask(
            &mut resumed,
            "events.subscribe",
            json!({"kinds":["left"],"cursor":5}),
        )
        .await;
        assert_eq!(read(&mut resumed).await["eventSeq"], 6);

        let (mut named, named_server) = connect(&state, &endpoint).await;
        let mut identity = ask(
            &mut named,
            "session.open",
            json!({"apiVersions":[{"major":1,"minor":2}]}),
        )
        .await;
        for name in ["bag", "scene"] {
            ask(
                &mut named,
                "events.subscribe",
                json!({"subscriptionId":name,"kinds":[name]}),
            )
            .await;
        }
        {
            let mut runtime = state.lock().await;
            runtime.publish("bag", Value::Null);
            runtime.publish("scene", Value::Null);
        }
        let first_bag = read(&mut named).await;
        let first_scene = read(&mut named).await;
        assert_eq!(first_bag["subscriptionId"], "bag");
        assert_eq!(first_scene["subscriptionId"], "scene");
        drop(named);
        named_server.await.unwrap().unwrap();
        {
            let mut runtime = state.lock().await;
            runtime.publish("scene", Value::Null);
            runtime.publish("bag", Value::Null);
        }
        identity["subscriptionCursors"] =
            json!({"bag":identity["cursor"],"scene":first_scene["eventSeq"]});
        let (mut named, _) = connect(&state, &endpoint).await;
        let current = ask(&mut named, "session.resume", identity.clone()).await;
        assert_eq!(
            current["subscriptionCursors"],
            identity["subscriptionCursors"]
        );
        assert_eq!(read(&mut named).await, first_bag);
        assert_eq!(read(&mut named).await["subscriptionId"], "scene");
        assert_eq!(read(&mut named).await["subscriptionId"], "bag");
        ask(&mut named, "ping", json!({})).await;
    }
}
