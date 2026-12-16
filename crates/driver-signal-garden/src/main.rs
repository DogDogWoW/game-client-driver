use automation_runtime::{BackendIdentity, DriverRuntime};
use driver_api::{
    ActionCapability, ActionEvidence, ActionOutcome, ActionPhase, ApiVersion, DriverError,
    DriverIdentity, DriverInfo, DriverResult, DriverV1, StateSampleTimes, UiNode,
    DRIVER_API_VERSION,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::time::Instant;
use tokio::net::TcpListener;

const GAME: &str = "signal_garden";
const SCENE: &str = "garden";
const SET_LAMP: &str = "signal_garden.set_lamp";

#[derive(Default, Serialize)]
struct SignalGarden {
    amber: bool,
    blue: bool,
    green: bool,
}

impl SignalGarden {
    fn complete(&self) -> bool {
        self.amber && self.blue && self.green
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Lamp {
    Amber,
    Blue,
    Green,
}

#[derive(Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum Action {
    #[serde(rename = "signal_garden.set_lamp")]
    SetLamp { lamp: Lamp, lit: bool },
}

impl Action {
    fn parse(value: &Value) -> DriverResult<Self> {
        Self::deserialize(value)
            .map_err(|error| DriverError::new("INVALID_PARAMS", error.to_string()))
    }
}

impl DriverV1 for SignalGarden {
    fn identity(&self) -> Option<DriverIdentity> {
        Some(DriverIdentity {
            game_id: GAME.into(),
            game_version: env!("CARGO_PKG_VERSION").into(),
            driver_id: GAME.into(),
            driver_version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    fn info(&self) -> DriverInfo {
        DriverInfo {
            driver: GAME.into(),
            build: env!("CARGO_PKG_VERSION").into(),
            api: DRIVER_API_VERSION,
            capabilities: vec!["state".into()],
            extensions: Vec::new(),
        }
    }

    fn capability_supported(&self, capability: &str, _api: ApiVersion) -> bool {
        !capability.starts_with("ui.")
    }

    fn action_capabilities(&self) -> &'static [ActionCapability] {
        &[ActionCapability {
            kind: SET_LAMP,
            evidence: ActionEvidence::Observed,
            transport: "direct",
            scenes: &[SCENE],
        }]
    }

    fn state(&mut self) -> DriverResult<Value> {
        Ok(json!({"scene":SCENE,"details":{"lamps":self,"complete":self.complete()}}))
    }

    fn supports_state_sample_times(&self) -> bool {
        true
    }

    fn state_with_sample_times(
        &mut self,
        _fresh_after: Option<Instant>,
    ) -> DriverResult<(Value, StateSampleTimes)> {
        let sampled = Instant::now();
        let times = ["/scene", "/details/lamps", "/details/complete"]
            .into_iter()
            .map(|path| (path.to_owned(), sampled))
            .collect();
        Ok((self.state()?, times))
    }

    fn tree(&mut self, _parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        Err(DriverError::new(
            "unsupported",
            "Signal Garden uses game state",
        ))
    }

    fn validate_action(&self, action: &Value, _api: ApiVersion) -> DriverResult<()> {
        Action::parse(action).map(|_| ())
    }

    fn act(&mut self, action: Value) -> DriverResult<ActionOutcome> {
        let Action::SetLamp { lamp, lit } = Action::parse(&action)?;
        let state = match lamp {
            Lamp::Amber => &mut self.amber,
            Lamp::Blue => &mut self.blue,
            Lamp::Green => &mut self.green,
        };
        *state = lit;
        Ok(ActionOutcome {
            status: ActionPhase::Observed,
            detail: json!({"lamp":lamp,"lit":*state,"complete":self.complete(),"transport":"direct"}),
        })
    }
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let runtime = DriverRuntime::start_with_backend(
        SignalGarden::default(),
        BackendIdentity {
            id: "loopback-tcp".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        },
    );
    {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{}", listener.local_addr()?)?;
        stdout.flush()?;
    }

    loop {
        let (stream, _) = listener.accept().await?;
        let runtime = runtime.clone();
        tokio::spawn(async move {
            if let Err(error) = runtime.serve_connection(stream).await {
                eprintln!("Signal Garden connection: {error}");
            }
        });
    }
}
