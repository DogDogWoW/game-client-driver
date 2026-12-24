use super::{
    driver::{unavailable, NativeUi, S5a3Driver},
    readback::{stale, Actor},
};
use driver_api::*;
use serde_json::{json, Value};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const PANEL_LIMIT: Duration = Duration::from_millis(350);
const INTERVAL: Duration = Duration::from_millis(15);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Inventory {
    Closed,
    Open { window: usize, root: usize },
}

impl Inventory {
    pub fn is_open(self) -> bool {
        !matches!(self, Self::Closed)
    }
}

pub(super) struct InventoryRead {
    pub actor: Actor,
    pub state: Inventory,
}

#[derive(Clone)]
pub(super) struct PanelRequest {
    pub name: String,
    pub object: Option<usize>,
    pub expected: bool,
    pub open: bool,
}

impl PanelRequest {
    pub fn matches(&self, actor: &Actor) -> bool {
        self.name == actor.name && self.object.is_none_or(|id| id == actor.object)
    }

    // Invoked on the window thread only. An idempotent target must still
    // match the stated baseline and the current owner before it is observed.
    pub fn commit(
        &self,
        read: InventoryRead,
        blocked: Option<bool>,
        change: impl FnOnce(bool) -> Option<()>,
    ) -> DriverResult<Actor> {
        if blocked != Some(false)
            || !self.matches(&read.actor)
            || self.expected != read.state.is_open()
        {
            return Err(stale());
        }
        if self.open != self.expected {
            change(self.open).ok_or_else(stale)?;
        }
        Ok(read.actor)
    }
}

pub(super) struct PanelTask {
    request: PanelRequest,
    result: Receiver<DriverResult<(ActionOutcome, usize)>>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for PanelTask {
    fn drop(&mut self) {
        // A failed service must not leave a second writer behind on restart.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn unknown() -> DriverError {
    DriverError::new("OUTCOME_UNKNOWN", "The S5A3 panel worker lost its receipt")
}

fn run(
    ui: NativeUi,
    request: &PanelRequest,
    deadline: Instant,
) -> DriverResult<(ActionOutcome, usize)> {
    if Instant::now() >= deadline {
        return Err(DriverError::new(
            "dispatch_timeout",
            "The S5A3 panel request expired before dispatch",
        ));
    }
    let actor = (ui.set_inventory)(request, deadline)?;
    let changed = request.open != request.expected;
    let mut observed = !changed;
    while !observed && Instant::now() < deadline {
        if let Ok(Some(read)) = (ui.inventory)(deadline) {
            if read.actor != actor {
                break;
            }
            observed = read.state.is_open() == request.open && Instant::now() <= deadline;
        }
        if !observed {
            thread::park_timeout(INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }
    let mut detail = json!({"panel":"inventory","requestedOpen":request.open,
        "dispatched":changed,"unchanged":!changed,"pending":!observed});
    if observed {
        detail["open"] = json!(request.open);
    } else {
        detail["code"] = json!("OUTCOME_UNKNOWN");
    }
    Ok((
        ActionOutcome {
            status: if observed {
                ActionPhase::Observed
            } else {
                ActionPhase::Dispatched
            },
            detail,
        },
        actor.object,
    ))
}

pub(super) fn begin(d: &mut S5a3Driver, p: &Value) -> DriverResult<()> {
    let ui = d.native.ok_or_else(unavailable)?;
    let deadline = Instant::now() + PANEL_LIMIT;
    let request = PanelRequest {
        name: p["character"].as_str().ok_or_else(stale)?.to_owned(),
        object: d.actor.as_ref().map(|a| a.object),
        expected: p["expectedOpen"].as_bool().ok_or_else(stale)?,
        open: p["open"].as_bool().ok_or_else(stale)?,
    };
    let (send, result) = mpsc::sync_channel(1);
    let operation = request.clone();
    let wake = d.wake.clone();
    let worker = thread::Builder::new()
        .name("s5a3-inventory".into())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(|| run(ui, &operation, deadline))
                .unwrap_or_else(|_| Err(unknown()));
            let _ = send.send(outcome);
            if let Some(wake) = wake {
                wake();
            }
        })
        .map_err(|_| DriverError::new("unavailable", "Could not start the S5A3 panel worker"))?;
    // A change can close and reopen the same native object between two
    // runtime samples. Retire its old root before publishing this operation.
    if request.expected != request.open {
        d.inventory_node = None;
    }
    d.panel = Some(PanelTask {
        request,
        result,
        worker: Some(worker),
    });
    Ok(())
}

pub(super) fn poll(d: &mut S5a3Driver) -> Option<DriverResult<ActionOutcome>> {
    let outcome = match d.panel.as_ref()?.result.try_recv() {
        Ok(outcome) => outcome,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => Err(unknown()),
    };
    let mut task = d.panel.take()?;
    // Publication precedes the wake. No native calls follow publication.
    task.worker.take();
    let outcome = outcome.map(|(receipt, object)| {
        // A direct request may not have had an earlier state sample.
        task.request.object = Some(object);
        receipt
    });
    let uncertain = match &outcome {
        Ok(reply) => reply.status == ActionPhase::Dispatched,
        Err(error) => error.code == "OUTCOME_UNKNOWN",
    };
    // An independently observed opening may already have issued its new
    // reference while this worker was waking the runtime.
    if uncertain || outcome.is_ok() && !task.request.open && task.request.expected {
        d.inventory_node = None;
    }
    if uncertain {
        d.unconfirmed = Some(task.request.clone());
    }
    Some(outcome)
}
