pub use driver_api::{
    ActionCapability, ActionEvidence, ActionOutcome, ActionPhase, ActionWaker, ApiVersion,
    DriverError, DriverEvent, DriverIdentity, DriverInfo, DriverResult, Extension, UiNode, UiRange,
    UiReadCapability, DRIVER_API_VERSION, STATE_SAMPLE_AGE,
};
use serde_json::Value;
use std::time::Instant;
mod model;
mod held_actions;
pub mod ordinary_vigilante;
pub mod training_buff;
pub mod training_critical;
pub mod training_monster;
pub mod training_hp;
pub mod training_icons;
pub mod training_objects;
pub mod training_tp;
mod jump_stats;
pub use jump_stats::training_jump;
pub use held_actions::{HeldActionSamples, HeldGuard};
pub mod run_gesture;
pub use model::*;
mod adapter;
pub use adapter::DnfAdapter;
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
pub const XUI_SNAPSHOT_V1: &str = "xui.snapshot/1";
pub const XUI_GUARDED_ACTIONS_V1: &str = "xui.guarded_actions/1";
pub const XUI_GUARDED_CLICK_PREFIX: &str = "xui_guarded:";

pub fn xui_snapshot_extension(layouts: &[&str]) -> Extension {
    Extension {
        name: XUI_SNAPSHOT_V1.into(),
        version: ApiVersion::V1,
        params: serde_json::json!({"type":"object","required":["layout"],"additionalProperties":false,
            "properties":{"layout":{"enum":layouts}}}),
        result: serde_json::json!({"type":"object","required":["layout","nodes","consistency","complete"]}),
    }
}

pub fn xui_snapshot_layout(params: &Value) -> DriverResult<&str> {
    params
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("layout"))
        .and_then(Value::as_str)
        .ok_or_else(|| DriverError::new("invalid_params", "Expected a registered XUI layout"))
}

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

const CLIENT_WINDOW_FIELDS: [&str; 6] = [
    "/details/client_window/ready",
    "/details/client_window/visible",
    "/details/client_window/foreground",
    "/details/client_window/onScreen",
    "/details/client_window/foregroundProcess",
    "/details/client_window/visibleOnScreenCount",
];

impl StateSampleTimes {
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

/// Each call is serialized by the runtime. Game adapters marshal work onto
/// their owning thread. Node IDs identify one live incarnation of a control.
pub trait DnfDriver: Send + 'static {
    fn info(&self) -> DriverInfo;
    fn identity(&self) -> Option<DriverIdentity> {
        None
    }
    /// Describes paths for which the adapter can report an action outcome.
    fn action_capabilities(&self) -> &'static [ActionCapability] {
        &[]
    }
    /// Fields an adapter may expose for each role returned by `ui.read`.
    fn ui_read_capabilities(&self) -> &'static [UiReadCapability] {
        &[]
    }
    fn event_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    /// Scene names where a driver-specific event can be observed.
    /// An empty slice leaves the scene scope unspecified.
    fn event_scenes(&self, _kind: &str) -> &'static [&'static str] {
        &[]
    }
    fn state(&mut self) -> DriverResult<Snapshot>;
    fn supports_state_sample_times(&self) -> bool {
        false
    }
    fn state_with_sample_times(
        &mut self,
        _fresh_after: Option<Instant>,
    ) -> DriverResult<(Snapshot, StateSampleTimes)> {
        self.state()
            .map(|snapshot| (snapshot, StateSampleTimes::default()))
    }
    /// `None` lists roots. A live parent lists its immediate children.
    fn tree(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>>;
    /// Enumerate controls using the same roles as `ui_read` where available.
    fn tree_with_control_roles(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        self.tree(parent)
    }
    /// List a zero-based, bounded slice of a live parent's typed children.
    fn tree_page(&mut self, parent: &str, offset: u32, limit: u32) -> DriverResult<Vec<UiNode>> {
        Ok(self
            .tree_with_control_roles(Some(parent))?
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect())
    }
    /// Optionally read a bounded page of typed children and their content in one sample.
    /// Returning `None` lets the runtime enumerate and read children individually.
    fn ui_read_children_page(
        &mut self,
        _parent: &str,
        _offset: u32,
        _limit: u32,
    ) -> Option<DriverResult<Vec<UiContent>>> {
        None
    }
    /// Read one live control without changing the UI.
    fn ui_read(&mut self, _node_id: &str) -> DriverResult<UiContent> {
        Err(DriverError::new(
            "unsupported",
            "Control reading is unavailable",
        ))
    }
    /// Read a bounded, zero-based slice of the control's list entries.
    fn ui_read_entries(
        &mut self,
        _node_id: &str,
        _offset: u32,
        _limit: u32,
    ) -> DriverResult<UiContent> {
        Err(DriverError::new(
            "unsupported",
            "List entry reading is unavailable",
        ))
    }
    fn panels(&self) -> Vec<PanelCapability> {
        Vec::new()
    }
    /// If specified, restricts a field to a subset of the panel's scenes.
    fn panel_field_scenes(
        &self,
        _panel: PanelKind,
        _field: &str,
    ) -> Option<&'static [&'static str]> {
        None
    }
    /// Read the current character's loaded panel model without opening it.
    fn panel_read(&mut self, _panel: PanelKind) -> DriverResult<PanelSnapshot> {
        Err(DriverError::new(
            "unsupported",
            "Panel reading is unavailable",
        ))
    }
    /// Give adapters the option to read only the requested slots from the model.
    /// An empty slice still queries whether the model is loaded.
    fn panel_read_slots(
        &mut self,
        panel: PanelKind,
        _slots: &[String],
    ) -> DriverResult<PanelSnapshot> {
        self.panel_read(panel)
    }
    /// Read worn equipment and main inventory on the same game-thread turn.
    /// The two snapshots are ordered equipment, inventory.
    fn equipment_inventory_sample(
        &mut self,
        _equipment_slots: &[String],
        _inventory_slots: &[String],
    ) -> DriverResult<[PanelSnapshot; 2]> {
        Err(DriverError::new(
            "unsupported",
            "Same-frame equipment and inventory reading is unavailable",
        ))
    }
    /// Read the requested logical panels on one game-thread turn, in request order.
    /// Adapters must discard samples if ownership changes during the read.
    fn panel_sample(
        &mut self,
        queries: &[(PanelKind, Vec<String>)],
    ) -> DriverResult<Vec<PanelSnapshot>> {
        match queries {
            [(PanelKind::Equipment, worn), (PanelKind::Inventory, bag)] => {
                Ok(self.equipment_inventory_sample(worn, bag)?.into())
            }
            [(PanelKind::Inventory, bag), (PanelKind::Equipment, worn)] => {
                let [worn, bag] = self.equipment_inventory_sample(worn, bag)?;
                Ok(vec![bag, worn])
            }
            _ => Err(DriverError::new(
                "unsupported",
                "Same-frame panel reading is unavailable",
            )),
        }
    }
    /// `Close` and `StopMove` are dispatched synchronously during deferred actions.
    fn act(&mut self, action: Action) -> DriverResult<ActionOutcome>;
    /// Accept an action for completion on the driver's owning thread.
    /// Returning `None` selects the synchronous `act` implementation.
    fn defer_action(&mut self, _action: &Action) -> Option<DriverResult<()>> {
        None
    }
    /// Ask the active driver-owned operation to stop at its next safe point.
    /// The runtime checks the original action and session before calling this.
    /// Acceptance does not confirm release or reverse an already submitted effect.
    fn request_action_stop(&mut self, _action: &Action) -> bool {
        false
    }
    /// Optionally wake the runtime when a deferred action has new evidence to consume.
    fn set_action_waker(&mut self, _wake: ActionWaker) {}
    /// Drain progress from the pending action before checking for its terminal outcome.
    fn take_action_events(&mut self) -> Vec<DriverEvent> {
        Vec::new()
    }
    /// Drain game-thread evidence independent of a pending action.
    fn take_native_events(&mut self) -> Vec<DriverEvent> {
        Vec::new()
    }

    /// Drain follow-up evidence with an explicit actionId for a completed action.
    fn take_completed_action_events(&mut self) -> Vec<DriverEvent> {
        Vec::new()
    }
    /// Return a completed deferred action once. The runtime serializes starts.
    fn poll_action(&mut self) -> Option<DriverResult<ActionOutcome>> {
        None
    }
    fn poll(&mut self) -> Vec<DriverEvent> {
        Vec::new()
    }
    /// Lets the driver associate later observations with a completed runtime request.
    fn action_completed(&mut self, _action_id: &str, _outcome: &ActionOutcome) {}
    /// Receives one structured JSON record for each operation stage.
    fn operation_log(&mut self, record: &Value) {
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), "{record}");
    }
    fn extension(&mut self, name: &str, _params: Value) -> DriverResult<Value> {
        Err(DriverError::new(
            "unsupported",
            format!("Unsupported extension {name}"),
        ))
    }
}
