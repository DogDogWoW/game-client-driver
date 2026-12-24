use super::{
    inventory::{Inventory, InventoryRead, PanelRequest, PanelTask},
    readback::{Actor, Frame, Notice, Scene},
};
use driver_api::*;
use serde_json::{json, Value};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(super) const CALL_LIMIT: Duration = Duration::from_millis(400);
pub(super) const CLOSE: &str = "dnf.ui.close_client";

#[derive(Clone, Copy)]
pub(super) struct NativeUi {
    pub inventory: fn(Instant) -> DriverResult<Option<InventoryRead>>,
    pub set_inventory: fn(&PanelRequest, Instant) -> DriverResult<Actor>,
    pub roster: fn() -> DriverResult<(usize, Vec<String>)>,
    pub select_character: fn(String, Option<usize>) -> DriverResult<ActionOutcome>,
    pub confirm_notice: fn(Actor, Notice) -> DriverResult<ActionOutcome>,
}

pub(super) struct S5a3Driver {
    pub close: fn() -> DriverResult<ActionOutcome>,
    pub closing: bool,
    pub entry_unknown: bool,
    snapshot: fn(bool) -> (Frame, Value),
    write_ready: fn() -> DriverResult<()>,
    pub native: Option<NativeUi>,
    instance: String,
    generation: u64,
    epoch: u64,
    scene: Scene,
    pub actor: Option<Actor>,
    pub inventory_node: Option<(Inventory, String)>,
    pub notice: Option<(Notice, String)>,
    pub consumed_notice: Option<(Actor, Notice)>,
    pub wake: Option<ActionWaker>,
    pub panel: Option<PanelTask>,
    pub unconfirmed: Option<PanelRequest>,
}

pub(super) fn unavailable() -> DriverError {
    DriverError::new("unsupported", "No verified S5A3 native UI binding")
}

impl S5a3Driver {
    pub fn new(
        close: fn() -> DriverResult<ActionOutcome>,
        snapshot: fn(bool) -> (Frame, Value),
        write_ready: fn() -> DriverResult<()>,
        native: Option<NativeUi>,
    ) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let created = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let instance = format!(
            "{}:{created}:{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        Self {
            close,
            closing: false,
            entry_unknown: false,
            snapshot,
            write_ready,
            native,
            instance,
            generation: 0,
            epoch: 0,
            scene: Scene::Unknown,
            actor: None,
            inventory_node: None,
            notice: None,
            consumed_notice: None,
            wake: None,
            panel: None,
            unconfirmed: None,
        }
    }

    fn node_id(&mut self, role: &str) -> String {
        self.generation += 1;
        format!("s5a3:{role}:{}:{}", self.instance, self.generation)
    }

    pub fn observe(
        &mut self,
        scene: Scene,
        actor: Option<Actor>,
        roster_ready: Option<bool>,
        inventory: Option<Inventory>,
    ) {
        // A missing sample invalidates the public handles below, but cannot
        // undo a dispatch. Only positive evidence retires the previous owner.
        let roster = matches!(scene, Scene::CharacterSelect(_)) && roster_ready == Some(true);
        if scene == Scene::Town && actor.is_some() {
            self.entry_unknown = false;
        }
        if self.consumed_notice.as_ref().is_some_and(|(owner, _)| {
            roster || actor.as_ref().is_some_and(|current| owner != current)
        }) {
            self.consumed_notice = None;
        }
        if let Some(request) = &self.unconfirmed {
            let resolved = roster
                || actor.as_ref().is_some_and(|current| {
                    !request.matches(current)
                        || inventory.is_some_and(|state| state.is_open() == request.open)
                });
            // This only unlocks a new scope. It never rewrites the old receipt.
            if resolved && (self.write_ready)().is_ok() {
                self.unconfirmed = None;
            }
        }
        if self.scene != scene || self.actor != actor {
            self.scene = scene;
            self.actor = actor;
            self.epoch += 1;
            self.inventory_node = None;
            self.notice = None;
        }
    }

    pub fn inventory_view(&mut self) -> (Option<bool>, Option<String>) {
        let read = self
            .native
            .and_then(|ui| (ui.inventory)(Instant::now() + CALL_LIMIT).ok().flatten());
        let Some(InventoryRead { actor, state }) = read else {
            self.inventory_node = None;
            return (None, None);
        };
        self.observe(Scene::Town, Some(actor), None, Some(state));
        if state == Inventory::Closed {
            self.inventory_node = None;
        } else if self
            .inventory_node
            .as_ref()
            .is_none_or(|(prior, _)| *prior != state)
        {
            self.inventory_node = Some((state, self.node_id("inventory")));
        }
        (
            Some(state.is_open()),
            self.inventory_node.as_ref().map(|(_, id)| id.clone()),
        )
    }

    fn inventory_root(&mut self) -> DriverResult<Option<UiNode>> {
        self.native.ok_or_else(unavailable)?;
        Ok(self.inventory_view().1.map(|id| UiNode {
            id,
            role: "window".into(),
            visible: Some(true),
            ..UiNode::default()
        }))
    }
}

impl DriverV1 for S5a3Driver {
    fn identity(&self) -> Option<DriverIdentity> {
        Some(DriverIdentity {
            game_id: "dnf".into(),
            game_version: "S5A3".into(),
            driver_id: "s5a3".into(),
            driver_version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    fn info(&self) -> DriverInfo {
        let mut capabilities = vec![
            "state.client_window.ready",
            "state.client_window.responding",
            "state.client_window.quietStartupState",
            "state.client_window.quietStartupActive",
        ];
        if self.native.is_some() {
            capabilities.extend([
                "state.control_epoch",
                "state.character_roster_ready",
                "state.character_entry_unconfirmed",
                "state.key_notice_confirmation",
                "ui.tree",
                "ui.find",
                "ui.read",
            ]);
        }
        DriverInfo {
            driver: "s5a3".into(),
            build: "24.9.12.0-x86".into(),
            api: DRIVER_API_VERSION,
            capabilities: capabilities.into_iter().map(String::from).collect(),
            extensions: Vec::new(),
        }
    }

    fn state(&mut self) -> DriverResult<Value> {
        let (frame, mut details) = (self.snapshot)(self.native.is_some());
        self.observe(frame.scene, frame.actor, frame.roster_ready, None);
        // An unreadable button or transient modal failure is not dismissal.
        if frame.scene == Scene::Town && frame.modal == Some(false)
            || frame.notice.is_some_and(|n| {
                self.consumed_notice
                    .as_ref()
                    .is_some_and(|(_, old)| *old != n)
            })
        {
            self.consumed_notice = None;
        }
        let visible = frame.notice.filter(|_| self.consumed_notice.is_none());
        if self.notice.as_ref().map(|(notice, _)| *notice) != visible {
            self.notice = visible.map(|notice| (notice, self.node_id("confirm_key_notice")));
        }
        let modal = match frame.modal {
            Some(false) => None,
            Some(true) => Some("s5a3_blocking_ui"),
            None => Some("unknown"),
        };
        details["control_epoch"] = json!(self.epoch);
        details["character_roster_ready"] = json!(frame.roster_ready);
        details["character_entry_unconfirmed"] = json!(self.entry_unknown);
        details["key_notice_confirmation"] = json!(self.notice.as_ref().map(|(_, id)| id));
        let mut state = json!({
            "scene":self.scene.name(),"character":self.actor.as_ref().map(|actor|&actor.name),
            "position":null,"currentAction":null,"windows":[],"modal":modal
        });
        state["details"] = details;
        Ok(state)
    }

    fn tree(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        if let Some(id) = parent {
            self.ui_read(id)?;
            return Ok(Vec::new());
        }
        Ok(self.inventory_root()?.into_iter().collect())
    }

    fn ui_read_capabilities(&self) -> &'static [UiReadCapability] {
        if self.native.is_none() {
            return &[];
        }
        &[UiReadCapability {
            role: "window",
            fields: &["node.visible", "node.hasChildren"],
        }]
    }

    fn ui_read(&mut self, node_id: &str) -> DriverResult<UiContent> {
        let node = self
            .inventory_root()?
            .filter(|node| node.id == node_id)
            .ok_or_else(|| {
                DriverError::new("stale_node", "The S5A3 inventory root is not current")
            })?;
        Ok(UiContent {
            node,
            fields: ["value", "checked", "range", "panel", "slot"]
                .into_iter()
                .map(|k| (k.to_owned(), Value::Null))
                .collect(),
        })
    }

    fn guard_queued_actions(&self) -> bool {
        true
    }

    fn control_scope(&self, snapshot: &Value) -> Value {
        let details = &snapshot["details"];
        json!([
            snapshot["scene"],
            snapshot["character"],
            snapshot["modal"],
            details["control_epoch"],
            details["client_window"]["ready"],
            details["character_roster_ready"],
            details["key_notice_confirmation"]
        ])
    }

    fn action_ready(&self) -> DriverResult<()> {
        if self.closing {
            return Err(DriverError::new(
                "CLIENT_CLOSING",
                "The client is already closing",
            ));
        }
        if self.panel.is_some() {
            return Err(DriverError::new(
                "ACTION_BUSY",
                "A S5A3 inventory action is running",
            ));
        }
        if self.unconfirmed.is_some() {
            return Err(DriverError::new(
                "OUTCOME_UNKNOWN",
                "Read back the pending S5A3 inventory change first",
            ));
        }
        (self.write_ready)()
    }

    fn close_action(&self) -> Option<(&'static str, &'static str)> {
        Some((CLOSE, "1.0"))
    }
    fn set_action_waker(&mut self, wake: ActionWaker) {
        self.wake = Some(wake)
    }

    // The base object only owns observation and lifecycle. The registry owns every write.
    fn validate_action(&self, _: &Value, _: ApiVersion) -> DriverResult<()> {
        Err(DriverError::new("unsupported", "Use a bound S5A3 action"))
    }
    fn act(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        Err(DriverError::new("unsupported", "Use a bound S5A3 action"))
    }
}
