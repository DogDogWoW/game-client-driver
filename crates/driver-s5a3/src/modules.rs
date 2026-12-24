use super::{
    driver::{unavailable, S5a3Driver, CLOSE},
    inventory,
    readback::{stale, Scene, NAME_LIMIT},
};
use driver_api::*;
use driver_dnf_core::{sample, DeferredAction, Kind, ModuleDriver, Registry};
use serde_json::{json, Value};

const TOWN: &[&str] = &["town"];
const SELECT: &[&str] = &["character_select"];

fn capability(kind: &'static str, scenes: &'static [&'static str]) -> ActionCapability {
    ActionCapability {
        kind,
        scenes,
        transport: "native_ui",
        evidence: ActionEvidence::DispatchOnly,
    }
}

fn close_target(p: &Value) -> bool {
    p["pid"] == std::process::id() && p["confirm"] == true
}

pub(super) fn assemble(driver: S5a3Driver) -> ModuleDriver<S5a3Driver> {
    let mut r = Registry::<S5a3Driver>::new();
    for catalog in [
        include_str!("../../../contracts/ui.json"),
        include_str!("../../../contracts/inventory.json"),
        include_str!("../../../contracts/character.json"),
    ] {
        r.catalog(catalog);
    }
    r.action_version(
        "ui.close_client",
        "1.0",
        ActionCapability {
            kind: CLOSE,
            transport: "window_message",
            evidence: ActionEvidence::DispatchOnly,
            scenes: &[],
        },
        |d, p| {
            if !close_target(&p) {
                return Err(stale());
            }
            let receipt = (d.close)()?;
            d.closing = true;
            Ok(receipt)
        },
    );
    r.check_action_args("ui.close_client", "1.0", close_target);
    r.query("inventory.window_state", TOWN, |d, _| {
        inventory_state(d, false)
    });

    if driver.native.is_some() {
        register_native(&mut r);
    } else {
        for (kind, id, version) in [
            (Kind::Query, "ui.panel_state", "1.0"),
            (Kind::Query, "character.current", "1.0"),
            (Kind::Query, "character.roster", "1.1"),
            (Kind::Action, "character.select", "1.2"),
            (Kind::Action, "ui.click", "1.0"),
            (Kind::Action, "ui.set_panel_open", "1.0"),
        ] {
            r.disabled(kind, id, version, "native_ui_unavailable");
        }
    }
    ModuleDriver::new(driver, r)
}

fn register_native(r: &mut Registry<S5a3Driver>) {
    r.query(
        "character.current",
        &["character_select", "town"],
        |d, _| {
            let state = d.state()?;
            let scene = &state["scene"];
            if scene == "unknown" || scene == "town" && !state["character"].is_string() {
                return Err(DriverError::new(
                    "not_loaded",
                    "No verified S5A3 character context",
                ));
            }
            Ok(sample(
                json!({"scene":scene,"name":state["character"]}),
                json!({"scene":scene,"controlEpoch":state["details"]["control_epoch"]}),
                true,
            ))
        },
    );
    r.query_version("character.roster", "1.1", SELECT, |d, _| {
        let (manager, rows) = (d.native.ok_or_else(unavailable)?.roster)()?;
        d.observe(Scene::CharacterSelect(manager), None, Some(true), None);
        Ok(sample(
            dnf_views::occupied_roster(rows.into_iter().enumerate()),
            json!({"scene":"character_select","occupiedSlotsOnly":true}),
            true,
        ))
    });
    r.action_version(
        "character.select",
        "1.2",
        capability("dnf.character.select", SELECT),
        |d, p| {
            let name = p["name"].as_str().ok_or_else(stale)?.to_owned();
            let slot = p["slot"].as_u64().map(|n| n as usize);
            if d.entry_unknown {
                return Err(DriverError::new(
                    "OUTCOME_UNKNOWN",
                    "Read back the prior S5A3 character entry first",
                ));
            }
            let result = (d.native.ok_or_else(unavailable)?.select_character)(name, slot);
            d.entry_unknown = match &result {
                Ok(outcome) => outcome.detail["pending"] == true,
                Err(error) => error.code == "OUTCOME_UNKNOWN",
            };
            let mut outcome = result?;
            outcome.detail["requestedCharacter"] = p["name"].clone();
            Ok(outcome)
        },
    );
    r.check_action_args("character.select", "1.2", |p| {
        p["name"]
            .as_str()
            .is_some_and(|s| !s.contains('\0') && s.encode_utf16().count() < NAME_LIMIT)
    });
    r.limits(
        Kind::Action,
        "character.select",
        "1.2",
        json!({"slot":{"maximum":399}}),
    );

    r.query("ui.panel_state", TOWN, |d, _| inventory_state(d, true));
    r.deferred_action(
        "ui.set_panel_open",
        "1.0",
        ActionCapability {
            evidence: ActionEvidence::Observed,
            ..capability("dnf.ui.set_panel_open", TOWN)
        },
        DeferredAction {
            begin: inventory::begin,
            poll: inventory::poll,
            stop: None,
            holds_input: false,
        },
    );
    for (kind, id) in [
        (Kind::Query, "ui.panel_state"),
        (Kind::Action, "ui.set_panel_open"),
    ] {
        r.options(
            kind,
            id,
            "1.0",
            json!({"panels":["inventory"],"panelScenes":{"inventory":TOWN}}),
        );
        r.limits(kind, id, "1.0", json!({"panel":{"enum":["inventory"]}}));
    }

    r.action_version(
        "ui.click",
        "1.0",
        capability("dnf.ui.click", TOWN),
        confirm_notice,
    );
    r.options(
        Kind::Action,
        "ui.click",
        "1.0",
        json!({
            "targets":["key_binding_notice_confirmation"],
            "nodeSource":"/details/key_notice_confirmation"
        }),
    );
    r.limits(
        Kind::Action,
        "ui.click",
        "1.0",
        json!({"guardInventoryGeneration":{"const":false}}),
    );
    r.check_action_args("ui.click", "1.0", |p| {
        p["node"]
            .as_str()
            .is_some_and(|s| s.starts_with("s5a3:confirm_key_notice:"))
    });
}

fn inventory_state(d: &mut S5a3Driver, required: bool) -> DriverResult<Value> {
    let (open, id) = d.inventory_view();
    let scope = match (open, d.actor.as_ref()) {
        (Some(_), Some(actor)) => json!({"scene":"town","character":actor.name}),
        _ if required => {
            return Err(DriverError::new(
                "not_loaded",
                "S5A3 inventory or owner unavailable",
            ))
        }
        _ => json!({}),
    };
    Ok(sample(
        dnf_views::inventory_window(open, id.as_deref()),
        scope,
        open.is_some(),
    ))
}

fn confirm_notice(d: &mut S5a3Driver, p: Value) -> DriverResult<ActionOutcome> {
    let actor = d.actor.clone().ok_or_else(stale)?;
    let (notice, _) = d
        .notice
        .take_if(|(_, id)| p["node"] == *id)
        .ok_or_else(|| {
            DriverError::new(
                "stale_node",
                "This is not the current S5A3 key-binding notice",
            )
        })?;
    let receipt = (d.native.ok_or_else(unavailable)?.confirm_notice)(actor.clone(), notice);
    if receipt.is_ok() || matches!(&receipt,Err(err) if err.code=="OUTCOME_UNKNOWN") {
        d.consumed_notice = Some((actor, notice));
    }
    receipt
}
