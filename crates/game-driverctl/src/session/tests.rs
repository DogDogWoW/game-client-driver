//! Drive both real pipe hops with a synthetic Agent API peer. No game or resident processes.
use super::*;
use tokio::net::windows::named_pipe::NamedPipeServer;

type Peer = Wire<NamedPipeServer>;

async fn call(endpoint: &str, args: &[&str]) -> Result<Value, Failure> {
    let args = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    crate::biz::execute(Some(endpoint.into()), &args)
        .await
        .map(Option::unwrap)
}

async fn receive(peer: &mut Peer, method: &str) -> Value {
    let req = peer.read().await.unwrap();
    assert_eq!(req["method"], method, "unexpected frame: {req}");
    req
}

async fn respond(peer: &mut Peer, req: &Value, value: Value) {
    peer.write(&json!({"requestId":req["requestId"],"ok":true,"result":value}))
        .await
        .unwrap();
}

async fn handshake(pipe: NamedPipeServer, resume: bool) -> Peer {
    attach(pipe, resume, "a").await
}

async fn attach(pipe: NamedPipeServer, resume: bool, instance: &str) -> Peer {
    attach_with_close(pipe, resume, instance, false).await
}

async fn attach_with_close(
    pipe: NamedPipeServer,
    resume: bool,
    instance: &str,
    close: bool,
) -> Peer {
    pipe.connect().await.unwrap();
    let mut peer = Wire::new(pipe);
    let req = receive(
        &mut peer,
        if resume {
            "session.resume"
        } else {
            "session.open"
        },
    )
    .await;
    if resume {
        for (key, expected) in [
            ("resumeToken", "private"),
            ("instanceId", "a"),
            ("sessionId", "s"),
        ] {
            assert_eq!(req["params"][key], expected);
        }
    }
    let mut info = json!({"driver":"fixture","build":"test","api":{"major":1,"minor":1},
        "actionCapabilities":[{"kind":"dnf.ui.set_panel_open"},{"kind":"dnf.ui.select_inventory_page"},{"kind":"dnf.demo.change"},
            {"kind":"stop_action","transport":"agent_runtime","evidence":"dispatch_only"}],
        "extensions":[{"name":"dnf.contracts","version":{"major":1,"minor":0}},
                      {"name":"dnf.query","version":{"major":1,"minor":0}}],
        "eventCapabilities":[{"kind":"ui.panel_opened","category":"ui"},{"kind":"counter.changed","category":"demo"},{"kind":"town.position_sampled","category":"town","delivery":"sample","sourceIntervalMs":{"minimum":1,"maximum":60000}}],
        "eventKinds":["ui.panel_opened","counter.changed","town.position_sampled"],"capabilities":["act.dnf.ui.set_panel_open","act.dnf.ui.select_inventory_page","act.dnf.demo.change","act.waitFor.accepted","events.subscribe"]});
    let mut hello = json!({"sessionId":"s","instanceId":instance,"resumeToken":"private","cursor":3,
        "apiVersion":{"major":1,"minor":2},"driverApiVersion":info["api"],"capabilities":["events.subscribe"]});
    if close {
        info["actionCapabilities"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":"dnf.ui.close_client"}));
        info["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(json!("act.dnf.ui.close_client"));
        info["closeAction"] = json!({"kind":"dnf.ui.close_client","contractVersion":"1.0"});
        hello["closeAction"] = info["closeAction"].clone();
    }
    for key in [
        "extensions",
        "eventKinds",
        "eventCapabilities",
        "actionCapabilities",
        "capabilities",
    ] {
        hello[key] = info[key].clone();
    }
    respond(&mut peer, &req, hello).await;
    let req = receive(&mut peer, "info").await;
    respond(&mut peer, &req, info.take()).await;
    peer
}

const PANEL_CONTRACTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/session/fixtures");

async fn describe(peer: &mut Peer) {
    let req = receive(peer, "extension").await;
    assert_eq!(req["params"]["name"], "dnf.contracts");
    assert_eq!(req["params"]["args"], json!({"module":"ui"}));
    let mut doc: Value = serde_json::from_str(include_str!("fixtures/ui.json")).unwrap();
    for row in doc["contracts"].as_array_mut().unwrap() {
        row["binding"] = match row["id"].as_str().unwrap() {
            "ui.panel_state" => json!({"method":"extension","name":"dnf.query"}),
            "ui.set_panel_open" => json!({"method":"act","kind":"dnf.ui.set_panel_open"}),
            "ui.panel_opened" => {
                row["options"]["limits"]["panel"] = json!({"enum":["inventory"]});
                json!({"method":"events.subscribe","kind":"ui.panel_opened"})
            }
            _ => continue,
        };
        row["implementation"] = json!("implemented");
        row["assembly"] = json!("bound");
    }
    respond(peer, &req, doc).await;
}

async fn panel(peer: &mut Peer, open: bool) {
    named_panel(peer, "inventory", open).await;
}

async fn named_panel(peer: &mut Peer, name: &str, open: bool) {
    let req = receive(peer, "extension").await;
    assert_eq!(req["params"]["name"], "dnf.query");
    assert_eq!(
        req["params"]["args"],
        json!({"id":"ui.panel_state","contractVersion":"1.0","args":{"panel":name}})
    );
    respond(
        peer,
        &req,
        json!({"value":{"open":open,"windowRef":open.then_some("window")},
        "scope":{"character":"A","scene":"town","sceneRef":"visit"},"complete":true}),
    )
    .await;
}

async fn single_write(peer: &mut Peer) -> Value {
    let req = receive(peer, "act").await;
    assert_eq!(
        req["params"]["action"],
        json!({"kind":"dnf.ui.set_panel_open","contractVersion":"1.1",
        "args":{"character":"A","panel":"inventory","open":true,"expectedOpen":false,
            "scene":"town","sceneRef":"visit"}})
    );
    req
}

const OPEN: &[&str] = &[
    "act",
    "ui.set_panel_open",
    r#"{"panel":"inventory","open":true}"#,
    "--contracts",
    PANEL_CONTRACTS,
];

async fn exercise<F: std::future::Future<Output = ()>>(
    run: impl FnOnce(String, NamedPipeServer) -> F,
) {
    let endpoint = driver_endpoint(&Uuid::new_v4().to_string());
    let listener = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&endpoint)
        .unwrap();
    tokio::task::LocalSet::new()
        .run_until(async {
            tokio::select! {
                biased;
                result=serve(&endpoint,Some("default"))=>panic!("unexpected service exit {result:?}"),
                result=timeout(Duration::from_secs(8),run(endpoint.clone(),listener))=>result.unwrap(),
            }
        })
        .await;
}

#[tokio::test]
async fn biz_reuses_verified_session_without_diagnostics_or_redundant_writes() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            for _ in 0..4 {
                describe(&mut peer).await;
                panel(&mut peer, true).await;
            }
            receive(&mut peer, "extension").await
        };
        let cli = async {
            for _ in 0..2 {
                let reply = call(
                    &endpoint,
                    &["query", "ui.panel_state", r#"{"panel":"inventory"}"#],
                )
                .await
                .unwrap();
                assert_eq!(reply["value"]["open"], true);
            }
            let result = call(&endpoint, OPEN).await.unwrap();
            assert_eq!(result["dispatch"], "not_sent");
            let stale = call(
                &endpoint,
                &[
                    "act",
                    "ui.set_panel_open",
                    r#"{"panel":"inventory","open":false,"character":"B"}"#,
                ],
            )
            .await
            .unwrap_err()
            .json();
            assert_eq!(stale["reason"], "stale_target");
            let session = call(&endpoint, &["session"]).await.unwrap();
            assert_eq!(session["metrics"]["handshakes"], 1);
            assert!(session.get("resumeToken").is_none());
        };
        tokio::select! { _=cli=>(), req=driver=>panic!("unexpected request: {req}"), }
    })
    .await;
}

#[tokio::test]
async fn biz_lost_driver_reply_resumes_original_session_and_never_reposts() {
    for recorded in [true, false] {
        exercise(|endpoint, listener| async move {
            let driver = async {
                let mut peer = handshake(listener, false).await;
                describe(&mut peer).await;
                panel(&mut peer, false).await;
                let req = single_write(&mut peer).await;
                let next = ServerOptions::new().create(&endpoint).unwrap();
                drop(peer);
                let mut peer = handshake(next, true).await;
                let status = receive(&mut peer, "action.status").await;
                assert_eq!(status["params"]["actionId"], req["params"]["actionId"]);
                if recorded {
                    respond(&mut peer, &status, json!({"actionId":req["params"]["actionId"],"status":"dispatched"})).await;
                } else {
                    peer.write(&json!({"requestId":status["requestId"],"ok":false,"error":{"code":"ACTION_UNKNOWN"}})).await.unwrap();
                }
                panel(&mut peer, true).await;
                peer.read().await
            };
            let cli = async {
                let reply = call(&endpoint, OPEN).await;
                assert_eq!(reply.is_ok(), recorded);
                let report = reply.unwrap_or_else(Failure::json);
                assert_eq!(report["effect"], true);
                assert_eq!(report["phase"], if recorded { "dispatched" } else { "unknown" });
                if !recorded {
                    assert_eq!(report["cause"]["code"], "ACTION_UNKNOWN");
                }
                let mut forged = report["operation"].clone();
                forged["actionId"] = json!("another-session");
                let error = call(&endpoint, &["status", &forged.to_string()]).await.unwrap_err().json();
                assert_eq!(error["code"], "OUTCOME_UNKNOWN");
            };
            tokio::select! { _=cli=>(), req=driver=>panic!("unexpected request: {req:?}"), }
        })
        .await;
    }
}

#[tokio::test]
async fn biz_early_uncorrelated_event_only_wakes_independent_read_and_releases_its_subscription() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            describe(&mut peer).await;
            panel(&mut peer, false).await;
            let sub = receive(&mut peer, "events.subscribe").await;
            let id = &sub["params"]["subscriptionId"];
            assert_eq!(sub["params"]["kinds"], json!(["ui.panel_opened"]));
            assert_eq!(
                sub["params"]["data"],
                json!({"panel":"inventory","character":"A"})
            );
            respond(&mut peer, &sub, json!({"cursor":3,"subscriptionId":id})).await;
            let req = single_write(&mut peer).await;
            peer.write(
                &json!({"eventSeq":4,"subscriptionId":id,"kind":"ui.panel_opened",
                "data":{"character":"A","panel":"inventory"}}),
            )
            .await
            .unwrap();
            respond(
                &mut peer,
                &req,
                json!({"actionId":req["params"]["actionId"],"status":"dispatched"}),
            )
            .await;
            panel(&mut peer, false).await;
            panel(&mut peer, true).await;
            let end = receive(&mut peer, "events.unsubscribe").await;
            assert_eq!(end["params"]["subscriptionId"], *id);
            respond(&mut peer, &end, json!({"subscriptionId":id})).await;
        };
        let cli = async {
            let mut args = OPEN.to_vec();
            args.extend(["--wait", "effect"]);
            let report = call(&endpoint, &args).await.unwrap();
            assert_eq!(report["phase"], "dispatched");
            assert_eq!(report["effect"], true);
            assert_eq!(report["observation"]["event"]["eventSeq"], 4);
            assert!(report["observation"]["event"]["data"]
                .get("actionId")
                .is_none());
        };
        tokio::join!(driver, cli);
    })
    .await;
}

#[tokio::test]
async fn biz_observers_keep_separate_cursors_and_report_gaps() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            let mut ids = vec![];
            for cursor in [5, 8] {
                let req = receive(&mut peer, "events.subscribe").await;
                let id = &req["params"]["subscriptionId"];
                assert_eq!(req["params"]["cursor"], cursor);
                respond(
                    &mut peer,
                    &req,
                    json!({"cursor":cursor,"subscriptionId":id}),
                )
                .await;
                ids.push(id.clone());
            }
            assert_ne!(ids[0], ids[1]);
            let cancelled = receive(&mut peer, "events.unsubscribe").await;
            assert_eq!(cancelled["params"]["subscriptionId"], ids[0]);
            respond(&mut peer, &cancelled, json!({"subscriptionId":ids[0]})).await;
            for (seq, kind) in [
                (8, "ui.panel_opened"),
                (9, "ui.panel_opened"),
                (9, "events.gap"),
            ] {
                peer.write(&json!({"eventSeq":seq,"kind":kind,"subscriptionId":ids[1],"data":{}}))
                    .await
                    .unwrap();
            }
            let end = receive(&mut peer, "events.unsubscribe").await;
            assert_eq!(end["params"]["subscriptionId"], ids[1]);
            respond(&mut peer, &end, json!({"subscriptionId":ids[1]})).await;
        };
        let cli = async {
            let client = Business::bind(endpoint.clone(), "default".into(), None, None)
                .await
                .unwrap();
            let first = client
                .subscribe(json!({"kinds":["ui.panel_opened"],"cursor":5}))
                .await
                .unwrap();
            let mut second = client
                .subscribe(json!({"kinds":["ui.panel_opened"],"cursor":8}))
                .await
                .unwrap();
            drop(first);
            assert_eq!(second.next(&client).await.unwrap()["eventSeq"], 9);
            let gap = second.next(&client).await.unwrap_err().json();
            assert_eq!(gap["code"], "CURSOR_EXPIRED");
            assert_eq!(gap["cursor"], 9);
        };
        tokio::join!(driver, cli);
    })
    .await;
}

#[tokio::test]
async fn biz_changed_instance_cannot_receive_old_status_or_watch() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            describe(&mut peer).await;
            panel(&mut peer, false).await;
            single_write(&mut peer).await;
            let next = ServerOptions::new().create(&endpoint).unwrap();
            drop(peer);
            next.connect().await.unwrap();
            let mut peer = Wire::new(next);
            let resume = receive(&mut peer, "session.resume").await;
            assert_eq!(resume["params"]["instanceId"], "a");
            peer.write(&json!({"requestId":resume["requestId"],"ok":false,"error":{"code":"INSTANCE_CHANGED"}})).await.unwrap();
            assert!(peer.read().await.is_err());
        };
        let cli = async {
            let failure = call(&endpoint, OPEN).await.unwrap_err().json();
            assert_eq!(failure["code"], "OUTCOME_UNKNOWN");
            assert_eq!(failure["cause"]["code"], "INSTANCE_CHANGED");
            assert_eq!(failure["operation"]["instanceId"], "a");
        };
        tokio::join!(driver, cli);
    })
    .await;
}

#[tokio::test]
async fn biz_disabled_and_out_of_range_actions_stop_before_the_first_write() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            for disabled in [true, false] {
                let req = receive(&mut peer, "extension").await;
                assert_eq!(req["params"]["name"], "dnf.contracts");
                let mut doc: Value =
                    serde_json::from_str(include_str!("fixtures/ui.json")).unwrap();
                let reader = &mut doc["contracts"][0];
                reader["implementation"] = json!("implemented");
                reader["assembly"] = json!("bound");
                reader["binding"] = json!({"method":"extension","name":"dnf.query"});
                let row = doc["contracts"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|r| r["id"] == "ui.select_inventory_page")
                    .unwrap();
                row["implementation"] = json!("implemented");
                if disabled {
                    row["assembly"] = json!("disabled");
                    row["reason"] = json!("profile_disabled");
                } else {
                    row["assembly"] = json!("bound");
                    row["binding"] = json!({"method":"act","kind":"dnf.ui.select_inventory_page"});
                    row["options"] = json!({"limits":{"index":{"maximum":3}}});
                }
                respond(&mut peer, &req, doc).await;
            }
            peer.read().await
        };
        let cli = async {
            let args = [
                "act",
                "ui.select_inventory_page",
                r#"{"windowRef":"w","index":4}"#,
                "--contracts",
                PANEL_CONTRACTS,
            ];
            let blocked = call(&endpoint, &args).await.unwrap_err().json();
            assert_eq!(blocked["reason"], "unavailable");
            assert_eq!(blocked["cause"], "profile_disabled");
            let limit = call(&endpoint, &args).await.unwrap_err().json();
            assert_eq!(limit["reason"], "missing_option");
        };
        tokio::select! { _=cli=>(), req=driver=>panic!("unexpected write: {req:?}"), }
    })
    .await;
}

#[tokio::test]
async fn biz_panel_explicit_version_keeps_original_guards_without_scene_fields() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            describe(&mut peer).await;
            panel(&mut peer, false).await;
            let req = receive(&mut peer, "act").await;
            assert_eq!(
                req["params"]["action"],
                json!({"kind":"dnf.ui.set_panel_open","contractVersion":"1.0",
                "args":{"character":"A","panel":"inventory","open":true,"expectedOpen":false}})
            );
            respond(
                &mut peer,
                &req,
                json!({"actionId":req["params"]["actionId"],"status":"dispatched"}),
            )
            .await;
            panel(&mut peer, true).await;
            peer.read().await
        };
        let cli = async {
            let mut args = OPEN.to_vec();
            args.extend(["--contract-version", "1.0"]);
            let result = call(&endpoint, &args).await.unwrap();
            assert_eq!(result["effect"], true);
        };
        tokio::select! {_=cli=>(),extra=driver=>panic!("unexpected {extra:?}")}
    })
    .await;
}

#[tokio::test]
async fn biz_panel_without_event_coverage_reads_back_without_subscribing() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            describe(&mut peer).await;
            named_panel(&mut peer, "game_menu", false).await;
            let req = receive(&mut peer, "act").await;
            assert_eq!(req["params"]["action"]["args"]["panel"], "game_menu");
            respond(
                &mut peer,
                &req,
                json!({"actionId":req["params"]["actionId"],"status":"dispatched"}),
            )
            .await;
            named_panel(&mut peer, "game_menu", false).await;
            named_panel(&mut peer, "game_menu", true).await;
            peer.read().await
        };
        let cli = async {
            let reply = call(
                &endpoint,
                &[
                    "act",
                    "ui.set_panel_open",
                    r#"{"panel":"game_menu","open":true}"#,
                    "--wait",
                    "effect",
                ],
            )
            .await
            .unwrap();
            assert_eq!(reply["effect"], true);
            assert!(reply["observation"].is_null());
        };
        tokio::select! {_=cli=>(),extra=driver=>panic!("unexpected {extra:?}")}
    })
    .await;
}

#[tokio::test]
async fn biz_partial_or_not_dispatched_does_not_repost_or_claim_independent_success() {
    for partial in [false, true] {
        exercise(|endpoint, listener| async move {
            let driver = async {
                let mut peer = handshake(listener, false).await;
                describe(&mut peer).await;
                panel(&mut peer, false).await;
                let req = single_write(&mut peer).await;
                let id = &req["params"]["actionId"];
                let receipt = if partial {
                    json!({"actionId":id,"status":"dispatched","detail":{"stage":"input",
                        "partial":true,"pending":true,"dispatched":true,"released":false,"code":"OUTCOME_UNKNOWN"}})
                } else {
                    json!({"actionId":id,"status":"rejected","detail":{"notExecuted":true,"code":"not_dispatched"}})
                };
                respond(&mut peer, &req, receipt.clone()).await;
                let status = receive(&mut peer, "action.status").await;
                assert_eq!(status["params"]["actionId"], *id);
                respond(&mut peer, &status, receipt).await;
                peer.read().await
            };
            let cli = async {
                let first = call(&endpoint, OPEN).await.unwrap_err().json();
                let output = json!({"ok":false,"error":first}).to_string();
                let status = call(&endpoint, &["status", &output]).await.unwrap_err().json();
                for result in [&first, &status] {
                    assert_eq!(result["code"], if partial {"OUTCOME_UNKNOWN"} else {"ACTION_REJECTED"});
                    assert_eq!(result["dispatch"], if partial {"sent"} else {"not_sent"});
                    assert!(result["effect"].is_null());
                    assert_eq!(result["receipt"], first["receipt"]);
                }
            };
            tokio::select! {_=cli=>(),extra=driver=>panic!("unexpected {extra:?}")}
        }).await;
    }
}

#[tokio::test]
async fn biz_conflicting_id_never_queries_someone_elses_receipt() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            describe(&mut peer).await;
            panel(&mut peer, false).await;
            let req = single_write(&mut peer).await;
            peer.write(&json!({"requestId":req["requestId"],"ok":false,"error":{"code":"ACTION_CONFLICT"}})).await.unwrap();
            peer.read().await
        };
        let cli = async {
            let error = call(&endpoint, OPEN).await.unwrap_err().json();
            assert_eq!(error["code"], "ACTION_CONFLICT");
            let mut op = error["operation"].clone();
            assert_eq!(op["recoverable"], false);
            let status = call(&endpoint, &["status", &op.to_string()]).await.unwrap_err().json();
            assert_eq!(status["code"], "ACTION_CONFLICT");
            op.as_object_mut().unwrap().remove("recoverable");
            let saved = call(&endpoint, &["status", &op.to_string()]).await.unwrap_err().json();
            assert_eq!(saved["cause"]["code"], "OPERATION_MISMATCH");
        };
        tokio::select! {_=cli=>(),extra=driver=>panic!("unexpected {extra:?}")}
    })
    .await;
}

#[tokio::test]
async fn biz_failed_unsubscribe_recovers_only_the_remaining_cursor() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            let mut ids = vec![];
            for cursor in [5, 8] {
                let sub = receive(&mut peer, "events.subscribe").await;
                let id = &sub["params"]["subscriptionId"];
                respond(
                    &mut peer,
                    &sub,
                    json!({"subscriptionId":id,"cursor":cursor}),
                )
                .await;
                ids.push(id.clone());
            }
            let end = receive(&mut peer, "events.unsubscribe").await;
            assert_eq!(end["params"]["subscriptionId"], ids[0]);
            let next = ServerOptions::new().create(&endpoint).unwrap();
            peer.write(&json!({"requestId":end["requestId"],"ok":false,"error":{"code":"DENIED"}}))
                .await
                .unwrap();
            assert!(peer.read().await.is_err());
            let mut peer = handshake(next, true).await;
            let sub = receive(&mut peer, "events.subscribe").await;
            assert_eq!(sub["params"]["subscriptionId"], ids[1]);
            assert_eq!(sub["params"]["cursor"], 8);
            respond(&mut peer, &sub, json!({"subscriptionId":ids[1],"cursor":8})).await;
            peer.write(
                &json!({"eventSeq":9,"kind":"ui.panel_opened","subscriptionId":ids[1],"data":{}}),
            )
            .await
            .unwrap();
            let end = receive(&mut peer, "events.unsubscribe").await;
            assert_eq!(end["params"]["subscriptionId"], ids[1]);
            respond(&mut peer, &end, json!({"subscriptionId":ids[1]})).await;
        };
        let cli = async {
            let c = Business::bind(endpoint.clone(), "default".into(), None, None)
                .await
                .unwrap();
            let first = c
                .subscribe(json!({"kinds":["ui.panel_opened"],"cursor":5}))
                .await
                .unwrap();
            let mut second = c
                .subscribe(json!({"kinds":["ui.panel_opened"],"cursor":8}))
                .await
                .unwrap();
            drop(first);
            assert_eq!(second.next(&c).await.unwrap()["eventSeq"], 9);
        };
        tokio::join!(cli, driver);
    })
    .await;
}

#[tokio::test]
async fn biz_fresh_bind_can_select_new_instance_but_old_session_cannot_follow() {
    exercise(|endpoint, listener| async move {
        let (ready, wait) = oneshot::channel();
        let (closed, wait_closed) = oneshot::channel();
        let driver = async {
            let peer = handshake(listener, false).await;
            wait.await.unwrap();
            let next = ServerOptions::new().create(&endpoint).unwrap();
            drop(peer);
            closed.send(()).unwrap();
            next.connect().await.unwrap();
            let mut peer = Wire::new(next);
            let resume = receive(&mut peer, "session.resume").await;
            let fresh = ServerOptions::new().create(&endpoint).unwrap();
            peer.write(&json!({"requestId":resume["requestId"],"ok":false,"error":{"code":"INSTANCE_CHANGED"}})).await.unwrap();
            let mut replacement = attach(fresh, false, "b").await;
            replacement.read().await
        };
        let cli = async {
            let old = Business::bind(endpoint.clone(), "default".into(), Some("a"), None).await.unwrap();
            ready.send(()).unwrap();
            wait_closed.await.unwrap();
            tokio::task::yield_now().await;
            let current = call(&endpoint, &["session", "--expect-instance", "b"]).await.unwrap();
            assert_eq!(current["instanceId"], "b");
            let error = old.call("action.status", json!({"actionId":"old"}), None).await.unwrap_err().json();
            assert_eq!(error["code"], "INSTANCE_CHANGED");
        };
        tokio::select! {_=cli=>(),extra=driver=>panic!("unexpected {extra:?}")}
    })
    .await;
}

#[tokio::test]
async fn biz_scenario_pins_before_expected_error_and_never_skips_failed_first_bind() {
    for bound in [true, false] {
        exercise(|endpoint, listener| async move {
            let driver = async {
                let mut peer = handshake(listener, false).await;
                if bound {
                    describe(&mut peer).await;
                    let read = receive(&mut peer, "extension").await;
                    assert_eq!(read["params"]["name"], "dnf.query");
                    peer.write(&json!({"requestId":read["requestId"],"ok":false,"error":{"code":"wrong_scene"}})).await.unwrap();
                }
                peer.read().await
            };
            let cli = async {
                let first = if bound {
                    json!({"method":"biz","params":["query","ui.panel_state",{"panel":"inventory"}],"expectError":"wrong_scene"})
                } else {
                    json!({"method":"biz","params":["session","--expect-instance","b"],"expect_error":"INSTANCE_CHANGED"})
                };
                let second = json!({"method":"biz","params":["act","ui.set_panel_open",{"panel":"inventory","open":true},"--expect-instance","b"]});
                let path = std::env::temp_dir().join(format!("biz-{}.json", Uuid::new_v4()));
                std::fs::write(&path, json!({"steps":[first,second]}).to_string()).unwrap();
                let result = crate::scenario::run(path.to_str().unwrap(), Some(endpoint.clone()), false).await;
                std::fs::remove_file(path).unwrap();
                let error = result.unwrap_err().json();
                if bound {
                    assert_eq!(error["step"], 2);
                    assert_eq!(error["reason"], "stale_target");
                } else {
                    assert_eq!(error["step"], 1);
                    assert_eq!(error["code"], "INSTANCE_CHANGED");
                }
            };
            tokio::select! {_=cli=>(),extra=driver=>panic!("unexpected {extra:?}")}
        })
        .await;
    }
}

#[tokio::test]
async fn biz_subscription_ack_must_match_source_request_on_open_and_recovery() {
    for resume in [false, true] {
        exercise(|endpoint, listener| async move {
            let driver = async {
                let mut peer = handshake(listener, false).await;
                if resume {
                    let sub = receive(&mut peer, "events.subscribe").await;
                    let id = &sub["params"]["subscriptionId"];
                    let next = ServerOptions::new().create(&endpoint).unwrap();
                    respond(&mut peer, &sub, json!({"subscriptionId":id,"cursor":4,"samplingReady":false,"samplingAfter":7,"sourceIntervalMs":200})).await;
                    peer.write(&json!({"eventSeq":5,"kind":"town.position_sampled","subscriptionId":id,"data":{}})).await.unwrap();
                    let ping = receive(&mut peer, "extension").await;
                    respond(&mut peer, &ping, json!({})).await;
                    drop(peer);
                    peer = handshake(next, true).await;
                }
                let sub = receive(&mut peer, "events.subscribe").await;
                let id = &sub["params"]["subscriptionId"];
                let mut ack = json!({"subscriptionId":id,"cursor":sub["params"]["cursor"],"samplingReady":false,"samplingAfter":8});
                if resume {
                    ack["sourceIntervalMs"] = json!(201);
                }
                respond(&mut peer, &sub, ack).await;
                let end = receive(&mut peer, "events.unsubscribe").await;
                assert_eq!(end["params"]["subscriptionId"], *id);
                respond(&mut peer, &end, json!({"subscriptionId":id})).await;
            };
            let cli = async {
                let c = Business::bind(endpoint.clone(), "default".into(), None, None).await.unwrap();
                let initial = c.subscribe(json!({"kinds":["town.position_sampled"],"data":{"character":"A"},"sourceIntervalMs":200,"cursor":4})).await;
                let error = if resume {
                    let mut watch = initial.unwrap();
                    assert_eq!(watch.next(&c).await.unwrap()["eventSeq"], 5);
                    let _ = c.call("extension", json!({"name":"dnf.contracts"}), None).await;
                    watch.next(&c).await.unwrap_err()
                } else {
                    initial.err().unwrap()
                };
                assert_eq!(error.json()["code"], "SUBSCRIPTION_MISMATCH");
            };
            tokio::join!(cli, driver);
        })
        .await;
    }
}

#[tokio::test]
async fn biz_overflow_discards_frames_from_previous_subscription_generation() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            let frame = |n: u64| json!({"eventSeq":n,"kind":"ui.panel_opened","subscriptionId":"test","data":{}});
            let initial = receive(&mut peer, "events.subscribe").await;
            respond(&mut peer, &initial, json!({"subscriptionId":"test","cursor":0})).await;
            for seq in 1..=129 {
                peer.write(&frame(seq)).await.unwrap();
            }
            let recovery = receive(&mut peer, "events.subscribe").await;
            assert_eq!(recovery["params"]["cursor"], 128);
            // The old sender can still drain its queue until the subscribe ACK.
            peer.write(&frame(130)).await.unwrap();
            respond(&mut peer, &recovery, json!({"subscriptionId":"test","cursor":128})).await;
            peer.write(&frame(129)).await.unwrap();
            peer.write(&frame(130)).await.unwrap();
            let end = receive(&mut peer, "events.unsubscribe").await;
            respond(&mut peer, &end, json!({"subscriptionId":"test"})).await;
        };
        let cli = async {
            let shared = Mutex::new(Session { business: true, ..Session::default() });
            let params = |cursor: u64| json!({"kinds":["ui.panel_opened"],"cursor":cursor});
            let mut first = subscribe_watch(&shared, &endpoint, "test", params(0), None, None).await.unwrap();
            while !first.events.is_closed() {
                tokio::task::yield_now().await;
            }
            for seq in 1..=128 {
                assert_eq!(first.events.recv().await.unwrap()["eventSeq"], seq);
            }
            let mut second = subscribe_watch(&shared, &endpoint, "test", params(128), Some("a"), Some("s")).await.unwrap();
            for seq in [129, 130] {
                assert_eq!(second.events.recv().await.unwrap()["eventSeq"], seq);
            }
            unsubscribe_watch(&shared, "test", &second).await;
        };
        tokio::join!(cli, driver);
    })
    .await;
}

#[tokio::test]
async fn biz_describe_checks_scope_options_and_conflicts_without_reading_state() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = handshake(listener, false).await;
            for _ in 0..6 {
                let req = receive(&mut peer, "extension").await;
                assert_eq!(req["params"]["name"], "dnf.contracts");
                let mut doc: Value = serde_json::from_str(include_str!("../../../../contracts/ui.json")).unwrap();
                for row in doc["contracts"].as_array_mut().unwrap() {
                    match row["id"].as_str() {
                        Some("ui.panel_state") => row["binding"] = json!({"method":"extension","name":"dnf.query"}),
                        Some("ui.set_panel_open") => {
                            row["binding"] = json!({"method":"act","kind":"dnf.ui.set_panel_open"});
                            row["options"]["panels"] = json!(["inventory"]);
                            row["scopes"] = json!([
                                {"match":{"panel":"unavailable"},"implementation":"not_implemented","evidence":"driver"},
                                {"match":{"panel":"ambiguous"},"implementation":"unsupported","evidence":"source1"},
                                {"match":{"panel":"ambiguous"},"implementation":"implemented","evidence":"source2"}
                            ]);
                        }
                        _ => continue,
                    }
                    row["implementation"] = json!("implemented");
                    row["assembly"] = json!("bound");
                }
                respond(&mut peer, &req, doc).await;
            }
            peer.read().await
        };
        let cli = async {
            for (flag, input, reason) in [
                ("--scope", r#"{"panel":"inventory"}"#, ""),
                ("--require", r#"{"panels":"other"}"#, "missing_option"),
                ("--scope", r#"{"panel":"unavailable"}"#, "not_implemented"),
                ("--scope", r#"{"panel":"ambiguous"}"#, "conflicting_scope"),
            ] {
                let result = call(&endpoint, &["describe", "action", "ui.set_panel_open", "--wait", "effect", flag, input]).await.unwrap();
                assert!(result.get("definition").is_some() && result["contracts"].is_array());
                assert!(result.get("fromBaseline").is_none());
                assert_eq!(result["callable"], reason.is_empty(), "{result}");
                if !reason.is_empty() {
                    assert_eq!(result["error"]["reason"], reason);
                }
                assert_eq!(result["scopeConflicts"], json!([{"panel":"ambiguous"}]));
            }
            for panel in ["inventory", "unavailable"] {
                let scope = json!({"panel":panel}).to_string();
                let result = call(&endpoint, &["describe", "action", "ui.set_panel_open",
                    "--contract-version", "1.0", "--summary", "--scope", &scope]).await.unwrap();
                assert!(result.get("definition").is_none() && result.get("contracts").is_none());
                assert_eq!(result["contractVersion"], "1.0");
                if panel == "inventory" {
                    assert_eq!(result["required"], json!(["panel","open"]));
                    assert_eq!(result["fromBaseline"], json!(["expectedOpen","character"]));
                    assert_eq!(result["options"]["waitFor"], json!(["receipt","accepted","effect"]));
                } else {
                    assert_eq!(result["callable"], false);
                    assert_eq!(result["error"]["reason"], "not_implemented");
                    assert!(result.get("required").is_none());
                }
            }
        };
        tokio::select! {_=cli=>(),extra=driver=>panic!("unexpected {extra:?}")}
    })
    .await;
}

#[tokio::test]
async fn biz_maintenance_recovers_submission_when_first_reply_is_lost() {
    exercise(|endpoint, listener| async move {
        let done = tokio::sync::Notify::new();
        let driver = async {
            let mut peer = handshake(listener, false).await;
            let next = ServerOptions::new().create(&endpoint).unwrap();
            let act = receive(&mut peer, "act").await;
            assert_eq!(act["params"]["actionId"], "original");
            assert!(act["params"].get("waitFor").is_none());
            drop(peer);
            let mut peer = handshake(next, true).await;
            let status = receive(&mut peer, "action.status").await;
            assert_eq!(status["params"], json!({"actionId":"original"}));
            respond(&mut peer, &status, json!({"actionId":"original","status":"accepted"})).await;
            let stop = receive(&mut peer, "act").await;
            assert_eq!(stop["params"]["action"],
                json!({"kind":"stop_action","targetActionId":"original"}));
            respond(&mut peer, &stop, json!({"actionId":"stop","status":"dispatched"})).await;
            done.notified().await;
        };
        let monitor = async {
            let shared = Mutex::new(Session { business: true, ..Session::default() });
            business::forward(&shared, &endpoint, &json!({"method":"__biz_bind"})).await.unwrap();
            let op = json!({"instanceId":"a","sessionId":"s","actionId":"original",
                "binding":{"kind":"dnf.demo.change","method":"act"},"contractVersion":"1.0","args":{}});
            let mut req = json!({"method":"act","expectedInstance":"a","expectedSession":"s","operation":op,
                "params":{"actionId":"original","action":{"kind":"dnf.demo.change","contractVersion":"1.0","args":{}}}});
            assert!(business::forward(&shared, &endpoint, &req).await.is_err());
            business::refresh_active(&shared, &endpoint).await;
            assert_eq!(shared.lock().await.handshakes, 2);
            req["params"] = json!({"actionId":"stop","action":{"kind":"stop_action","targetActionId":"original"}});
            business::forward(&shared, &endpoint, &req).await.unwrap();
            done.notify_one();
        };
        tokio::join!(driver, monitor);
    })
    .await;
}

#[tokio::test]
async fn biz_maintenance_resumes_active_without_reposting_or_blocking_stop() {
    exercise(|endpoint, listener| async move {
        let disconnected = tokio::sync::Notify::new();
        let checking = tokio::sync::Notify::new();
        let confirmed = tokio::sync::Notify::new();
        let driver = async {
            let mut peer = handshake(listener, false).await;
            let next = ServerOptions::new().create(&endpoint).unwrap();
            let act = receive(&mut peer, "act").await;
            assert_eq!(act["params"]["actionId"], "long");
            respond(&mut peer, &act, json!({"actionId":"long","status":"accepted"})).await;
            disconnected.notified().await;
            drop(peer);
            let mut peer = handshake(next, true).await;
            let status = receive(&mut peer, "action.status").await;
            assert_eq!(status["params"], json!({"actionId":"long"}));
            checking.notify_one();
            // The stop must reach the runtime before its original status reply.
            let stop = receive(&mut peer, "act").await;
            assert_eq!(stop["params"]["action"]["kind"], "stop_action");
            assert_eq!(stop["params"]["action"]["targetActionId"], "long");
            respond(&mut peer, &stop, json!({"actionId":"stop","status":"dispatched"})).await;
            respond(&mut peer, &status, json!({"actionId":"long","status":"not_dispatched"})).await;
            confirmed.notified().await;
        };
        let monitor = async {
            let shared = Mutex::new(Session { business: true, ..Session::default() });
            business::forward(&shared, &endpoint, &json!({"method":"__biz_bind"})).await.unwrap();
            let op = json!({"instanceId":"a","sessionId":"s","actionId":"long",
                "binding":{"kind":"dnf.demo.change","method":"act"},"contractVersion":"1.0","args":{}});
            let mut req = json!({"method":"act","expectedInstance":"a","expectedSession":"s","operation":op,
                "params":{"actionId":"long","action":{"kind":"dnf.demo.change","contractVersion":"1.0","args":{}},"waitFor":"accepted"}});
            business::forward(&shared, &endpoint, &req).await.unwrap();
            shared.lock().await.disconnected();
            disconnected.notify_one();
            req["params"] = json!({"actionId":"stop","action":{"kind":"stop_action","targetActionId":"long"}});
            let stop = async {
                checking.notified().await;
                business::forward(&shared, &endpoint, &req).await.unwrap();
            };
            tokio::join!(business::refresh_active(&shared, &endpoint), stop);
            confirmed.notify_one();
            shared.lock().await.disconnected();
            // Terminal action: a second maintenance tick must not reconnect.
            timeout(Duration::from_millis(250), business::refresh_active(&shared, &endpoint)).await.unwrap();
            assert_eq!(shared.lock().await.handshakes, 2);
        };
        tokio::join!(driver, monitor);
    })
    .await;
}

#[tokio::test]
async fn biz_local_sample_reconnect_announces_boundary_before_replay() {
    let endpoint = driver_endpoint(&Uuid::new_v4().to_string());
    let path = service_endpoint(&endpoint, Some("default"));
    let first = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&path)
        .unwrap();
    let next = ServerOptions::new().create(&path).unwrap();
    let resumed = tokio::sync::Notify::new();
    let received = tokio::sync::Notify::new();
    let service = async {
        for (pipe, id, after) in [(first, "first", 7), (next, "next", 18)] {
            pipe.connect().await.unwrap();
            let mut peer = Wire::new(pipe);
            let req = receive(&mut peer, "__watch").await;
            assert_eq!(req["expectedInstance"], "a");
            assert_eq!(req["expectedSession"], "s");
            assert_eq!(req["params"]["cursor"], 7);
            respond(
                &mut peer,
                &req,
                json!({"instanceId":"a","subscriptionId":id,
                "cursor":7,"samplingAfter":after,"samplingReady":false}),
            )
            .await;
            resumed.notified().await;
            if id == "next" {
                peer.write(&json!({"eventSeq":12,"subscriptionId":id,
                    "kind":"town.position_sampled","data":{"character":"A"}}))
                    .await
                    .unwrap();
                received.notified().await;
            }
        }
    };
    let cli = async {
        let client = Business {
            endpoint,
            owner: "default".into(),
            info: json!({"instanceId":"a","sessionId":"s","eventCapabilities":[
                {"kind":"town.position_sampled","delivery":"sample"}]}),
        };
        let mut stream = client
            .subscribe(json!({"kinds":["town.position_sampled"],
            "cursor":7,"data":{"character":"A"}}))
            .await
            .unwrap();
        resumed.notify_one();
        assert_eq!(stream.next_watch(&client).await.unwrap(), None);
        assert_eq!(stream.ack["samplingAfter"], 18);
        assert_eq!(stream.ack["subscriptionId"], "next");
        assert_eq!(stream.cursor, 7);
        resumed.notify_one();
        assert_eq!(stream.next(&client).await.unwrap()["eventSeq"], 12);
        received.notify_one();
    };
    timeout(Duration::from_secs(3), async { tokio::join!(service, cli) })
        .await
        .unwrap();
}

#[tokio::test]
async fn biz_recovered_sample_watch_uses_new_source_boundary_and_original_interval() {
    exercise(|endpoint, listener| async move {
        let delivered = tokio::sync::Notify::new();
        let boundary = tokio::sync::Notify::new();
        let driver = async {
            let mut peer = handshake(listener, false).await;
            let mut next = Some(ServerOptions::new().create(&endpoint).unwrap());
            let mut id = Value::Null;
            for (cursor, after, seq) in [(3, 6, 4), (4, 12, 10)] {
                let sub = receive(&mut peer, "events.subscribe").await;
                assert_eq!(sub["params"]["cursor"], cursor);
                assert_eq!(sub["params"]["sourceIntervalMs"], 250);
                let current = &sub["params"]["subscriptionId"];
                if id.is_null() {
                    id = current.clone();
                } else {
                    assert_eq!(id, *current);
                }
                respond(&mut peer, &sub, json!({"cursor":cursor,"subscriptionId":id,"samplingReady":false,"samplingAfter":after,"sourceIntervalMs":250})).await;
                if cursor == 4 {
                    boundary.notified().await;
                }
                peer.write(&json!({"eventSeq":seq,"subscriptionId":id,"kind":"town.position_sampled","data":{"character":"A"}})).await.unwrap();
                if cursor == 3 {
                    delivered.notified().await;
                    drop(peer);
                    peer = handshake(next.take().unwrap(), true).await;
                }
            }
            let end = receive(&mut peer, "events.unsubscribe").await;
            respond(&mut peer, &end, json!({"subscriptionId":id})).await;
        };
        let cli = async {
            let client = Business::bind(endpoint.clone(), "default".into(), None, None).await.unwrap();
            let mut stream = client.subscribe(json!({"kinds":["town.position_sampled"],"cursor":3,"sourceIntervalMs":250,"data":{"character":"A"}})).await.unwrap();
            for (seq, after) in [(4, 6), (10, 12)] {
                if seq == 10 {
                    assert_eq!(stream.next_watch(&client).await.unwrap(), None);
                    assert_eq!(stream.cursor, 4);
                    assert_eq!(stream.ack["samplingAfter"], 12);
                    assert_eq!(stream.ack["samplingReady"], false);
                    boundary.notify_one();
                }
                assert_eq!(stream.next(&client).await.unwrap()["eventSeq"], seq);
                assert_eq!(stream.ack["samplingAfter"], after);
                assert_eq!(stream.ack["sourceIntervalMs"], 250);
                assert_eq!(stream.ack["samplingReady"], false);
                if seq == 4 {
                    delivered.notify_one();
                }
            }
        };
        tokio::join!(cli, driver);
    })
    .await;
}

#[tokio::test]
async fn biz_cross_module_effect_chooses_usable_version_once_and_recovers_its_reader() {
    let dir = std::env::temp_dir().join(format!("biz-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let mut action = json!({"module":"demo","type":"action","id":"demo.change","contractVersion":"1.2",
        "params":{"type":"object","additionalProperties":false,"required":["name","amount","before","source"],
        "properties":{"name":{"type":"string"},"amount":{"type":"integer"},"before":{"type":"integer"},"source":{"type":"string"}}},
        "result":{"type":"object","required":["status","actionId"]},
        "requires":[{"type":"query","id":"meter.read","contractVersion":"1.4"}],
        "effect":{"query":"meter.read","contractVersion":"1.4","args":{"key":"name"},
            "identity":{"source":"/scope/id"},"expected":{"before":"/value/n"},"target":{"amount":"/value/n"},
            "events":[{"id":"counter.changed","contractVersion":"1.0","when":{"amount":8},"data":{"key":"name"}}]},
        "options":{"waitFor":["effect"]}});
    let mut high = action.clone();
    high["contractVersion"] = json!("1.8");
    high["options"]["waitFor"] = json!(["accepted"]);
    let mut meter = json!({"module":"counters","type":"query","id":"meter.read","contractVersion":"1.4",
        "params":{"type":"object","additionalProperties":false,"required":["key"],"properties":{"key":{"type":"string"}}},
        "result":{"type":"object","required":["value","complete","scope"],"properties":{
            "value":{"type":"object","required":["n"],"properties":{"n":{"type":"integer"}}},
            "scope":{"type":"object"},"complete":{"type":"boolean"}}}});
    let mut event = json!({"module":"signals","type":"event","id":"counter.changed","contractVersion":"1.0",
        "category":"demo","delivery":"change","params":{},"result":{"type":"object","properties":{"key":{"type":"string"}}}});
    std::fs::write(dir.join("meter.json"), "broken unrelated file").unwrap();
    std::fs::write(
        dir.join("signals.json"),
        json!({"schemaVersion":1,"contracts":[event]}).to_string(),
    )
    .unwrap();
    event["implementation"] = json!("implemented");
    event["assembly"] = json!("bound");
    event["binding"] = json!({"method":"events.subscribe","kind":"counter.changed"});
    std::fs::write(
        dir.join("demo.json"),
        json!({"schemaVersion":1,"contracts":[action,high]}).to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("counters.json"),
        json!({"schemaVersion":1,"contracts":[meter]}).to_string(),
    )
    .unwrap();
    for row in [&mut action, &mut high, &mut meter] {
        row["implementation"] = json!("implemented");
        row["assembly"] = json!("bound");
        row["binding"] = if row["type"] == "query" {
            json!({"method":"extension","name":"dnf.query"})
        } else {
            json!({"method":"act","kind":"dnf.demo.change"})
        };
    }
    let root = dir.to_str().unwrap().to_owned();
    exercise(|endpoint, listener| async move {
        let removed = tokio::sync::Notify::new();
        let driver = async {
            let mut peer = handshake(listener, false).await;
            for _ in 0..2 {
                let doc = receive(&mut peer, "extension").await;
                assert_eq!(doc["params"]["args"]["module"], "demo");
                respond(
                    &mut peer,
                    &doc,
                    json!({"schemaVersion":1,"contracts":[action,high]}),
                )
                .await;
                let query = receive(&mut peer, "extension").await;
                assert_eq!(query["params"]["args"]["module"], "counters");
                respond(
                    &mut peer,
                    &query,
                    json!({"schemaVersion":1,"contracts":[meter]}),
                )
                .await;
            }
            let mut sent = Value::Null;
            let mut subscription = Value::Null;
            for n in [3, 8, 8] {
                let req = receive(&mut peer, "extension").await;
                assert_eq!(
                    req["params"]["args"],
                    json!({"id":"meter.read","contractVersion":"1.4","args":{"key":"X"}})
                );
                respond(
                    &mut peer,
                    &req,
                    json!({"value":{"n":n},"complete":true,"scope":{"id":"stable"}}),
                )
                .await;
                if n == 3 {
                    let query = receive(&mut peer, "extension").await;
                    assert_eq!(query["params"]["args"]["module"], "signals");
                    respond(
                        &mut peer,
                        &query,
                        json!({"schemaVersion":1,"contracts":[event]}),
                    )
                    .await;
                    let sub = receive(&mut peer, "events.subscribe").await;
                    subscription = sub["params"]["subscriptionId"].clone();
                    assert_eq!(sub["params"]["kinds"], json!(["counter.changed"]));
                    assert_eq!(sub["params"]["data"], json!({"key":"X"}));
                    respond(
                        &mut peer,
                        &sub,
                        json!({"cursor":3,"subscriptionId":subscription}),
                    )
                    .await;
                    let req = receive(&mut peer, "act").await;
                    assert_eq!(
                        req["params"]["action"],
                        json!({"kind":"dnf.demo.change","contractVersion":"1.2",
                        "args":{"name":"X","amount":8,"before":3,"source":"stable"}})
                    );
                    sent = req["params"]["actionId"].clone();
                    respond(
                        &mut peer,
                        &req,
                        json!({"actionId":sent,"status":"dispatched"}),
                    )
                    .await;
                } else if !sent.is_null() {
                    let end = receive(&mut peer, "events.unsubscribe").await;
                    assert_eq!(end["params"]["subscriptionId"], subscription);
                    respond(&mut peer, &end, json!({"subscriptionId":subscription})).await;
                    removed.notify_one();
                    let req = receive(&mut peer, "action.status").await;
                    assert_eq!(req["params"]["actionId"], sent);
                    respond(
                        &mut peer,
                        &req,
                        json!({"actionId":sent,"status":"dispatched"}),
                    )
                    .await;
                    sent = Value::Null;
                    let query = receive(&mut peer, "extension").await;
                    assert_eq!(query["params"]["args"]["module"], "counters");
                    meter["result"]["properties"]["value"]["properties"]["extra"] =
                        json!({"type":"string"});
                    respond(
                        &mut peer,
                        &query,
                        json!({"schemaVersion":1,"contracts":[meter]}),
                    )
                    .await;
                }
            }
            peer.read().await
        };
        let cli = async {
            let args = [
                "act",
                "demo.change",
                r#"{"name":"X","amount":8}"#,
                "--contracts",
                &root,
                "--wait",
                "effect",
            ];
            let mut fixed = args.to_vec();
            fixed.extend(["--contract-version", "1.8"]);
            assert_eq!(
                call(&endpoint, &fixed).await.unwrap_err().json()["reason"],
                "missing_option"
            );
            let reply = call(&endpoint, &args).await.unwrap();
            assert_eq!(reply["effect"], true);
            assert_eq!(reply["operation"]["contractVersion"], "1.2");
            assert!(reply["observation"]["subscription"].is_object());
            removed.notified().await;
            let status = call(
                &endpoint,
                &[
                    "status",
                    &json!({"ok":true,"result":reply}).to_string(),
                    "--contracts",
                    &root,
                ],
            )
            .await
            .unwrap();
            assert_eq!(status["effect"], true);
            assert_eq!(status["operation"], reply["operation"]);
        };
        tokio::select! {_=cli=>(),extra=driver=>panic!("unexpected {extra:?}")}
    })
    .await;
    for file in ["demo.json", "meter.json", "counters.json", "signals.json"] {
        std::fs::remove_file(dir.join(file)).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();
}

#[tokio::test]
async fn biz_stop_only_controls_the_original_pending_action_and_never_reposts() {
    for mode in ["queued", "pending", "lost"] {
        exercise(|endpoint, listener| async move {
            let driver = async {
                let mut peer = handshake(listener, false).await;
                describe(&mut peer).await;
                panel(&mut peer, false).await;
                let req = single_write(&mut peer).await;
                let target = &req["params"]["actionId"];
                assert_eq!(req["params"]["waitFor"], "accepted");
                respond(&mut peer, &req, json!({"actionId":target,"status":"accepted"})).await;
                let stop = receive(&mut peer, "act").await;
                let id = &stop["params"]["actionId"];
                assert_ne!(id, target);
                assert_eq!(stop["params"]["action"], json!({"kind":"stop_action","targetActionId":target}));
                if mode == "lost" {
                    let next = ServerOptions::new().create(&endpoint).unwrap();
                    drop(peer);
                    peer = handshake(next, true).await;
                } else {
                    respond(
                        &mut peer,
                        &stop,
                        json!({"actionId":id,"status":"dispatched",
                        "detail":{"targetActionId":target,"stopRequested":true,"stage":if mode=="queued"{"cancelled"}else{"pending"}}}),
                    )
                    .await;
                }
                let status = receive(&mut peer, "action.status").await;
                assert_eq!(status["params"]["actionId"], *target);
                let reply = if mode == "queued" {
                    json!({"actionId":target,"status":"rejected","detail":{"code":"ACTION_CANCELLED","stopRequested":true,"notExecuted":true,"released":true}})
                } else {
                    json!({"actionId":target,"status":"accepted","detail":{"stopRequested":true,"stage":"executing"}})
                };
                respond(&mut peer, &status, reply).await;
                peer.read().await
            };
            let cli = async {
                let mut args = OPEN.to_vec();
                args.extend(["--wait", "accepted"]);
                let original = call(&endpoint, &args).await.unwrap();
                let op = &original["operation"];
                for field in ["owner", "actionId", "instanceId", "args"] {
                    let mut forged = op.clone();
                    forged[field] = json!("wrong");
                    assert!(call(&endpoint, &["stop", &forged.to_string()]).await.is_err());
                }
                let wrapped = json!({"ok":true,"result":original});
                assert!(call(&endpoint, &["stop", &wrapped.to_string()]).await.is_err());
                let op = op.to_string();
                let result = call(&endpoint, &["stop", &op]).await;
                assert_eq!(result.is_err(), mode == "lost");
                let report = result.unwrap_or_else(Failure::json);
                assert_eq!(report["stopRequested"], true);
                if mode == "queued" {
                    assert_eq!(report["stopped"], true);
                    assert_eq!(report["released"], true);
                } else {
                    assert!(report["stopped"].is_null() && report["released"].is_null());
                }
                let duplicate = call(&endpoint, &["stop", &op]).await.unwrap_err().json();
                assert_eq!(duplicate["code"], "STOP_ALREADY_REQUESTED");
            };
            tokio::select! {_=cli=>(),extra=driver=>panic!("unexpected {extra:?}")}
        })
        .await;
    }
}

#[test]
fn s9a5_close_negotiates_one_verified_route_without_fallback() {
    let mut hello = json!({"apiVersion":{"major":1,"minor":2},
        "actionCapabilities":[{"kind":"close"},{"kind":"dnf.ui.close_client"}],
        "capabilities":["act.close","act.dnf.ui.close_client"],
        "closeAction":{"kind":"dnf.ui.close_client","contractVersion":"1.0"}});
    assert_eq!(
        close_request(&hello, 42).unwrap(),
        json!({"kind":"dnf.ui.close_client",
        "contractVersion":"1.0","args":{"pid":42,"confirm":true}})
    );
    let mut bad = hello.clone();
    bad["capabilities"] = json!(["act.close"]);
    assert!(close_request(&bad, 42).is_err());
    bad = hello.clone();
    bad["actionCapabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"dnf.ui.close_client"}));
    assert!(close_request(&bad, 42).is_err());
    for invalid in [
        json!(null),
        json!({"kind":"missing","contractVersion":"1.0"}),
        json!({"kind":"close","contractVersion":"1.0"}),
        json!({"kind":"dnf.ui.close_client","contractVersion":"any"}),
        json!({"kind":"dnf.ui.close_client"}),
    ] {
        hello["closeAction"] = invalid;
        assert_eq!(
            close_request(&hello, 42).unwrap_err().json()["code"],
            "DISCOVERY_MISMATCH"
        );
    }
    hello.as_object_mut().unwrap().remove("closeAction");
    assert_eq!(close_request(&hello, 42).unwrap(), json!({"kind":"close"}));
    hello["actionCapabilities"] = json!([]);
    assert!(close_request(&hello, 42).is_err());
}

#[tokio::test]
async fn s9a5_close_pipe_dispatches_once_and_requires_the_original_pid_to_exit() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            listener.connect().await.unwrap();
            let mut peer = Wire::new(listener);
            let open = receive(&mut peer, "session.open").await;
            let info = json!({"driver":"fixture","build":"synthetic","api":{"major":1,"minor":1},
                "actionCapabilities":[{"kind":"dnf.ui.close_client"},{"kind":"close"}],
                "closeAction":{"kind":"dnf.ui.close_client","contractVersion":"1.0"},
                "capabilities":["act.dnf.ui.close_client"]});
            let mut hello = info.clone();
            hello["instanceId"] = json!("a");
            hello["sessionId"] = json!("s");
            hello["resumeToken"] = json!("private");
            hello["cursor"] = json!(0);
            hello["driverApiVersion"] = info["api"].clone();
            hello["apiVersion"] = json!({"major":1,"minor":2});
            respond(&mut peer, &open, hello).await;
            let discovery = receive(&mut peer, "info").await;
            respond(&mut peer, &discovery, info).await;
            let act = receive(&mut peer, "act").await;
            assert_eq!(
                act["params"]["action"],
                json!({"kind":"dnf.ui.close_client",
                "contractVersion":"1.0","args":{"pid":std::process::id(),"confirm":true}})
            );
            respond(
                &mut peer,
                &act,
                json!({"actionId":act["params"]["actionId"],"status":"dispatched"}),
            )
            .await;
            let more = peer.read().await;
            assert!(more.is_err(), "unexpected second close: {more:?}");
            act["params"]["actionId"].clone()
        };
        let cli = async {
            let mut session = Session::default();
            let invalid = session
                .close(&endpoint, json!({"expectedPid":0}), Some("a"), None)
                .await
                .unwrap_err()
                .json();
            assert_eq!(invalid["code"], "INSTANCE_CHANGED");
            let result = session
                .close(
                    &endpoint,
                    json!({"expectedPid":std::process::id(),"timeoutMs":200}),
                    Some("a"),
                    None,
                )
                .await
                .unwrap_err()
                .json();
            assert_eq!(result["code"], "CLOSE_TIMEOUT");
            assert_eq!(result["status"], "dispatched");
            result["actionId"].clone()
        };
        let (sent, tracked) = tokio::join!(driver, cli);
        assert_eq!(sent, tracked);
    })
    .await;
}

#[tokio::test]
async fn s9a5_biz_cleanup_only_uses_the_original_pending_record_and_submits_once() {
    exercise(|endpoint, listener| async move {
        let driver = async {
            let mut peer = attach_with_close(listener, false, "a", true).await;
            let write = receive(&mut peer, "act").await;
            assert_eq!(write["params"]["actionId"], "original");
            respond(
                &mut peer,
                &write,
                json!({"actionId":"original","status":"accepted"}),
            )
            .await;
            let close = receive(&mut peer, "act").await;
            assert_eq!(
                close["params"]["action"],
                json!({"kind":"dnf.ui.close_client",
                "contractVersion":"1.0","args":{"pid":std::process::id(),"confirm":true}})
            );
            let id = close["params"]["actionId"].clone();
            respond(
                &mut peer,
                &close,
                json!({"actionId":id,"status":"rejected"}),
            )
            .await;
            assert!(timeout(Duration::from_millis(150), peer.read())
                .await
                .is_err());
            id
        };
        let cli = async {
            let client = Business::bind(endpoint.clone(), "default".into(), None, None)
                .await
                .unwrap();
            let op = json!({"endpoint":endpoint,"owner":"default","sessionId":"s","instanceId":"a",
                "actionId":"original","binding":{"method":"act","kind":"dnf.demo.change"},
                "contractVersion":"1.0","args":{}});
            client
                .call(
                    "act",
                    json!({"actionId":"original","action":{"kind":"dnf.demo.change",
                "contractVersion":"1.0","args":{}},"waitFor":"accepted"}),
                    Some(&op),
                )
                .await
                .unwrap();
            let params = json!({"expectedPid":std::process::id(),"timeoutMs":500});
            let mut wrong = op.clone();
            wrong["args"] = json!({"unexpected":true});
            let bad = client
                .call("__biz_close", params.clone(), Some(&wrong))
                .await
                .unwrap_err()
                .json();
            assert_eq!(bad["code"], "OPERATION_MISMATCH");
            let refused = client
                .call("__biz_close", params.clone(), Some(&op))
                .await
                .unwrap_err()
                .json();
            assert_eq!(refused["code"], "CLOSE_REJECTED");
            let retry = client
                .call("__biz_close", params, Some(&op))
                .await
                .unwrap_err()
                .json();
            assert_eq!(retry["code"], "CLOSE_ALREADY_REQUESTED");
            assert_eq!(retry["actionId"], refused["actionId"]);
            refused["actionId"].clone()
        };
        let (sent, tracked) = tokio::join!(driver, cli);
        assert_eq!(sent, tracked);
    })
    .await;
}
