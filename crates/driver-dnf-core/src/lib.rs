//! Instance-local DNF business contracts. This crate does not link game builds.
mod registry;
mod validation;

pub use driver_api::DriverV1;
use driver_api::*;
pub use registry::{DeferredAction, Gap, Kind, Registry};
use registry::{Handler, Route, DESCRIBE, QUERY};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use validation::{check_api, parameters, request, sample_shape, API};

pub fn sample(value: Value, scope: Value, complete: bool) -> Value {
    json!({"value": value, "scope": scope, "complete": complete})
}

fn checked_outcome(spec: &Value, outcome: ActionOutcome) -> DriverResult<ActionOutcome> {
    if driver_contract::valid_action_outcome(spec, &json!(outcome.status), &outcome.detail) {
        Ok(outcome)
    } else {
        // Validation happens after the handler ran. Rejection would falsely
        // imply that it is safe to submit the operation again.
        Err(DriverError::new(
            "OUTCOME_UNKNOWN",
            "The action returned malformed evidence",
        ))
    }
}

/// Minimal state source for a build without an optional UI or business module.
pub struct BasicDriver<T> {
    pub client: T,
    pub info: DriverInfo,
    pub state: fn(&mut T) -> DriverResult<Value>,
}

impl<T: Send + 'static> DriverV1 for BasicDriver<T> {
    fn info(&self) -> DriverInfo {
        self.info.clone()
    }
    fn state(&mut self) -> DriverResult<Value> {
        (self.state)(&mut self.client)
    }
    fn tree(&mut self, _: Option<&str>) -> DriverResult<Vec<UiNode>> {
        Err(DriverError::new("unsupported", "UI tree not installed"))
    }
    fn validate_action(&self, _: &Value, _: ApiVersion) -> DriverResult<()> {
        Err(DriverError::new(
            "unsupported",
            "Actions require a registered contract",
        ))
    }
    fn act(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        Err(DriverError::new(
            "unsupported",
            "Actions require a registered contract",
        ))
    }
}

// Keep polling independent of the number of installed queries and actions.
struct Source<D> {
    kind: &'static str,
    category: &'static str,
    scenes: &'static [&'static str],
    poll: registry::EventSource<D>,
    spec_index: usize,
    observing: bool,
    schedule: Option<HashMap<Value, Instant>>,
}

impl<D> Source<D> {
    /// Keep a timestamp only for targets with an explicit cadence. A consumer
    /// that requests the native cadence must never inherit another's delay.
    fn due(&mut self, targets: &mut Vec<&Value>, demand: &dyn EventDemand, now: Instant) {
        let Some(previous) = &mut self.schedule else {
            return;
        };
        if previous.len() > 1 && targets.len() > 1 {
            let active: std::collections::HashSet<_> = targets.iter().copied().collect();
            previous.retain(|target, _| active.contains(target));
        } else {
            previous.retain(|target, _| targets.contains(&target));
        }
        targets.retain(|&target| {
            let Some(ms) = demand.source_interval_ms(self.kind, target) else {
                previous.remove(target);
                return true;
            };
            if let Some(last) = previous.get_mut(target) {
                if now.saturating_duration_since(*last) < Duration::from_millis(ms) {
                    return false;
                }
                *last = now;
            } else {
                previous.insert(target.clone(), now);
            }
            true
        });
    }
}

struct PendingAction {
    index: usize,
    action: Value,
    stop_requested: bool,
}

/// Business handlers and runtime services share the same instance.
pub struct ModuleDriver<D> {
    driver: D,
    registry: Registry<D>,
    actions: Vec<ActionCapability>,
    pending: Option<PendingAction>,
    events: Vec<&'static str>,
    scoped_events: HashMap<&'static str, usize>,
    sources: Vec<Source<D>>,
    enabled: bool,
    has_queries: bool,
}

fn descriptor(name: &str) -> Extension {
    let params = if name == DESCRIBE {
        json!({"type":"object","additionalProperties":false,"properties":{
            "module":{"type":"string"},"type":{"type":"string"},"id":{"type":"string"},"contractVersion":{"type":"string"}
        }})
    } else {
        json!({"type":"object","required":["id","contractVersion","args"],"additionalProperties":false,
            "properties":{"id":{"type":"string"},"contractVersion":{"type":"string"},"args":{"type":"object"}}})
    };
    let result = if name == DESCRIBE {
        json!({"type":"object","required":["schemaVersion","contracts"]})
    } else {
        json!({"type":"object","required":["value","scope","complete"]})
    };
    Extension {
        name: name.into(),
        version: ApiVersion::V1,
        params,
        result,
    }
}

impl<D: DriverV1> ModuleDriver<D> {
    pub fn new(driver: D, mut registry: Registry<D>) -> Self {
        let mut actions = Vec::new();
        let mut events = driver.instance_event_kinds().to_vec();
        let mut scoped_events = HashMap::new();
        let mut sources = Vec::new();
        let enabled = !driver
            .info()
            .extensions
            .iter()
            .any(|ext| matches!(ext.name.as_str(), DESCRIBE | QUERY));
        let mut has_queries = false;
        if enabled {
            registry.assemble(&driver);
            for (index, item) in registry.entries.iter().enumerate() {
                if let Some(Route::Source(kind, ..) | Route::Event(kind)) = item.route {
                    if item.spec["delivery"] != "sample"
                        && (item.spec.get("scopes").is_some()
                            || item.spec["options"].get("scopePolicy").is_some()
                            || item.spec["options"].get("limits").is_some())
                    {
                        scoped_events.insert(kind, index);
                    }
                }
                match item.route {
                    Some(Route::Action(cap, _)) if !actions.contains(&cap) => actions.push(cap),
                    Some(Route::Source(kind, category, poll)) => {
                        events.push(kind);
                        sources.push(Source {
                            kind,
                            category,
                            scenes: item.scenes,
                            poll,
                            spec_index: index,
                            observing: false,
                            schedule: (item.spec["options"]["sourceIntervalMs"] == true)
                                .then(HashMap::new),
                        });
                    }
                    Some(Route::Query(_)) => has_queries = true,
                    _ => {}
                }
            }
        } else {
            registry
                .diagnostics
                .push("reserved_extension_collision".into());
        }
        Self {
            driver,
            registry,
            actions,
            pending: None,
            events,
            scoped_events,
            sources,
            enabled,
            has_queries,
        }
    }

    pub fn diagnostics(&self) -> &[String] {
        &self.registry.diagnostics
    }

    fn query(&mut self, mut envelope: Value) -> DriverResult<Value> {
        let (id, version, args) = request(&envelope, "id")?;
        let Some(item) = self
            .registry
            .entries
            .iter()
            .find(|c| c.matches(Kind::Query, id, version))
        else {
            return Err(self.registry.unbound(Kind::Query, id, version));
        };
        let Some(Route::Query(read)) = item.route else {
            return Err(self.registry.unbound(Kind::Query, id, version));
        };
        parameters(&item.spec, args)?;
        let result = read(&mut self.driver, envelope["args"].take())?;
        sample_shape(&item.spec, &result)?;
        Ok(result)
    }

    fn action_option(&self, name: &str) -> bool {
        matches!(
            name,
            "act.waitFor.accepted" | "act.async" | "act.supersedes"
        ) || name.strip_prefix("act.").is_some_and(|kind| {
            self.actions.iter().any(|cap| {
                kind.strip_prefix(cap.kind)
                    .is_some_and(|rest| rest.starts_with('.'))
            })
        })
    }

    fn module_action(&self, action: &Value) -> bool {
        self.enabled
            && action["kind"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("dnf."))
    }

    fn writer(&self, action: &Value) -> DriverResult<usize> {
        if !self.module_action(action) {
            return Err(DriverError::new("unsupported", "No registered action"));
        }
        let (kind, version, args) = request(action, "kind")?;
        let mut logical_id = None;
        for (index, item) in self.registry.entries.iter().enumerate() {
            if item.action_kind != Some(kind) {
                continue;
            }
            let id = item.spec["id"].as_str();
            if item.spec["contractVersion"] != version {
                logical_id = logical_id.or(id);
                continue;
            }
            if !matches!(item.route, Some(Route::Action(..))) {
                logical_id = id;
                continue;
            }
            parameters(&item.spec, args)?;
            if item.check_args.is_some_and(|check| !check(args)) {
                return Err(validation::invalid(
                    "Invalid combination of action arguments",
                ));
            }
            return Ok(index);
        }
        Err(self.registry.unbound(
            Kind::Action,
            logical_id.unwrap_or_else(|| kind.strip_prefix("dnf.").unwrap_or(kind)),
            version,
        ))
    }
}

// Keep optimized reads, event sources and lifecycle hooks on the state owner.
macro_rules! delegate {
    () => {};
    (fn $name:ident(&self $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)?; $($rest:tt)*) => {
        fn $name(&self $(, $arg: $ty)*) $(-> $ret)? {
            self.driver.$name($($arg),*)
        }
        delegate!($($rest)*);
    };
    (fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)?; $($rest:tt)*) => {
        fn $name(&mut self $(, $arg: $ty)*) $(-> $ret)? {
            self.driver.$name($($arg),*)
        }
        delegate!($($rest)*);
    };
}

impl<D: DriverV1> DriverV1 for ModuleDriver<D> {
    fn info(&self) -> DriverInfo {
        let mut info = self.driver.info();
        info.extensions.clear();
        // Only runtime flags and options of an installed action may accompany
        // the registry's action list. They never introduce a callable route.
        info.capabilities
            .retain(|name| !name.starts_with("act.") || self.action_option(name));
        if self.enabled {
            info.extensions.push(descriptor(DESCRIBE));
            if self.has_queries {
                info.extensions.push(descriptor(QUERY));
            }
            for cap in &self.actions {
                info.capabilities.push(format!("act.{}", cap.kind));
            }
        }
        info
    }

    fn instance_action_capabilities(&self) -> &[ActionCapability] {
        &self.actions
    }

    fn capability_supported(&self, name: &str, api: ApiVersion) -> bool {
        if self.sources.iter().any(|source| source.kind == name) {
            return api == API;
        }
        if matches!(name, DESCRIBE | QUERY) {
            return self.enabled && api == API && (name == DESCRIBE || self.has_queries);
        }
        if let Some(kind) = name.strip_prefix("act.") {
            if self.actions.iter().any(|cap| cap.kind == kind) {
                return api == API;
            }
            return api == API
                && self.action_option(name)
                && self.driver.capability_supported(name, api);
        }
        self.driver.capability_supported(name, api)
    }

    fn extension_is_write(&self, name: &str, _: &Value, api: ApiVersion) -> DriverResult<bool> {
        if !self.enabled || !matches!(name, DESCRIBE | QUERY) {
            return Err(DriverError::new("unsupported", "No registered extension"));
        }
        check_api(api)?;
        Ok(false)
    }

    fn extension_for_api(
        &mut self,
        name: &str,
        args: Value,
        api: ApiVersion,
    ) -> DriverResult<Value> {
        self.extension_is_write(name, &args, api)?;
        if name == DESCRIBE {
            return self.registry.describe(&args);
        }
        self.query(args)
    }

    fn extension(&mut self, name: &str, args: Value) -> DriverResult<Value> {
        self.extension_for_api(name, args, API)
    }

    fn validate_action(&self, action: &Value, api: ApiVersion) -> DriverResult<()> {
        check_api(api)?;
        self.writer(action).map(|_| ())
    }

    fn act(&mut self, mut action: Value) -> DriverResult<ActionOutcome> {
        let index = self.writer(&action)?;
        if self.pending.is_some() {
            return Err(DriverError::new(
                "ACTION_BUSY",
                "A module action is running",
            ));
        }
        self.driver.action_ready()?;
        match self.registry.entries[index].route {
            Some(Route::Action(_, Handler::Immediate(write))) => {
                let outcome = write(&mut self.driver, action["args"].take())?;
                checked_outcome(&self.registry.entries[index].spec, outcome)
            }
            _ => Err(DriverError::new(
                "INCOMPATIBLE_API",
                "This action requires deferred execution",
            )),
        }
    }

    fn defer_action(&mut self, action: &Value) -> Option<DriverResult<()>> {
        if !self.module_action(action) {
            return None;
        }
        let index = match self.writer(action) {
            Ok(index) => index,
            Err(error) => return Some(Err(error)),
        };
        let Some(Route::Action(_, Handler::Deferred(handler))) =
            &self.registry.entries[index].route
        else {
            return None;
        };
        if self.pending.is_some() {
            return Some(Err(DriverError::new(
                "ACTION_BUSY",
                "A module action is running",
            )));
        }
        if let Err(error) = self.driver.action_ready() {
            return Some(Err(error));
        }
        let result = (handler.begin)(&mut self.driver, &action["args"]);
        if result.is_ok() {
            self.pending = Some(PendingAction {
                index,
                action: action.clone(),
                stop_requested: false,
            });
        }
        Some(result)
    }

    fn request_action_stop(&mut self, action: &Value) -> bool {
        let Some(pending) = &mut self.pending else {
            return false;
        };
        if pending.stop_requested || &pending.action != action {
            return false;
        }
        let Some(Route::Action(_, Handler::Deferred(handler))) =
            &self.registry.entries[pending.index].route
        else {
            return false;
        };
        pending.stop_requested = handler.stop.is_some_and(|stop| stop(&mut self.driver));
        pending.stop_requested
    }

    fn action_holds_input(&self, action: &Value) -> bool {
        self.writer(action)
            .is_ok_and(|index| match &self.registry.entries[index].route {
                Some(Route::Action(_, Handler::Deferred(handler))) => handler.holds_input,
                Some(Route::Action(_, Handler::Immediate(_))) => {
                    self.driver.action_holds_input(action)
                }
                _ => false,
            })
    }

    fn poll_action(&mut self) -> Option<DriverResult<ActionOutcome>> {
        let index = self.pending.as_ref()?.index;
        let Some(Route::Action(_, Handler::Deferred(handler))) =
            &self.registry.entries[index].route
        else {
            unreachable!()
        };
        let result = (handler.poll)(&mut self.driver)?;
        let spec = &self.registry.entries[index].spec;
        self.pending = None;
        Some(result.and_then(|outcome| checked_outcome(spec, outcome)))
    }

    fn close_action(&self) -> Option<(&'static str, &'static str)> {
        if !self.enabled {
            return None;
        }
        let (kind, version) = self.driver.close_action()?;
        self.registry
            .entries
            .iter()
            .any(|item| {
                item.action_kind == Some(kind)
                    && item.spec["contractVersion"] == version
                    && matches!(item.route, Some(Route::Action(_, Handler::Immediate(_))))
            })
            .then_some((kind, version))
    }

    fn action_log_target(&self, action: &Value) -> Option<(&'static str, Value)> {
        if !self.module_action(action) {
            return None;
        }
        let mut fallback = None;
        for entry in &self.registry.entries {
            let Some(Route::Action(cap, _)) = &entry.route else {
                continue;
            };
            if action["kind"] != cap.kind {
                continue;
            }
            fallback = Some((cap.kind, Value::Null));
            if action["contractVersion"] == entry.spec["contractVersion"] {
                return self
                    .driver
                    .action_log_target(action)
                    .filter(|(kind, _)| *kind == cap.kind)
                    .or(fallback);
            }
        }
        fallback
    }

    fn event_category<'a>(&self, kind: &'a str) -> Option<&'a str> {
        self.sources
            .iter()
            .find(|source| source.kind == kind)
            .map(|source| source.category)
            .or_else(|| self.driver.event_category(kind))
    }

    fn instance_event_kinds(&self) -> &[&'static str] {
        &self.events
    }

    fn event_is_sample(&self, kind: &str) -> bool {
        self.sources.iter().find(|s| s.kind == kind).map_or_else(
            || self.driver.event_is_sample(kind),
            |s| self.registry.entries[s.spec_index].spec["delivery"] == "sample",
        )
    }

    fn source_interval_supported(&self, kind: &str) -> bool {
        self.sources.iter().find(|s| s.kind == kind).map_or_else(
            || self.driver.source_interval_supported(kind),
            |s| s.schedule.is_some(),
        )
    }

    fn event_filter_allowed(&self, kind: &str, explicit_target: Option<&Value>) -> bool {
        if let Some(source) = self.sources.iter().find(|source| source.kind == kind) {
            let spec = &self.registry.entries[source.spec_index].spec;
            if spec["delivery"] == "sample" {
                return explicit_target.is_some_and(|data| parameters(spec, data).is_ok());
            }
        }
        if let Some(&index) = self.scoped_events.get(kind) {
            let spec = &self.registry.entries[index].spec;
            if let Some(data) = explicit_target {
                if driver_contract::event_filter(spec, data).is_err() {
                    return false;
                }
            }
        }
        self.driver.event_filter_allowed(kind, explicit_target)
    }

    fn event_data_allowed(&self, kind: &str, data: &Value) -> bool {
        self.driver.event_data_allowed(kind, data)
            && self.scoped_events.get(kind).is_none_or(|&index| {
                let spec = &self.registry.entries[index].spec;
                driver_contract::event_filter(spec, data).is_ok()
            })
    }

    fn event_scenes(&self, kind: &str) -> &'static [&'static str] {
        self.sources
            .iter()
            .find(|source| source.kind == kind)
            .map(|source| source.scenes)
            .unwrap_or_else(|| self.driver.event_scenes(kind))
    }

    fn poll(&mut self) -> Vec<DriverEvent> {
        struct Idle;
        impl EventDemand for Idle {
            fn targets(&self, _: &str) -> Vec<&Value> {
                Vec::new()
            }
        }
        self.poll_with_demand(&Idle)
    }

    fn poll_with_demand(&mut self, demand: &dyn EventDemand) -> Vec<DriverEvent> {
        let mut events = self.driver.poll_with_demand(demand);
        for source in &mut self.sources {
            let mut targets = Vec::new();
            let spec = &self.registry.entries[source.spec_index].spec;
            let sample = spec["delivery"] == "sample";
            if sample {
                targets = demand.targets(source.kind);
                targets.retain(|args| parameters(spec, args).is_ok());
                if targets.is_empty() {
                    if source.observing {
                        source.observing = false;
                        if let Some(previous) = &mut source.schedule {
                            previous.clear();
                        }
                        (source.poll)(&mut self.driver, &[]);
                    }
                    continue;
                }
                source.observing = true;
                if source.schedule.is_some() {
                    source.due(&mut targets, demand, Instant::now());
                    if targets.is_empty() {
                        // All targets are still retained, none is due this tick.
                        continue;
                    }
                }
            }
            events.extend(
                (source.poll)(&mut self.driver, &targets)
                    .into_iter()
                    .filter(|data| {
                        // Validate each change independently. Samples must also
                        // match an explicit target due on this poll.
                        driver_contract::valid_result(spec, data)
                            && driver_contract::event_filter(spec, data).is_ok()
                            && (!sample
                                || targets.iter().any(|target| matches_target(target, data)))
                    })
                    .map(|data| DriverEvent {
                        kind: source.kind.to_owned(),
                        data,
                    }),
            );
        }
        events
    }

    delegate! {
        fn identity(&self) -> Option<DriverIdentity>;
        fn ui_read_capabilities(&self) -> &'static [UiReadCapability];
        fn event_kinds(&self) -> &'static [&'static str];
        fn state(&mut self) -> DriverResult<Value>;
        fn supports_state_sample_times(&self) -> bool;
        fn state_with_sample_times(&mut self, after:Option<Instant>) -> DriverResult<(Value, StateSampleTimes)>;
        fn tree(&mut self, parent:Option<&str>) -> DriverResult<Vec<UiNode>>;
        fn tree_with_control_roles(&mut self, parent:Option<&str>) -> DriverResult<Vec<UiNode>>;
        fn tree_page(&mut self, parent:&str, offset:u32, limit:u32) -> DriverResult<Vec<UiNode>>;
        fn ui_read_children_page(&mut self,parent:&str,offset:u32,limit:u32) -> Option<DriverResult<Vec<UiContent>>>;
        fn ui_read(&mut self,node:&str) -> DriverResult<UiContent>;
        fn ui_read_entries(&mut self,node:&str,offset:u32,limit:u32) -> DriverResult<UiContent>;
        fn panels(&self) -> Vec<PanelCapability>;
        fn panel_field_scenes(&self,panel:&str,field:&str) -> Option<&'static [&'static str]>;
        fn panel_read(&mut self,panel:&str) -> DriverResult<PanelSnapshot>;
        fn panel_read_slots(&mut self,panel:&str,slots:&[String]) -> DriverResult<PanelSnapshot>;
        fn panel_sample(&mut self,queries:&[(String,Vec<String>)]) -> DriverResult<Vec<PanelSnapshot>>;
        fn panel_known(&self,panel:&str) -> bool;
        fn panel_field_known(&self,panel:&str,field:&str) -> bool;
        fn guard_queued_actions(&self) -> bool;
        fn control_scope(&self,snapshot:&Value) -> Value;
        fn action_ready(&self) -> DriverResult<()>;
        fn action_progress(&self) -> Option<Value>;
        fn set_action_waker(&mut self,wake:ActionWaker);
        fn take_action_events(&mut self) -> Vec<DriverEvent>;
        fn take_native_events(&mut self) -> Vec<DriverEvent>;
        fn take_completed_action_events(&mut self) -> Vec<DriverEvent>;
        fn action_completed(&mut self,id:&str,outcome:&ActionOutcome);
        fn operation_log(&mut self,record:&Value);
    }
}

fn matches_target(target: &Value, sample: &Value) -> bool {
    match target.as_object() {
        Some(fields) => fields.iter().all(|(key, expected)| {
            sample
                .get(key)
                .is_some_and(|actual| matches_target(expected, actual))
        }),
        None => sample == target,
    }
}
