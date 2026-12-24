//! Shared DNF samples, panel views and native interaction guards.
//! Business routing and version-specific client access live with the caller.
#[cfg(windows)]
pub use client_log_watch;
pub use driver_api::{
    ActionCapability, ActionEvidence, ActionOutcome, ActionPhase, ActionWaker, ApiVersion,
    DriverError, DriverEvent, DriverIdentity, DriverInfo, DriverResult, UiNode, UiRange,
    UiReadCapability, DRIVER_API_VERSION, STATE_SAMPLE_AGE,
};
use serde_json::Value;
use std::time::Instant;
mod held_actions;
mod jump_stats;
mod model;
pub mod ordinary_vigilante;
pub mod training;
pub mod training_buff;
pub mod training_critical;
pub mod training_hp;
pub mod training_icons;
pub mod training_monster;
pub mod training_objects;
pub mod training_tp;
pub use held_actions::{HeldActionSamples, HeldGuard};
pub use jump_stats::training_jump;
pub mod run_gesture;
pub use model::*;
mod panel_view;
pub use panel_view::{PanelView, ITEM_PANEL_UI_READ_CAPABILITIES, SKILLBAR_UI_READ_CAPABILITIES};

pub fn validate_shortcut_item(slot: &PanelSlot, expected_item_id: u32) -> DriverResult<()> {
    match (slot.occupancy, slot.item_id) {
        (Occupancy::Empty, _) => Err(DriverError::new("slot_empty", "The item shortcut is empty")),
        (Occupancy::Occupied, Some(actual)) if actual == expected_item_id => Ok(()),
        (Occupancy::Occupied, Some(_)) => Err(DriverError::new(
            "item_mismatch",
            "The item shortcut contains a different item",
        )),
        _ => Err(DriverError::new(
            "not_loaded",
            "The item shortcut identity is unavailable",
        )),
    }
}
pub const STATE_TOWN_WALK: &str = "state.actor_motion.town_walk";

pub fn xui_tab_snapshot(
    layout: &str,
    root: UiNode,
    tabs: impl IntoIterator<Item = (usize, UiNode, String)>,
    generation: u64,
    guarded: bool,
    consistency: &str,
) -> Value {
    use serde_json::json;
    let group = format!("{}/xui-tab-group", root.id);
    let mut nodes = vec![
        json!({"node":root,"class":"ROOT","binding":"derived","generation":generation,
               "effectiveVisible":root.visible}),
        json!({"node":{"id":group,"role":"tab_list"},"parent":root.id,"class":"CNTabGroup",
               "localId":"0","binding":"derived","generation":generation}),
    ];
    for (index, tab, definition_key) in tabs {
        nodes.push(
            json!({"node":tab,"parent":group,"class":"CNTab","generation":generation,
             "definitionKey":definition_key,"index":index,"binding":"derived",
             "guarded":guarded && tab.actions.iter().any(|action| action == "click"),
             "effectiveVisible":tab.visible.map(|visible| visible && root.visible == Some(true))}),
        );
    }
    json!({"layout":layout,"nodes":nodes,"consistency":consistency,"complete":true})
}

/// Monotonic sample origins for the matching snapshot. Missing means unproven.
#[derive(Default)]
pub struct StateSampleTimes {
    pub position: Option<Instant>,
    pub moving: Option<Instant>,
    pub town_walk: Option<Instant>,
    pub client_window: Option<Instant>,
    pub scene: Option<Instant>,
}

const CLIENT_WINDOW_FIELDS: &[&str] = &[
    "/details/client_window/responding",
    "/details/client_window/ready",
    "/details/client_window/visible",
    "/details/client_window/foreground",
    "/details/client_window/onScreen",
    "/details/client_window/foregroundProcess",
    "/details/client_window/visibleOnScreenCount",
    "/details/client_window/quietStartupState",
    "/details/client_window/quietStartupActive",
];

impl StateSampleTimes {
    pub fn into_origins(self) -> driver_api::StateSampleTimes {
        [
            "/position",
            "/position/x",
            "/position/y",
            "/details/actor_motion/moving",
            "/details/actor_motion/town_walk_active",
            "/scene",
            "/details/character_roster_ready",
        ]
        .into_iter()
        .chain(CLIENT_WINDOW_FIELDS.iter().copied())
        .filter_map(|path| self.at(path).map(|at| (path.to_owned(), at)))
        .collect()
    }

    pub fn at(&self, path: &str) -> Option<Instant> {
        match path {
            "/position" | "/position/x" | "/position/y" => self.position,
            "/details/actor_motion/moving" => self.moving,
            "/details/actor_motion/town_walk_active" => self.town_walk,
            "/scene" | "/details/character_roster_ready" => self.scene,
            path if CLIENT_WINDOW_FIELDS.contains(&path) => self.client_window,
            _ => None,
        }
    }
}

#[test]
fn native_sample_origins_only_include_observed_sources() {
    let now = Instant::now();
    let times = StateSampleTimes {
        position: Some(now),
        client_window: Some(now),
        ..Default::default()
    };
    let origins = times.into_origins();
    assert_eq!(origins.len(), 3 + CLIENT_WINDOW_FIELDS.len());
    for path in [
        "/position",
        "/position/x",
        "/position/y",
        "/details/client_window/responding",
        "/details/client_window/quietStartupState",
        "/details/client_window/quietStartupActive",
    ] {
        assert_eq!(origins.get(path), Some(&now));
    }
    assert!(!origins.contains_key("/scene"));
    assert!(!origins.contains_key("/details/actor_motion/moving"));
    assert!(StateSampleTimes::default().into_origins().is_empty());
}
