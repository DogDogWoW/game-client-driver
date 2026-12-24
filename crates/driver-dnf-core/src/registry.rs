use driver_api::*;
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) const DESCRIBE: &str = "dnf.contracts";
pub(crate) const QUERY: &str = "dnf.query";
pub(crate) const VERSION: &str = "1.0";

pub type Reader<D> = fn(&mut D, Value) -> DriverResult<Value>;
pub type Writer<D> = fn(&mut D, Value) -> DriverResult<ActionOutcome>;
/// An optional operation in the same instance queue as synchronous writes.
/// begin must not block. poll returns a terminal receipt exactly once. A
/// successful stop request does not imply that held input has been released.
pub struct DeferredAction<D> {
    pub begin: fn(&mut D, &Value) -> DriverResult<()>,
    pub poll: fn(&mut D) -> Option<DriverResult<ActionOutcome>>,
    pub stop: Option<fn(&mut D) -> bool>,
    pub holds_input: bool,
}

pub(crate) enum Handler<D> {
    Immediate(Writer<D>),
    Deferred(DeferredAction<D>),
}
/// Change sources drain with no targets. Sample sources get the explicit,
/// validated targets shared by all observers, then one empty slice to release
/// any per-observer resources. With sourceIntervalMs opt-in, a nonempty slice
/// contains only targets due now. A release must never start a sample.
pub type EventSource<D> = fn(&mut D, &[&Value]) -> Vec<Value>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Query,
    Action,
    Event,
}

/// Only proven absences use these states. Unassessed entries remain unknown.
#[derive(Clone, Copy)]
pub enum Gap {
    NotImplemented,
    Unsupported,
}

pub(crate) enum Route<D> {
    Query(Reader<D>),
    Action(ActionCapability, Handler<D>),
    Event(&'static str),
    Source(&'static str, &'static str, EventSource<D>),
}

pub(crate) struct Entry<D> {
    pub kind: Kind,
    pub spec: Value,
    pub route: Option<Route<D>>,
    // A registration is a build fact even when an earlier option error
    // prevents installation. Count attempts independently of live routes.
    registered: bool,
    // Private diagnostic key only. A failed binding never retains its handler.
    pub action_kind: Option<&'static str>,
    pub check_args: Option<fn(&Value) -> bool>,
    pub scenes: &'static [&'static str],
}

impl<D> Entry<D> {
    fn bind(&mut self, scenes: &'static [&'static str], route: Route<D>) {
        self.spec["scenes"] = json!(scenes);
        self.scenes = scenes;
        if self.spec.get("diagnostic").is_none() {
            self.route = Some(route);
        }
    }

    fn disable(&mut self, reason: &str) {
        self.route = None;
        if reason == "duplicate_contract" {
            self.spec["implementation"] = json!("unknown");
        }
        if matches!(reason, "conflicting_registration" | "duplicate_contract") {
            if self.spec["implementation"] == "unknown" {
                self.spec.as_object_mut().unwrap().remove("evidence");
            }
            self.spec.as_object_mut().unwrap().remove("scenes");
            self.spec.as_object_mut().unwrap().remove("reason");
        }
        self.spec["assembly"] = json!("failed");
        self.spec["diagnostic"] = json!(reason);
        let object = self.spec.as_object_mut().unwrap();
        for field in ["binding", "recovery", "agentApi"] {
            object.remove(field);
        }
    }

    pub fn matches(&self, kind: Kind, id: &str, version: &str) -> bool {
        self.kind == kind && self.spec["id"] == id && self.spec["contractVersion"] == version
    }
}

/// The host chooses the catalogs it links. No workspace scan or shared mutable state.
pub struct Registry<D> {
    pub(crate) entries: Vec<Entry<D>>,
    pub(crate) diagnostics: Vec<String>,
}

impl<D> Default for Registry<D> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            diagnostics: Vec::new(),
        }
    }
}

impl<D> Registry<D> {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn unbound(&self, kind: Kind, id: &str, version: &str) -> DriverError {
        let mut code = "unknown";
        for row in &self.entries {
            if row.kind != kind || row.spec["id"] != id {
                continue;
            }
            if row.spec["contractVersion"] != version {
                code = "incompatible_contract";
                continue;
            }
            code = match row.spec["implementation"].as_str() {
                _ if row.spec["assembly"] == "failed" => "assembly_failed",
                _ if row.route.is_some() => "incompatible_contract", // key exists on another transport
                Some(status @ ("not_implemented" | "unsupported" | "unknown")) => status,
                _ => "unavailable",
            };
            break;
        }
        DriverError::new(code, "No matching binding for this instance")
    }

    pub fn catalog(&mut self, source: &str) {
        self.catalog_if(source, |_, _, _| true);
    }

    /// Select declarations while decoding the catalog once. Omitted keys are
    /// absent from discovery, including the list of unknown implementations.
    pub fn catalog_if(&mut self, source: &str, include: impl Fn(Kind, &str, &str) -> bool) {
        #[derive(Deserialize)]
        struct Catalog {
            #[serde(rename = "schemaVersion")]
            schema_version: u32,
            contracts: Vec<Value>,
        }
        let Ok(catalog) = serde_json::from_str::<Catalog>(source) else {
            self.diagnostics.push("invalid_catalog".into());
            return;
        };
        if catalog.schema_version != 1 {
            self.diagnostics.push("incompatible_catalog".into());
            return;
        }
        for mut row in catalog.contracts {
            let (Ok(kind), Some(id), Some(version)) = (
                serde_json::from_value::<Kind>(row["type"].clone()),
                row["id"].as_str(),
                row["contractVersion"].as_str(),
            ) else {
                self.diagnostics.push("invalid_contract_key".into());
                continue;
            };
            if !include(kind, id, version) {
                continue;
            }
            if let Some(old) = self
                .entries
                .iter_mut()
                .find(|e| e.matches(kind, id, version))
            {
                old.disable("duplicate_contract");
                continue;
            }
            if !driver_contract::offline_definition(&row) {
                self.diagnostics.push(format!("invalid_contract: {id}"));
                continue;
            }
            row["implementation"] = json!("unknown");
            self.entries.push(Entry {
                kind,
                spec: row,
                route: None,
                registered: false,
                action_kind: None,
                check_args: None,
                scenes: &[],
            });
        }
    }

    fn find_mut(&mut self, kind: Kind, id: &str, version: &str) -> Option<&mut Entry<D>> {
        let Some(item) = self
            .entries
            .iter_mut()
            .find(|e| e.matches(kind, id, version))
        else {
            self.diagnostics
                .push(format!("undeclared: {kind:?} {id} {version}"));
            return None;
        };
        if item.spec["diagnostic"] == "duplicate_contract" {
            return None;
        }
        Some(item)
    }

    fn select(&mut self, kind: Kind, id: &str, version: &str, fact: &str) -> Option<&mut Entry<D>> {
        let item = self.find_mut(kind, id, version)?;
        if item.registered {
            // Conflicting routes are never callable. Keep only the build
            // fact on which *all* registrations agree. Unknown is sticky.
            if item.spec["implementation"] != fact {
                item.spec["implementation"] = json!("unknown");
            }
            item.disable("conflicting_registration");
            return None;
        }
        item.registered = true;
        item.spec["implementation"] = json!(fact);
        Some(item)
    }

    /// The build contains this path, but its current configuration did not install it.
    pub fn disabled(&mut self, kind: Kind, id: &str, version: &str, reason: &str) {
        if let Some(item) = self.select(kind, id, version, "implemented") {
            if reason.trim().is_empty() {
                item.disable("missing_reason");
                return;
            }
            if item.spec.get("diagnostic").is_none() {
                item.spec["assembly"] = json!("disabled");
            }
            item.spec["reason"] = json!(reason);
        }
    }

    pub fn options(&mut self, kind: Kind, id: &str, version: &str, options: Value) {
        if let Some(item) = self.find_mut(kind, id, version) {
            if item.spec.get("diagnostic").is_some() {
                return;
            }
            let Value::Object(options) = options else {
                item.disable("invalid_options");
                return;
            };
            if item.spec.get("options").is_none() {
                item.spec["options"] = json!({});
            }
            for (key, value) in options {
                if key == "limits" {
                    let Some(limits) = value.as_object() else {
                        item.disable("invalid_options");
                        return;
                    };
                    let Some(current) = item.spec["options"]
                        .as_object_mut()
                        .unwrap()
                        .entry("limits")
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                    else {
                        item.disable("invalid_options");
                        return;
                    };
                    for (field, rule) in limits {
                        let existing = current.entry(field).or_insert_with(|| json!({}));
                        let (Some(existing), Some(additions)) =
                            (existing.as_object_mut(), rule.as_object())
                        else {
                            item.disable("invalid_options");
                            return;
                        };
                        for (name, value) in additions {
                            if existing.get(name).is_some_and(|prior| prior != value) {
                                item.disable("conflicting_limits");
                                return;
                            }
                            existing.insert(name.clone(), value.clone());
                        }
                    }
                } else if item.spec["options"]
                    .get(&key)
                    .is_some_and(|old| old != &value)
                {
                    let narrower = key == "waitFor"
                        && item.spec["options"][&key]
                            .as_array()
                            .zip(value.as_array())
                            .is_some_and(|(old, new)| new.iter().all(|mode| old.contains(mode)));
                    if !narrower {
                        item.disable("conflicting_options");
                        return;
                    }
                    item.spec["options"][key] = value;
                } else {
                    item.spec["options"][key] = value;
                }
            }
        }
    }

    pub fn limits(&mut self, kind: Kind, id: &str, version: &str, limits: Value) {
        self.options(kind, id, version, json!({"limits":limits}))
    }

    /// Check combinations that independent field limits cannot express.
    /// This runs after schema checks, without a live client or side effects.
    pub fn check_action_args(&mut self, id: &str, version: &str, check: fn(&Value) -> bool) {
        if let Some(item) = self.find_mut(Kind::Action, id, version) {
            if item.check_args.replace(check).is_some() {
                item.disable("conflicting_argument_check");
            }
        }
    }

    /// Narrow a contract for a specific build. Scopes never establish a
    /// callable route, nor can they lift parameter or assembly restrictions.
    pub fn scopes(&mut self, kind: Kind, id: &str, version: &str, records: Value) {
        if let Some(entry) = self.find_mut(kind, id, version) {
            if entry.spec.get("diagnostic").is_some() {
                return;
            }
            let Some(rows) = records.as_array() else {
                entry.disable("invalid_scopes");
                return;
            };
            entry
                .spec
                .as_object_mut()
                .unwrap()
                .entry("scopes")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap()
                .extend_from_slice(rows);
        }
    }

    pub fn gap(&mut self, kind: Kind, id: &str, version: &str, gap: Gap, evidence: &str) {
        let fact = match gap {
            _ if evidence.trim().is_empty() => "unknown",
            Gap::NotImplemented => "not_implemented",
            Gap::Unsupported => "unsupported",
        };
        if let Some(item) = self.select(kind, id, version, fact) {
            if fact == "unknown" {
                item.disable("missing_evidence");
                return;
            }
            item.spec["evidence"] = json!(evidence);
        }
    }

    pub fn query(&mut self, id: &str, scenes: &'static [&'static str], read: Reader<D>) {
        self.query_version(id, VERSION, scenes, read)
    }

    pub fn query_version(
        &mut self,
        id: &str,
        version: &str,
        scenes: &'static [&'static str],
        read: Reader<D>,
    ) {
        if let Some(item) = self.select(Kind::Query, id, version, "implemented") {
            item.bind(scenes, Route::Query(read));
        }
    }

    pub fn action(
        &mut self,
        wire_kind: &'static str,
        scenes: &'static [&'static str],
        write: Writer<D>,
    ) {
        self.action_with_evidence(wire_kind, scenes, ActionEvidence::DispatchOnly, write)
    }

    pub fn action_with_evidence(
        &mut self,
        wire_kind: &'static str,
        scenes: &'static [&'static str],
        evidence: ActionEvidence,
        write: Writer<D>,
    ) {
        let Some(id) = wire_kind.strip_prefix("dnf.") else {
            self.diagnostics
                .push(format!("reserved_action: {wire_kind}"));
            return;
        };
        self.action_version(
            id,
            VERSION,
            ActionCapability {
                kind: wire_kind,
                scenes,
                evidence,
                transport: "game_thread",
            },
            write,
        )
    }

    pub fn action_version(
        &mut self,
        id: &str,
        version: &str,
        capability: ActionCapability,
        write: Writer<D>,
    ) {
        self.register_action(id, version, capability, Handler::Immediate(write))
    }

    pub fn deferred_action(
        &mut self,
        id: &str,
        version: &str,
        capability: ActionCapability,
        handler: DeferredAction<D>,
    ) {
        self.register_action(id, version, capability, Handler::Deferred(handler))
    }

    /// Narrow the scenes advertised by one registered revision. The shared
    /// wire capability and the handler's runtime checks remain unchanged.
    pub fn action_scenes(&mut self, id: &str, version: &str, scenes: &'static [&'static str]) {
        let Some(item) = self.find_mut(Kind::Action, id, version) else {
            return;
        };
        if item.spec.get("diagnostic").is_some() {
            return;
        }
        let Some(route @ Route::Action(cap, _)) = item.route.take() else {
            item.disable("invalid_action_scenes");
            return;
        };
        let valid = |names: &[&str]| {
            names.iter().enumerate().all(|(i, name)| {
                !name.is_empty()
                    && !name.contains(char::is_whitespace)
                    && !names[..i].contains(name)
            })
        };
        if item.scenes != cap.scenes
            || scenes.is_empty()
            || scenes.len() >= cap.scenes.len()
            || !valid(cap.scenes)
            || !valid(scenes)
            || !scenes.iter().all(|scene| cap.scenes.contains(scene))
        {
            item.disable("invalid_action_scenes");
            return;
        }
        item.bind(scenes, route);
    }

    fn register_action(
        &mut self,
        id: &str,
        version: &str,
        capability: ActionCapability,
        handler: Handler<D>,
    ) {
        if let Some(item) = self.select(Kind::Action, id, version, "implemented") {
            if !capability.kind.starts_with("dnf.")
                || capability.kind.len() <= 4
                || capability.kind.contains(char::is_whitespace)
            {
                item.disable("reserved_action");
                return;
            }
            item.action_kind = Some(capability.kind);
            item.bind(capability.scenes, Route::Action(capability, handler));
        }
    }

    /// Associate an existing event source. Registration never generates a second event.
    pub fn event(&mut self, kind: &'static str, scenes: &'static [&'static str]) {
        self.event_version(kind, VERSION, kind, scenes)
    }

    pub fn event_version(
        &mut self,
        id: &str,
        version: &str,
        kind: &'static str,
        scenes: &'static [&'static str],
    ) {
        if let Some(item) = self.select(Kind::Event, id, version, "implemented") {
            if item.spec["delivery"] == "sample" {
                item.disable("missing_sampling_source");
                return;
            }
            item.bind(scenes, Route::Event(kind));
        }
    }

    /// New sources supply data only. Runtime assigns identity and sequence numbers.
    pub fn source(
        &mut self,
        kind: &'static str,
        category: &'static str,
        scenes: &'static [&'static str],
        poll: EventSource<D>,
    ) {
        self.source_version(kind, VERSION, kind, category, scenes, poll)
    }

    pub fn source_version(
        &mut self,
        id: &str,
        version: &str,
        kind: &'static str,
        category: &'static str,
        scenes: &'static [&'static str],
        poll: EventSource<D>,
    ) {
        if let Some(item) = self.select(Kind::Event, id, version, "implemented") {
            if category.is_empty() || item.spec["category"] != category {
                item.disable("invalid_category");
                return;
            }
            // Validate the full schema with its final instance limits during
            // assembly, independently of the order options were installed.
            if item.spec["delivery"] == "sample"
                && item.spec["params"]["required"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
            {
                item.disable("missing_sampling_scope");
                return;
            }
            item.bind(scenes, Route::Source(kind, category, poll));
        }
    }

    pub(crate) fn describe(&self, filter: &Value) -> DriverResult<Value> {
        let filter = filter
            .as_object()
            .filter(|obj| {
                obj.iter().all(|(key, value)| {
                    matches!(key.as_str(), "module" | "type" | "id" | "contractVersion")
                        && value.as_str().is_some_and(|s| !s.is_empty())
                })
            })
            .ok_or_else(|| {
                DriverError::new("INVALID_PARAMS", "Expected a module or contract key")
            })?;
        let entries: Vec<_> = self
            .entries
            .iter()
            .filter(|row| filter.iter().all(|(key, value)| row.spec[key] == *value))
            .map(|row| &row.spec)
            .collect();
        Ok(json!({"schemaVersion":1, "contracts":entries,"diagnostics":self.diagnostics}))
    }
}

impl<D: DriverV1> Registry<D> {
    pub(crate) fn assemble(&mut self, driver: &D) {
        for entry in &mut self.entries {
            if entry.spec.get("diagnostic").is_some() {
                continue;
            }
            if !driver_contract::scope::supported(&entry.spec) {
                entry.disable("invalid_scopes");
                continue;
            }
            let conflicts = driver_contract::scope::conflicts(&entry.spec);
            if !conflicts.is_empty() {
                entry.spec["scopeConflicts"] = Value::Array(conflicts);
            }
        }
        // Resolve collisions before exposing either handler, regardless of registration order.
        let mut seen = std::collections::BTreeMap::<_, Vec<usize>>::new();
        let mut invalid = Vec::new();
        for (i, entry) in self.entries.iter().enumerate() {
            let key = match entry.route {
                Some(Route::Action(cap, _)) => {
                    if driver
                        .instance_action_capabilities()
                        .iter()
                        .any(|old| old.kind == cap.kind)
                    {
                        invalid.push(i);
                    }
                    ("act", cap.kind)
                }
                Some(Route::Event(kind) | Route::Source(kind, _, _)) => ("event", kind),
                _ => continue,
            };
            seen.entry(key).or_default().push(i);
        }
        for group in seen.values().filter(|g| g.len() > 1) {
            let first = &self.entries[group[0]];
            // An act request always includes the exact contract revision.
            // Only minors of the same action can share a wire capability.
            // Event payloads have no contract-version discriminator.
            let compatible = group.iter().all(|&index| {
                let entry = &self.entries[index];
                matches!((&first.route,&entry.route),
                    (Some(Route::Action(a,_)),Some(Route::Action(b,_))) if a == b)
                    && first.spec["id"] == entry.spec["id"]
                    && first.spec["contractVersion"]
                        .as_str()
                        .unwrap()
                        .split('.')
                        .next()
                        == entry.spec["contractVersion"]
                            .as_str()
                            .unwrap()
                            .split('.')
                            .next()
            });
            if !compatible {
                invalid.extend_from_slice(group);
            }
        }
        for i in invalid {
            self.entries[i].disable("conflicting_route");
        }
        for entry in &mut self.entries {
            if entry.route.is_none() {
                continue;
            }
            if !driver_contract::dependencies_supported(&entry.spec) {
                entry.disable("invalid_dependency");
                continue;
            }
            if entry.kind == Kind::Event
                && (entry
                    .spec
                    .get("delivery")
                    .is_some_and(|v| v != "sample" && v != "change")
                    || (entry.spec["delivery"] != "sample"
                        && (!driver_contract::supported_event_filter(&entry.spec)
                            || entry.spec["options"]["highFrequency"] == true)))
            {
                entry.disable("invalid_delivery");
                continue;
            }
            if (entry.kind != Kind::Event || entry.spec["delivery"] == "sample")
                && !driver_contract::supported(&entry.spec)
            {
                entry.disable("invalid_parameters");
                continue;
            }
            if !driver_contract::supported_result(&entry.spec) {
                entry.disable("invalid_result_schema");
                continue;
            }
            if !driver_contract::effect::supported(&entry.spec) {
                entry.disable("invalid_effect");
                continue;
            }
            if let Some(option) = entry.spec["options"].get("sourceIntervalMs") {
                if !option.is_boolean()
                    || entry.spec["delivery"] != "sample"
                    || !matches!(entry.route, Some(Route::Source(..)))
                {
                    entry.disable("invalid_source_interval");
                    continue;
                }
            }
            let binding = match &entry.route {
                None => continue,
                Some(Route::Query(_)) => json!({"method":"extension","name":QUERY}),
                Some(Route::Action(cap, handler)) => {
                    for key in ["deferred", "cancellable", "holdsInput"] {
                        if let Some(options) =
                            entry.spec.get_mut("options").and_then(Value::as_object_mut)
                        {
                            options.remove(key);
                        }
                    }
                    if let Handler::Deferred(delayed) = handler {
                        entry.spec["options"]["deferred"] = json!(true);
                        entry.spec["options"]["cancellable"] = json!(delayed.stop.is_some());
                        entry.spec["options"]["holdsInput"] = json!(delayed.holds_input);
                    }
                    // Acceptance is a transport stage, independent of the
                    // business-specific evidence needed for an effect.
                    if entry.spec["options"].get("waitFor").is_none() {
                        entry.spec["options"]["waitFor"] = json!(["accepted"]);
                    }
                    entry.spec["evidence"] = json!(cap.evidence);
                    entry.spec["recovery"] = json!("action.status");
                    let mut binding = json!({"method":"act","kind":cap.kind});
                    if entry.scenes != cap.scenes {
                        binding["sceneSubset"] = json!(true);
                    }
                    binding
                }
                Some(Route::Event(kind)) => {
                    if !driver.instance_event_kinds().contains(kind)
                        || !driver.capability_supported(kind, crate::validation::API)
                        || driver
                            .event_category(kind)
                            .is_none_or(|c| c != entry.spec["category"])
                    {
                        entry.disable("missing_event_source");
                        continue;
                    }
                    json!({"method":"events.subscribe","kind":kind})
                }
                Some(Route::Source(kind, _, _)) => {
                    if kind.is_empty()
                        || kind.contains(char::is_whitespace)
                        || driver.instance_event_kinds().contains(kind)
                        || kind.starts_with("action.")
                        || kind.starts_with("events.")
                        || matches!(
                            *kind,
                            "state.changed" | "ui.modal_opened" | "ui.modal_closed"
                        )
                    {
                        entry.disable("conflicting_route");
                        continue;
                    }
                    json!({"method":"events.subscribe","kind":kind})
                }
            };
            entry.spec["assembly"] = json!("bound");
            entry.spec["binding"] = binding;
            entry.spec["agentApi"] = json!(["1.2"]);
        }
        // Reader declarations are available regardless of registration order.
        // A missing reader is handled by dependency resolution below. A
        // malformed mapping must also make dependents of the action unusable.
        for index in 0..self.entries.len() {
            let entry = &self.entries[index];
            if entry.route.is_none() || entry.spec.get("effect").is_none() {
                continue;
            }
            let effect = &entry.spec["effect"];
            let reader = self.entries.iter().find(|query| {
                matches!(query.route, Some(Route::Query(_)))
                    && query.spec["id"] == effect["query"]
                    && query.spec["contractVersion"] == effect["contractVersion"]
            });
            if reader.is_some_and(|query| {
                !driver_contract::effect::compatible_reader(&entry.spec, &query.spec)
            }) {
                self.entries[index].disable("invalid_effect");
            }
        }
        // A dependency is ready only after all its own required sources are ready.
        let mut ready = vec![false; self.entries.len()];
        loop {
            let mut changed = false;
            for (i, entry) in self.entries.iter().enumerate() {
                if ready[i] || entry.route.is_none() {
                    continue;
                }
                if entry.spec.get("requires").is_none_or(|v| {
                    v.as_array().is_some_and(|deps| {
                        deps.iter().all(|dep| {
                            self.entries.iter().enumerate().any(|(j, c)| {
                                ready[j]
                                    && ["type", "id", "contractVersion"]
                                        .iter()
                                        .all(|k| c.spec[k] == dep[k])
                            })
                        })
                    })
                }) {
                    ready[i] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        for (entry, ok) in self.entries.iter_mut().zip(ready) {
            if entry.route.is_some() && !ok {
                entry.disable("missing_or_cyclic_dependency");
            }
        }
    }
}
