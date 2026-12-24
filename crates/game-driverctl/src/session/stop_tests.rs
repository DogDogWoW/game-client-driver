use super::*;

#[test]
fn stop_requires_the_saved_operation_and_reserves_both_ids_before_sending() {
    let op = json!({"instanceId":"i","sessionId":"s","actionId":"original","args":{"room":1}});
    let mut req = json!({"expectedInstance":"i","expectedSession":"s","operation":op,
        "params":{"actionId":"stop","action":{"kind":"stop_action","targetActionId":"original"}}});
    let mut session = Session::default();
    let stop = |session: &mut Session, req: &Value| {
        reserve_stop(session, req, req["params"]["actionId"].as_str().unwrap())
    };
    assert_eq!(
        stop(&mut session, &req).unwrap_err().json()["code"],
        "OPERATION_MISMATCH"
    );
    session.actions.insert("original".into(), Record::new(&op));
    assert_eq!(
        stop(&mut session, &req).unwrap_err().json()["code"],
        "INCOMPATIBLE_API"
    );
    session.info = Some(
        json!({"apiVersion":{"major":1,"minor":2},"actionCapabilities":[
            {"kind":"stop_action","transport":"agent_runtime","evidence":"dispatch_only"}
        ]}),
    );
    for path in [
        "/expectedInstance",
        "/expectedSession",
        "/operation/args/room",
        "/params/action/targetActionId",
        "/params/actionId",
    ] {
        let mut bad = req.clone();
        *bad.pointer_mut(path).unwrap() = if path == "/params/actionId" {
            json!("original")
        } else {
            json!("other")
        };
        assert!(stop(&mut session, &bad).is_err(), "{path}");
    }
    let mut extra = req.clone();
    extra["params"]["supersedesActionId"] = json!("other");
    assert!(stop(&mut session, &extra).is_err());
    assert!(session.actions["original"].stop_id.is_none());

    stop(&mut session, &req).unwrap();
    assert!(id_reserved(&session, "stop"));
    req["params"]["actionId"] = json!("another-stop");
    assert_eq!(
        stop(&mut session, &req).unwrap_err().json()["code"],
        "STOP_ALREADY_REQUESTED"
    );
    assert_eq!(session.actions["original"].op, op);
}

#[test]
fn discovery_checks_only_the_relevant_write_capabilities_and_unique_runtime_stop() {
    let base = json!({"capabilities":["events.subscribe","act.dnf.test","act.waitFor.accepted"]});
    let mut info = json!({"apiVersion":{"major":1,"minor":2},
        "capabilities":["act.waitFor.accepted","act.dnf.test"],
        "actionCapabilities":[{"kind":"stop_action","transport":"agent_runtime","evidence":"dispatch_only"}]});
    assert_eq!(write_capabilities(&info), write_capabilities(&base));
    for missing in ["act.dnf.test", "act.waitFor.accepted"] {
        let mut changed = info.clone();
        changed["capabilities"]
            .as_array_mut()
            .unwrap()
            .retain(|s| s != missing);
        assert_ne!(write_capabilities(&changed), write_capabilities(&base));
    }
    assert!(can_stop(&info));
    let cap = info["actionCapabilities"][0].clone();
    info["actionCapabilities"][0]["transport"] = json!("other");
    assert!(!can_stop(&info));
    info["actionCapabilities"].as_array_mut().unwrap().push(cap);
    assert!(!can_stop(&info));
}

#[test]
fn resumed_watch_checks_identity_and_cursor_and_distinguishes_source_loss() {
    let ack = json!({"instanceId":"i","subscriptionId":"sub","cursor":17,"samplingAfter":21});
    let check =
        |value: &Value| subscription_cursor(value, &json!("i"), Some(&json!("sub")), Some(17));
    assert_eq!(check(&ack).unwrap(), 17);
    for key in ["instanceId", "subscriptionId", "cursor"] {
        let mut changed = ack.clone();
        changed[key] = if key == "cursor" {
            json!(18)
        } else {
            json!("other")
        };
        assert_eq!(
            check(&changed).unwrap_err().json()["code"],
            "SUBSCRIPTION_MISMATCH"
        );
    }
    let gap = json!({"kind":"events.gap","data":{"latestCursor":20}});
    assert_eq!(gap_error(&gap, 17).json()["code"], "CURSOR_EXPIRED");
    for event in [
        json!({"sourceGap":true}),
        json!({"data":{"sourceGap":true}}),
    ] {
        let err = gap_error(&event, 17).json();
        assert_eq!(err["code"], "EVENT_SOURCE_LOST");
        assert_eq!(err["detail"], event);
    }
    let error = Failure::Remote(json!({"code":"event_source_gap"}));
    assert_eq!(watch_error(error).json()["code"], "EVENT_SOURCE_LOST");
}

#[test]
fn long_action_lives_through_stop_then_expires_from_first_terminal_receipt() {
    let mut session = Session::default();
    session.info = Some(
        json!({"apiVersion":{"major":1,"minor":2},"actionCapabilities":[
        {"kind":"stop_action","transport":"agent_runtime","evidence":"dispatch_only"}]}),
    );
    let op = json!({"instanceId":"i","sessionId":"s","actionId":"long","binding":{"kind":"dnf.demo.hold","method":"act"},"contractVersion":"1.0","args":{}});
    let mut req = json!({"expectedInstance":"i","expectedSession":"s","operation":op,
        "params":{"actionId":"long","action":{"kind":"dnf.demo.hold","contractVersion":"1.0","args":{}},"waitFor":"accepted"}});
    let mut replacement = req.clone();
    replacement["params"]["supersedesActionId"] = json!("another");
    assert!(authorize(&mut session, &replacement, "act").is_err());
    assert!(session.actions.is_empty());
    authorize(&mut session, &req, "act").unwrap();
    let record = session.actions.get_mut("long").unwrap();
    let active = json!({"ok":true,"result":{"actionId":"long","status":"accepted"}});
    record.observe(&active);
    record.updated -= Duration::from_secs(180);
    req["params"] = json!({"actionId":"long"});
    authorize(&mut session, &req, "action.status").unwrap();
    let mut stop = req.clone();
    stop["params"] =
        json!({"actionId":"control","action":{"kind":"stop_action","targetActionId":"long"}});
    authorize(&mut session, &stop, "act").unwrap();
    let record = session.actions.get_mut("long").unwrap();
    record.observe(&active);
    record.updated -= Duration::from_secs(180);
    stop["params"]["actionId"] = json!("retry");
    assert_eq!(
        authorize(&mut session, &stop, "act").unwrap_err().json()["code"],
        "STOP_ALREADY_REQUESTED"
    );
    let record = session.actions.get_mut("long").unwrap();
    record.observe(&json!({"ok":true,"result":{"actionId":"long","status":"observed","detail":{"stopped":true,"released":true}}}));
    record.updated -= Duration::from_secs(119);
    let finished = record.updated;
    record.observe(&active);
    assert_eq!(record.updated, finished);
    authorize(&mut session, &req, "action.status").unwrap();
    session.actions.get_mut("long").unwrap().updated -= Duration::from_secs(10);
    assert!(authorize(&mut session, &req, "action.status").is_err());
    assert!(!id_reserved(&session, "control"));
    let mut orphan = Record::new(&op);
    orphan.observe(&active);
    orphan.updated -= ACTIVE_GRACE;
    assert!(orphan.retained());
    orphan.unconfirmed_since = Some(Instant::now() - ACTIVE_GRACE);
    assert!(!orphan.retained());
    orphan.observe(&active);
    assert!(orphan.retained());
    assert!(orphan.unconfirmed_since.is_none());
}

#[test]
fn submitted_without_first_reply_has_a_bounded_recovery_window() {
    let op = json!({"actionId":"original"});
    let mut action = Record::new(&op);
    assert_eq!(action.unconfirmed_since, Some(action.updated));
    action.updated -= RECEIPT_WINDOW;
    action.unconfirmed_since = Some(action.updated);
    let submitted = action.updated;
    for reply in [
        json!({"ok":false,"error":{"code":"ACTION_UNKNOWN"}}),
        json!({"ok":false,"error":{"code":"TRANSPORT_ERROR"}}),
        json!({"ok":true,"result":{"actionId":"other","status":"accepted"}}),
    ] {
        action.observe(&reply);
        assert!(action.stage == Stage::Submitted && action.retained());
        assert_eq!(action.unconfirmed_since, Some(submitted));
    }
    action.unconfirmed_since = Some(Instant::now() - ACTIVE_GRACE);
    assert!(!action.retained());

    let mut recovered = Record::new(&op);
    recovered.unconfirmed_since = Some(submitted);
    recovered.observe(&json!({"ok":true,"result":{"actionId":"original","status":"running"}}));
    assert!(recovered.stage == Stage::Active && recovered.unconfirmed_since.is_none());
    recovered.observe(&json!({"ok":true,"result":{"actionId":"original","status":"dispatched"}}));
    recovered.updated -= RECEIPT_WINDOW;
    assert!(recovered.stage == Stage::Finished && !recovered.retained());
}

#[tokio::test]
async fn idle_waits_for_active_actions_and_their_first_terminal_receipt() {
    let shared = Mutex::new(Session::default());
    let mut action = Record::new(&json!({"actionId":"original"}));
    action.observe(&json!({"ok":true,"result":{"actionId":"original","status":"running"}}));
    action.updated -= ACTIVE_GRACE;
    shared
        .lock()
        .await
        .actions
        .insert("original".into(), action);
    let idle_now = || idle(&shared, true, Duration::ZERO);
    assert!(timeout(Duration::from_millis(20), idle_now())
        .await
        .is_err());
    shared.lock().await.actions.get_mut("original").unwrap().observe(
        &json!({"ok":true,"result":{"actionId":"original","status":"dispatched","detail":{"partial":true}}}),
    );
    assert!(timeout(Duration::from_millis(20), idle_now())
        .await
        .is_err());
    shared
        .lock()
        .await
        .actions
        .get_mut("original")
        .unwrap()
        .updated -= RECEIPT_WINDOW;
    timeout(Duration::from_secs(1), idle_now()).await.unwrap();
}

#[test]
fn explicit_non_execution_and_partial_dispatch_end_active_monitoring() {
    for mut value in [
        json!({"status":"not_dispatched"}),
        json!({"status":"rejected","detail":{"notExecuted":true}}),
        json!({"detail":{"notExecuted":true}}),
        json!({"detail":{"code":"NOT_DISPATCHED"}}),
        json!({"code":"not_dispatched"}),
        json!({"status":"dispatched","detail":{"partial":true}}),
    ] {
        let mut action = Record::new(&json!({"actionId":"original"}));
        action.observe(&json!({"ok":true,"result":{"actionId":"original","status":"accepted"}}));
        value["actionId"] = json!("original");
        assert_eq!(not_executed(&value), value["status"] != "dispatched");
        action.observe(&json!({"ok":true,"result":value}));
        assert!(action.stage == Stage::Finished);
        if not_executed(&value) {
            let mut action = Record::new(&json!({"actionId":"original"}));
            action.observe(&json!({"ok":false,"error":value}));
            assert!(action.stage == Stage::Finished);
        }
    }
}

#[test]
fn sample_ack_must_confirm_source_interval_and_monotonic_freshness() {
    let ack = json!({"cursor":5,"samplingAfter":9,"samplingReady":false,"sourceIntervalMs":250});
    let check = |a: &Value| sampling_boundary(true, Some(250), true, Some(8), a);
    assert_eq!(check(&ack).unwrap(), Some(9));
    for key in ["samplingReady", "samplingAfter", "sourceIntervalMs"] {
        let mut bad = ack.clone();
        bad.as_object_mut().unwrap().remove(key);
        assert!(check(&bad).is_err());
    }
    for (key, v) in [
        ("sourceIntervalMs", json!(100)),
        ("samplingReady", json!(true)),
        ("samplingAfter", json!(7)),
        ("samplingAfter", json!(4)),
    ] {
        let mut bad = ack.clone();
        bad[key] = v;
        assert!(check(&bad).is_err());
    }
    assert!(sampling_boundary(false, Some(250), true, None, &ack).is_err());
    assert!(sampling_boundary(true, Some(250), false, None, &ack).is_err());
    let fixed = json!({"cursor":11,"samplingReady":false,"samplingAfter":11});
    assert_eq!(
        sampling_boundary(true, None, false, None, &fixed).unwrap(),
        Some(11)
    );
}
