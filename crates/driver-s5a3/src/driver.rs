use driver_dnf::{
    Action, ActionCapability, ActionEvidence, ActionOutcome, ApiVersion, DriverError, DriverIdentity, DriverInfo,
    DriverResult, DnfDriver, Extension, Panel, Snapshot, UiContent, UiNode, DRIVER_API_VERSION,
};
use serde_json::{json, Value};

const INVENTORY_STATE: &str = "s5a3.inventory_state";
const CHARACTER_ROSTER: &str = "s5a3.character_roster";
const NATIVE_UI_UNAVAILABLE: &str = "The S5A3 host has no verified native inventory binding";

#[derive(Clone, Copy)]
pub(super) enum Inventory {
    Closed,
    Open(usize),
}

impl Inventory {
    pub(super) fn is_open(self) -> bool {
        matches!(self, Self::Open(_))
    }
}

pub(super) struct NativeUi {
    pub snapshot: fn() -> DriverResult<Snapshot>,
    pub inventory: fn() -> DriverResult<Option<Inventory>>,
    pub set_inventory: fn(bool) -> DriverResult<ActionOutcome>,
    pub roster: fn() -> DriverResult<Vec<String>>,
    pub select_character: fn(String) -> DriverResult<ActionOutcome>,
    pub confirm_notice: fn() -> DriverResult<ActionOutcome>,
}

pub struct S5a3Driver {
    close: fn() -> DriverResult<ActionOutcome>,
    window_ready: fn() -> Option<bool>,
    native: Option<NativeUi>,
    inventory_object: Option<usize>,
    inventory_generation: u64,
}

const ACTIONS: [ActionCapability; 4] = [
    ActionCapability {
        kind: "close",
        evidence: ActionEvidence::DispatchOnly,
        transport: "window_message",
        scenes: &[],
    },
    ActionCapability {
        kind: "set_panel_open",
        evidence: ActionEvidence::Observed,
        transport: "native_ui",
        scenes: &["town"],
    },
    ActionCapability {
        kind: "select_character",
        evidence: ActionEvidence::DispatchOnly,
        transport: "native_ui",
        scenes: &["character_select"],
    },
    ActionCapability {
        kind: "click",
        evidence: ActionEvidence::DispatchOnly,
        transport: "native_ui",
        scenes: &["town"],
    },
];

pub(super) fn key_notice_ref() -> String {
    format!("s5a3:confirm_key_notice:{}", std::process::id())
}

impl S5a3Driver {
    pub(super) fn new(
        close: fn() -> DriverResult<ActionOutcome>,
        window_ready: fn() -> Option<bool>,
        native: Option<NativeUi>,
    ) -> Self {
        Self {
            close,
            window_ready,
            native,
            inventory_object: None,
            inventory_generation: 0,
        }
    }

    fn inventory_view(&mut self) -> Value {
        let inventory = self
            .native
            .as_ref()
            .and_then(|ui| (ui.inventory)().ok().flatten());
        let object = match inventory {
            Some(Inventory::Open(object)) => Some(object),
            _ => None,
        };
        if object != self.inventory_object {
            self.inventory_object = object;
            self.inventory_generation += 1;
        }
        let window_ref = object.map(|_| {
            format!(
                "s5a3:inventory:{}:{}",
                std::process::id(),
                self.inventory_generation
            )
        });
        json!({"open":inventory.map(Inventory::is_open),"windowRef":window_ref})
    }

    fn inventory_node(&mut self) -> Option<UiNode> {
        let sample = self.inventory_view();
        let id = sample["windowRef"].as_str()?.to_owned();
        Some(UiNode {
            id,
            role: "window".into(),
            visible: Some(true),
            ..UiNode::default()
        })
    }
}

impl DnfDriver for S5a3Driver {
    fn identity(&self) -> Option<DriverIdentity> {
        Some(DriverIdentity {
            game_id: "dnf".into(),
            game_version: "S5A3".into(),
            driver_id: "s5a3".into(),
            driver_version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    fn info(&self) -> DriverInfo {
        let mut capabilities = vec!["act.close".into(), "state.client_window.ready".into()];
        let mut extensions = Vec::new();
        if self.native.is_some() {
            capabilities.extend([
                "act.set_panel_open".into(),
                "act.select_character".into(),
                "act.click".into(),
                "ui.read".into(),
            ]);
            extensions.push(Extension {
                name: CHARACTER_ROSTER.into(),
                version: ApiVersion::V1,
                params: json!({"type":"object","additionalProperties":false}),
                result: json!({"type":"object","required":["characters"],
                    "properties":{"characters":{"type":"array"}}}),
            });
        }
        extensions.push(Extension {
            name: INVENTORY_STATE.into(),
            version: ApiVersion::V1,
            params: json!({"type":"object","additionalProperties":false}),
            result: json!({"type":"object","required":["open","windowRef"],
                "properties":{"open":{"type":["boolean","null"]},"windowRef":{"type":["string","null"]}}}),
        });
        DriverInfo {
            driver: "s5a3".into(),
            build: "24.9.12.0-x86".into(),
            api: DRIVER_API_VERSION,
            capabilities,
            extensions,
        }
    }

    fn action_capabilities(&self) -> &'static [ActionCapability] {
        if self.native.is_some() {
            &ACTIONS
        } else {
            &ACTIONS[..1]
        }
    }

    fn state(&mut self) -> DriverResult<Snapshot> {
        let mut snapshot = self
            .native
            .as_ref()
            .and_then(|ui| (ui.snapshot)().ok())
            .unwrap_or_else(|| Snapshot {
                scene: "unknown".into(),
                modal: Some("unknown".into()),
                ..Snapshot::default()
            });
        snapshot.details["client_window"]["ready"] = json!((self.window_ready)());
        Ok(snapshot)
    }

    fn tree(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        if self.native.is_none() {
            return Err(DriverError::new("unsupported", NATIVE_UI_UNAVAILABLE));
        }
        if let Some(id) = parent {
            self.ui_read(id)?;
            return Ok(Vec::new());
        }
        Ok(self.inventory_node().into_iter().collect())
    }

    fn ui_read(&mut self, node_id: &str) -> DriverResult<UiContent> {
        if let Some(node) = self.inventory_node().filter(|node| node.id == node_id) {
            return Ok(UiContent {
                node,
                ..UiContent::default()
            });
        }
        Err(DriverError::new(
            "stale_node",
            "The S5A3 inventory window is unavailable",
        ))
    }

    fn act(&mut self, action: Action) -> DriverResult<ActionOutcome> {
        match action {
            Action::Close => (self.close)(),
            Action::SetPanelOpen {
                panel: Panel::Inventory,
                open,
            } => {
                let ui = self
                    .native
                    .as_ref()
                    .ok_or_else(|| DriverError::new("unsupported", NATIVE_UI_UNAVAILABLE))?;
                (ui.set_inventory)(open)
            }
            Action::SelectCharacter { name } => {
                let ui = self
                    .native
                    .as_ref()
                    .ok_or_else(|| DriverError::new("unsupported", NATIVE_UI_UNAVAILABLE))?;
                (ui.select_character)(name)
            }
            Action::Click { node } if node == key_notice_ref() => {
                let ui = self
                    .native
                    .as_ref()
                    .ok_or_else(|| DriverError::new("unsupported", NATIVE_UI_UNAVAILABLE))?;
                (ui.confirm_notice)()
            }
            _ => Err(DriverError::new("unsupported", NATIVE_UI_UNAVAILABLE)),
        }
    }

    fn extension(&mut self, name: &str, params: Value) -> DriverResult<Value> {
        if !params.as_object().is_some_and(|object| object.is_empty()) {
            return Err(DriverError::new(
                "invalid_params",
                "Expected an empty object",
            ));
        }
        match name {
            INVENTORY_STATE => Ok(self.inventory_view()),
            CHARACTER_ROSTER => {
                let ui = self
                    .native
                    .as_ref()
                    .ok_or_else(|| DriverError::new("unsupported", NATIVE_UI_UNAVAILABLE))?;
                let rows: Vec<_> = (ui.roster)()?
                    .into_iter()
                    .enumerate()
                    .map(|(slot, name)| json!({"slot":slot,"name":name}))
                    .collect();
                Ok(json!({"characters":rows}))
            }
            _ => Err(DriverError::new("unsupported", "Unknown S5A3 native read")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering};

    #[test]
    fn missing_native_binding_yields_unknown_and_refuses_dispatch() {
        let mut driver = S5a3Driver::new(
            || {
                Ok(ActionOutcome {
                    status: driver_dnf::ActionPhase::Dispatched,
                    detail: json!({"message":"WM_CLOSE"}),
                })
            },
            || Some(false),
            None,
        );
        assert_eq!(
            driver.action_capabilities()[0].evidence,
            ActionEvidence::DispatchOnly
        );
        assert_eq!(
            driver.info().capabilities,
            ["act.close", "state.client_window.ready"]
        );
        assert_eq!(
            driver.act(Action::Close).unwrap().status,
            driver_dnf::ActionPhase::Dispatched
        );
        assert_eq!(
            driver.extension(INVENTORY_STATE, json!({})).unwrap(),
            json!({"open":null,"windowRef":null})
        );
        assert_eq!(
            driver
                .act(Action::SetPanelOpen {
                    panel: Panel::Inventory,
                    open: true
                })
                .unwrap_err()
                .code,
            "unsupported"
        );
    }

    #[test]
    fn window_readiness_distinguishes_absent_and_unverified() {
        let mut driver = S5a3Driver::new(
            || panic!("state must not dispatch close"),
            || Some(false),
            None,
        );
        assert_eq!(
            driver.state().unwrap().details["client_window"]["ready"],
            false
        );
        driver.window_ready = || Some(true);
        assert_eq!(
            driver.state().unwrap().details["client_window"]["ready"],
            true
        );
        driver.window_ready = || None;
        assert_eq!(
            driver.state().unwrap().details["client_window"]["ready"],
            Value::Null
        );
    }

    #[test]
    fn inventory_read_keeps_unknown_distinct_from_a_closed_window() {
        static SAMPLE: AtomicU8 = AtomicU8::new(0);
        let native = NativeUi {
            snapshot: || unreachable!(),
            inventory: || {
                Ok(match SAMPLE.load(Ordering::Relaxed) {
                    0 => Some(Inventory::Closed),
                    1 => Some(Inventory::Open(42)),
                    _ => None,
                })
            },
            set_inventory: |_| unreachable!(),
            roster: || unreachable!(),
            select_character: |_| unreachable!(),
            confirm_notice: || unreachable!(),
        };
        let mut driver = S5a3Driver::new(|| unreachable!(), || Some(true), Some(native));
        assert_eq!(
            driver.inventory_view(),
            json!({"open":false,"windowRef":null})
        );
        SAMPLE.store(1, Ordering::Relaxed);
        let first = driver.inventory_view();
        assert_eq!(first["open"], true);
        assert_eq!(driver.inventory_view(), first);
        SAMPLE.store(2, Ordering::Relaxed);
        assert_eq!(
            driver.inventory_view(),
            json!({"open":null,"windowRef":null})
        );
        SAMPLE.store(1, Ordering::Relaxed);
        assert_ne!(driver.inventory_view()["windowRef"], first["windowRef"]);
    }
}
