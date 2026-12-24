use driver_api::{
    ActionCapability, ActionEvidence, ActionOutcome, ActionPhase, ApiVersion, DriverInfo,
    DriverResult, DRIVER_API_VERSION,
};
use driver_dnf_core::{sample, BasicDriver, DriverV1, Gap, Kind, ModuleDriver, Registry};
use serde_json::{json, Value};

const API: ApiVersion = ApiVersion { major: 1, minor: 2 };
type Build = BasicDriver<u32>;

fn client(n: u32) -> Build {
    BasicDriver {
        client: n,
        info: DriverInfo {
            driver: "test".into(),
            build: "test".into(),
            api: DRIVER_API_VERSION,
            capabilities: vec![],
            extensions: vec![],
        },
        state: |n| Ok(json!({"value":n})),
    }
}
fn definition(ty: &str, id: &str) -> Value {
    json!({"module":"sample","type":ty,"id":id,"contractVersion":"1.0",
        "params":{"type":"object","properties":{},"required":[],"additionalProperties":false},
        "result":{"type":"object"}})
}
fn registry(rows: Vec<Value>) -> Registry<Build> {
    let mut r = Registry::new();
    r.catalog(&json!({"schemaVersion":1,"contracts":rows}).to_string());
    r
}
fn read(d: &mut Build, _: Value) -> DriverResult<Value> {
    Ok(sample(json!({"n":d.client}), json!({}), true))
}
fn write(d: &mut Build, _: Value) -> DriverResult<ActionOutcome> {
    d.client += 1;
    Ok(ActionOutcome {
        status: ActionPhase::Dispatched,
        detail: Value::Null,
    })
}
fn query(d: &mut ModuleDriver<Build>, id: &str) -> DriverResult<Value> {
    d.extension_for_api(
        "dnf.query",
        json!({"id":id,"contractVersion":"1.0","args":{}}),
        API,
    )
}
fn describe(d: &mut ModuleDriver<Build>, id: &str) -> Value {
    d.extension("dnf.contracts", json!({"id":id})).unwrap()["contracts"][0].take()
}

#[test]
fn catalog_filter_keeps_exact_keys_and_never_exposes_omitted_routes() {
    let mut latest = definition("query", "sample.read");
    latest["contractVersion"] = json!("1.1");
    let source = json!({"schemaVersion":1, "contracts":[
        definition("query","sample.read"), latest, definition("action","sample.change")
    ]});
    let mut r = Registry::new();
    r.catalog_if(&source.to_string(), |kind, id, version| {
        kind == Kind::Query && id == "sample.read" && version == "1.0"
    });
    r.query("sample.read", &[], read);
    let mut d = ModuleDriver::new(client(3), r);
    assert!(d.diagnostics().is_empty());
    let doc = d.extension("dnf.contracts", json!({})).unwrap();
    assert_eq!(doc["contracts"].as_array().unwrap().len(), 1);
    assert_eq!(doc["contracts"][0]["contractVersion"], "1.0");
    assert_eq!(query(&mut d, "sample.read").unwrap()["value"]["n"], 3);
    assert!(d
        .act(json!({"kind":"dnf.sample.change","contractVersion":"1.0","args":{}}))
        .is_err());
}

#[test]
fn read_only_build_needs_no_old_adapter_and_owns_its_state() {
    let build = |n| {
        let mut r = registry(vec![
            definition("query", "sample.read"),
            definition("action", "sample.change"),
        ]);
        r.query("sample.read", &[], read);
        ModuleDriver::new(client(n), r)
    };
    let (mut a, mut b) = (build(1), build(9));
    assert_eq!(query(&mut a, "sample.read").unwrap()["value"]["n"], 1);
    assert_eq!(query(&mut b, "sample.read").unwrap()["value"]["n"], 9);
    assert!(a.instance_action_capabilities().is_empty());
    assert_eq!(
        describe(&mut a, "sample.change")["implementation"],
        "unknown"
    );
    assert!(a
        .act(json!({"kind":"dnf.sample.change","contractVersion":"1.0","args":{}}))
        .is_err());
    assert!(a.tree(None).is_err());
    for name in ["dnf.contracts", "dnf.query"] {
        assert!(!a.capability_supported(name, ApiVersion::V1));
        assert!(a
            .extension_for_api(name, json!({}), ApiVersion::V1)
            .is_err());
    }
    assert!(a.extension("dnf.contracts", json!({"write":true})).is_err());
}

#[test]
fn diagnostics_and_implementation_are_independent_of_config_and_protocol() {
    let mut r = registry(
        ["missing", "absent", "disabled", "uncertain", "nomemo"]
            .into_iter()
            .map(|id| definition("query", id))
            .collect(),
    );
    r.gap(
        Kind::Query,
        "missing",
        "1.0",
        Gap::NotImplemented,
        "reader pending",
    );
    r.gap(
        Kind::Query,
        "absent",
        "1.0",
        Gap::Unsupported,
        "absent in fixture",
    );
    r.gap(Kind::Query, "nomemo", "1.0", Gap::Unsupported, "");
    r.disabled(Kind::Query, "disabled", "1.0", "profile_disabled");
    let mut d = ModuleDriver::new(client(0), r);
    for (id, status, error) in [
        ("missing", "not_implemented", "not_implemented"),
        ("absent", "unsupported", "unsupported"),
        ("uncertain", "unknown", "unknown"),
        ("nomemo", "unknown", "assembly_failed"),
        ("disabled", "implemented", "unavailable"),
    ] {
        let row = describe(&mut d, id);
        assert_eq!(row["implementation"], status);
        assert!(row.get("binding").is_none());
        assert_eq!(query(&mut d, id).unwrap_err().code, error);
    }
    assert_eq!(describe(&mut d, "disabled")["assembly"], "disabled");
    assert_eq!(describe(&mut d, "nomemo")["diagnostic"], "missing_evidence");
    assert!(!d.info().extensions.iter().any(|e| e.name == "dnf.query"));
}

#[test]
fn duplicate_keys_routes_and_missing_dependencies_cannot_dispatch() {
    let mut orphan = definition("action", "orphan");
    orphan["requires"] = json!([{"type":"query","id":"duplicate","contractVersion":"1.0"}]);
    let cyclic = |id: &str, dep: &str| {
        let mut q = definition("query", id);
        q["requires"] = json!([{"type":"query","id":dep,"contractVersion":"1.0"}]);
        q
    };
    let mut r = registry(vec![
        definition("query", "duplicate"),
        definition("query", "duplicate"),
        definition("action", "a"),
        definition("action", "b"),
        orphan,
        cyclic("cycle_a", "cycle_b"),
        cyclic("cycle_b", "cycle_a"),
        definition("query", "good"),
    ]);
    let cap = ActionCapability {
        kind: "dnf.shared",
        transport: "fixture",
        scenes: &[],
        evidence: ActionEvidence::DispatchOnly,
    };
    for id in ["a", "b"] {
        r.action_version(id, "1.0", cap, write);
    }
    for id in ["duplicate", "cycle_a", "cycle_b", "good"] {
        r.query(id, &[], read);
    }
    r.action("dnf.orphan", &[], write);
    let mut d = ModuleDriver::new(client(0), r);
    for id in ["duplicate", "a", "b", "cycle_a", "cycle_b", "orphan"] {
        let row = describe(&mut d, id);
        assert!(row["diagnostic"].is_string());
        assert!(row.get("binding").is_none());
    }
    assert!(d.instance_action_capabilities().is_empty());
    for kind in ["dnf.orphan", "dnf.shared"] {
        let cmd = json!({"kind":kind,"contractVersion":"1.0","args":{}});
        assert_eq!(
            d.validate_action(&cmd, API).unwrap_err().code,
            "assembly_failed"
        );
        assert_eq!(d.act(cmd).unwrap_err().code, "assembly_failed");
    }
    assert_eq!(query(&mut d, "good").unwrap()["value"]["n"], 0);
}

#[test]
fn raw_writes_distinguish_a_gap_from_an_incompatible_or_disabled_route() {
    let mut newer = definition("action", "sample.write");
    newer["contractVersion"] = json!("1.3");
    let mut r = registry(vec![
        newer,
        definition("action", "sample.disabled"),
        definition("action", "sample.pending"),
        definition("action", "sample.absent"),
    ]);
    r.action_version(
        "sample.write",
        "1.3",
        ActionCapability {
            kind: "dnf.sample.write",
            scenes: &[],
            transport: "fixture",
            evidence: ActionEvidence::DispatchOnly,
        },
        write,
    );
    r.disabled(Kind::Action, "sample.disabled", "1.0", "profile");
    r.gap(
        Kind::Action,
        "sample.pending",
        "1.0",
        Gap::NotImplemented,
        "pending",
    );
    r.gap(
        Kind::Action,
        "sample.absent",
        "1.0",
        Gap::Unsupported,
        "absent",
    );
    let mut d = ModuleDriver::new(client(0), r);
    for (id, expected) in [
        ("write", "incompatible_contract"),
        ("disabled", "unavailable"),
        ("pending", "not_implemented"),
        ("absent", "unsupported"),
        ("other", "unknown"),
    ] {
        let cmd = json!({"kind":format!("dnf.sample.{id}"),"contractVersion":"1.0","args":{}});
        assert_eq!(d.validate_action(&cmd, API).unwrap_err().code, expected);
        assert_eq!(d.act(cmd).unwrap_err().code, expected);
    }
    d.act(json!({"kind":"dnf.sample.write","contractVersion":"1.3","args":{}}))
        .unwrap();
    assert_eq!(d.state().unwrap()["value"], 1);
}

#[test]
fn instance_limits_and_required_guards_apply_to_raw_requests() {
    let mut action = definition("action", "sample.change");
    action["params"]["properties"] =
        json!({"slot":{"type":"integer","minimum":0},"guard":{"type":"string","minLength":1}});
    action["params"]["required"] = json!(["guard", "slot"]);
    let mut r = registry(vec![action]);
    r.action("dnf.sample.change", &[], write);
    r.limits(
        Kind::Action,
        "sample.change",
        "1.0",
        json!({"slot":{"minimum":9,"maximum":40}}),
    );
    let mut d = ModuleDriver::new(client(0), r);
    let mut cmd = json!({"kind":"dnf.sample.change","contractVersion":"1.0","args":{"guard":"item","slot":40}});
    assert_eq!(
        describe(&mut d, "sample.change")["options"]["waitFor"],
        json!(["accepted"])
    );
    assert!(!d.capability_supported("act.dnf.sample.change", ApiVersion::V1));
    assert!(d.validate_action(&cmd, ApiVersion::V1).is_err());
    d.validate_action(&cmd, API).unwrap();
    d.act(cmd.clone()).unwrap();
    for args in [
        json!({"guard":"item","slot":41}),
        json!({"slot":9}),
        json!({"guard":"","slot":9}),
        json!({"guard":"item","slot":9,"force":true}),
        json!({"guard":"item","slot":"9"}),
    ] {
        cmd["args"] = args;
        assert!(d.validate_action(&cmd, API).is_err());
        assert!(d.act(cmd.clone()).is_err());
    }
    cmd["args"] = json!({"guard":"item","slot":9});
    cmd["contractVersion"] = json!("2.0");
    assert!(d.act(cmd.clone()).is_err());
    cmd["contractVersion"] = json!("1.0");
    cmd["extra"] = json!(true);
    assert!(d.act(cmd).is_err());
    assert_eq!(d.state().unwrap()["value"], 1);
}

#[test]
fn action_argument_combinations_apply_to_preflight_and_direct_writes() {
    let mut action = definition("action", "sample.change");
    action["params"]["properties"] = json!({"first":{"type":"integer"},"last":{"type":"integer"}});
    action["params"]["required"] = json!(["first", "last"]);
    let cmd = |first, last| {
        json!({"kind":"dnf.sample.change","contractVersion":"1.0",
        "args":{"first":first,"last":last}})
    };
    for duplicate in [false, true] {
        let mut r = registry(vec![action.clone()]);
        r.action("dnf.sample.change", &[], write);
        r.check_action_args("sample.change", "1.0", |v| {
            v["first"].as_i64().unwrap() < v["last"].as_i64().unwrap()
        });
        if duplicate {
            r.check_action_args("sample.change", "1.0", |_| true);
        }
        let mut d = ModuleDriver::new(client(0), r);
        let mut missing = cmd(0, 1);
        missing["args"].as_object_mut().unwrap().remove("first");
        for invalid in [missing, cmd(1, 1), cmd(2, 1)] {
            let error = d.validate_action(&invalid, API).unwrap_err();
            if !duplicate {
                assert_eq!(error.code, "INVALID_PARAMS");
            }
            assert_eq!(
                d.defer_action(&invalid).unwrap().unwrap_err().code,
                error.code
            );
            assert_eq!(d.act(invalid).unwrap_err().code, error.code);
        }
        assert_eq!(d.validate_action(&cmd(0, 1), API).is_ok(), !duplicate);
        assert_eq!(d.act(cmd(0, 1)).is_ok(), !duplicate);
        assert_eq!(d.state().unwrap()["value"], u32::from(!duplicate));
    }
}

#[test]
fn new_event_category_does_not_require_an_old_whitelist() {
    let event = |id: &str| {
        let mut row = definition("event", id);
        row["category"] = json!("catalogue");
        row
    };
    let mut r = registry(vec![
        event("sample.changed"),
        event("sample.missing"),
        event("action.accepted"),
    ]);
    r.event("sample.missing", &[]);
    r.source("sample.changed", "catalogue", &["town"], |d, _| {
        vec![json!({"n":d.client})]
    });
    r.source("action.accepted", "catalogue", &[], |_, _| {
        panic!("reserved name must not run")
    });
    let mut d = ModuleDriver::new(client(5), r);
    assert_eq!(d.instance_event_kinds(), &["sample.changed"]);
    assert_eq!(d.event_category("sample.changed"), Some("catalogue"));
    assert_eq!(d.event_scenes("sample.changed"), &["town"]);
    assert!(!d.capability_supported("sample.changed", ApiVersion::V1));
    assert_eq!(d.poll()[0].data, json!({"n":5}));
    assert_eq!(
        describe(&mut d, "sample.missing")["diagnostic"],
        "missing_event_source"
    );
    assert_eq!(
        describe(&mut d, "action.accepted")["diagnostic"],
        "conflicting_route"
    );
}

#[test]
fn sampled_source_requires_a_valid_explicit_target_and_stops_when_idle() {
    struct Demand(Vec<Value>);
    impl driver_api::EventDemand for Demand {
        fn targets(&self, kind: &str) -> Vec<&Value> {
            assert_eq!(kind, "sample.observed");
            self.0.iter().collect()
        }
    }
    let mut spec = definition("event", "sample.observed");
    spec["category"] = json!("sample");
    spec["delivery"] = json!("sample");
    spec["params"]["properties"] = json!({"actor":{"type":"string","minLength":1}});
    spec["params"]["required"] = json!(["actor"]);
    let mut r = registry(vec![spec]);
    r.source("sample.observed", "sample", &[], |d, targets| {
        if targets.is_empty() {
            d.client += 100;
            return vec![json!({"shouldNotPublishOnRelease":true})];
        }
        d.client += 1;
        targets
            .iter()
            .map(|item| json!({"actor":item["actor"],"step":d.client}))
            .collect()
    });
    let mut d = ModuleDriver::new(client(0), r);
    assert!(d.poll().is_empty());
    assert!(!d.event_filter_allowed("sample.observed", None));
    assert!(!d.event_filter_allowed("sample.observed", Some(&json!({"actor":""}))));
    assert!(d.event_filter_allowed("sample.observed", Some(&json!({"actor":"a"}))));
    let mut targets = Demand(vec![
        json!({}),
        json!({"actor":""}),
        json!({"actor":"a","force":true}),
    ]);
    assert!(d.poll_with_demand(&targets).is_empty());
    targets
        .0
        .extend([json!({"actor":"a"}), json!({"actor":"b"})]);
    let events = d.poll_with_demand(&targets);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].data, json!({"actor":"a","step":1}));
    assert_eq!(events[1].data, json!({"actor":"b","step":1}));
    targets.0.clear();
    assert!(d.poll_with_demand(&targets).is_empty());
    assert!(d.poll_with_demand(&targets).is_empty());
    assert_eq!(d.state().unwrap()["value"], 101);
}

#[test]
fn assembly_failure_keeps_build_facts_without_retaining_dispatch() {
    let mut command = definition("action", "sample.apply");
    command["requires"] = json!([{"type":"query","id":"sample.source","contractVersion":"1.0"}]);
    let mut event = definition("event", "sample.changed");
    event["category"] = json!("sample");
    let mut r = registry(vec![command, event, definition("query", "sample.invalid")]);
    r.query("sample.invalid", &["town"], read);
    r.scopes(Kind::Query, "sample.invalid", "1.0", json!([{}]));
    r.event("sample.changed", &["town"]);
    r.action("dnf.sample.apply", &["town"], write);
    let mut d = ModuleDriver::new(client(0), r);
    for id in ["sample.apply", "sample.changed", "sample.invalid"] {
        let row = describe(&mut d, id);
        assert_eq!(row["implementation"], "implemented");
        assert_eq!(row["assembly"], "failed");
        assert_eq!(row["scenes"], json!(["town"]));
        assert!(row.get("binding").is_none());
    }
    assert!(d.instance_action_capabilities().is_empty());
    assert!(d.instance_event_kinds().is_empty());
    assert_eq!(
        d.act(json!({"kind":"dnf.sample.apply","contractVersion":"1.0","args":{}}))
            .unwrap_err()
            .code,
        "assembly_failed"
    );
    assert_eq!(d.state().unwrap()["value"], 0);
}

#[test]
fn explicit_scopes_apply_to_raw_queries_and_writes_without_hiding_other_targets() {
    let mut spec = definition("query", "sample.read");
    spec["params"]["properties"] = json!({"part":{"type":"string","minLength":1}});
    spec["params"]["required"] = json!(["part"]);
    let mut action = spec.clone();
    action["type"] = json!("action");
    action["id"] = json!("sample.change");
    let mut r = registry(vec![spec, action]);
    for (ty, id) in [
        (Kind::Query, "sample.read"),
        (Kind::Action, "sample.change"),
    ] {
        r.options(ty, id, "1.0", json!({"scopePolicy":"explicit"}));
        r.scopes(ty,id,"1.0",json!([
            {"match":{"part":"weapon"},"implementation":"implemented","evidence":"fixture"},
            {"match":{"part":"pending"},"implementation":"not_implemented","evidence":"planned"},
            {"match":{"part":"absent"},"implementation":"unsupported","evidence":"no slot"},
            {"match":{"part":"clash"},"implementation":"unsupported","evidence":"old"},
            {"match":{"part":"clash"},"implementation":"implemented","evidence":"new"}
        ]));
        r.limits(ty, id, "1.0", json!({"part":{"enum":["weapon"]}}));
    }
    r.query("sample.read", &[], read);
    r.action("dnf.sample.change", &[], write);
    let mut d = ModuleDriver::new(client(0), r);
    assert_eq!(
        describe(&mut d, "sample.change")["scopeConflicts"],
        json!([{"part":"clash"}])
    );
    let request = |part: &str| json!({"kind":"dnf.sample.change","contractVersion":"1.0","args":{"part":part}});
    for (part, reason) in [
        ("pending", "not_implemented"),
        ("absent", "unsupported"),
        ("other", "unknown"),
        ("clash", "conflicting_scope"),
    ] {
        let command = request(part);
        let query = json!({"id":"sample.read","contractVersion":"1.0","args":command["args"]});
        assert_eq!(d.extension("dnf.query", query).unwrap_err().code, reason);
        assert_eq!(d.validate_action(&command, API).unwrap_err().code, reason);
        assert_eq!(d.act(command).unwrap_err().code, reason);
    }
    d.act(request("weapon")).unwrap();
    assert_eq!(d.state().unwrap()["value"], 1);
}

#[test]
fn shared_wire_minor_versions_are_advertised_once_and_dispatched_exactly() {
    let first = definition("action", "sample.change");
    let mut next = first.clone();
    next["contractVersion"] = json!("1.1");
    next["params"]["properties"] = json!({"step":{"type":"integer","minimum":1,"maximum":2}});
    next["params"]["required"] = json!(["step"]);
    let cap = ActionCapability {
        kind: "dnf.sample.change",
        scenes: &["town", "dungeon"],
        transport: "test",
        evidence: ActionEvidence::DispatchOnly,
    };
    let mut r = registry(vec![first.clone(), next.clone()]);
    r.action_version("sample.change", "1.0", cap, write);
    r.action_scenes("sample.change", "1.0", &["town"]);
    r.action_version("sample.change", "1.1", cap, |d, args| {
        d.client += args["step"].as_u64().unwrap() as u32;
        Ok(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: Value::Null,
        })
    });
    let mut d = ModuleDriver::new(client(0), r);
    assert_eq!(d.instance_action_capabilities(), &[cap]);
    assert_eq!(d.info().capabilities, ["act.dnf.sample.change"]);
    let rows = d.extension("dnf.contracts", json!({})).unwrap();
    let rows = rows["contracts"].as_array().unwrap();
    assert_eq!(rows[0]["scenes"], json!(["town"]));
    assert_eq!(rows[0]["binding"]["sceneSubset"], true);
    assert_eq!(rows[1]["scenes"], json!(cap.scenes));
    assert!(rows[1]["binding"].get("sceneSubset").is_none());
    let cmd = |v: &str, args: Value| json!({"kind":cap.kind,"args":args,"contractVersion":v});
    assert!(d.act(cmd("1.0", json!({"step":2}))).is_err());
    assert!(d.act(cmd("1.1", json!({}))).is_err());
    d.act(cmd("1.1", json!({"step":2}))).unwrap();
    d.act(cmd("1.0", json!({}))).unwrap();
    assert_eq!(d.state().unwrap()["value"], 3);
    next["contractVersion"] = json!("2.0");
    let mut r = registry(vec![first, next]);
    r.action_version("sample.change", "1.0", cap, write);
    r.action_version("sample.change", "2.0", cap, write);
    let d = ModuleDriver::new(client(0), r);
    assert!(d.instance_action_capabilities().is_empty());
}

#[test]
fn action_scene_subsets_require_one_nonempty_strict_narrowing() {
    let cap = ActionCapability {
        kind: "dnf.sample.change",
        scenes: &["town", "dungeon", "loading"],
        transport: "test",
        evidence: ActionEvidence::Observed,
    };
    let build = |wire: ActionCapability, scenes: &'static [&'static str], repeat: bool| {
        let mut r = registry(vec![definition("action", "sample.change")]);
        r.action_version("sample.change", "1.0", wire, write);
        if repeat {
            r.action_scenes("sample.change", "1.0", &["town"]);
        }
        r.action_scenes("sample.change", "1.0", scenes);
        let mut d = ModuleDriver::new(client(0), r);
        assert!(d.instance_action_capabilities().is_empty());
        assert_eq!(
            describe(&mut d, "sample.change")["diagnostic"],
            "invalid_action_scenes"
        );
    };
    for scenes in [
        cap.scenes,
        &[],
        &["town", "town"],
        &["unknown"],
        &["loading", "town", "dungeon"],
    ] {
        build(cap, scenes, false);
    }
    build(cap, &["dungeon"], true);
    for scenes in [&[][..], &["town", "town"], &["town", ""]] {
        build(ActionCapability { scenes, ..cap }, &["town"], false);
    }
}

#[test]
fn a_build_can_narrow_wait_modes_but_cannot_invent_or_restore_them() {
    let mut action = definition("action", "sample.change");
    action["options"] = json!({"waitFor":["accepted","receipt"]});
    for (modes, error) in [
        (json!(["accepted"]), None),
        (json!(["receipt", "accepted"]), Some("conflicting_options")),
        (json!(["accepted", "accepted"]), Some("invalid_effect")),
        (json!(["unexpected"]), Some("conflicting_options")),
    ] {
        let mut r = registry(vec![action.clone()]);
        r.action("dnf.sample.change", &[], write);
        r.options(
            Kind::Action,
            "sample.change",
            "1.0",
            json!({"waitFor":["accepted"]}),
        );
        r.options(
            Kind::Action,
            "sample.change",
            "1.0",
            json!({"waitFor":modes}),
        );
        let row = describe(&mut ModuleDriver::new(client(1), r), "sample.change");
        assert_eq!(row["diagnostic"].as_str(), error);
        assert_eq!(row["assembly"] == "bound", error.is_none());
        if error.is_none() {
            assert_eq!(row["options"]["waitFor"], modes);
        }
    }
}

#[test]
fn malformed_effect_and_results_fail_locally() {
    let mut bad = definition("action", "bad");
    bad["options"] = json!({"waitFor":["effect"]});
    let mut broken = definition("query", "broken");
    broken["result"] = json!({"type":"object","unevaluated":true});
    let mut typed = definition("query", "typed");
    typed["result"] = json!({"type":"object","properties":{"value":{"type":"object","properties":{"n":{"type":"boolean"}}}}});
    let mut r = registry(vec![bad, broken, typed, definition("query", "good")]);
    r.action("dnf.bad", &[], write);
    for id in ["broken", "typed", "good"] {
        r.query(id, &[], read);
    }
    let mut d = ModuleDriver::new(client(1), r);
    assert_eq!(describe(&mut d, "bad")["diagnostic"], "invalid_effect");
    assert_eq!(
        describe(&mut d, "broken")["diagnostic"],
        "invalid_result_schema"
    );
    assert_eq!(query(&mut d, "typed").unwrap_err().code, "INVALID_RESULT");
    assert_eq!(query(&mut d, "good").unwrap()["value"]["n"], 1);
}

#[test]
fn paced_samples_only_poll_due_targets_and_release_once() {
    struct Demand(Vec<(Value, Option<u64>)>);
    impl driver_api::EventDemand for Demand {
        fn targets(&self, _: &str) -> Vec<&Value> {
            self.0.iter().map(|t| &t.0).collect()
        }
        fn source_interval_ms(&self, _: &str, target: &Value) -> Option<u64> {
            self.0.iter().find(|(v, _)| v == target).and_then(|t| t.1)
        }
    }
    let mut item = definition("event", "sample.observed");
    item["category"] = "sample".into();
    item["delivery"] = "sample".into();
    item["params"]["properties"] = json!({"actor":{"type":"string"}});
    item["params"]["required"] = json!(["actor"]);
    let mut r = registry(vec![item]);
    r.options(
        Kind::Event,
        "sample.observed",
        "1.0",
        json!({"sourceIntervalMs":true}),
    );
    r.source("sample.observed", "sample", &[], |d, targets| {
        d.client += if targets.is_empty() { 100 } else { 1 };
        targets.iter().copied().cloned().collect()
    });
    let mut d = ModuleDriver::new(client(0), r);
    assert!(d.event_is_sample("sample.observed"));
    assert!(d.source_interval_supported("sample.observed"));
    let a = json!({"actor":"A"});
    let b = json!({"actor":"B"});
    let mut needs = Demand(vec![(a.clone(), Some(60_000))]);
    assert_eq!(d.poll_with_demand(&needs).len(), 1);
    assert!(d.poll_with_demand(&needs).is_empty());
    needs.0.push((b.clone(), None));
    for _ in 0..2 {
        let events = d.poll_with_demand(&needs);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, b);
    }
    needs.0.remove(1);
    needs.0[0].1 = None;
    assert_eq!(d.poll_with_demand(&needs)[0].data, a);
    needs.0.clear();
    assert!(d.poll_with_demand(&needs).is_empty());
    assert!(d.poll_with_demand(&needs).is_empty());
    assert_eq!(d.state().unwrap()["value"], 104);
}

#[test]
fn additive_limits_do_not_overwrite_or_weaken_previous_fields() {
    let setup = || {
        let mut spec = definition("action", "sample.change");
        spec["params"]["properties"] = json!({"slot":{"type":"integer"},"group":{"type":"string"}});
        spec["params"]["required"] = json!(["slot", "group"]);
        let mut r = registry(vec![spec]);
        r.action("dnf.sample.change", &[], write);
        for limits in [
            json!({"slot":{"maximum":40}}),
            json!({"group":{"enum":["weapon"]}}),
        ] {
            r.limits(Kind::Action, "sample.change", "1.0", limits);
        }
        r
    };
    let mut d = ModuleDriver::new(client(0), setup());
    let cmd = |slot, group| json!({"kind":"dnf.sample.change","args":{"slot":slot,"group":group},"contractVersion":"1.0"});
    assert_eq!(d.act(cmd(41, "weapon")).unwrap_err().code, "missing_option");
    assert_eq!(d.act(cmd(40, "other")).unwrap_err().code, "missing_option");
    d.act(cmd(40, "weapon")).unwrap();
    let mut r = setup();
    r.limits(
        Kind::Action,
        "sample.change",
        "1.0",
        json!({"slot":{"maximum":64}}),
    );
    let mut d = ModuleDriver::new(client(0), r);
    let row = describe(&mut d, "sample.change");
    assert_eq!(row["diagnostic"], "conflicting_limits");
    assert_eq!(row["implementation"], "implemented");
    assert_eq!(
        d.act(cmd(40, "weapon")).unwrap_err().code,
        "assembly_failed"
    );
}

#[test]
fn scoped_event_filters_survive_broad_reads_and_reject_bad_delivery() {
    let event = |id: &str, delivery: &str| {
        let mut row = definition("event", id);
        row["category"] = json!("sample");
        row["delivery"] = json!(delivery);
        row["result"]["properties"] = json!({"part":{"type":"string"}});
        row
    };
    let mut r = registry(vec![
        event("sample.changed", "change"),
        event("sample.typo", "samples"),
    ]);
    r.source("sample.typo", "sample", &[], |_, _| {
        panic!("bad delivery must never start")
    });
    r.source("sample.changed", "sample", &[], |_, _| vec![]);
    r.scopes(
        Kind::Event,
        "sample.changed",
        "1.0",
        json!([
            {"match":{"part":"unknown"},"implementation":"unknown","evidence":"fixture"}
        ]),
    );
    r.limits(
        Kind::Event,
        "sample.changed",
        "1.0",
        json!({"part":{"enum":["unknown","known"]}}),
    );
    let mut d = ModuleDriver::new(client(0), r);
    assert_eq!(
        describe(&mut d, "sample.typo")["diagnostic"],
        "invalid_delivery"
    );
    assert!(d.poll().is_empty());
    for (part, allowed) in [("unknown", false), ("other", false), ("known", true)] {
        let data = json!({"part":part});
        assert_eq!(
            d.event_filter_allowed("sample.changed", Some(&data)),
            allowed
        );
        assert_eq!(d.event_data_allowed("sample.changed", &data), allowed);
    }
}

#[test]
fn assembly_checks_effect_against_the_exact_reader_before_enabling_dependents() {
    let mut action = definition("action", "sample.change");
    action["params"]["required"] = json!(["actor", "target", "before", "goal"]);
    action["params"]["properties"] = json!({
        "actor":{"type":"string"},"target":{"type":"integer","minimum":1},
        "before":{"type":"boolean"},"goal":{"type":"boolean","const":true}
    });
    action["effect"] = json!({
        "query":"sample.read","contractVersion":"1.1","args":{"id":"target"},
        "scope":{"scene":"test"},"identity":{"actor":"/scope/actor"},
        "expected":{"before":"/value/on"},"target":{"goal":"/value/on"},
        "presence":{"/value/on":"/value/reference"}
    });
    action["requires"] = json!([{"type":"query","id":"sample.read","contractVersion":"1.1"}]);
    action["options"] = json!({"waitFor":["effect"]});
    let mut reader = definition("query", "sample.read");
    reader["params"]["required"] = json!(["id"]);
    reader["params"]["properties"] = json!({"id":{"type":"integer","maximum":100}});
    reader["result"] = json!({"type":"object","required":["scope","value","complete"],"properties":{
        "complete":{"type":"boolean"},"scope":{"type":"object"},
        "value":{"type":"object","required":["on","reference"],"properties":{
            "on":{"type":["boolean","null"]},"reference":{"type":["string","null"]}
        }}
    }});
    let mut dependent = definition("query", "sample.dependent");
    dependent["requires"] = json!([{"type":"action","id":"sample.change","contractVersion":"1.0"}]);
    let build = |a: Value, mut q: Value| {
        q["contractVersion"] = json!("1.1");
        let mut r = registry(vec![a, dependent.clone(), reader.clone(), q]);
        r.action("dnf.sample.change", &[], write);
        r.query("sample.read", &[], read);
        r.query("sample.dependent", &[], read);
        r.query_version("sample.read", "1.1", &[], read);
        ModuleDriver::new(client(0), r)
    };
    let mut valid = build(action.clone(), reader.clone());
    assert_eq!(describe(&mut valid, "sample.change")["assembly"], "bound");
    assert_eq!(
        describe(&mut valid, "sample.dependent")["assembly"],
        "bound"
    );
    for (path, value) in [
        ("/effect/args", json!({})),
        ("/effect/args", json!({"id":"target","extra":"target"})),
        ("/effect/args/id", json!("actor")),
        ("/effect/target/goal", json!("/value/missing")),
        ("/effect/expected/before", json!("/value/reference")),
        ("/effect/presence", json!({"/value/reference":"/value/on"})),
        (
            "/result/properties/value/properties/on",
            json!({"type":"boolean","const":false}),
        ),
        (
            "/result/properties/value/properties/reference",
            json!({"type":"integer"}),
        ),
        (
            "/result/properties/scope",
            json!({"type":"object","additionalProperties":false,"properties":{}}),
        ),
        (
            "/result/properties/complete",
            json!({"type":"boolean","const":false}),
        ),
        ("/params/properties/id/maximum", json!(0)),
    ] {
        let (mut a, mut q) = (action.clone(), reader.clone());
        let spec = if path.starts_with("/effect") {
            &mut a
        } else {
            &mut q
        };
        *spec.pointer_mut(path).unwrap() = value;
        let mut d = build(a, q);
        let row = describe(&mut d, "sample.change");
        assert_eq!(row["implementation"], "implemented", "{path}");
        assert_eq!(row["diagnostic"], "invalid_effect", "{path} {row}");
        assert!(row.get("binding").is_none());
        assert_eq!(
            describe(&mut d, "sample.dependent")["diagnostic"],
            "missing_or_cyclic_dependency"
        );
        assert!(d.instance_action_capabilities().is_empty());
        assert_eq!(d.state().unwrap()["value"], 0);
    }
}

#[test]
fn assembly_conflicts_preserve_build_facts_in_both_registration_orders() {
    for before in [true, false] {
        let mut r = registry(
            ["active", "disabled", "absent", "clash"]
                .map(|id| definition("action", id))
                .to_vec(),
        );
        let conflict = |r: &mut Registry<Build>| {
            for id in ["active", "disabled", "absent"] {
                for value in [true, false] {
                    r.options(Kind::Action, id, "1.0", json!({"flag": value}));
                }
            }
        };
        if before {
            conflict(&mut r);
            r.disabled(Kind::Action, "clash", "1.0", "profile");
        }
        r.action("dnf.active", &["town"], write);
        r.disabled(Kind::Action, "disabled", "1.0", "profile");
        r.gap(Kind::Action, "absent", "1.0", Gap::Unsupported, "fixture");
        r.action("dnf.clash", &[], write);
        if !before {
            conflict(&mut r);
            r.disabled(Kind::Action, "clash", "1.0", "profile");
        }
        let mut d = ModuleDriver::new(client(0), r);
        assert!(d.instance_action_capabilities().is_empty());
        for (id, status) in [
            ("active", "implemented"),
            ("disabled", "implemented"),
            ("absent", "unsupported"),
            ("clash", "implemented"),
        ] {
            let row = describe(&mut d, id);
            assert_eq!(row["implementation"], status, "{row}");
            assert_eq!(row["assembly"], "failed");
            assert!(row.get("binding").is_none());
            let expected = if id == "clash" {
                "conflicting_registration"
            } else {
                "conflicting_options"
            };
            assert_eq!(row["diagnostic"], expected);
            let action = json!({"kind":format!("dnf.{id}"),"contractVersion":"1.0","args":{}});
            assert_eq!(d.act(action).unwrap_err().code, "assembly_failed");
        }
        assert_eq!(describe(&mut d, "active")["scenes"], json!(["town"]));
        assert_eq!(describe(&mut d, "absent")["evidence"], "fixture");
        assert!(describe(&mut d, "clash").get("reason").is_none());
        assert_eq!(d.state().unwrap()["value"], 0);
    }
}

#[test]
fn assembly_conflicting_claims_agree_only_if_every_registration_does() {
    for (claims, status) in [
        ("action action", "implemented"),
        ("action disabled action", "implemented"),
        ("absent absent", "unsupported"),
        ("action absent", "unknown"),
        ("absent action", "unknown"),
        ("action action absent action", "unknown"),
        ("absent action absent", "unknown"),
        ("absent pending absent", "unknown"),
        ("unproven absent absent", "unknown"),
        ("absent unproven absent", "unknown"),
        ("action action unproven", "unknown"),
    ] {
        let mut r = registry(vec![definition("action", "change")]);
        for claim in claims.split_ascii_whitespace() {
            match claim {
                "action" => r.action("dnf.change", &["town"], write),
                "disabled" => r.disabled(Kind::Action, "change", "1.0", "profile"),
                "absent" => r.gap(Kind::Action, "change", "1.0", Gap::Unsupported, "fixture"),
                "pending" => r.gap(
                    Kind::Action,
                    "change",
                    "1.0",
                    Gap::NotImplemented,
                    "fixture",
                ),
                "unproven" => r.gap(Kind::Action, "change", "1.0", Gap::Unsupported, " "),
                _ => unreachable!(),
            }
        }
        let mut d = ModuleDriver::new(client(0), r);
        let row = describe(&mut d, "change");
        assert_eq!(row["implementation"], status, "{claims} {row}");
        assert_eq!(row["diagnostic"], "conflicting_registration");
        assert_eq!(row["assembly"], "failed");
        assert!(row.get("binding").is_none());
        assert!(row.get("reason").is_none());
        assert_eq!(row.get("evidence").is_some(), status == "unsupported");
        assert!(d.instance_action_capabilities().is_empty());
    }
}

#[test]
fn assembly_sample_limits_cannot_erase_source_registration() {
    for before in [false, true] {
        let mut event = definition("event", "sample.observed");
        event["category"] = json!("sample");
        event["delivery"] = json!("sample");
        event["params"]["required"] = json!(["id"]);
        event["params"]["properties"] = json!({"id":{"type":"integer"}});
        let mut r = registry(vec![event]);
        let wrong_key = |r: &mut Registry<Build>| {
            r.limits(
                Kind::Event,
                "sample.observed",
                "1.0",
                json!({"other":{"maximum":3}}),
            );
        };
        if before {
            wrong_key(&mut r);
        }
        r.source("sample.observed", "sample", &[], |_, _| {
            panic!("bad source started")
        });
        if !before {
            wrong_key(&mut r);
        }
        let mut d = ModuleDriver::new(client(0), r);
        let row = describe(&mut d, "sample.observed");
        assert_eq!(row["implementation"], "implemented");
        assert_eq!(row["diagnostic"], "invalid_parameters");
        assert!(d.instance_event_kinds().is_empty());
    }
}

#[test]
fn change_sources_validate_every_fact_before_delivery_without_coalescing() {
    let mut row = definition("event", "sample.changed");
    row["category"] = "sample".into();
    row["delivery"] = "change".into();
    row["result"] = json!({"type":"object","required":["label","n"],
        "properties":{"label":{"type":"string"},"n":{"type":"integer"}}});
    let mut r = registry(vec![row]);
    r.limits(
        Kind::Event,
        "sample.changed",
        "1.0",
        json!({"label":{"enum":["active","paused"]}}),
    );
    r.scopes(
        Kind::Event,
        "sample.changed",
        "1.0",
        json!([
            {"match":{"label":"paused"},"implementation":"unsupported","evidence":"fixture"}
        ]),
    );
    r.source("sample.changed", "sample", &[], |_, inputs| {
        assert!(inputs.is_empty());
        vec![
            json!({"label":"active","n":1}),
            json!({"label":"active"}),
            json!({"label":"active","n":false}),
            json!({"label":"other","n":2}),
            json!({"label":"paused","n":3}),
            json!({"label":"active","n":1}),
            json!({"label":"active","n":4}),
        ]
    });
    let mut d = ModuleDriver::new(client(0), r);
    assert!(!d.event_is_sample("sample.changed"));
    let values: Vec<_> = d
        .poll()
        .into_iter()
        .map(|e| e.data["n"].as_u64().unwrap())
        .collect();
    assert_eq!(values, [1, 1, 4]);
}

#[test]
fn a_source_cannot_publish_another_targets_sample_or_malformed_baseline() {
    let mut item = definition("event", "sample.observed");
    item["category"] = "sample".into();
    item["delivery"] = "sample".into();
    item["params"]["properties"] = json!({"actor":{"type":"string"},"slot":{"type":"integer"}});
    item["params"]["required"] = json!(["actor"]);
    item["result"] =
        json!({"type":"object","required":["actor","n"],"properties":{"n":{"type":"integer"}}});
    struct Demand(Value);
    impl driver_api::EventDemand for Demand {
        fn targets(&self, _: &str) -> Vec<&Value> {
            vec![&self.0]
        }
    }
    let mut r = registry(vec![item]);
    r.scopes(
        Kind::Event,
        "sample.observed",
        "1.0",
        json!([{"match":{"slot":2},"implementation":"unsupported","evidence":"fixture"}]),
    );
    r.source("sample.observed", "sample", &[], |_, _| {
        vec![
            json!({"actor":"B","n":42}),
            json!({"actor":"A","n":"bad"}),
            json!({"actor":"A","n":3,"slot":2}),
            json!({"actor":"A","n":1}),
        ]
    });
    let mut d = ModuleDriver::new(client(0), r);
    let events = d.poll_with_demand(&Demand(json!({"actor":"A"})));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, json!({"actor":"A","n":1}));
}

#[test]
fn action_output_is_checked_after_immediate_and_deferred_delivery() {
    let typed = |id| {
        let mut row = definition("action", id);
        row["result"] = json!({"type":"object","required":["actionId","status"],"properties":{
            "actionId":{"type":"string"},"status":{"type":"string"},
            "detail":{"type":"object","properties":{"released":{"type":"boolean"}}}
        }});
        row
    };
    let mut r = registry(vec![typed("sample.change"), typed("sample.hold")]);
    r.action("dnf.sample.change", &[], write);
    r.deferred_action(
        "sample.hold",
        "1.0",
        ActionCapability {
            kind: "dnf.sample.hold",
            scenes: &[],
            transport: "example",
            evidence: ActionEvidence::DispatchOnly,
        },
        driver_dnf_core::DeferredAction {
            begin: |d, _| {
                d.client += 1;
                Ok(())
            },
            stop: None,
            holds_input: false,
            poll: |_| {
                Some(Ok(ActionOutcome {
                    status: ActionPhase::Dispatched,
                    detail: json!({"released": "unverified"}),
                }))
            },
        },
    );
    let mut d = ModuleDriver::new(client(0), r);
    let act = |kind| json!({"kind":kind,"contractVersion":"1.0","args":{}});
    assert_eq!(
        d.act(act("dnf.sample.change")).unwrap_err().code,
        "OUTCOME_UNKNOWN"
    );
    d.defer_action(&act("dnf.sample.hold")).unwrap().unwrap();
    assert_eq!(
        d.poll_action().unwrap().unwrap_err().code,
        "OUTCOME_UNKNOWN"
    );
    assert!(d.poll_action().is_none());
    assert_eq!(d.state().unwrap()["value"], 2);
}

#[test]
fn deferred_action_has_one_begin_one_stop_target_and_one_terminal_result() {
    let mut r = registry(vec![
        definition("action", "sample.hold"),
        definition("action", "sample.change"),
    ]);
    r.action("dnf.sample.change", &[], write);
    let cap = ActionCapability {
        kind: "dnf.hold_wire",
        scenes: &[],
        transport: "example",
        evidence: ActionEvidence::Observed,
    };
    r.deferred_action(
        "sample.hold",
        "1.0",
        cap,
        driver_dnf_core::DeferredAction {
            begin: |d, _| {
                d.client += 1;
                Ok(())
            },
            stop: Some(|d| {
                d.client += 10;
                true
            }),
            holds_input: true,
            poll: |d| {
                (d.client == 11).then(|| {
                    Ok(ActionOutcome {
                        status: ActionPhase::Observed,
                        detail: json!({"stopped":true,"released":true}),
                    })
                })
            },
        },
    );
    let mut d = ModuleDriver::new(client(0), r);
    let act = json!({"kind":"dnf.hold_wire","args":{},"contractVersion":"1.0"});
    let mut wrong = act.clone();
    wrong["contractVersion"] = "1.5".into();
    assert_eq!(
        d.defer_action(&wrong).unwrap().unwrap_err().code,
        "incompatible_contract"
    );
    assert!(d.action_holds_input(&act));
    assert_eq!(d.act(act.clone()).unwrap_err().code, "INCOMPATIBLE_API");
    assert_eq!(
        describe(&mut d, "sample.hold")["options"]["cancellable"],
        true
    );
    d.defer_action(&act).unwrap().unwrap();
    assert!(d.poll_action().is_none());
    assert_eq!(
        d.defer_action(&act).unwrap().unwrap_err().code,
        "ACTION_BUSY"
    );
    assert_eq!(
        d.act(json!({"kind":"dnf.sample.change","args":{},"contractVersion":"1.0"}))
            .unwrap_err()
            .code,
        "ACTION_BUSY"
    );
    assert!(!d.request_action_stop(&wrong));
    assert!(d.request_action_stop(&act));
    assert!(!d.request_action_stop(&act));
    assert_eq!(d.poll_action().unwrap().unwrap().detail["released"], true);
    assert!(d.poll_action().is_none());
    assert!(!d.request_action_stop(&act));
    assert_eq!(d.state().unwrap()["value"], 11);
}

#[test]
fn an_unknown_required_dependency_constraint_is_not_ignored() {
    let mut item = definition("action", "sample.change");
    item["requires"] = json!([{"type":"query","id":"sample.read","contractVersion":"1.0","options":{"mustBeSafe":true}}]);
    let mut r = registry(vec![item, definition("query", "sample.read")]);
    r.query("sample.read", &[], read);
    r.action("dnf.sample.change", &[], write);
    let mut d = ModuleDriver::new(client(0), r);
    assert_eq!(
        describe(&mut d, "sample.change")["diagnostic"],
        "invalid_dependency"
    );
    assert_eq!(query(&mut d, "sample.read").unwrap()["value"]["n"], 0);
}

struct DirectRoutes;

impl DriverV1 for DirectRoutes {
    fn info(&self) -> DriverInfo {
        let mut info = client(1).info;
        info.capabilities = vec![
            "state".into(),
            "act.direct".into(),
            "act.dnf.sample.change.flag".into(),
        ];
        info.extensions.push(driver_api::Extension {
            name: "direct".into(),
            version: ApiVersion::V1,
            params: json!({}),
            result: json!({}),
        });
        info
    }

    fn action_capabilities(&self) -> &'static [ActionCapability] {
        &[ActionCapability {
            kind: "direct",
            evidence: ActionEvidence::DispatchOnly,
            transport: "fixture",
            scenes: &[],
        }]
    }

    fn state(&mut self) -> DriverResult<Value> {
        Ok(json!({"state":"ok"}))
    }

    fn tree(&mut self, _: Option<&str>) -> DriverResult<Vec<driver_api::UiNode>> {
        Ok(vec![])
    }

    fn act(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        panic!("unregistered write")
    }

    fn defer_action(&mut self, _: &Value) -> Option<DriverResult<()>> {
        panic!("unregistered deferred write")
    }

    fn poll_action(&mut self) -> Option<DriverResult<ActionOutcome>> {
        panic!("unregistered poll")
    }

    fn request_action_stop(&mut self, _: &Value) -> bool {
        panic!("unregistered stop")
    }

    fn targeted_control(&self, _: &str) -> Option<(&'static str, &'static str)> {
        Some(("direct", "move"))
    }

    fn action_holds_input(&self, _: &Value) -> bool {
        true
    }

    fn action_log_target(&self, _: &Value) -> Option<(&'static str, Value)> {
        Some(("direct", json!("private")))
    }

    fn extension(&mut self, _: &str, _: Value) -> DriverResult<Value> {
        panic!("unregistered extension")
    }
}

#[test]
fn only_registered_routes_can_run_or_describe_actions() {
    let mut r = Registry::new();
    r.catalog(
        &json!({"schemaVersion":1,"contracts":[definition("action", "sample.change")]}).to_string(),
    );
    r.action("dnf.sample.change", &[], |_: &mut DirectRoutes, _| {
        Ok(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: Value::Null,
        })
    });
    let mut d = ModuleDriver::new(DirectRoutes, r);
    let info = d.info();
    assert_eq!(info.extensions.len(), 1);
    assert_eq!(info.extensions[0].name, "dnf.contracts");
    assert_eq!(
        info.capabilities,
        [
            "state",
            "act.dnf.sample.change.flag",
            "act.dnf.sample.change"
        ]
    );
    assert_eq!(d.instance_action_capabilities().len(), 1);
    assert!(d.action_capabilities().is_empty());
    assert!(!d.capability_supported("act.direct", API));
    assert!(!d.capability_supported("dnf.query", API));
    assert!(d.extension_is_write("direct", &json!({}), API).is_err());
    assert!(d.extension("direct", json!({})).is_err());
    assert!(d.targeted_control("direct").is_none());
    let direct = json!({"kind":"direct","contractVersion":"1.0","args":{}});
    assert!(d.validate_action(&direct, API).is_err());
    assert!(d.defer_action(&direct).is_none());
    assert!(d.poll_action().is_none());
    assert!(!d.action_holds_input(&direct));
    assert!(!d.request_action_stop(&direct));
    assert!(d.action_log_target(&direct).is_none());
    assert!(d.act(direct).is_err());
    assert_eq!(d.state().unwrap()["state"], "ok");
    let mut cmd = json!({"kind":"dnf.sample.change","contractVersion":"1.0","args":{}});
    assert!(d.action_holds_input(&cmd));
    assert_eq!(
        d.action_log_target(&cmd),
        Some(("dnf.sample.change", Value::Null))
    );
    d.act(cmd.clone()).unwrap();
    cmd["args"] = json!({"force":true});
    assert!(!d.action_holds_input(&cmd));
    assert!(d.act(cmd).is_err());
}

#[test]
fn reserved_extension_collision_disables_even_direct_writes() {
    for name in ["dnf.contracts", "dnf.query"] {
        let mut build = client(1);
        build.info.extensions.push(driver_api::Extension {
            name: name.into(),
            version: ApiVersion::V1,
            params: json!({}),
            result: json!({}),
        });
        let mut r = registry(vec![definition("action", "sample.change")]);
        r.action("dnf.sample.change", &[], write);
        let mut d = ModuleDriver::new(build, r);
        assert_eq!(d.diagnostics(), &["reserved_extension_collision"]);
        assert!(d.info().extensions.is_empty());
        assert!(d.instance_action_capabilities().is_empty());
        assert!(!d.capability_supported(name, API));
        assert!(d.extension(name, json!({})).is_err());
        let cmd = json!({"kind":"dnf.sample.change","contractVersion":"1.0","args":{}});
        assert!(d.validate_action(&cmd, API).is_err());
        assert!(d.action_log_target(&cmd).is_none());
        assert!(d.act(cmd).is_err());
        assert_eq!(d.state().unwrap()["value"], 1);
    }
}
