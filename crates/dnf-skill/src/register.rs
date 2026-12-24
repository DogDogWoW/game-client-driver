//! Bind only the operations for which the driver has verified native handlers.
use driver_api::{ActionCapability, ActionEvidence, ActionOutcome, DriverResult};
use driver_dnf_core::{DeferredAction, Kind, Registry};
use serde_json::{json, Value};

const TOWN: &[&str] = &["town"];
type Write<D> = fn(&mut D, Value) -> DriverResult<ActionOutcome>;

fn dispatch(kind: &'static str) -> ActionCapability {
    ActionCapability {
        kind,
        scenes: TOWN,
        transport: "game_thread",
        evidence: ActionEvidence::DispatchOnly,
    }
}

pub fn learned<D>(r: &mut Registry<D>, read: fn(&mut D, Value) -> DriverResult<Value>) {
    r.query("skill.learned", TOWN, read);
    r.limits(
        Kind::Query,
        "skill.learned",
        "1.0",
        json!({"skillId":{"maximum":511}}),
    );
}

pub fn draft<D>(
    r: &mut Registry<D>,
    decrease_version: &'static str,
    select: Write<D>,
    increase: Write<D>,
    decrease: Write<D>,
) {
    for (id, version, kind, handler) in [
        ("skill.select", "1.0", "dnf.skill.select", select),
        (
            "skill.increase_draft",
            "1.0",
            "dnf.skill.increase_draft",
            increase,
        ),
        (
            "skill.decrease_draft",
            decrease_version,
            "dnf.skill.decrease_draft",
            decrease,
        ),
    ] {
        r.action_version(id, version, dispatch(kind), handler);
        r.limits(
            Kind::Action,
            id,
            version,
            json!({"skillId":{"maximum":511},"level":{"maximum":255}}),
        );
    }
}

// Each step is a separate request. Fee consent and any prompt belong to that step.
pub fn rank_change<D>(r: &mut Registry<D>, learn: Write<D>, confirm: Write<D>) {
    for (id, kind, handler) in [
        ("skill.learn", "dnf.skill.learn", learn),
        ("skill.confirm_learn", "dnf.skill.confirm_learn", confirm),
    ] {
        r.action_version(id, "1.1", dispatch(kind), handler);
        r.limits(Kind::Action, id, "1.1", json!({
            "skillId":{"maximum":511},"expectedLevel":{"maximum":255},"targetLevel":{"maximum":255}
        }));
    }
}

pub fn shortcut_move<D>(
    r: &mut Registry<D>,
    version: &'static str,
    handler: DeferredAction<D>,
    check: fn(&Value) -> bool,
) {
    let id = "skill.move_shortcut";
    r.deferred_action(
        id,
        version,
        ActionCapability {
            evidence: ActionEvidence::ConditionalObservation,
            ..dispatch("dnf.skill.move_shortcut")
        },
        handler,
    );
    let exchange = version == "1.1";
    let mut limits = json!({
        "page":{"maximum":1},"sourceSlot":{"maximum":13},"targetSlot":{"maximum":13},
        "skillId":{"maximum":511},"level":{"maximum":255}
    });
    if exchange {
        limits["targetSkillId"] = json!({"maximum":511});
        limits["targetLevel"] = json!({"maximum":255});
    }
    r.options(
        Kind::Action,
        id,
        version,
        json!({"exchange":exchange,"limits":limits}),
    );
    // A conflicting replacement must fail validation before stopping the original input.
    r.check_action_args(id, version, check);
}
