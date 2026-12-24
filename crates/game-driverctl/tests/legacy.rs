#![cfg(windows)]

use serde_json::{json, Value};
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    process::Command,
    time::timeout,
};
use uuid::Uuid;

const CLI: &str = env!("CARGO_BIN_EXE_game-driverctl");
const LIMIT: Duration = Duration::from_secs(8);

// Bind the old service before spawning the CLI. No driver or resident process is needed.
fn fixture() -> (Command, String, NamedPipeServer) {
    let instance = format!("legacy-{}", Uuid::new_v4());
    let mut hash = DefaultHasher::new();
    format!(r"\\.\pipe\game-driver-{instance}").hash(&mut hash);
    let path = format!(r"\\.\pipe\game-driverctl-session-v7-{:016x}", hash.finish());
    let pipe = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&path)
        .unwrap();
    let mut cli = Command::new(CLI);
    cli.args(["--instance", &instance])
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    (cli, path, pipe)
}

async fn respond(pipe: &mut NamedPipeServer, mut reply: Value) -> Value {
    pipe.connect().await.unwrap();
    let mut line = String::new();
    BufReader::new(&mut *pipe)
        .read_line(&mut line)
        .await
        .unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    assert!(request["requestId"].is_string());
    reply["requestId"] = request["requestId"].clone();
    pipe.write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    request
}

#[tokio::test]
async fn conflicting_selectors_fail_before_connecting() {
    let output = Command::new(CLI)
        .args(["--instance", "test", "info", "--pid", "4294967295"])
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"ok":false,"error":{"code":"CLI_ERROR","message":"choose one of endpoint, pid or instance"}})
    );
}

#[tokio::test]
async fn legacy_requests_keep_payloads_exit_codes_and_single_line_replies() {
    let id = format!("1700000000000:{}", Uuid::new_v4());
    for (method, params, reply, code) in [
        (
            "extension",
            json!({"name":"legacy.inventory_state","args":{}}),
            json!({"ok":true,"result":{"open":false,"windowRef":null}}),
            0,
        ),
        (
            "action",
            json!({"actionId":id,"action":{"kind":"set_panel_open","panel":"inventory","open":true}}),
            json!({"ok":false,"error":{"code":"OUTCOME_UNKNOWN","actionId":id,"cause":{"code":"INSTANCE_CHANGED"}}}),
            1,
        ),
    ] {
        timeout(LIMIT, async {
            let (mut cli, _, mut pipe) = fixture();
            let child = cli.args([method, &params.to_string()]).spawn().unwrap();
            let request = respond(&mut pipe, reply.clone()).await;
            assert_eq!(request["method"], method);
            assert_eq!(request["params"], params);
            let output = child.wait_with_output().await.unwrap();
            assert_eq!(output.status.code(), Some(code));
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert_eq!(stdout.lines().count(), 1);
            assert_eq!(serde_json::from_str::<Value>(&stdout).unwrap(), reply);
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn legacy_watch_resumes_from_last_printed_event_and_ignores_replay() {
    timeout(LIMIT, async {
        let (mut cli, path, mut pipe) = fixture();
        let mut filter = json!({"kinds":["ui.panel_opened"],"data":{"panel":"inventory"}});
        let mut params = filter.clone();
        params["limit"] = json!(2);
        let mut child = cli.args(["watch", &params.to_string()]).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let ack = |cursor: u64| json!({"ok":true,"result":{"instanceId":"A","cursor":cursor}});
        let first = respond(&mut pipe, ack(10)).await;
        assert_eq!(first["method"], "__watch");
        assert_eq!(first["params"], filter);
        let event = |seq: u64| json!({"eventSeq":seq,"kind":"ui.panel_opened","data":{"panel":"inventory"}});
        let one = event(11);
        let two = event(13);
        pipe.write_all(format!("{one}\n").as_bytes()).await.unwrap();
        let line = lines.next_line().await.unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), one);

        // Keep the service name live across the disconnect, after the CLI flushed event 11.
        let mut next = ServerOptions::new().create(&path).unwrap();
        drop(pipe);
        let resume = respond(&mut next, ack(11)).await;
        filter["cursor"] = json!(11);
        assert_eq!(resume["method"], "__watch");
        assert_eq!(resume["params"], filter);
        assert_eq!(resume["expectedInstance"], "A");
        next.write_all(format!("{one}\n{two}\n").as_bytes()).await.unwrap();
        let line = lines.next_line().await.unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), two);
        assert!(lines.next_line().await.unwrap().is_none());
        assert_eq!(child.wait().await.unwrap().code(), Some(0));
    })
    .await
    .unwrap();
}
