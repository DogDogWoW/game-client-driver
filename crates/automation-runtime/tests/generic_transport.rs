use automation_runtime::{BackendIdentity, DriverRuntime};
use driver_api::{
    ActionOutcome, ActionPhase, ApiVersion, DriverError, DriverIdentity, DriverInfo, DriverResult,
    DriverV1, PanelCapability, PanelSnapshot, PanelStatus, UiNode,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use uuid::Uuid;

#[derive(Default)]
struct Counter(u64);

impl DriverV1 for Counter {
    fn identity(&self) -> Option<DriverIdentity> {
        Some(DriverIdentity {
            game_id: "counter_game".into(),
            game_version: "2.0.0".into(),
            driver_id: "counter".into(),
            driver_version: "3.0.0".into(),
        })
    }

    fn info(&self) -> DriverInfo {
        DriverInfo {
            driver: "counter".into(),
            build: "fixture".into(),
            api: ApiVersion { major: 1, minor: 1 },
            capabilities: vec!["panel.read".into()],
            extensions: vec![],
        }
    }

    fn state(&mut self) -> DriverResult<Value> {
        Ok(json!({"counter":self.0}))
    }

    fn tree(&mut self, _parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        Ok(vec![])
    }

    fn panels(&self) -> Vec<PanelCapability> {
        vec![PanelCapability {
            panel: "metrics".into(),
            fields: vec!["count".into()],
            scenes: vec![],
        }]
    }

    fn panel_read(&mut self, panel: &str) -> DriverResult<PanelSnapshot> {
        Ok(PanelSnapshot {
            panel: panel.into(),
            character: None,
            status: PanelStatus::Loaded,
            source: None,
            slots: vec![
                json!({"slot":"value","occupancy":"occupied","count":self.0})
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            containers: Default::default(),
        })
    }

    fn validate_action(&self, action: &Value, _api: ApiVersion) -> DriverResult<()> {
        if action["kind"] == "increment_counter" && action["delta"].as_u64().is_some() {
            Ok(())
        } else {
            Err(DriverError::new(
                "INVALID_PARAMS",
                "Expected a counter increment",
            ))
        }
    }

    fn act(&mut self, action: Value) -> DriverResult<ActionOutcome> {
        self.0 += action["delta"].as_u64().unwrap();
        Ok(ActionOutcome {
            status: ActionPhase::Observed,
            detail: json!({"counter":self.0}),
        })
    }
}

async fn call(
    client: &mut BufReader<impl AsyncRead + AsyncWrite + Unpin>,
    method: &str,
    params: Value,
) -> Value {
    let id = Uuid::new_v4().to_string();
    let request = json!({"requestId":id,"method":method,"params":params});
    client
        .get_mut()
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let mut line = String::new();
        assert!(client.read_line(&mut line).await.unwrap() > 0);
        let reply: Value = serde_json::from_str(&line).unwrap();
        if reply["requestId"] == id {
            assert_eq!(reply["ok"], true, "{reply}");
            return reply["result"].clone();
        }
    }
}

async fn exercise(stream: impl AsyncRead + AsyncWrite + Unpin, backend: Option<&str>) {
    let mut client = BufReader::new(stream);
    let info = call(
        &mut client,
        "session.open",
        json!({"apiVersions":[{"major":1,"minor":2}]}),
    )
    .await;
    assert_eq!(info["panels"][0]["panel"], "metrics");
    assert_eq!(info["apiVersion"], json!({"major":1,"minor":2}));
    let reported = call(&mut client, "info", json!({})).await;
    assert_eq!(reported["build"], "fixture");
    assert_eq!(reported["api"], json!({"major":1,"minor":1}));
    if let Some(backend) = backend {
        assert_eq!(
            info["identity"],
            json!({
                "gameId":"counter_game","gameVersion":"2.0.0","driverId":"counter",
                "driverVersion":"3.0.0","backendId":backend,"backendVersion":"4.0.0",
            })
        );
        assert_eq!(reported["identity"], info["identity"]);
    } else {
        assert!(info.get("identity").is_none());
        assert!(reported.get("identity").is_none());
    }
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let request = json!({"actionId":format!("{millis}:{}",Uuid::new_v4()),
                         "action":{"kind":"increment_counter","delta":2}});
    let receipt = call(&mut client, "act", request.clone()).await;
    assert_eq!(receipt["detail"]["counter"], 2);
    assert_eq!(call(&mut client, "act", request).await, receipt);
    let state = call(&mut client, "state", json!({})).await;
    assert_eq!(state["snapshot"], json!({"counter":2}));
    let panel = call(
        &mut client,
        "panel.read",
        json!({"panel":"metrics","fields":["count"]}),
    )
    .await;
    assert_eq!(panel["slots"][0]["count"], 2);
}

#[tokio::test]
async fn generic_driver_over_duplex() {
    let (client, server) = tokio::io::duplex(8192);
    let runtime = DriverRuntime::start(Counter::default());
    let connection = tokio::spawn(async move { runtime.serve_connection(server).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), exercise(client, None))
        .await
        .unwrap();
    connection.await.unwrap().unwrap();
}

#[cfg(all(windows, feature = "windows-pipe"))]
#[tokio::test]
async fn generic_driver_over_windows_pipe() {
    use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
    let endpoint = format!(r"\\.\pipe\game-driver-fixture-{}", Uuid::new_v4());
    let server = ServerOptions::new()
        .reject_remote_clients(true)
        .create(&endpoint)
        .unwrap();
    let client = ClientOptions::new().open(endpoint).unwrap();
    server.connect().await.unwrap();
    let runtime = DriverRuntime::start_with_backend(
        Counter::default(),
        BackendIdentity {
            id: "named-pipe".into(),
            version: "4.0.0".into(),
        },
    );
    let connection = tokio::spawn(async move { runtime.serve_connection(server).await });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        exercise(client, Some("named-pipe")),
    )
    .await
    .unwrap();
    connection.await.unwrap().unwrap();
}
