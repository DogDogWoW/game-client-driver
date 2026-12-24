use super::*;
use driver_api::{ActionPhase, DriverEvent, DriverInfo, DriverResult, Extension};
use tokio::io::{AsyncReadExt, DuplexStream};

#[derive(Default)]
struct Fixture {
    actions: Vec<ActionCapability>,
    events: Vec<&'static str>,
    writes: u32,
    stopping: bool,
    stops: u32,
    refuse_stop: bool,
    stop_detail: Option<Value>,
    state_reads: u32,
    epoch: u32,
    completed: Vec<String>,
    late_events: Vec<DriverEvent>,
}

impl DriverV1 for Fixture {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            driver: "fixture".into(),
            build: "test".into(),
            api: driver_api::DRIVER_API_VERSION,
            capabilities: vec!["act.adjust".into()],
            extensions: ["counter", "counter.detail"]
                .map(|name| Extension {
                    name: name.into(),
                    version: ApiVersion::V1,
                    params: json!({}),
                    result: json!({}),
                })
                .into(),
        }
    }

    fn instance_action_capabilities(&self) -> &[ActionCapability] {
        &self.actions
    }

    fn instance_event_kinds(&self) -> &[&'static str] {
        &self.events
    }

    fn poll_with_demand(&mut self, demand: &dyn EventDemand) -> Vec<DriverEvent> {
        let mut events = Vec::new();
        for kind in ["counter.changed", "counter.sample"] {
            events.extend(demand.targets(kind).into_iter().map(|target| {
                let mut data = target.clone();
                if let Some(interval) = demand.source_interval_ms(kind, target) {
                    data["requestedMs"] = json!(interval);
                }
                DriverEvent {
                    kind: kind.into(),
                    data,
                }
            }));
        }
        events
    }

    fn source_interval_supported(&self, kind: &str) -> bool {
        kind == "counter.sample"
    }

    fn event_is_sample(&self, kind: &str) -> bool {
        kind == "counter.fixed" || self.source_interval_supported(kind)
    }

    fn event_filter_allowed(&self, kind: &str, target: Option<&Value>) -> bool {
        match kind {
            "counter.sample" => target.is_some_and(|data| data["id"].is_u64()),
            "ui.modal_opened" => false, // The runtime owns this event.
            _ => true,
        }
    }

    fn capability_supported(&self, name: &str, api: ApiVersion) -> bool {
        !name.starts_with("ui.")
            && (api.minor >= 2
                || !matches!(name, "act.adjust" | "counter.detail" | "counter.changed"))
    }

    fn state(&mut self) -> DriverResult<Value> {
        self.state_reads += 1;
        let mut value = json!({"count":self.writes});
        if self.guard_queued_actions() {
            value["epoch"] = json!(self.epoch);
        }
        Ok(value)
    }

    fn guard_queued_actions(&self) -> bool {
        self.close_action().is_some()
    }
    fn close_action(&self) -> Option<(&'static str, &'static str)> {
        self.actions
            .iter()
            .find(|a| a.kind == "fixture.close")
            .map(|cap| (cap.kind, "1.0"))
    }
    fn control_scope(&self, snapshot: &Value) -> Value {
        json!([
            snapshot["scene"],
            snapshot["character"],
            snapshot["modal"],
            snapshot["epoch"]
        ])
    }
    fn action_progress(&self) -> Option<Value> {
        self.guard_queued_actions()
            .then(|| json!({"confirmed":1,"pending":2}))
    }
    fn action_holds_input(&self, action: &Value) -> bool {
        self.guard_queued_actions() && action["hold"] == true
    }

    fn tree(&mut self, _: Option<&str>) -> DriverResult<Vec<UiNode>> {
        Ok(vec![])
    }

    fn extension_is_write(&self, _: &str, args: &Value, _: ApiVersion) -> DriverResult<bool> {
        match args["op"].as_str() {
            Some("read") => Ok(false),
            Some("add") => Ok(true),
            _ => Err(error("INVALID_PARAMS", "Unknown operation")),
        }
    }

    fn extension_for_api(&mut self, _: &str, args: Value, api: ApiVersion) -> DriverResult<Value> {
        if args["op"] == "add" {
            self.writes += 1;
        }
        Ok(json!({"count":self.writes,"minor":api.minor}))
    }

    fn act(&mut self, action: Value) -> DriverResult<ActionOutcome> {
        if let Some(detail) = action.get("dispatchEvidence") {
            return Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: detail.clone(),
            });
        }
        if let Some(code) = action["error"].as_str() {
            return Err(error(code, "fixture error"));
        }
        if action["notExecuted"] == true {
            return Ok(ActionOutcome {
                status: ActionPhase::Rejected,
                detail: json!({"code":"TEST_REJECTION","notExecuted":true}),
            });
        }
        self.writes += 1;
        Ok(ActionOutcome {
            status: ActionPhase::Observed,
            detail: json!({"count":self.writes}),
        })
    }

    fn defer_action(&mut self, action: &Value) -> Option<DriverResult<()>> {
        (action["hold"] == true).then_some(Ok(()))
    }

    fn request_action_stop(&mut self, _: &Value) -> bool {
        self.stops += 1;
        if self.refuse_stop {
            return false;
        }
        self.stopping = true;
        true
    }

    fn action_completed(&mut self, id: &str, _: &ActionOutcome) {
        self.completed.push(id.to_owned());
    }

    fn take_completed_action_events(&mut self) -> Vec<DriverEvent> {
        std::mem::take(&mut self.late_events)
    }

    fn poll_action(&mut self) -> Option<DriverResult<ActionOutcome>> {
        std::mem::take(&mut self.stopping).then(|| {
            Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: self
                    .stop_detail
                    .take()
                    .unwrap_or_else(|| json!({"released":true})),
            })
        })
    }

    fn operation_log(&mut self, _: &Value) {}
}

fn fixture() -> DriverRuntime<Fixture> {
    DriverRuntime::start(Fixture {
        actions: vec![ActionCapability {
            kind: "adjust",
            evidence: ActionEvidence::Observed,
            transport: "fixture",
            scenes: &[],
        }],
        events: vec![
            "counter.changed",
            "counter.ready",
            "counter.sample",
            "counter.fixed",
        ],
        ..Fixture::default()
    })
}

fn request(method: &str, params: Value) -> Request {
    Request {
        request_id: "test".into(),
        method: method.into(),
        params,
    }
}

fn open(runtime: &mut Runtime<Fixture>, minor: u16) -> Value {
    runtime
        .handshake(
            &request(
                "session.open",
                json!({"apiVersions":[{"major":1,"minor":minor}]}),
            ),
            &mut None,
            &watch::channel(false).0,
        )
        .unwrap()
}

fn action_id() -> String {
    format!("{}:{}", unix_millis(), Uuid::new_v4())
}

fn sampled(runtime: &mut Runtime<Fixture>) -> Vec<Value> {
    let before = runtime.events.len();
    runtime.poll_driver();
    runtime
        .events
        .iter()
        .skip(before)
        .map(|(_, event)| event.data.clone())
        .collect()
}

#[tokio::test]
async fn demand_requires_an_explicit_kind_and_nonempty_object_on_api12() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    assert!(sampled(&mut runtime).is_empty());
    let old = open(&mut runtime, 1);
    let session = open(&mut runtime, 2);
    let mut cursor = 0;
    let selector = json!({"kinds":["counter.changed"],"data":{"id":1}});
    runtime
        .subscribe(
            old["sessionId"].as_str().unwrap(),
            &mut cursor,
            &request("events.subscribe", selector),
        )
        .unwrap();
    for filter in [
        json!({}),
        json!({"data":{"id":1}}),
        json!({"categories":["counter"],"data":{"id":1}}),
        json!({"kinds":["counter.ready"],"data":{"id":1}}),
        json!({"kinds":["counter.changed"]}),
        json!({"kinds":["counter.changed"],"data":{}}),
        json!({"kinds":["counter.changed"],"data":[1]}),
        json!({"kinds":["counter.changed"],"data":1}),
    ] {
        runtime
            .subscribe(
                session["sessionId"].as_str().unwrap(),
                &mut cursor,
                &request("events.subscribe", filter.clone()),
            )
            .unwrap();
        assert!(sampled(&mut runtime).is_empty(), "{filter}");
    }
    let filter = json!({"kinds":["counter.changed"],"data":{"id":2}});
    runtime
        .subscribe(
            session["sessionId"].as_str().unwrap(),
            &mut cursor,
            &request("events.subscribe", filter),
        )
        .unwrap();
    assert_eq!(sampled(&mut runtime), [json!({"id":2})]);
    runtime.publish("events.gap", json!({"sourceGap":true}));
    assert!(sampled(&mut runtime).is_empty());
}

#[tokio::test]
async fn demand_shares_targets_until_the_last_subscription_is_removed() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let first = open(&mut runtime, 2);
    let second = open(&mut runtime, 2);
    let a = first["sessionId"].as_str().unwrap();
    let b = second["sessionId"].as_str().unwrap();
    let mut cursor = 0;
    let shared = json!({"id":1,"room":3});
    let other = json!({"id":1,"room":4});
    for (id, filter) in [
        (a, json!({"kinds":["counter.changed"],"data":shared})),
        (
            b,
            json!({"subscriptionId":"one","kinds":["counter.changed"],"data":{"room":3,"id":1}}),
        ),
        (
            b,
            json!({"subscriptionId":"two","kinds":["counter.changed"],"data":other}),
        ),
    ] {
        runtime
            .subscribe(id, &mut cursor, &request("events.subscribe", filter))
            .unwrap();
    }
    let targets = sampled(&mut runtime);
    assert_eq!(targets.len(), 2);
    assert!(targets.contains(&shared) && targets.contains(&other));
    for (id, filter, expected) in [
        (b, json!({"subscriptionId":"two"}), vec![shared.clone()]),
        (a, json!({}), vec![shared]),
        (b, json!({"subscriptionId":"one"}), vec![]),
    ] {
        runtime
            .subscribe(id, &mut cursor, &request("events.unsubscribe", filter))
            .unwrap();
        assert_eq!(sampled(&mut runtime), expected);
    }
}

#[tokio::test]
async fn demand_survives_disconnect_and_resume_but_never_outlives_retention() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let mut session = open(&mut runtime, 2);
    let id = session["sessionId"].as_str().unwrap().to_owned();
    let target = json!({"id":7});
    let filter = json!({"subscriptionId":"test","kinds":["counter.changed"],"data":target});
    runtime
        .subscribe(&id, &mut 0, &request("events.subscribe", filter))
        .unwrap();
    // open() drops the test connection receiver. Pruning marks it disconnected.
    runtime.prune();
    assert!(runtime.sessions[&id].disconnected.is_some());
    assert_eq!(sampled(&mut runtime), [target.clone()]);
    session["subscriptionCursors"] = json!({"test":0});
    runtime
        .handshake(
            &request("session.resume", session),
            &mut None,
            &watch::channel(false).0,
        )
        .unwrap();
    assert_eq!(sampled(&mut runtime), [target]);
    runtime.sessions.get_mut(&id).unwrap().disconnected = Some(Instant::now() - RETENTION);
    // On-demand reads can poll between periodic cleanups.
    assert!(sampled(&mut runtime).is_empty());
    runtime.prune();
    assert!(!runtime.sessions.contains_key(&id));
}

#[tokio::test]
async fn sampling_ack_separates_replay_from_new_samples() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let session = open(&mut runtime, 2);
    let id = session["sessionId"].as_str().unwrap();
    let mut cursor = 0;
    for cap in session["eventCapabilities"].as_array().unwrap() {
        if cap["kind"] == "counter.sample" {
            assert_eq!(
                cap["sourceIntervalMs"],
                json!({"minimum":1,"maximum":60000})
            );
        } else {
            assert!(cap.get("sourceIntervalMs").is_none());
        }
    }
    runtime.publish("counter.sample", json!({"id":7}));
    runtime.publish("counter.changed", json!({"id":7}));
    let mut params =
        json!({"kinds":["counter.sample"],"data":{"id":7},"cursor":0,"sourceIntervalMs":1});
    let ack = runtime
        .subscribe(
            id,
            &mut cursor,
            &request("events.subscribe", params.clone()),
        )
        .unwrap();
    assert_eq!(ack["cursor"], 0);
    assert_eq!(ack["samplingReady"], false);
    assert_eq!(ack["samplingAfter"], 2);
    assert_eq!(ack["sourceIntervalMs"], 1);
    runtime.poll_driver();
    let replay = runtime.next_push(id, &mut cursor).unwrap().unwrap();
    assert_eq!(replay["eventSeq"], 1);
    let fresh = runtime.next_push(id, &mut cursor).unwrap().unwrap();
    assert_eq!(fresh["eventSeq"], 3);
    assert_eq!(fresh["data"]["requestedMs"], 1);

    params.as_object_mut().unwrap().remove("sourceIntervalMs");
    let ack = runtime
        .subscribe(id, &mut cursor, &request("events.subscribe", params))
        .unwrap();
    assert_eq!(ack["samplingAfter"], 3);
    assert_eq!(ack["samplingReady"], false);
    assert!(ack.get("sourceIntervalMs").is_none());
    let ordinary = runtime
        .subscribe(
            id,
            &mut cursor,
            &request("events.subscribe", json!({"kinds":["counter.changed"]})),
        )
        .unwrap();
    assert_eq!(ordinary, json!({"cursor":3,"kinds":["counter.changed"]}));
}

#[tokio::test]
async fn mixed_samples_and_resumed_subscriptions_use_a_new_publication_boundary() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let mut session = open(&mut runtime, 2);
    let id = session["sessionId"].as_str().unwrap().to_owned();
    let mut after = 0;
    runtime.publish("counter.sample", json!({"id":5}));
    let mixed = json!({"kinds":["counter.changed","counter.fixed","counter.sample"],
        "categories":["counter"],"data":{"id":5},"cursor":0});
    let ack = runtime
        .subscribe(&id, &mut after, &request("events.subscribe", mixed))
        .unwrap();
    assert_eq!(ack["samplingAfter"], 1);
    assert_eq!(ack["samplingReady"], false);
    assert!(ack.get("sourceIntervalMs").is_none());
    let named = json!({"subscriptionId":"sample","kind":"counter.sample",
        "data":{"id":5},"sourceIntervalMs":600,"cursor":0});
    let mut expected = runtime
        .subscribe(&id, &mut after, &request("events.subscribe", named))
        .unwrap();
    assert_eq!(expected["samplingAfter"], 1);
    runtime.publish("counter.changed", json!({"id":5}));
    runtime.publish("counter.sample", json!({"id":5}));
    session["subscriptionCursors"] = json!({"sample":0});
    let resumed = runtime
        .handshake(
            &request("session.resume", session),
            &mut None,
            &watch::channel(false).0,
        )
        .unwrap();
    expected["samplingAfter"] = json!(3);
    assert_eq!(resumed["subscriptionAcks"]["sample"], expected);
    assert_eq!(resumed["subscription"]["samplingReady"], false);
    assert_eq!(resumed["subscription"]["samplingAfter"], 3);
    assert_eq!(resumed["subscription"]["cursor"], 0);
    assert_eq!(
        runtime.next_push(&id, &mut after).unwrap().unwrap()["eventSeq"],
        1
    );
}

#[tokio::test]
async fn a_fixed_cadence_sample_has_a_freshness_boundary_but_no_adjustable_interval() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let session = open(&mut runtime, 2);
    let id = session["sessionId"].as_str().unwrap();
    let cap = session["eventCapabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|cap| cap["kind"] == "counter.fixed")
        .unwrap();
    assert_eq!(cap["delivery"], "sample");
    assert!(cap.get("sourceIntervalMs").is_none());
    runtime.publish("counter.fixed", json!({"id":1}));
    let mut cursor = 0;
    let mut params = json!({"kind":"counter.fixed","subscriptionId":"fixed","data":{"id":1}});
    let ack = runtime
        .subscribe(
            id,
            &mut cursor,
            &request("events.subscribe", params.clone()),
        )
        .unwrap();
    assert_eq!(ack["samplingReady"], false);
    assert_eq!(ack["samplingAfter"], 1);
    assert!(ack.get("sourceIntervalMs").is_none());
    params["sourceIntervalMs"] = json!(100);
    for invalid in [params, json!({"kind":"counter.fixed","data":{}})] {
        assert_eq!(
            runtime
                .subscribe(id, &mut cursor, &request("events.subscribe", invalid))
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
    }
    runtime.publish("counter.fixed", json!({"id":1}));
    let event = runtime.next_push(id, &mut cursor).unwrap().unwrap();
    assert_eq!(event["eventSeq"], 2);
    assert_eq!(event["subscriptionId"], "fixed");
    let replay = runtime
        .request(id, &request("events", json!({"cursor":0})))
        .unwrap();
    assert_eq!(replay["events"], json!([]));
}

#[tokio::test]
async fn source_intervals_require_one_supported_target_and_never_change_read_filters() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let old = open(&mut runtime, 1);
    let session = open(&mut runtime, 2);
    let id = session["sessionId"].as_str().unwrap();
    let mut cursor = 0;
    let valid = json!({"kinds":["counter.sample"],"data":{"id":7},"sourceIntervalMs":60000});
    assert_eq!(
        runtime
            .subscribe(
                old["sessionId"].as_str().unwrap(),
                &mut cursor,
                &request("events.subscribe", valid.clone())
            )
            .unwrap_err()
            .code,
        "INCOMPATIBLE_API"
    );
    runtime
        .subscribe(id, &mut cursor, &request("events.subscribe", valid.clone()))
        .unwrap();
    for mut params in [
        json!({}),
        json!({"categories":["counter"],"data":{"id":7}}),
        json!({"kinds":["counter.sample"],"categories":["counter"],"data":{"id":7}}),
        json!({"kinds":["counter.sample","counter.changed"],"data":{"id":7}}),
        json!({"kinds":["counter.sample"]}),
        json!({"kinds":["counter.sample"],"data":{}}),
        json!({"kinds":["counter.sample"],"data":{"id":"7"}}),
        json!({"kinds":["counter.changed"],"data":{"id":7}}),
        json!({"kinds":["ui.modal_opened"],"data":{"id":7}}),
        json!({"kinds":["missing"],"data":{"id":7}}),
    ] {
        params["sourceIntervalMs"] = json!(100);
        assert_eq!(
            runtime
                .subscribe(id, &mut cursor, &request("events.subscribe", params))
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
    }
    for ms in [
        json!(0),
        json!(-1),
        json!(60001),
        json!("5"),
        json!(1.5),
        json!(null),
    ] {
        let mut bad = valid.clone();
        bad["sourceIntervalMs"] = ms;
        assert_eq!(
            runtime
                .subscribe(id, &mut cursor, &request("events.subscribe", bad))
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
    }
    assert_eq!(
        runtime
            .subscribe(
                id,
                &mut cursor,
                &request("events.unsubscribe", valid.clone())
            )
            .unwrap_err()
            .code,
        "INVALID_PARAMS"
    );
    let mut read = valid;
    read["cursor"] = json!(0);
    read["timeoutMs"] = json!(0);
    for method in ["events", "events.recent"] {
        assert_eq!(
            runtime
                .request(id, &request(method, read.clone()))
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
    }
    // Rejected filters cannot overwrite the previous live subscription.
    assert_eq!(sampled(&mut runtime), [json!({"id":7,"requestedMs":60000})]);
    drop(runtime);
    for params in [
        read.clone(),
        json!({"cursor":0,"timeoutMs":0,"sequence":[read]}),
    ] {
        assert_eq!(
            wait(state.0.clone(), params, AGENT_API_VERSION)
                .await
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
    }
}

#[tokio::test]
async fn demand_uses_fastest_interval_per_target_across_resume_cancel_and_expiry() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let a = open(&mut runtime, 2);
    let mut b = open(&mut runtime, 2);
    let first = a["sessionId"].as_str().unwrap();
    let second = b["sessionId"].as_str().unwrap().to_owned();
    for (session, params) in [
        (
            first,
            json!({"kind":"counter.sample","data":{"id":6},"sourceIntervalMs":500}),
        ),
        (
            first,
            json!({"subscriptionId":"other","kind":"counter.sample","data":{"id":7},"sourceIntervalMs":30}),
        ),
        (
            &second,
            json!({"subscriptionId":"fast","kind":"counter.sample","data":{"id":6},"sourceIntervalMs":150}),
        ),
        (
            &second,
            json!({"subscriptionId":"full","kind":"counter.sample","data":{"id":6}}),
        ),
    ] {
        runtime
            .subscribe(session, &mut 0, &request("events.subscribe", params))
            .unwrap();
    }
    let check = |runtime: &mut Runtime<Fixture>, expected: Value| {
        let items = sampled(runtime);
        assert_eq!(items.len(), 2);
        assert!(items.contains(&json!({"id":7,"requestedMs":30})));
        assert!(items.contains(&expected));
    };
    check(&mut runtime, json!({"id":6}));
    runtime
        .subscribe(
            &second,
            &mut 0,
            &request("events.unsubscribe", json!({"subscriptionId":"full"})),
        )
        .unwrap();
    runtime.prune();
    check(&mut runtime, json!({"id":6,"requestedMs":150}));
    b["subscriptionCursors"] = json!({"fast":0});
    runtime
        .handshake(
            &request("session.resume", b),
            &mut None,
            &watch::channel(false).0,
        )
        .unwrap();
    check(&mut runtime, json!({"id":6,"requestedMs":150}));
    runtime.sessions.get_mut(&second).unwrap().disconnected = Some(Instant::now() - RETENTION);
    check(&mut runtime, json!({"id":6,"requestedMs":500}));
    runtime.publish("events.gap", json!({"sourceGap":true}));
    assert!(sampled(&mut runtime).is_empty());
}

#[tokio::test]
async fn deferred_status_survives_id_expiry_for_its_resumed_owner_only() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let session = open(&mut runtime, 2);
    let owner = session["sessionId"].as_str().unwrap();
    let other = open(&mut runtime, 2);
    let other = other["sessionId"].as_str().unwrap();
    let issued = unix_millis();
    let action = format!("{issued}:{}", Uuid::new_v4());
    let send = request(
        "act",
        json!({"actionId":action,"action":{"kind":"adjust","hold":true},"waitFor":"accepted"}),
    );
    let status = request("action.status", json!({"actionId":action}));
    runtime.request(owner, &send).unwrap();
    runtime.arm_queued_action(&action);
    runtime.poll_action();
    let now = issued + RETENTION.as_millis() * 2;
    runtime.action_now(now);
    runtime.prune();
    runtime
        .handshake(
            &request("session.resume", session.clone()),
            &mut None,
            &watch::channel(false).0,
        )
        .unwrap();
    assert_eq!(
        runtime.request(owner, &status).unwrap()["detail"]["stage"],
        "executing"
    );
    assert_eq!(
        runtime.request(other, &status).unwrap_err().code,
        "ACTION_EXPIRED"
    );
    assert_eq!(
        runtime.request(owner, &send).unwrap_err().code,
        "ACTION_EXPIRED"
    );
    let stop = || {
        request(
            "act",
            json!({"actionId":format!("{now}:{}", Uuid::new_v4()),
            "action":{"kind":"stop_action","targetActionId":action}}),
        )
    };
    assert_eq!(
        runtime.request(other, &stop()).unwrap_err().code,
        "ACTION_NOT_PENDING"
    );
    assert!(!runtime.driver.stopping);
    runtime.request(owner, &stop()).unwrap();
    assert_eq!(
        runtime.request(owner, &status).unwrap()["detail"]["stopRequested"],
        true
    );
    runtime.poll_action();

    // A wall-clock jump cannot consume the post-completion window. Moving it
    // back must not reopen submission, with or without the retained receipt.
    runtime.action_now(now + RETENTION.as_millis());
    runtime.prune();
    assert_eq!(
        runtime.request(owner, &status).unwrap()["detail"]["released"],
        true
    );
    assert_eq!(
        runtime.request(other, &status).unwrap_err().code,
        "ACTION_EXPIRED"
    );
    assert_eq!(
        runtime.request(owner, &send).unwrap_err().code,
        "ACTION_EXPIRED"
    );
    let receipt = runtime
        .actions
        .get_mut(&action)
        .unwrap()
        .deferred_receipt
        .as_mut()
        .unwrap();
    receipt.1 -= RETENTION;
    assert_eq!(
        runtime.request(owner, &status).unwrap_err().code,
        "ACTION_EXPIRED"
    );
    runtime.prune();
    assert!(!runtime.actions.contains_key(&action));
    assert_eq!(
        runtime.request(owner, &status).unwrap_err().code,
        "ACTION_EXPIRED"
    );
    assert_eq!(
        runtime.request(owner, &send).unwrap_err().code,
        "ACTION_EXPIRED"
    );
    assert!(runtime.active_action(&action).is_none());
}

#[tokio::test]
async fn accepted_only_and_immediate_actions_keep_the_original_expiry_window() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let session = open(&mut runtime, 2);
    let owner = session["sessionId"].as_str().unwrap();
    let immediate = action_id();
    let queued = action_id();
    let never_seen = action_id();
    let send = |id: &str| {
        request(
            "act",
            json!({"actionId":id,"action":{"kind":"adjust","hold":id == queued},"waitFor":"accepted"}),
        )
    };
    runtime.request(owner, &send(&immediate)).unwrap();
    runtime.arm_queued_action(&immediate);
    runtime.poll_action();
    runtime.request(owner, &send(&queued)).unwrap();
    runtime.action_now(unix_millis() + RETENTION.as_millis());
    for action in [&immediate, &queued, &never_seen] {
        let status = request("action.status", json!({"actionId":action}));
        assert_eq!(
            runtime.request(owner, &status).unwrap_err().code,
            "ACTION_EXPIRED"
        );
        assert_eq!(
            runtime.request(owner, &send(action)).unwrap_err().code,
            "ACTION_EXPIRED"
        );
    }
    runtime.prune();
    assert_eq!(runtime.actions.len(), 1);
    runtime.arm_queued_action(&queued);
    runtime.poll_action();
    let rejected = runtime.actions[&queued].reply.as_ref().unwrap();
    assert_eq!(rejected["detail"]["code"], "ACTION_EXPIRED");
    assert_eq!(rejected["detail"]["notExecuted"], true);
    assert_eq!(runtime.driver.writes, 1);
    runtime.prune();
    assert!(runtime.actions.is_empty());
}

#[tokio::test]
async fn disconnect_expiry_keeps_only_the_running_and_recently_completed_owner() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let session = open(&mut runtime, 2);
    let owner = session["sessionId"].as_str().unwrap();
    let other = open(&mut runtime, 2);
    let other = other["sessionId"].as_str().unwrap();
    let action = action_id();
    runtime
        .subscribe(
            owner,
            &mut 0,
            &request(
                "events.subscribe",
                json!({"kind":"counter.sample","subscriptionId":"old","data":{"id":2}}),
            ),
        )
        .unwrap();
    runtime
        .request(
            owner,
            &request(
                "act",
                json!({"actionId":action,
        "waitFor":"accepted","action":{"kind":"adjust","hold":true}}),
            ),
        )
        .unwrap();
    runtime.arm_queued_action(&action);
    runtime.poll_action();
    for id in [owner, other] {
        runtime.sessions.get_mut(id).unwrap().disconnected = Some(Instant::now() - RETENTION);
    }
    runtime.prune();
    assert!(!runtime.sessions.contains_key(other));
    assert!(runtime.sessions.contains_key(owner));
    assert!(sampled(&mut runtime).is_empty());
    let mut wrong = session.clone();
    wrong["resumeToken"] = json!("not-the-owner");
    let resume = |runtime: &mut Runtime<Fixture>, params: Value| {
        runtime.handshake(
            &request("session.resume", params),
            &mut None,
            &watch::channel(false).0,
        )
    };
    assert_eq!(
        resume(&mut runtime, wrong).unwrap_err().code,
        "INVALID_RESUME_TOKEN"
    );
    resume(&mut runtime, session.clone()).unwrap();
    runtime
        .request(
            owner,
            &request(
                "act",
                json!({"actionId":action_id(),
        "action":{"kind":"stop_action","targetActionId":action}}),
            ),
        )
        .unwrap();
    runtime.sessions.get_mut(owner).unwrap().disconnected = Some(Instant::now() - RETENTION);
    runtime.poll_action();
    runtime.prune();
    resume(&mut runtime, session.clone()).unwrap();
    let status = request("action.status", json!({"actionId":action}));
    assert_eq!(
        runtime.request(owner, &status).unwrap()["detail"]["released"],
        true
    );
    runtime.sessions.get_mut(owner).unwrap().disconnected = Some(Instant::now() - RETENTION);
    runtime
        .actions
        .get_mut(&action)
        .unwrap()
        .deferred_receipt
        .as_mut()
        .unwrap()
        .1 -= RETENTION;
    runtime.prune();
    assert!(!runtime.sessions.contains_key(owner));
}

fn fill_receipts(runtime: &mut Runtime<Fixture>) {
    let now = unix_millis();
    for n in runtime.actions.len()..MAX_ACTIONS {
        runtime.actions.insert(
            n.to_string(),
            ActionRecord {
                issued: now,
                body: Value::Null,
                supersedes: None,
                reply: Ok(Value::Null),
                deferred_receipt: None,
            },
        );
    }
    assert_eq!(runtime.actions.len(), MAX_ACTIONS);
}

#[tokio::test]
async fn full_receipt_table_allows_only_an_owned_stop_without_eviction_or_duplicate_dispatch() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let session = open(&mut runtime, 2);
    let owner = session["sessionId"].as_str().unwrap();
    let other = open(&mut runtime, 2);
    let other = other["sessionId"].as_str().unwrap();
    let action = action_id();
    runtime
        .request(
            owner,
            &request(
                "act",
                json!({"actionId":action,
        "waitFor":"accepted","action":{"kind":"adjust","hold":true}}),
            ),
        )
        .unwrap();
    runtime.arm_queued_action(&action);
    runtime.poll_action();
    fill_receipts(&mut runtime);
    let stop = || {
        request(
            "act",
            json!({"actionId":action_id(),
        "action":{"kind":"stop_action","targetActionId":action}}),
        )
    };
    assert_eq!(
        runtime.request(other, &stop()).unwrap_err().code,
        "ACTION_NOT_PENDING"
    );
    assert_eq!(runtime.actions.len(), MAX_ACTIONS);
    assert_eq!(runtime.driver.stops, 0);
    let control = stop();
    let response = runtime.request(owner, &control).unwrap();
    assert_eq!(response["detail"]["stopRequested"], true);
    assert_eq!(runtime.request(owner, &control).unwrap(), response);
    assert_eq!(
        runtime.request(owner, &stop()).unwrap_err().code,
        "ACTION_LIMIT"
    );
    assert_eq!(runtime.actions.len(), MAX_ACTIONS + 1);
    runtime.poll_action();
    let status = request("action.status", json!({"actionId":action}));
    let terminal = runtime.request(owner, &status).unwrap();
    assert_eq!(terminal["detail"]["released"], true);
    assert_eq!(runtime.request(owner, &control).unwrap(), response);
    assert_eq!(runtime.request(owner, &status).unwrap(), terminal);
    assert_eq!(runtime.driver.stops, 1);
}

#[tokio::test]
async fn refused_stop_cannot_exhaust_the_replacements_slot_and_expiry_restores_capacity() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let session = open(&mut runtime, 2);
    let owner = session["sessionId"].as_str().unwrap();
    runtime.read_state().unwrap();
    let first = action_id();
    let next = action_id();
    let mut action =
        json!({"actionId":first,"waitFor":"accepted","action":{"kind":"adjust","hold":true}});
    runtime
        .request(owner, &request("act", action.clone()))
        .unwrap();
    runtime.arm_queued_action(&first);
    runtime.poll_action();
    runtime.driver.refuse_stop = true;
    action["actionId"] = json!(next);
    action["supersedesActionId"] = json!(first);
    runtime.request(owner, &request("act", action)).unwrap();
    runtime.arm_queued_action(&next);
    fill_receipts(&mut runtime);
    let stop = |id: &str| {
        request(
            "act",
            json!({"actionId":action_id(),"action":{"kind":"stop_action","targetActionId":id}}),
        )
    };
    let denied = stop(&first);
    for _ in 0..2 {
        assert_eq!(
            runtime.request(owner, &denied).unwrap_err().code,
            "ACTION_NOT_CANCELLABLE"
        );
    }
    assert_eq!(
        runtime.request(owner, &stop(&first)).unwrap_err().code,
        "ACTION_LIMIT"
    );
    assert_eq!(runtime.driver.stops, 2); // replacement request, then the single explicit attempt
    assert_eq!(runtime.actions.len(), MAX_ACTIONS + 1);
    runtime.driver.refuse_stop = false;
    runtime.driver.stopping = true; // the predecessor finishes independently
    runtime.poll_action();
    assert_eq!(runtime.pending_action.as_ref().unwrap().id, next);
    let control = stop(&next);
    assert_eq!(
        runtime.request(owner, &control).unwrap()["detail"]["stopRequested"],
        true
    );
    assert_eq!(runtime.actions.len(), MAX_ACTIONS + STOP_RESERVE);
    runtime.poll_action();
    assert_eq!(runtime.driver.stops, 3);
    let now = runtime.action_now(unix_millis() + RETENTION.as_millis());
    runtime.prune();
    assert_eq!(runtime.actions.len(), 2); // both deferred receipts remain owner-queryable
    assert_eq!(
        runtime.request(owner, &control).unwrap_err().code,
        "ACTION_EXPIRED"
    );
    let id = format!("{now}:{}", Uuid::new_v4());
    runtime
        .request(
            owner,
            &request("act", json!({"actionId":id,"action":{"kind":"adjust"}})),
        )
        .unwrap();
    assert_eq!(runtime.driver.writes, 1);
}

#[tokio::test]
async fn conflicting_dispatch_preserves_evidence_without_completing_or_replaying_success() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let session = open(&mut runtime, 2);
    let owner = session["sessionId"].as_str().unwrap();
    for detail in [
        json!({"notExecuted":true}),
        json!({"dispatched":false}),
        json!({"code":"not_dispatched"}),
    ] {
        let id = action_id();
        let send = request(
            "act",
            json!({"actionId":id,"action":{"kind":"adjust","dispatchEvidence":detail}}),
        );
        let result = runtime.request(owner, &send).unwrap();
        assert_eq!(
            result,
            json!({"actionId":id,"status":"dispatched","detail":detail})
        );
        assert_eq!(
            runtime
                .request(owner, &request("action.status", json!({"actionId":id})))
                .unwrap(),
            result
        );
        let event = &runtime.events.back().unwrap().1;
        assert_eq!(event.kind, "action.failed");
        assert_eq!(event.data["code"], "OUTCOME_UNKNOWN");
        assert_eq!(event.data["receipt"], result);
        runtime.driver.late_events.push(DriverEvent {
            kind: "counter.changed".into(),
            data: json!({"actionId":id}),
        });
    }
    runtime.poll_action();
    assert!(runtime.driver.completed.is_empty());
    assert!(!runtime
        .events
        .iter()
        .any(|(_, event)| event.kind == "counter.changed"));
    let normal = runtime
        .request(
            owner,
            &request(
                "act",
                json!({"actionId":action_id(),"action":{"kind":"adjust"}}),
            ),
        )
        .unwrap();
    assert_eq!(normal["status"], "observed");
    assert_eq!(runtime.driver.completed.len(), 1);
}

#[tokio::test]
async fn not_dispatched_receipts_replay_without_correlating_late_success_events() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let session = open(&mut runtime, 2);
    let owner = session["sessionId"].as_str().unwrap();
    for (body, expected) in [
        (
            json!({"kind":"adjust","error":"not_dispatched"}),
            "action.rejected",
        ),
        (
            json!({"kind":"adjust","notExecuted":true}),
            "action.rejected",
        ),
        (
            json!({"kind":"adjust","error":"OUTCOME_UNKNOWN"}),
            "action.failed",
        ),
    ] {
        let id = action_id();
        let send = request("act", json!({"actionId":id,"action":body}));
        let reply = runtime.request(owner, &send);
        assert_eq!(runtime.request(owner, &send), reply);
        assert_eq!(
            runtime.request(owner, &request("action.status", json!({"actionId":id}))),
            reply
        );
        let event = &runtime.events.back().unwrap().1;
        assert_eq!(event.kind, expected);
        assert_eq!(
            event.data["detail"]["notExecuted"] == true,
            expected == "action.rejected"
        );
        runtime.driver.late_events.push(DriverEvent {
            kind: "counter.changed".into(),
            data: json!({"actionId":id}),
        });
    }
    runtime.poll_action();
    assert_eq!(runtime.driver.writes, 0);
    assert!(runtime.driver.completed.is_empty());
    assert!(!runtime
        .events
        .iter()
        .any(|(_, event)| event.kind == "counter.changed"));
}

#[tokio::test]
async fn terminal_source_gap_still_allows_status_and_owned_stop() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let session = open(&mut runtime, 2);
    let id = session["sessionId"].as_str().unwrap();
    let action = action_id();
    let send = request(
        "act",
        json!({"actionId":action,"action":{"kind":"adjust","hold":true},"waitFor":"accepted"}),
    );
    let status = request("action.status", json!({"actionId":action}));
    let stop = request(
        "act",
        json!({"actionId":action_id(),"action":{"kind":"stop_action","targetActionId":action}}),
    );
    runtime.request(id, &send).unwrap();
    runtime.arm_queued_action(&action);
    runtime.poll_action();
    runtime.publish("events.gap", json!({"sourceGap":true}));
    assert_eq!(
        runtime.request(id, &status).unwrap()["detail"]["stage"],
        "executing"
    );
    assert_eq!(
        runtime.request(id, &stop).unwrap()["detail"]["stopRequested"],
        true
    );
    runtime.poll_action();
    assert_eq!(
        runtime.request(id, &status).unwrap()["detail"]["released"],
        true
    );
}

#[tokio::test]
async fn sample_delivery_checks_each_filter_for_push_replay_and_wait() {
    let state = fixture();
    let exact = json!({"kinds":["counter.sample"],"data":{"id":7}});
    let category = json!({"categories":["counter"],"kinds":["counter.ready"],"data":{"id":7}});
    {
        let mut runtime = state.0.lock().await;
        let first = open(&mut runtime, 2);
        let second = open(&mut runtime, 2);
        let a = first["sessionId"].as_str().unwrap();
        let b = second["sessionId"].as_str().unwrap();
        let (mut left, mut right) = (0, 0);
        for invalid in [
            json!({"kinds":["counter.sample"]}),
            json!({"kinds":["counter.sample"],"data":{"wrong":7}}),
        ] {
            assert_eq!(
                runtime
                    .subscribe(a, &mut left, &request("events.subscribe", invalid))
                    .unwrap_err()
                    .code,
                "INVALID_PARAMS"
            );
        }
        for (id, cursor, filter) in [(a, &mut left, exact.clone()), (b, &mut right, json!({}))] {
            runtime
                .subscribe(id, cursor, &request("events.subscribe", filter))
                .unwrap();
        }
        for (id, cursor, mut filter) in [
            (a, &mut left, exact.clone()),
            (b, &mut right, category.clone()),
        ] {
            filter["subscriptionId"] = json!("named");
            runtime
                .subscribe(id, cursor, &request("events.subscribe", filter))
                .unwrap();
        }
        assert_eq!(sampled(&mut runtime), [json!({"id":7})]);
        let first = runtime.next_push(a, &mut left).unwrap().unwrap();
        assert_eq!(first["kind"], "counter.sample");
        assert!(first["subscriptionId"].is_null());
        assert_eq!(
            runtime.next_push(a, &mut left).unwrap().unwrap()["subscriptionId"],
            "named"
        );
        assert!(runtime.next_push(b, &mut right).unwrap().is_none());
        for method in ["events", "events.recent"] {
            for (mut filter, visible) in [
                (json!({}), false),
                (category.clone(), false),
                (json!({"kinds":["counter.sample"],"data":{"id":8}}), false),
                (exact.clone(), true),
            ] {
                filter["cursor"] = json!(0);
                let reply = runtime.request(b, &request(method, filter)).unwrap();
                assert_eq!(
                    !reply["events"].as_array().unwrap().is_empty(),
                    visible,
                    "{method}"
                );
            }
        }
        runtime.publish("ui.modal_opened", json!({}));
        assert_eq!(
            runtime.next_push(b, &mut right).unwrap().unwrap()["kind"],
            "ui.modal_opened"
        );
    }
    for (mut step, visible) in [(category, false), (exact, true)] {
        let sequence = json!({"cursor":0,"timeoutMs":0,"sequence":[step]});
        let result = wait(state.0.clone(), sequence, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(result["matched"], visible);
        step["cursor"] = json!(0);
        step["timeoutMs"] = json!(0);
        let result = wait(state.0.clone(), step, AGENT_API_VERSION)
            .await
            .unwrap();
        assert_eq!(result["event"]["kind"] == "counter.sample", visible);
    }
}

#[tokio::test]
async fn sample_wait_and_sequence_register_and_release_without_a_subscription() {
    let state = fixture();
    for params in [
        json!({"cursor":0,"kind":"counter.sample"}),
        json!({"cursor":0,"sequence":[{"kind":"counter.sample","data":{"id":7}},
            {"kind":"counter.sample","data":{"id":"invalid"}}]}),
    ] {
        assert_eq!(
            wait(state.0.clone(), params, AGENT_API_VERSION)
                .await
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
        assert!(state.0.lock().await.wait_demands.is_empty());
    }
    let params = json!({"cursor":0,"kind":"counter.sample","data":{"id":7}});
    let first = wait(state.0.clone(), params, AGENT_API_VERSION);
    tokio::pin!(first);
    tokio::select! {
        biased;
        result = &mut first => panic!("wait ended early: {result:?}"),
        _ = std::future::ready(()) => {}
    }
    {
        let mut runtime = state.0.lock().await;
        assert_eq!(sampled(&mut runtime), [json!({"id":7})]);
    }
    let reply = first.await.unwrap();
    let cursor = reply["event"]["eventSeq"].as_u64().unwrap();
    assert_eq!(reply["event"]["data"]["id"], 7);
    {
        let mut runtime = state.0.lock().await;
        assert!(sampled(&mut runtime).is_empty());
    }
    let sequence = wait(
        state.0.clone(),
        json!({"cursor":cursor,"data":{"id":8},
        "sequence":[{"kind":"counter.sample"},{"kind":"counter.sample"}]}),
        AGENT_API_VERSION,
    );
    tokio::pin!(sequence);
    tokio::select! {
        biased;
        result = &mut sequence => panic!("sequence ended early: {result:?}"),
        _ = std::future::ready(()) => {}
    }
    {
        let mut runtime = state.0.lock().await;
        for _ in 0..2 {
            assert_eq!(sampled(&mut runtime), [json!({"id":8})]);
        }
    }
    let reply = sequence.await.unwrap();
    assert_eq!(reply["matched"], true);
    assert_eq!(reply["events"].as_array().unwrap().len(), 2);
    let mut runtime = state.0.lock().await;
    assert!(sampled(&mut runtime).is_empty());
    assert!(runtime.wait_demands.is_empty());
}

#[tokio::test]
async fn cancelled_and_timed_out_waits_restore_persistent_sample_cadence() {
    let state = fixture();
    let filter = json!({"kind":"counter.sample","data":{"id":7},"cursor":0});
    {
        let mut runtime = state.0.lock().await;
        let session = open(&mut runtime, 2);
        let owner = session["sessionId"].as_str().unwrap();
        let mut persistent = filter.clone();
        persistent["sourceIntervalMs"] = json!(333);
        runtime
            .subscribe(owner, &mut 0, &request("events.subscribe", persistent))
            .unwrap();
    }
    {
        let waiting = wait(state.0.clone(), filter, AGENT_API_VERSION);
        tokio::pin!(waiting);
        tokio::select! {
            biased;
            result = &mut waiting => panic!("wait ended early: {result:?}"),
            _ = std::future::ready(()) => {}
        }
        let mut runtime = state.0.lock().await;
        assert_eq!(sampled(&mut runtime), [json!({"id":7})]);
        // Drop the waiting future while the matching sample is still unread.
    }
    for params in [
        json!({"cursor":0,"kind":"counter.sample","data":{"id":8},"timeoutMs":0}),
        json!({"cursor":0,"sequence":[{"kind":"counter.sample","data":{"id":8}}],"timeoutMs":0}),
    ] {
        wait(state.0.clone(), params, AGENT_API_VERSION)
            .await
            .unwrap();
        let mut runtime = state.0.lock().await;
        assert_eq!(sampled(&mut runtime), [json!({"id":7,"requestedMs":333})]);
        assert!(runtime.wait_demands.is_empty());
    }
}

#[tokio::test]
async fn discovery_and_dispatch_use_the_same_instance_and_session() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let old = open(&mut runtime, 1);
    let current = open(&mut runtime, 2);
    let id = old["sessionId"].as_str().unwrap();
    let new_id = current["sessionId"].as_str().unwrap();
    assert_eq!(old["extensions"].as_array().unwrap().len(), 1);
    assert_eq!(current["extensions"].as_array().unwrap().len(), 2);
    assert_eq!(current["actionCapabilities"][0]["kind"], "adjust");
    assert!(current["eventKinds"]
        .as_array()
        .unwrap()
        .contains(&json!("counter.changed")));
    assert!(!old["eventKinds"]
        .as_array()
        .unwrap()
        .contains(&json!("counter.changed")));
    for session in [&old, &current] {
        assert!(session["eventKinds"]
            .as_array()
            .unwrap()
            .contains(&json!("ui.modal_opened")));
        let info = runtime
            .request(
                session["sessionId"].as_str().unwrap(),
                &request("info", json!({})),
            )
            .unwrap();
        for key in [
            "capabilities",
            "extensions",
            "eventKinds",
            "actionCapabilities",
            "eventCapabilities",
        ] {
            assert_eq!(session[key], info[key]);
        }
    }
    let detail = request(
        "extension",
        json!({"name":"counter.detail","args":{"op":"read"}}),
    );
    assert_eq!(
        runtime.request(id, &detail).unwrap_err().code,
        "INCOMPATIBLE_API"
    );
    assert_eq!(runtime.request(new_id, &detail).unwrap()["minor"], 2);
    let action = request(
        "act",
        json!({"actionId":action_id(),"action":{"kind":"adjust"}}),
    );
    assert_eq!(
        runtime.request(id, &action).unwrap_err().code,
        "INCOMPATIBLE_API"
    );
    assert_eq!(runtime.driver.writes, 0);
    let mut cursor = 0;
    runtime
        .subscribe(
            id,
            &mut cursor,
            &request(
                "events.subscribe",
                json!({"kinds":["counter.changed","counter.ready"]}),
            ),
        )
        .unwrap();
    runtime.publish("counter.changed", json!({}));
    runtime.publish("counter.ready", json!({}));
    assert_eq!(
        runtime.next_push(id, &mut cursor).unwrap().unwrap()["kind"],
        "counter.ready"
    );
    let replay = request("events", json!({"cursor":0}));
    assert_eq!(
        runtime.request(id, &replay).unwrap()["events"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        runtime.request(new_id, &replay).unwrap()["events"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn mixed_extension_respects_queued_and_pending_actions_across_sessions() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let owner = open(&mut runtime, 2);
    let other = open(&mut runtime, 1);
    let owner = owner["sessionId"].as_str().unwrap();
    let other = other["sessionId"].as_str().unwrap();
    let id = action_id();
    let submit = request(
        "act",
        json!({"actionId":id,"action":{"kind":"adjust","hold":true},"waitFor":"accepted"}),
    );
    let status = request("action.status", json!({"actionId":id}));
    let extension = |op: &str| request("extension", json!({"name":"counter","args":{"op":op}}));
    assert_eq!(
        runtime.request(owner, &submit).unwrap()["status"],
        "accepted"
    );
    for stage in ["queued", "executing"] {
        assert_eq!(
            runtime.request(owner, &status).unwrap()["detail"]["stage"],
            stage
        );
        assert_eq!(
            runtime.request(other, &status).unwrap_err().code,
            "OUTCOME_UNKNOWN"
        );
        for sid in [owner, other] {
            assert_eq!(
                runtime.request(sid, &extension("add")).unwrap_err().code,
                "ACTION_BUSY"
            );
        }
        assert_eq!(
            runtime.request(other, &extension("read")).unwrap(),
            json!({"count":0,"minor":1})
        );
        assert_eq!(
            runtime
                .request(other, &extension("unknown"))
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
        runtime.arm_queued_action(&id);
        runtime.poll_action();
    }
    let stop = request(
        "act",
        json!({"actionId":action_id(),"action":{"kind":"stop_action","targetActionId":id}}),
    );
    runtime.request(owner, &stop).unwrap();
    runtime.poll_action();
    assert_eq!(
        runtime.request(owner, &status).unwrap()["detail"]["released"],
        true
    );
    // A receipt is instance-wide. Knowing the ID does not authorize a stop.
    assert_eq!(
        runtime.request(other, &status).unwrap()["detail"]["released"],
        true
    );
    assert_eq!(
        runtime.request(other, &extension("add")).unwrap()["count"],
        1
    );
}

async fn read(client: &mut BufReader<DuplexStream>) -> Value {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(2), client.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn connect(
    runtime: &DriverRuntime<Fixture>,
    capacity: usize,
    minor: u16,
) -> (
    BufReader<DuplexStream>,
    Value,
    tokio::task::JoinHandle<io::Result<()>>,
) {
    let (client, server) = tokio::io::duplex(capacity);
    let instance = runtime.clone();
    let task = tokio::spawn(async move { instance.serve_connection(server).await });
    let mut client = BufReader::new(client);
    send(
        client.get_mut(),
        json!({"requestId":"open","method":"session.open","params":{
            "apiVersions":[{"major":1,"minor":minor}]
        }}),
    )
    .await
    .unwrap();
    let open = read(&mut client).await;
    (client, open["result"].clone(), task)
}

#[tokio::test]
async fn pending_reply_limit_still_allows_an_immediate_stop() {
    let state = fixture();
    let (mut client, _, serving) = connect(&state, 128 * 1024, 2).await;
    let id = action_id();
    let params = json!({"actionId":id,"action":{"kind":"adjust","hold":true}});
    for n in 0..=MAX_PENDING_REPLIES {
        send(
            client.get_mut(),
            json!({"requestId":n.to_string(),"method":"act","params":params}),
        )
        .await
        .unwrap();
    }
    assert_eq!(read(&mut client).await["error"]["code"], "ACTION_LIMIT");
    send(
        client.get_mut(),
        json!({"requestId":"stop","method":"act","params":{
        "actionId":action_id(),"action":{"kind":"stop_action","targetActionId":id}}}),
    )
    .await
    .unwrap();
    let reply = read(&mut client).await;
    assert_eq!(reply["requestId"], "stop");
    assert_eq!(reply["result"]["detail"]["stopRequested"], true);
    {
        let mut runtime = state.0.lock().await;
        runtime.poll_action();
        assert_eq!(runtime.driver.stops, 1);
    }
    for _ in 0..MAX_PENDING_REPLIES {
        let reply = read(&mut client).await;
        assert_eq!(reply["result"]["actionId"], id);
        assert_eq!(reply["result"]["detail"]["released"], true);
    }
    drop(client);
    serving.await.unwrap().unwrap();
}

#[tokio::test]
async fn only_legacy_sessions_push_without_an_explicit_subscription() {
    let state = fixture();
    for minor in 0..=2 {
        let (mut client, _, _) = connect(&state, 8192, minor).await;
        {
            let mut runtime = state.0.lock().await;
            runtime.publish("counter.changed", json!({}));
            runtime.publish("counter.ready", json!({}));
        }
        if minor == 0 {
            assert_eq!(read(&mut client).await["kind"], "counter.ready");
        }
        for _ in 0..2 {
            send(
                client.get_mut(),
                json!({"requestId":"ping","method":"ping"}),
            )
            .await
            .unwrap();
            assert_eq!(read(&mut client).await["requestId"], "ping");
        }
    }
}

#[tokio::test]
async fn a_filtered_default_cursor_keeps_up_with_named_pushes() {
    let state = fixture();
    let mut runtime = state.0.lock().await;
    let open = open(&mut runtime, 2);
    let id = open["sessionId"].as_str().unwrap();
    let mut cursor = 0;
    for filter in [
        json!({"kinds":["counter.changed"]}),
        json!({"subscriptionId":"named","kinds":["counter.ready"]}),
    ] {
        runtime
            .subscribe(id, &mut cursor, &request("events.subscribe", filter))
            .unwrap();
    }
    runtime.publish("counter.ready", json!({}));
    let event = runtime.next_push(id, &mut cursor).unwrap().unwrap();
    assert_eq!(event["subscriptionId"], "named");
    assert_eq!(cursor, 1);
    runtime.publish("counter.changed", json!({}));
    assert_eq!(
        runtime.next_push(id, &mut cursor).unwrap().unwrap()["kind"],
        "counter.changed"
    );
}

#[tokio::test]
async fn replay_gives_control_a_turn_then_continues_without_a_new_event() {
    let state = fixture();
    let (mut client, _, _) = connect(&state, 8192, 2).await;
    let count = REPLAY_BATCH * 2 + 1;
    {
        let mut runtime = state.0.lock().await;
        for index in 0..count {
            runtime.publish("counter.ready", json!({"index": index}));
        }
    }
    let subscribe = json!({"requestId":"sub","method":"events.subscribe","params":{"cursor":0,"kinds":["counter.ready"]}});
    let ping = json!({"requestId":"ping","method":"ping"});
    client
        .get_mut()
        .write_all(format!("{subscribe}\n{ping}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(read(&mut client).await["requestId"], "sub");
    for index in 0..count {
        if index == REPLAY_BATCH {
            assert_eq!(read(&mut client).await["requestId"], "ping");
        }
        assert_eq!(read(&mut client).await["data"]["index"], index);
    }
}

#[tokio::test]
async fn blocked_acceptance_does_not_strand_the_write_slot_or_reuse_a_partial_frame() {
    for reason in ["resume", "abort", "timeout"] {
        let state = fixture();
        let (mut client, open, task) = connect(&state, 32, 2).await;
        let id = action_id();
        send(
            client.get_mut(),
            json!({"requestId":"write","method":"act","params":{
                "actionId":id,"action":{"kind":"adjust"},"waitFor":"accepted"
            }}),
        )
        .await
        .unwrap();
        // One partial frame proves acceptance, while the old connection is still blocked.
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), client.read_u8())
                .await
                .unwrap()
                .unwrap(),
            b'{'
        );
        let mut outcome = {
            let mut runtime = state.0.lock().await;
            let pending = runtime.queued_action.as_ref().unwrap();
            assert!(!pending.armed);
            let outcome = pending.pending.outcome.subscribe();
            if reason == "resume" {
                runtime
                    .handshake(
                        &request("session.resume", open),
                        &mut None,
                        &watch::channel(false).0,
                    )
                    .unwrap();
            } else if reason == "abort" {
                task.abort();
            }
            outcome
        };
        let finished = tokio::time::timeout(WRITE_TIMEOUT + Duration::from_secs(2), task)
            .await
            .unwrap();
        match reason {
            "resume" => finished.unwrap().unwrap(),
            "abort" => assert!(finished.unwrap_err().is_cancelled()),
            _ => assert_eq!(
                finished.unwrap().unwrap_err().kind(),
                io::ErrorKind::TimedOut
            ),
        }
        let mut partial = Vec::new();
        client.read_to_end(&mut partial).await.unwrap();
        assert!(!partial.contains(&b'\n'));
        tokio::time::timeout(Duration::from_secs(2), outcome.changed())
            .await
            .unwrap()
            .unwrap();
        let runtime = state.0.lock().await;
        assert_eq!(runtime.driver.writes, 1);
        assert!(runtime.active_action(&id).is_none());
    }
}

fn with_close(state: &mut Runtime<Fixture>) -> (Value, Value) {
    state.driver.actions.push(ActionCapability {
        kind: "fixture.close",
        transport: "fixture",
        evidence: ActionEvidence::DispatchOnly,
        scenes: &[],
    });
    let first = open(state, 2);
    let second = open(state, 2);
    assert_eq!(
        first["closeAction"],
        json!({"kind":"fixture.close","contractVersion":"1.0"})
    );
    assert!(open(state, 1).get("closeAction").is_none());
    (first, second)
}

fn close_params() -> Value {
    json!({"actionId":action_id(),"action":{"kind":"fixture.close","contractVersion":"1.0",
        "args":{"pid":std::process::id(),"confirm":true}}})
}

#[tokio::test]
async fn negotiated_close_checks_ownership_and_waits_for_release_once() {
    for (detail, may_close) in [
        (json!({"released":true}), true),
        (json!({"released":false}), false),
        (json!({"released":true,"notExecuted":true}), false),
    ] {
        let rt = fixture();
        let mut state = rt.0.lock().await;
        let (owner, other) = with_close(&mut state);
        let original = action_id();
        let begin = json!({"actionId":original,"action":{"kind":"adjust","hold":true}});
        assert!(matches!(
            state.action(&begin, &owner, AGENT_API_VERSION),
            ActionResponse::Pending { .. }
        ));
        let status = state
            .operation(
                owner["sessionId"].as_str().unwrap(),
                &request("action.status", json!({"actionId":original})),
            )
            .unwrap();
        assert_eq!(status["detail"]["progress"]["confirmed"], 1);
        let close = close_params();
        assert_eq!(
            state
                .action(&close, &other, AGENT_API_VERSION)
                .ready()
                .unwrap_err()
                .code,
            "ACTION_NOT_PENDING"
        );
        for bad in [
            json!({"pid":0,"confirm":true}),
            json!({"pid":std::process::id(),"confirm":false}),
        ] {
            let mut invalid = close_params();
            invalid["action"]["args"] = bad;
            assert_eq!(
                state
                    .action(&invalid, &owner, AGENT_API_VERSION)
                    .ready()
                    .unwrap_err()
                    .code,
                "INVALID_PARAMS"
            );
        }
        assert_eq!(state.driver.stops, 0);
        state.driver.stop_detail = Some(detail);
        for _ in 0..2 {
            assert!(matches!(
                state.action(&close, &owner, AGENT_API_VERSION),
                ActionResponse::Pending { .. }
            ));
            assert_eq!(state.driver.writes, 0);
            assert_eq!(state.driver.stops, 1);
        }
        assert_eq!(
            state
                .action(&close_params(), &owner, AGENT_API_VERSION)
                .ready()
                .unwrap_err()
                .code,
            "ACTION_BUSY"
        );
        let other_write = json!({"actionId":action_id(),"action":{"kind":"adjust"}});
        assert_eq!(
            state
                .action(&other_write, &other, AGENT_API_VERSION)
                .ready()
                .unwrap_err()
                .code,
            "ACTION_BUSY"
        );
        state.poll_action();
        let replay = state
            .action(&close, &owner, AGENT_API_VERSION)
            .ready()
            .unwrap();
        if may_close {
            assert_eq!(replay["status"], "observed");
        } else {
            assert_eq!(replay["detail"]["code"], "PREDECESSOR_UNCONFIRMED");
            assert_eq!(replay["detail"]["notExecuted"], true);
        }
        assert_eq!(state.driver.writes, u32::from(may_close));
    }
}

#[tokio::test]
async fn negotiated_close_cancels_only_its_own_unstarted_action() {
    let rt = fixture();
    let mut state = rt.0.lock().await;
    let (owner, other) = with_close(&mut state);
    let id = action_id();
    let item = json!({"actionId":id,"waitFor":"accepted","action":{"kind":"adjust"}});
    assert!(matches!(
        state.action(&item, &owner, AGENT_API_VERSION),
        ActionResponse::Pending { .. }
    ));
    let close = close_params();
    assert!(state
        .action(&close, &other, AGENT_API_VERSION)
        .ready()
        .is_err());
    assert_eq!(state.queued_action.as_ref().unwrap().pending.id, id);
    assert!(state
        .action(&close, &owner, AGENT_API_VERSION)
        .ready()
        .is_ok());
    state.arm_queued_action(&id);
    state.poll_action();
    assert_eq!(state.driver.writes, 1);
    assert_eq!(
        state
            .action(&item, &owner, AGENT_API_VERSION)
            .ready()
            .unwrap()["detail"]["code"],
        "ACTION_CANCELLED"
    );
}

#[tokio::test]
async fn guarded_accepted_action_rechecks_context_before_first_write() {
    let rt = fixture();
    let mut state = rt.0.lock().await;
    let (owner, _) = with_close(&mut state);
    let id = action_id();
    let item = json!({"actionId":id,"waitFor":"accepted","action":{"kind":"adjust"}});
    assert!(matches!(
        state.action(&item, &owner, AGENT_API_VERSION),
        ActionResponse::Pending { .. }
    ));
    state.driver.epoch += 1;
    state.arm_queued_action(&id);
    state.poll_action();
    let outcome = state
        .action(&item, &owner, AGENT_API_VERSION)
        .ready()
        .unwrap();
    assert_eq!(outcome["detail"]["code"], "ACTION_CONTEXT_CHANGED");
    assert_eq!(outcome["detail"]["notExecuted"], true);
    assert_eq!(state.driver.writes, 0);
}

#[tokio::test(start_paused = true)]
async fn idle_readiness_ticks_skip_backlog_and_do_not_require_an_open_session() {
    let rt = fixture();
    let tick = |ms| async move {
        tokio::time::advance(Duration::from_millis(ms)).await;
        tokio::task::yield_now().await;
    };
    tokio::task::yield_now().await;
    tick(1).await;
    assert_eq!(rt.0.lock().await.driver.state_reads, 1);
    tick(198).await;
    assert_eq!(rt.0.lock().await.driver.state_reads, 1);
    tick(2).await;
    let state = rt.0.lock().await;
    assert_eq!(state.driver.state_reads, 2);
    assert!(state.sessions.is_empty());
    assert!(state.wait_demands.is_empty());
    // Hold the runtime across five periods. One late sample and at most
    // one rescheduled sample may run, never a burst of all missed ticks.
    tick(1010).await;
    drop(state);
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    let after = rt.0.lock().await.driver.state_reads;
    assert!((3..=4).contains(&after), "{after}");
    tick(201).await;
    assert_eq!(rt.0.lock().await.driver.state_reads, after + 1);
}
