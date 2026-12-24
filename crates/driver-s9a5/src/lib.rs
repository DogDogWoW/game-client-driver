#![cfg(all(windows, target_arch = "x86_64"))]

mod action_binding;
mod avatar_inventory;
mod awakening_notice;
mod character_create;
mod client_log;
mod command_input;
mod direct_room_move;
mod dungeon_result;
mod dungeon_select;
mod game_menu;
mod gate_notice;
mod ground_items;
mod input_task;
mod inventory;
mod keyboard;
mod learning_dialog;
mod modules;
mod native;
mod npc_menu;
mod pet_inventory;
mod plugin;
mod quest_panel;
mod revival_window;
mod room_automation;
mod room_enemies;
mod room_gates;
mod room_test;
mod roster;
mod skill_bar;
mod skill_panel;
mod talisman_inventory;
mod town_appearance;
mod town_move;
mod town_walk;
mod training;
mod window;
mod window_thread;
mod world;

use dnf_native::{PanelKind, Snapshot, StateSampleTimes};
use driver_api::{
    ActionCapability, ActionEvidence, ActionOutcome, ActionPhase, ActionWaker, ApiVersion,
    DriverError, DriverIdentity, DriverInfo, DriverResult, DriverV1, PanelCapability,
    PanelSnapshot, UiContent, UiNode, UiReadCapability, DRIVER_API_VERSION,
};
use serde_json::{json, Value};
use std::time::Instant;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

pub(crate) const CLIENT_BUILD: &str = "50.7.14.0-x64";

struct S9a5Driver {
    client_log: client_log::ClientLog,
    roster: Option<roster::Binding>,
    room: room_automation::Automation,
    training: training::View,
    menu_button: Option<(u64, game_menu::MenuButton)>,
    hud_menu: Option<(String, game_menu::HudButton, u64)>,
    hud_epoch: u64,
    awakening_notice: Option<(u64, awakening_notice::Notice)>,
    pending_learning: Option<PendingLearning>,
    learning_sequence: u64,
    pub(crate) skill_window: skill_panel::Window,
    pub(crate) shortcut_window: skill_bar::Window,
    input: Option<input_task::InputTask>,
    wake: Option<ActionWaker>,
    release_unconfirmed: bool,
    closing: bool,
    #[cfg(test)]
    native_override: Option<bool>,
}

struct PendingLearning {
    learning: skill_panel::Learning,
    node: String,
    listed: bool,
}

impl S9a5Driver {
    fn new(client_log: client_log::ClientLog, roster: Option<roster::Binding>) -> Self {
        Self {
            client_log,
            roster,
            room: Default::default(),
            training: Default::default(),
            skill_window: Default::default(),
            shortcut_window: Default::default(),
            menu_button: None,
            hud_menu: None,
            hud_epoch: 0,
            awakening_notice: None,
            pending_learning: None,
            learning_sequence: 0,
            input: None,
            wake: None,
            release_unconfirmed: false,
            closing: false,
            #[cfg(test)]
            native_override: None,
        }
    }

    fn menu_context(&self) -> Option<(u64, roster::Binding, bool)> {
        Some((
            self.client_log.game_menu_epoch()?,
            self.roster?,
            self.client_log.dungeon_entry().is_some(),
        ))
    }

    fn ready_roster(&mut self) -> DriverResult<roster::Binding> {
        self.client_log.refresh();
        self.roster
            .filter(|binding| {
                self.client_log.character_select_entered() == Some(true) && binding.ready()
            })
            .ok_or_else(|| {
                DriverError::new("not_loaded", "S9A5 is not in the active character roster")
            })
    }
}

// Loading alone does not establish a world. A repeated training entry may
// need exactly one native map sample to recover missing identity records.
fn world_scene(
    scene: Option<&'static str>,
    entered: bool,
    check_map: bool,
) -> Option<&'static str> {
    scene
        .filter(|scene| *scene == "town" || (*scene == "dungeon_loading" && (entered || check_map)))
}

impl DriverV1 for S9a5Driver {
    fn info(&self) -> DriverInfo {
        let mut capabilities = vec![
            "state.client_window.ready",
            "state.client_window.responding",
            "state.client_window.quietStartupState",
            "state.client_window.quietStartupActive",
        ];
        if self.client_log.available() {
            capabilities.extend([
                "state.character_select_entered",
                "state.cinematic",
                "state.logged_popups",
                "state.last_skill",
            ]);
            if self.roster.is_some() {
                capabilities.extend([
                    "state.native_scene",
                    "state.character_roster_ready",
                    "state.dungeon_entry",
                    "state.control_epoch",
                    "state.dungeon_run_id",
                ]);
                if inventory::supported() {
                    capabilities.extend([
                        "panel.read",
                        "panels.read.equipmentInventory",
                        "panels.read.sameFrame",
                    ]);
                }
                if game_menu::supported()
                    || awakening_notice::supported()
                    || training::supported()
                    || skill_panel::learn_supported()
                {
                    capabilities.push("ui.tree");
                }
                if training::supported() {
                    capabilities.push("ui.read");
                }
                if world::supported() {
                    capabilities.extend([
                        "state.position",
                        "state.town_appearance",
                        "state.map_index",
                        "state.last_monster_death",
                        "state.dungeon_room_visit_id",
                    ]);
                }
                if world::supports_combat_state() {
                    capabilities.push("state.combat_action_state");
                }
            }
        }
        DriverInfo {
            driver: "s9a5".into(),
            build: CLIENT_BUILD.into(),
            api: DRIVER_API_VERSION,
            capabilities: capabilities.into_iter().map(String::from).collect(),
            extensions: vec![],
        }
    }

    fn identity(&self) -> Option<DriverIdentity> {
        Some(DriverIdentity {
            game_id: "dnf".into(),
            game_version: "S9A5".into(),
            driver_id: "s9a5".into(),
            driver_version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    fn state(&mut self) -> DriverResult<Value> {
        self.client_log.refresh();
        self.check_input_context();
        let character_select_entered = self.client_log.character_select_entered();
        let scene = self
            .roster
            .filter(|_| character_select_entered == Some(true))
            .and_then(|binding| binding.scene());
        let mut dungeon_entry = (scene == Some("dungeon_loading"))
            .then(|| self.client_log.dungeon_entry())
            .flatten();
        let check_training_map =
            scene == Some("dungeon_loading") && self.client_log.needs_training_map();
        let native_world = self
            .roster
            .zip(world_scene(
                scene,
                dungeon_entry.is_some(),
                check_training_map,
            ))
            .and_then(|(binding, scene)| world::sample(binding, scene));
        if check_training_map {
            if let Some(cell) = native_world.as_ref().and_then(|world| world.cell) {
                self.client_log.confirm_training_map(cell.map_index);
                dungeon_entry = self.client_log.dungeon_entry();
            }
        }
        let native_world = native_world.filter(|_| !check_training_map || dungeon_entry.is_some());
        let cell = native_world.as_ref().and_then(|world| world.cell);
        let map_index = cell.map(|cell| cell.map_index);
        let combat_action_state = native_world
            .as_ref()
            .and_then(|world| world.combat_action_state);
        let town_appearance = native_world
            .as_ref()
            .and_then(|world| world.town_appearance.as_ref());
        let position = native_world
            .as_ref()
            .and_then(|world| world.position.clone());
        let scene = if dungeon_entry.is_some() {
            Some("dungeon")
        } else {
            scene
        };
        let last_monster_death = (scene == Some("dungeon"))
            .then(|| self.client_log.last_monster_death(map_index))
            .flatten();
        let room_visit = cell.and_then(|_| self.client_log.room_visit());
        let character_roster_ready = scene.map(|current| {
            current == "character_select" && self.roster.is_some_and(|binding| binding.ready())
        });
        // The scene already requires this process's character-select log record.
        // Reuse the same native evidence for the snapshot and the startup decision.
        let client_window = window::snapshot(scene, character_roster_ready, position.is_some());
        let actor_ref = native_world
            .as_ref()
            .and_then(|sample| sample.actor)
            .map(|actor| roster::reference("actor", self.client_log.control_epoch(), actor));
        Ok(json!(Snapshot {
            scene: scene.unwrap_or("unknown").into(),
            modal: Some(self.client_log.modal().into()),
            position,
            details: json!({
                "client_window": client_window,
                "control_epoch": self.client_log.control_epoch(),
                "actor_ref": actor_ref,
                "dungeon_run_id": self.client_log.dungeon_run(),
                "input_release_unconfirmed": self.release_unconfirmed,
                "character_select_entered": character_select_entered,
                "character_roster_ready": character_roster_ready,
                "dungeon_entry": dungeon_entry,
                "map_index": map_index,
                "dungeon_room_cell": cell.map(|cell| json!({"x":cell.x, "y":cell.y})),
                "dungeon_room_visit_id": room_visit,
                "dungeon_room_ready": (scene == Some("dungeon")).then_some(room_visit.is_some()),
                "cinematic": self.client_log.cinematic(),
                "last_skill": (scene == Some("dungeon")).then(|| self.client_log.last_skill()).flatten(),
                "last_monster_death": last_monster_death,
                "gate_notice": native_world.as_ref().and_then(|world| world.gate_notice.as_ref()),
                "town_appearance": town_appearance,
                "combat_action_state": combat_action_state,
                "logged_popups": self.client_log.logged_popups(),
                "audio": quiet_audio::status(),
                "startup_activations_blocked": quiet_launch::window::blocked(),
            }),
            ..Snapshot::default()
        }))
    }

    fn supports_state_sample_times(&self) -> bool {
        true
    }

    fn state_with_sample_times(
        &mut self,
        _fresh_after: Option<Instant>,
    ) -> DriverResult<(Value, driver_api::StateSampleTimes)> {
        let sampled_at = Instant::now();
        let snapshot = self.state()?;
        let times = StateSampleTimes {
            position: (!snapshot["position"].is_null()).then_some(sampled_at),
            client_window: Some(sampled_at),
            scene: (snapshot["scene"] != "unknown").then_some(sampled_at),
            ..StateSampleTimes::default()
        };
        let mut origins = times.into_origins();
        origins.retain(|path, _| snapshot.pointer(path).is_some_and(|value| !value.is_null()));
        Ok((snapshot, origins))
    }

    fn tree(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        self.menu_button = None;
        self.hud_menu = None;
        self.awakening_notice = None;
        self.client_log.refresh();
        if let Some((pending, roster)) = self.pending_learning.as_mut().zip(self.roster) {
            if pending.learning.epoch == self.client_log.control_epoch()
                && pending.learning.visible(roster)?
            {
                return match parent {
                    None => {
                        pending.listed = true;
                        Ok(vec![UiNode {
                            id: pending.node.clone(),
                            role: "button".into(),
                            control_name: Some("okCancel_ok".into()),
                            text: Some("确认".into()),
                            visible: Some(true),
                            enabled: Some(true),
                            actions: vec!["dnf.skill.confirm_learn".into()],
                            ..UiNode::default()
                        }])
                    }
                    Some(id) if id == pending.node => Ok(Vec::new()),
                    Some(_) => Err(learning_dialog::stale()),
                };
            }
            self.pending_learning = None;
        }
        if let Some((epoch, binding)) = self.client_log.awakening_notice_epoch().zip(self.roster) {
            let notice = window_thread::call(move || {
                Ok((binding.scene() == Some("town"))
                    .then(awakening_notice::Notice::active)
                    .flatten())
            })?;
            if let Some(notice) = notice {
                let nodes = match parent {
                    None => vec![awakening_notice::node(epoch)],
                    Some(id) if id == awakening_notice::button_id(epoch) => Vec::new(),
                    Some(_) => return Err(awakening_notice::stale()),
                };
                self.awakening_notice = Some((epoch, notice));
                return Ok(nodes);
            }
        }
        if let Some((epoch, binding, dungeon)) = self.menu_context() {
            let button = window_thread::call(move || {
                Ok(game_menu::Destination::for_scene(binding.scene(), dungeon)
                    .and_then(game_menu::MenuButton::active))
            })?;
            if let Some(button) = button {
                let nodes = game_menu::tree(epoch, parent, button.destination)?;
                self.menu_button = Some((epoch, button));
                return Ok(nodes);
            }
        }
        if self.training.refresh(&self.client_log, self.roster)? {
            return self.training.tree(parent);
        }
        if let Some(binding) = self.roster.filter(|_| {
            !self.client_log.room_input_blocked() && self.client_log.dungeon_entry().is_none()
        }) {
            let button = window_thread::call(move || {
                Ok((binding.scene() == Some("town"))
                    .then(game_menu::HudButton::active)
                    .flatten())
            })?;
            if let Some(button) = button.filter(|_| parent.is_none()) {
                self.hud_epoch += 1;
                let id = format!("{}{}", game_menu::HUD_PREFIX, self.hud_epoch);
                self.hud_menu = Some((id.clone(), button, self.client_log.control_epoch()));
                return Ok(vec![UiNode {
                    id,
                    role: "button".into(),
                    control_name: Some("main_menu".into()),
                    text: Some("游戏菜单".into()),
                    visible: Some(true),
                    enabled: Some(true),
                    actions: vec!["dnf.ui.open_game_menu".into()],
                    ..UiNode::default()
                }]);
            }
        }
        if parent.is_some() {
            return Err(game_menu::stale());
        }
        Ok(Vec::new())
    }

    fn ui_read_capabilities(&self) -> &'static [UiReadCapability] {
        training::CAPABILITIES
    }

    fn ui_read(&mut self, node_id: &str) -> DriverResult<UiContent> {
        if node_id.starts_with(training::PREFIX) {
            self.client_log.refresh();
            self.training.refresh(&self.client_log, self.roster)?;
            return self.training.read(node_id);
        }
        Err(DriverError::new(
            "unsupported",
            "This S9A5 control cannot be read",
        ))
    }

    fn validate_action(&self, _: &Value, _: ApiVersion) -> DriverResult<()> {
        Err(DriverError::new(
            "unsupported",
            "Only registered business contracts can write",
        ))
    }

    fn act(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        Err(DriverError::new(
            "unsupported",
            "Only registered business contracts can write",
        ))
    }

    fn action_ready(&self) -> DriverResult<()> {
        if self.release_unconfirmed {
            Err(DriverError::new(
                "INPUT_RELEASE_UNCONFIRMED",
                "The previous input release is not confirmed",
            ))
        } else if self.closing {
            Err(DriverError::new(
                "CLIENT_CLOSING",
                "The client is already closing",
            ))
        } else {
            Ok(())
        }
    }

    fn close_action(&self) -> Option<(&'static str, &'static str)> {
        Some((modules::CLOSE.kind, "1.0"))
    }

    fn action_progress(&self) -> Option<Value> {
        if self.holding() {
            None
        } else {
            self.room.progress()
        }
    }

    fn set_action_waker(&mut self, wake: ActionWaker) {
        self.wake = Some(wake);
    }

    fn guard_queued_actions(&self) -> bool {
        true
    }

    fn control_scope(&self, snapshot: &Value) -> Value {
        let d = &snapshot["details"];
        json!([
            snapshot["scene"],
            snapshot["character"],
            snapshot["modal"],
            d["control_epoch"],
            d["actor_ref"],
            d["dungeon_run_id"],
            d["dungeon_entry"]["dungeonId"],
            d["map_index"],
            d["dungeon_room_cell"],
            d["dungeon_room_visit_id"],
            d["dungeon_room_ready"],
            d["cinematic"],
            d["logged_popups"]
        ])
    }

    fn capability_supported(&self, name: &str, api: ApiVersion) -> bool {
        api.minor >= 2
            || !matches!(
                name,
                "panels.read.equipmentInventory" | "panels.read.sameFrame"
            )
    }

    fn panels(&self) -> Vec<PanelCapability> {
        if self.roster.is_some() && self.client_log.available() && inventory::supported() {
            inventory::panels().into_iter().map(Into::into).collect()
        } else {
            Vec::new()
        }
    }

    fn panel_read(&mut self, panel: &str) -> DriverResult<PanelSnapshot> {
        self.panel_read_slots(panel, &[])
    }

    fn panel_read_slots(&mut self, panel: &str, slots: &[String]) -> DriverResult<PanelSnapshot> {
        self.panel_sample(&[(panel.into(), slots.to_vec())])?
            .pop()
            .ok_or_else(|| DriverError::new("not_loaded", "Missing panel sample"))
    }

    fn panel_sample(
        &mut self,
        queries: &[(String, Vec<String>)],
    ) -> DriverResult<Vec<PanelSnapshot>> {
        let unavailable = || DriverError::new("unsupported", "Panel is unavailable");
        let scene = self
            .roster
            .filter(|_| self.client_log.available() && inventory::supported())
            .ok_or_else(unavailable)?;
        let queries = panel_queries(queries)?;
        inventory::sample(scene, queries)
            .map(|samples| samples.into_iter().map(Into::into).collect())
    }
}

fn panel_queries(queries: &[(String, Vec<String>)]) -> DriverResult<Vec<(PanelKind, Vec<String>)>> {
    if !(1..=3).contains(&queries.len())
        || (queries.len() > 1
            && queries
                .iter()
                .any(|(_, slots)| !(1..=32).contains(&slots.len())))
    {
        return Err(DriverError::new(
            "invalid_params",
            "Invalid panel batch or slot count",
        ));
    }
    let mut selected = Vec::with_capacity(queries.len());
    for (panel, slots) in queries {
        let kind = match panel.as_str() {
            "equipment" => PanelKind::Equipment,
            "inventory" => PanelKind::Inventory,
            "avatar" => PanelKind::Avatar,
            _ => return Err(DriverError::new("unsupported", "Unknown panel")),
        };
        if selected.iter().any(|(seen, _)| *seen == kind) {
            return Err(DriverError::new(
                "invalid_params",
                "Repeated panel in a single sample",
            ));
        }
        selected.push((kind, slots.clone()));
    }
    Ok(selected)
}

fn close() -> DriverResult<ActionOutcome> {
    let window = window::main()?;
    if unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } == 0 {
        return Err(DriverError::new(
            "window_unavailable",
            "Could not post WM_CLOSE",
        ));
    }
    Ok(ActionOutcome {
        status: ActionPhase::Dispatched,
        detail: json!({"message":"WM_CLOSE","target":"main_window","pid":std::process::id(),"dispatched":true,"released":true}),
    })
}
