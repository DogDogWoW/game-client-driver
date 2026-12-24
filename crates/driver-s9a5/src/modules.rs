//! One registry per client. No business command is passed through to a legacy adapter.
use super::*;
use driver_dnf_core::{sample, DeferredAction, Kind, ModuleDriver, Registry};
use serde::de::DeserializeOwned;

mod character;
mod dungeon;
mod input;
mod items;
mod skills;
#[cfg(test)]
mod tests;
mod training_room;
mod windows;

const TOWN: &[&str] = &["town"];
const DUNGEON: &[&str] = &["dungeon"];
const PLAY: &[&str] = &["town", "dungeon"];

pub(super) const CLOSE: ActionCapability = ActionCapability {
    kind: "dnf.ui.close_client",
    evidence: ActionEvidence::DispatchOnly,
    transport: "window_message",
    scenes: &[],
};

pub(super) fn assemble(d: S9a5Driver) -> ModuleDriver<S9a5Driver> {
    let mut r = Registry::new();
    for source in [
        include_str!("../../../contracts/ui.json"),
        include_str!("../../../contracts/character.json"),
        include_str!("../../../contracts/input.json"),
        include_str!("../../../contracts/town.json"),
        include_str!("../../../contracts/npc.json"),
        include_str!("../../../contracts/quest.json"),
        include_str!("../../../contracts/skill.json"),
        include_str!("../../../contracts/warehouse.json"),
        include_str!("../../../contracts/inventory.json"),
        include_str!("../../../contracts/equipment.json"),
        include_str!("../../../contracts/settlement.json"),
        include_str!("../../../contracts/loot.json"),
        include_str!("../../../contracts/training.json"),
        include_str!("../../../contracts/combat.json"),
    ] {
        r.catalog(source);
    }
    windows::register(&mut r, &d);
    input::register(&mut r, &d);
    character::register(&mut r, &d);
    items::register(&mut r, &d);
    skills::register(&mut r, &d);
    training_room::register(&mut r, &d);
    dungeon::register(&mut r, &d);
    ModuleDriver::new(d, r)
}

// Only assembly tests can provide a synthetic layout. Native operations always
// validate the current scene, target and original inputs at dispatch.
fn native_available(_d: &S9a5Driver, supported: impl FnOnce() -> bool) -> bool {
    #[cfg(test)]
    if let Some(available) = _d.native_override {
        return available;
    }
    supported()
}

fn invalid() -> DriverError {
    DriverError::new(
        "invalid_params",
        "Expected the declared arguments for this action",
    )
}

fn parse<T: DeserializeOwned>(value: Value) -> DriverResult<T> {
    serde_json::from_value(value).map_err(|e| DriverError::new("invalid_params", e.to_string()))
}

fn observed(detail: Value) -> ActionOutcome {
    ActionOutcome {
        status: ActionPhase::Observed,
        detail,
    }
}

fn dispatched(detail: Value) -> ActionOutcome {
    ActionOutcome {
        status: ActionPhase::Dispatched,
        detail,
    }
}

pub(super) fn unknown(message: &str) -> DriverError {
    DriverError::new("OUTCOME_UNKNOWN", message)
}
