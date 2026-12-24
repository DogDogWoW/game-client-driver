#![cfg(windows)]

use serde_json::{json, Value};
use std::{
    collections::hash_map::DefaultHasher,
    fs,
    hash::{Hash, Hasher},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::windows::named_pipe::ServerOptions,
    process::Command,
    time::timeout,
};
use uuid::Uuid;

struct Catalog(PathBuf);

impl Drop for Catalog {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("demo.json"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[tokio::test]
async fn lost_local_act_reply_only_queries_original_action_and_never_uses_v7() {
    let instance = format!("biz-{}", Uuid::new_v4());
    let mut hash = DefaultHasher::new();
    format!(r"\\.\pipe\game-driver-{instance}").hash(&mut hash);
    let old_path = format!(r"\\.\pipe\game-driverctl-session-v7-{:016x}", hash.finish());
    "default".hash(&mut hash);
    let prior = ServerOptions::new()
        .first_pipe_instance(true)
        .create(format!(
            r"\\.\pipe\game-driverctl-session-biz3-{:016x}",
            hash.finish()
        ))
        .unwrap();
    let path = format!(
        r"\\.\pipe\game-driverctl-session-biz4-{:016x}",
        hash.finish()
    );
    let old = ServerOptions::new()
        .first_pipe_instance(true)
        .create(old_path)
        .unwrap();
    let mut listener = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&path)
        .unwrap();

    let dir = std::env::temp_dir().join(&instance);
    fs::create_dir(&dir).unwrap();
    let catalog = Catalog(dir);
    let mut contracts = json!({"schemaVersion":1,"contracts":[{
        "type":"action","id":"demo.send","contractVersion":"1.7","module":"demo",
        "params":{"type":"object","additionalProperties":false,"required":[],"properties":{}},"result":{},"options":{}
    }]});
    fs::write(catalog.0.join("demo.json"), contracts.to_string()).unwrap();
    contracts["contracts"][0]["implementation"] = json!("implemented");
    contracts["contracts"][0]["assembly"] = json!("bound");
    contracts["contracts"][0]["binding"] = json!({"method":"act","kind":"dnf.demo.send"});
    contracts["contracts"][0]["options"]["waitFor"] = json!(["accepted"]);

    let exercise = async {
        let child = Command::new(env!("CARGO_BIN_EXE_game-driverctl"))
            .args([
                "--instance",
                &instance,
                "biz",
                "act",
                "demo.send",
                "{}",
                "--contract-version",
                "1.7",
                "--wait",
                "accepted",
                "--contracts",
            ])
            .arg(&catalog.0)
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let output = child.wait_with_output();
        tokio::pin!(output);
        let mut action_id = Value::Null;
        // Keep successful replies open until the child reads them. Drop only the act pipe.
        let mut replies = Vec::new();
        for method in ["__biz_bind", "extension", "act", "action.status"] {
            tokio::select! {
                connected = listener.connect() => connected.unwrap(),
                early = &mut output => panic!("CLI exited before {method}: {:?}", early.unwrap()),
            }
            let next = ServerOptions::new().create(&path).unwrap();
            let mut pipe = BufReader::new(std::mem::replace(&mut listener, next));
            let mut line = String::new();
            pipe.read_line(&mut line).await.unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert!(req["requestId"].is_string());
            assert_eq!(req["method"], method);
            if method != "__biz_bind" {
                assert_eq!(req["expectedInstance"], "instance-A");
                assert_eq!(req["expectedSession"], "session-A");
            }
            let params = &req["params"];
            let result = match method {
                "__biz_bind" => json!({
                    "instanceId":"instance-A","sessionId":"session-A",
                    "apiVersion":{"major":1,"minor":2},"driver":"demo","build":"mock",
                    "api":{"major":1,"minor":1},
                    "capabilities":["act.waitFor.accepted","act.dnf.demo.send"],
                    "extensions":[{"name":"dnf.contracts","version":{"major":1,"minor":0}}],
                    "actionCapabilities":[{"kind":"dnf.demo.send"}],"eventKinds":[]
                }),
                "extension" => {
                    assert_eq!(params["name"], "dnf.contracts");
                    contracts.clone()
                }
                "act" => {
                    assert_eq!(params["waitFor"], "accepted");
                    assert_eq!(
                        params["action"],
                        json!({"kind":"dnf.demo.send","contractVersion":"1.7","args":{}})
                    );
                    action_id = params["actionId"].clone();
                    assert!(action_id.as_str().is_some_and(|id| !id.is_empty()));
                    continue;
                }
                "action.status" => {
                    assert_eq!(params["actionId"], action_id);
                    json!({"actionId":action_id,"status":"dispatched"})
                }
                _ => unreachable!(),
            };
            let reply = json!({"requestId":req["requestId"],"ok":true,"result":result});
            pipe.get_mut()
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
            replies.push(pipe);
        }
        let output = tokio::select! {
            biased;
            _ = listener.connect() => panic!("unexpected request after status"),
            result = output => result.unwrap(),
        };
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(output.status.success(), "{reply}");
        assert_eq!(reply["result"]["operation"]["actionId"], action_id);
        assert_eq!(reply["result"]["phase"], "dispatched");
    };
    tokio::select! {
        biased;
        _ = old.connect() => panic!("business call connected to legacy v7 service"),
        _ = prior.connect() => panic!("business call used an obsolete business session"),
        result = timeout(Duration::from_secs(10), exercise) => result.unwrap(),
    }
}
