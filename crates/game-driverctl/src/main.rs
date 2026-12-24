mod biz;
mod launch;
mod scenario;
mod session;

use serde::Deserialize;
use serde_json::{json, Value};
use session::{driver_endpoint, invoke, Failure};
use windows_sys::Win32::{
    Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE},
    System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
};

fn invalid(message: impl Into<String>) -> Failure {
    Failure::Remote(json!({"code":"CLI_ERROR","message":message.into()}))
}

fn endpoint(selection: &Value) -> Result<Option<String>, Failure> {
    if selection
        .as_object()
        .is_some_and(|options| options.len() > 1)
    {
        return Err(invalid("choose one of endpoint, pid or instance"));
    }
    if let Some(value) = selection.get("endpoint") {
        let path = value
            .as_str()
            .filter(|path| path.starts_with(session::PREFIX) && path.len() > session::PREFIX.len());
        return path
            .map(|path| Some(path.to_owned()))
            .ok_or_else(|| invalid("endpoint must be a local named-pipe path"));
    }
    if let Some(value) = selection.get("instance") {
        let instance = value.as_str().filter(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        });
        return instance
            .map(|name| Some(driver_endpoint(name)))
            .ok_or_else(|| invalid("invalid instance name"));
    }
    if let Some(value) = selection.get("pid") {
        let pid = value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|pid| *pid > 0 && *pid <= u32::MAX.into());
        return pid
            .map(|pid| Some(driver_endpoint(&pid.to_string())))
            .ok_or_else(|| invalid("invalid PID"));
    }
    Ok(None)
}

fn release_info() -> Value {
    let agent = automation_core::AGENT_API_VERSION;
    let api = driver_api::DRIVER_API_VERSION;
    let agent_versions: Vec<String> = (0..=agent.minor)
        .map(|minor| format!("{}.{minor}", agent.major))
        .collect();
    json!({
        "schema_version": "1.0",
        "component": "driver",
        "version": env!("CARGO_PKG_VERSION"),
        "agent_api": agent_versions,
        "dnf_contracts": "1.0",
        "driver_api": format!("{}.{}", api.major, api.minor),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
    })
}

#[derive(Deserialize)]
struct InstalledPlugin {
    id: String,
    plugin: String,
}

fn doctor() -> Result<Value, Failure> {
    let executable = std::env::current_exe()?;
    let mut installed: Vec<_> = [
        ("tools", "game-driverctl.exe"),
        ("mock", "driver-mock.exe"),
        ("signal-garden", "driver-signal-garden.exe"),
    ]
    .into_iter()
    .filter_map(|(id, name)| {
        (id == "tools" || executable.with_file_name(name).is_file()).then_some(id.to_owned())
    })
    .collect();
    if let Ok(bytes) = std::fs::read(executable.with_file_name("adapter.json")) {
        if let Ok(adapter) = serde_json::from_slice::<InstalledPlugin>(&bytes) {
            let path = std::path::Path::new(&adapter.plugin);
            if path.file_name() == Some(path.as_os_str())
                && path.extension().is_some_and(|ext| ext == "dll")
                && executable.with_file_name(path).is_file()
            {
                installed.push(adapter.id);
            }
        }
    }
    let mut result = release_info();
    result["installed_components"] = json!(installed);
    result["endpoints"] = json!(session::sessions()?);
    Ok(result)
}

async fn execute() -> Result<Option<Value>, Failure> {
    let mut args = std::env::args().skip(1);
    let mut selection = json!({});
    let mut positional = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--endpoint" | "--pid" | "--instance" => {
                let name = &arg[2..];
                if selection.get(name).is_some() {
                    return Err(invalid(format!("duplicate option {arg}")));
                }
                selection[name] = json!(args
                    .next()
                    .ok_or_else(|| invalid(format!("missing value after {arg}")))?);
            }
            _ => positional.push(arg),
        }
    }
    let target = endpoint(&selection)?;
    let Some(command) = positional.first().map(String::as_str) else {
        return Err(invalid("game-driverctl [--pid PID | --endpoint PIPE | --instance NAME] <version|doctor|sessions|start|run|info|snapshot|tree|find|ui.read|panel.read|action|extension|wait|watch|close|biz>"));
    };
    match (command, &positional[1..]) {
        ("biz", rest) => return biz::execute(target, rest).await,
        ("__serve", [endpoint]) | ("__serve_biz", [endpoint, _]) => {
            endpoint
                .as_str()
                .starts_with(session::PREFIX)
                .then_some(())
                .ok_or_else(|| invalid("invalid endpoint"))?;
            tokio::task::LocalSet::new()
                .run_until(session::serve(
                    endpoint,
                    positional.get(2).map(String::as_str),
                ))
                .await?;
            Ok(Value::Null)
        }
        ("version" | "--version", []) if target.is_none() => {
            println!("game-driverctl {}", env!("CARGO_PKG_VERSION"));
            return Ok(None);
        }
        ("version", [flag]) if flag == "--json" && target.is_none() => Ok(release_info()),
        ("doctor", []) if target.is_none() => {
            let info = doctor()?;
            println!("game-driverctl {}", env!("CARGO_PKG_VERSION"));
            println!(
                "Local driver pipes: {}",
                info["endpoints"].as_array().unwrap().len()
            );
            return Ok(None);
        }
        ("doctor", [flag]) if flag == "--json" && target.is_none() => doctor(),
        ("version" | "--version" | "doctor", _) => Err(invalid(
            "version and doctor take only an optional --json and no target",
        )),
        ("sessions", []) if target.is_none() => Ok(json!({"endpoints":session::sessions()?})),
        ("run" | "start", [file]) => scenario::run(file, target, command == "start").await,
        ("sessions" | "run" | "start", _) => Err(invalid(
            "sessions takes no arguments, run and start take one JSON file",
        )),
        (method, rest) if rest.len() <= 1 => {
            let params = rest
                .first()
                .map(|value| serde_json::from_str(value))
                .transpose()
                .map_err(|error| invalid(format!("invalid params JSON: {error}")))?
                .unwrap_or_else(|| json!({}));
            let target = scenario::target_or_discover(target)?;
            if method == "watch" {
                session::watch(&target, params).await?;
                return Ok(None);
            }
            invoke(&target, method, params).await
        }
        _ => Err(invalid("command takes at most one JSON argument")),
    }
    .map(Some)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    // Child processes have their own standard streams. Close off inheritance of the CLI's
    // capture handles so callers consuming stdout to EOF can finish while the child is alive.
    for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            let handle = GetStdHandle(stream);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
    match execute().await {
        Ok(Some(result)) => {
            println!("{}", json!({"ok":true,"result":result}));
            std::process::ExitCode::SUCCESS
        }
        Ok(None) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            println!("{}", json!({"ok":false,"error":error.json()}));
            std::process::ExitCode::FAILURE
        }
    }
}
