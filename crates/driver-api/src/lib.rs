pub use automation_core::*;
use std::collections::BTreeMap;

pub type ActionWaker = std::sync::Arc<dyn Fn() + Send + Sync>;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Instant;

pub const DRIVER_API_VERSION: ApiVersion = ApiVersion { major: 1, minor: 1 };

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Extension {
    pub name: String,
    pub version: ApiVersion,
    pub params: Value,
    pub result: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DriverInfo {
    pub driver: String,
    pub build: String,
    pub api: ApiVersion,
    pub capabilities: Vec<String>,
    pub extensions: Vec<Extension>,
}

/// The deployed game and Driver versions, independent of the API and client build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverIdentity {
    pub game_id: String,
    pub game_version: String,
    pub driver_id: String,
    pub driver_version: String,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActionEvidence {
    DispatchOnly,
    /// Only some targets or readable states support confirmation.
    ConditionalObservation,
    /// A confirmed outcome is available on this path in normal operation.
    Observed,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct ActionCapability {
    pub kind: &'static str,
    pub evidence: ActionEvidence,
    pub transport: &'static str,
    pub scenes: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct UiReadCapability {
    pub role: &'static str,
    pub fields: &'static [&'static str],
}

pub const STATE_SAMPLE_AGE: &str = "state.read.sample_age";
#[derive(Serialize, Deserialize)]
pub struct UiContent {
    pub node: UiNode,
    #[serde(flatten)]
    pub fields: serde_json::Map<String, Value>,
}

pub type StateSampleTimes = BTreeMap<String, Instant>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PanelCapability {
    pub panel: String,
    pub fields: Vec<String>,
    pub scenes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PanelSnapshot {
    pub panel: String,
    pub character: Option<String>,
    pub status: PanelStatus,
    pub source: Option<String>,
    pub slots: Vec<serde_json::Map<String, Value>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub containers: BTreeMap<String, PanelStatus>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PanelStatus {
    Loaded,
    NotLoaded,
}

/// Each call is serialized by the runtime. Game adapters marshal work onto
/// their owning thread. Node IDs identify one live incarnation of a control.
pub trait DriverV1: Send + 'static {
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
    fn state(&mut self) -> DriverResult<Value>;
    fn supports_state_sample_times(&self) -> bool {
        false
    }
    fn state_with_sample_times(
        &mut self,
        _fresh_after: Option<Instant>,
    ) -> DriverResult<(Value, StateSampleTimes)> {
        self.state()
            .map(|snapshot| (snapshot, StateSampleTimes::new()))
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
    fn panel_field_scenes(&self, _panel: &str, _field: &str) -> Option<&'static [&'static str]> {
        None
    }
    /// Read the current character's loaded panel model without opening it.
    fn panel_read(&mut self, _panel: &str) -> DriverResult<PanelSnapshot> {
        Err(DriverError::new(
            "unsupported",
            "Panel reading is unavailable",
        ))
    }
    /// Give adapters the option to read only the requested slots from the model.
    /// An empty slice still queries whether the model is loaded.
    fn panel_read_slots(&mut self, panel: &str, _slots: &[String]) -> DriverResult<PanelSnapshot> {
        self.panel_read(panel)
    }
    /// Read the requested panels in request order in one coherent sample.
    fn panel_sample(
        &mut self,
        _queries: &[(String, Vec<String>)],
    ) -> DriverResult<Vec<PanelSnapshot>> {
        Err(DriverError::new(
            "unsupported",
            "Same-frame panel reading is unavailable",
        ))
    }

    fn panel_known(&self, panel: &str) -> bool {
        self.panels().iter().any(|value| value.panel == panel)
    }

    fn panel_field_known(&self, panel: &str, field: &str) -> bool {
        matches!(field, "slot" | "occupancy")
            || self
                .panels()
                .iter()
                .any(|value| value.panel == panel && value.fields.iter().any(|name| name == field))
    }

    /// Validate the action payload before assigning an action receipt.
    fn validate_action(&self, _action: &Value, _api: ApiVersion) -> DriverResult<()> {
        Ok(())
    }

    /// Return an allowlisted target for operation logging.
    fn action_log_target(&self, _action: &Value) -> Option<(&'static str, Value)> {
        None
    }

    /// Input-holding actions need release evidence before a queued replacement starts.
    fn action_holds_input(&self, _action: &Value) -> bool {
        false
    }

    /// A driver may declare an immediate control with a required pending action kind.
    fn targeted_control(&self, _kind: &str) -> Option<(&'static str, &'static str)> {
        None
    }

    /// Identifies the state boundary for replacements.
    fn control_scope(&self, snapshot: &Value) -> Value {
        serde_json::json!([snapshot["scene"], snapshot["character"], snapshot["modal"]])
    }

    fn capability_supported(&self, _capability: &str, _api: ApiVersion) -> bool {
        true
    }

    fn event_category<'a>(&self, kind: &'a str) -> Option<&'a str> {
        kind.split_once('.')
            .filter(|(category, _)| !category.is_empty())
            .map(|(category, _)| category)
    }

    fn act(&mut self, action: Value) -> DriverResult<ActionOutcome>;
    /// Accept an action for completion on the driver's owning thread.
    /// Returning `None` selects the synchronous `act` implementation.
    fn defer_action(&mut self, _action: &Value) -> Option<DriverResult<()>> {
        None
    }
    /// Ask the active driver-owned operation to stop at its next safe point.
    /// The runtime checks the original action and session before calling this.
    /// Acceptance does not confirm release or reverse an already submitted effect.
    fn request_action_stop(&mut self, _action: &Value) -> bool {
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
