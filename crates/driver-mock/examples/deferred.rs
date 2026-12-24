//! Standalone named-pipe fixture. No client, game input or production catalog.
//! Use `biz --contracts crates/driver-mock/examples/contracts` with this PID.
use driver_api::{
    ActionCapability, ActionEvidence, ActionOutcome, ActionPhase, DriverError, DriverInfo,
    DRIVER_API_VERSION,
};
use driver_dnf_core::{sample, BasicDriver, DeferredAction, ModuleDriver, Registry};
use serde_json::json;
use std::time::{Duration, Instant};

struct Counter {
    id: String,
    level: u64,
    writes: u64,
    deadline: Option<Instant>,
    stopping: bool,
}

fn main() -> std::io::Result<()> {
    let mut registry = Registry::<BasicDriver<Counter>>::new();
    registry.catalog(include_str!("contracts/demo.json"));
    registry.query("demo.level", &["demo"], |driver, _| {
        let c = &driver.client;
        Ok(sample(
            json!({"level":c.level,"writes":c.writes,"holding":c.deadline.is_some()}),
            json!({"scene":"demo","counter":c.id}),
            true,
        ))
    });
    registry.action_version(
        "demo.set",
        "1.0",
        ActionCapability {
            kind: "dnf.demo.set",
            evidence: ActionEvidence::DispatchOnly,
            transport: "mock",
            scenes: &["demo"],
        },
        |driver, args| {
            let c = &mut driver.client;
            if args["counter"] != c.id || args["expectedLevel"] != c.level {
                return Err(DriverError::new("stale_target", "Counter changed"));
            }
            c.level = args["level"]
                .as_u64()
                .ok_or_else(|| DriverError::new("invalid_params", "Expected an unsigned level"))?;
            c.writes += 1;
            Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: json!({}),
            })
        },
    );
    registry.deferred_action(
        "demo.hold",
        "1.0",
        ActionCapability {
            kind: "dnf.demo.hold",
            evidence: ActionEvidence::Observed,
            transport: "mock",
            scenes: &["demo"],
        },
        DeferredAction {
            // This flag exercises the runtime's release guard with a virtual resource.
            holds_input: true,
            begin: |driver, _| {
                let c = &mut driver.client;
                if c.deadline.is_some() {
                    return Err(DriverError::new("busy", "Already holding"));
                }
                c.deadline = Some(Instant::now() + Duration::from_secs(30));
                c.stopping = false;
                Ok(())
            },
            stop: Some(|driver| {
                let c = &mut driver.client;
                c.stopping = c.deadline.is_some_and(|at| Instant::now() < at);
                c.stopping
            }),
            poll: |driver| {
                let c = &mut driver.client;
                if !c.stopping && Instant::now() < c.deadline? {
                    return None;
                }
                c.deadline = None;
                let stopped = std::mem::take(&mut c.stopping);
                Some(Ok(ActionOutcome {
                    status: ActionPhase::Observed,
                    detail: json!({"stopRequested":stopped,"stopped":stopped,"released":true}),
                }))
            },
        },
    );
    let driver = BasicDriver {
        client: Counter {
            id: uuid::Uuid::new_v4().to_string(),
            level: 0,
            writes: 0,
            deadline: None,
            stopping: false,
        },
        info: DriverInfo {
            driver: "deferred-demo".into(),
            build: "mock-only".into(),
            api: DRIVER_API_VERSION,
            capabilities: vec![],
            extensions: vec![],
        },
        state: |c| Ok(json!({"scene":"demo","level":c.level,"holding":c.deadline.is_some()})),
    };
    let endpoint = format!(r"\\.\pipe\game-driver-{}", std::process::id());
    automation_runtime::serve(&endpoint, ModuleDriver::new(driver, registry))
}
