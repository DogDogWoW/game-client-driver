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
mod gate_notice;
mod game_menu;
mod ground_items;
mod inventory;
mod keyboard;
mod learning_dialog;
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
mod town_travel;
mod training;
mod window;
mod window_thread;
mod world;

use driver_dnf::{
    Action, ActionCapability, ActionEvidence, ActionOutcome, ActionPhase, ApiVersion, DnfDriver,
    DriverError, DriverIdentity, DriverInfo, DriverResult, Extension, PanelCapability, PanelKind,
    PanelSnapshot, Snapshot, StateSampleTimes, UiContent, UiNode, UiReadCapability, DRIVER_API_VERSION,
};
use serde_json::{json, Value};
use std::{sync::OnceLock, time::Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

pub(crate) const CLIENT_BUILD: &str = "50.7.14.0-x64";

struct S9a5Driver {
    client_log: client_log::ClientLog,
    roster: Option<roster::Binding>,
    room: room_automation::Automation,
    training: training::View,
    menu_button: Option<(u64, game_menu::MenuButton)>,
    hud_menu: Option<(String, game_menu::HudButton)>,
    hud_epoch: u64,
    awakening_notice: Option<(u64, awakening_notice::Notice)>,
    pending_learning: Option<PendingLearning>,
    learning_sequence: u64,
}

struct PendingLearning {
    learning: skill_panel::Learning,
    node: String,
    listed: bool,
}

const CLOSE: ActionCapability = ActionCapability {
    kind: "close",
    evidence: ActionEvidence::DispatchOnly,
    transport: "window_message",
    scenes: &[],
};
const KEY: ActionCapability = ActionCapability {
    kind: "key",
    evidence: ActionEvidence::DispatchOnly,
    transport: "native_key_frame",
    scenes: &[],
};
const PRESS_KEY: ActionCapability = ActionCapability {
    kind: "press_key",
    ..KEY
};
const PRESS_BINDING: ActionCapability = ActionCapability {
    kind: "press_binding",
    ..KEY
};
const PRESS_BINDING_CHORD: ActionCapability = ActionCapability {
    kind: "press_binding_chord",
    scenes: &["dungeon"],
    ..KEY
};
const SELECT_CHARACTER: ActionCapability = ActionCapability {
    kind: "select_character",
    evidence: ActionEvidence::DispatchOnly,
    transport: "native_ui",
    scenes: &["character_select"],
};
const WEAR_INVENTORY_ITEM: ActionCapability = ActionCapability {
    kind: "wear_inventory_item",
    evidence: ActionEvidence::DispatchOnly,
    transport: "native_inventory",
    scenes: &["town"],
};
const SELECT_DUNGEON: ActionCapability = ActionCapability {
    kind: "select_dungeon",
    evidence: ActionEvidence::Observed,
    transport: "native_ui",
    scenes: &["dungeon_select"],
};
const ENTER_SELECTED_DUNGEON: ActionCapability = ActionCapability {
    kind: "enter_selected_dungeon",
    evidence: ActionEvidence::DispatchOnly,
    ..SELECT_DUNGEON
};
const MOVE: ActionCapability = ActionCapability {
    kind: "move",
    evidence: ActionEvidence::DispatchOnly,
    transport: "direct",
    scenes: &["town", "dungeon"],
};
const CLICK: ActionCapability = ActionCapability {
    kind: "click",
    evidence: ActionEvidence::DispatchOnly,
    transport: "native_ui",
    scenes: &["town", "dungeon"],
};

impl S9a5Driver {
    fn menu_context(&mut self) -> Option<(u64, roster::Binding, bool)> {
        self.client_log.refresh();
        Some((self.client_log.game_menu_epoch()?, self.roster?, self.client_log.dungeon_entry().is_some()))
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

impl DnfDriver for S9a5Driver {
    fn info(&self) -> DriverInfo {
        let mut capabilities: Vec<_> = self
            .action_capabilities()
            .iter()
            .map(|action| format!("act.{}", action.kind))
            .collect();
        if capabilities.iter().any(|name| name == "act.press_binding_chord") {
            capabilities.push("act.press_binding_chord.lead_frames".into());
            if keyboard::supports_run_chord() {
                capabilities.push("act.press_binding_chord.run_gesture".into());
            }
        }
        capabilities.push("state.client_window.ready".into());
        let mut extensions = Vec::new();
        if keyboard::supported() && action_binding::supported() {
            extensions.push(Extension {
                name: action_binding::EXTENSION.into(),
                version: ApiVersion::V1,
                params: json!({"type":"object","additionalProperties":false,"required":["bindingId"],
                    "properties":{"bindingId":{"type":"string","pattern":"^(I[0-9]{2}|K10|K11)$"}}}),
                result: json!({"type":"object","required":["binding"],
                    "properties":{"binding":{"type":["object","null"]}}}),
            });
        }
        if self.client_log.available() {
            capabilities.push("state.character_select_entered".into());
            capabilities.push("state.cinematic".into());
            capabilities.push("state.logged_popups".into());
            capabilities.push("state.last_skill".into());
            if self.roster.is_some() {
                capabilities.push("state.native_scene".into());
                capabilities.push("state.dungeon_entry".into());
                extensions.push(Extension {
                    name: training::DIAGNOSTIC.into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","required":["active"]}),
                });
                extensions.push(driver_dnf::ordinary_vigilante::descriptor("s9a5.ordinary_vigilante"));
                extensions.push(driver_dnf::training_monster::descriptor(training::monster::NAME));
                extensions.push(driver_dnf::training_critical::descriptor(training::critical::NAME));
                extensions.push(driver_dnf::training_hp::descriptor(training::hp::NAME));
                extensions.push(Extension { name: "s9a5.training_109".into(), version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","required":["targets"]}) });
                extensions.push(driver_dnf::training_objects::descriptor("s9a5.training_objects"));
                extensions.push(Extension { name: "s9a5.training_113".into(), version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","required":["objects"]}) });
                extensions.push(driver_dnf::training_buff::descriptor("s9a5.training_115"));
                extensions.push(driver_dnf::training_icons::descriptor("s9a5.training_icons"));
                extensions.push(driver_dnf::training_tp::descriptor("s9a5.training_tp"));
                if character_create::supported() {
                    extensions.push(character_create::capability());
                }
                if room_automation::supported() {
                    extensions.extend(room_automation::extensions());
                }
                if dungeon_result::supported() {
                    extensions.push(dungeon_result::extension());
                }
                if inventory::supported() {
                    capabilities.extend([
                        "panel.read".into(),
                        "panels.read.equipmentInventory".into(),
                        "panels.read.sameFrame".into(),
                    ]);
                    extensions.push(Extension {
                        name: inventory::WAREHOUSE_EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false}),
                        result: json!({"type":"object","required":["characterId","personal","account"]}),
                    });
                    extensions.push(Extension {
                        name: inventory::WEARABLES_EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false,
                            "required":["container"],"properties":{"container":{
                                "enum":["pet","talisman","jade"]
                            }}}),
                        result: json!({"type":"object","required":["characterId","container","inventory"]}),
                    });
                }
                if inventory::wear_supported() {
                    extensions.push(Extension {
                        name: inventory::WEAR_EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false,
                            "required":["characterId","bagSlot","bagItemId","wornSlot","wornItemId"],
                            "properties":{
                                "characterId":{"type":"integer","minimum":1},
                                "bagSlot":{"type":"integer","minimum":9,"maximum":64},
                                "bagItemId":{"type":["integer","null"]},
                                "wornSlot":{"type":"string"},
                                "wornItemId":{"type":["integer","null"]}
                            }}),
                        result: json!({"type":"object","required":["status","characterId","bagSlot","wornSlot"]}),
                    });
                }
                if dungeon_select::supported() {
                    extensions.push(Extension {
                        name: dungeon_select::EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false}),
                        result: json!({"type":"object","required":["regionId","selected","candidates"]}),
                    });
                }
                if skill_bar::supported() {
                    extensions.push(Extension {
                        name: skill_bar::EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false}),
                        result: json!({"type":"object","required":["page","slots"],
                            "properties":{"page":{"type":"integer"},"slots":{"type":"array"}}}),
                    });
                }
                if skill_bar::layout_supported() {
                    extensions.push(Extension {
                        name: skill_bar::LAYOUT_EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false}),
                        result: json!({"type":"object","required":["page","slots"],
                            "properties":{"page":{"type":"integer"},"slots":{"type":"array"}}}),
                    });
                }
                if skill_bar::drag::supported() {
                    extensions.push(Extension {
                        name: skill_bar::drag::EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false,
                            "required":["expected_page","source_slot","target_slot","source_skill_id","target_skill_id"],
                            "properties":{
                                "expected_page":{"type":"integer","minimum":0,"maximum":1},
                                "source_slot":{"type":"integer","minimum":0,"maximum":13},
                                "target_slot":{"type":"integer","minimum":0,"maximum":13},
                                "source_skill_id":{"type":"integer","minimum":0,"maximum":511},
                                "target_skill_id":{"type":["integer","null"],"minimum":0,"maximum":511}
                            }}),
                        result: json!({"type":"object"}),
                    });
                }
                if skill_panel::supported() {
                    extensions.push(Extension {
                        name: skill_panel::EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false,
                            "properties":{"position":{"type":"integer","minimum":0}}}),
                        result: json!({"type":"object"}),
                    });
                }
                if skill_panel::select_supported() {
                    extensions.push(Extension {
                        name: skill_panel::SELECT_EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false,
                            "properties":{"skill_id":{"type":"integer","minimum":0,"maximum":511}}}),
                        result: json!({"type":"object"}),
                    });
                }
                if skill_panel::draft_supported() {
                    extensions.push(Extension {
                        name: skill_panel::DRAFT_EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false,
                            "properties":{"skill_id":{"type":"integer","minimum":0},
                                "expected_level":{"type":"integer","minimum":0},
                                "direction":{"enum":["increase","decrease"]}},
                            "dependentRequired":{"skill_id":["expected_level"],"expected_level":["skill_id"],
                                "direction":["skill_id","expected_level"]}}),
                        result: json!({"type":"object"}),
                    });
                }
                if skill_panel::learn_supported() {
                    extensions.push(Extension {
                        name: skill_panel::LEARN_EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false,
                            "required":["skill_id","expected_level"],
                            "properties":{"skill_id":{"type":"integer","minimum":0},
                                "expected_level":{"type":"integer","minimum":0},
                                "direction":{"enum":["increase","decrease"],"default":"increase"}}}),
                        result: json!({"type":"object"}),
                    });
                }
                if game_menu::supported() || awakening_notice::supported() || training::supported() {
                    capabilities.push("ui.tree".into());
                }
                if training::supported() {
                    capabilities.push("ui.read".into());
                }
                if world::supported() {
                    capabilities.push("state.position".into());
                    capabilities.push("state.town_appearance".into());
                    capabilities.push("state.map_index".into());
                    capabilities.push("state.last_monster_death".into());
                }
                if npc_menu::supported() {
                    extensions.extend(npc_menu::extensions());
                }
                if quest_panel::supported() {
                    extensions.extend(quest_panel::extensions());
                }
                if world::supports_combat_state() {
                    capabilities.push("state.combat_action_state".into());
                }
                if ground_items::supported() {
                    extensions.push(Extension {
                        name: ground_items::EXTENSION.into(),
                        version: ApiVersion::V1,
                        params: json!({"type":"object","additionalProperties":false}),
                        result: json!({"type":"object","required":["dungeonId","mapIndex","coverage","items"]}),
                    });
                }
                if town_move::supported() {
                    if town_walk::supported() { extensions.push(town_walk::extension()); }
                    capabilities.push("act.move.native".into());
                    if town_travel::enabled() {
                        extensions.push(town_travel::extension());
                    }
                }
                extensions.push(Extension {
                    name: roster::EXTENSION.into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","required":["characters"],
                        "properties":{"characters":{"type":"array"}}}),
                });
            }
        }
        DriverInfo {
            driver: "s9a5".into(),
            build: CLIENT_BUILD.into(),
            api: DRIVER_API_VERSION,
            capabilities,
            extensions,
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

    fn action_capabilities(&self) -> &'static [ActionCapability] {
        static ACTIONS: OnceLock<Vec<ActionCapability>> = OnceLock::new();
        ACTIONS.get_or_init(|| {
            let mut actions = vec![CLOSE];
            if keyboard::supported() {
                actions.extend([KEY, PRESS_KEY]);
                if action_binding::supported() {
                    actions.push(PRESS_BINDING);
                    if self.roster.is_some() && world::supported() {
                        actions.push(PRESS_BINDING_CHORD);
                    }
                }
            }
            if self.client_log.available() && self.roster.is_some() {
                actions.push(SELECT_CHARACTER);
                if game_menu::supported() || awakening_notice::supported() || training::supported() {
                    actions.push(CLICK);
                }
                if town_move::supported() {
                    actions.push(MOVE);
                }
                if inventory::wear_supported() {
                    actions.push(WEAR_INVENTORY_ITEM);
                }
            }
            if self.roster.is_some() && dungeon_select::controls_supported() {
                actions.extend([SELECT_DUNGEON, ENTER_SELECTED_DUNGEON]);
            }
            actions
        })
    }

    fn state(&mut self) -> DriverResult<Snapshot> {
        self.client_log.refresh();
        let character_select_entered = self.client_log.character_select_entered();
        let scene = self
            .roster
            .filter(|_| character_select_entered == Some(true))
            .and_then(|binding| binding.scene());
        let mut dungeon_entry = (scene == Some("dungeon_loading"))
            .then(|| self.client_log.dungeon_entry())
            .flatten();
        let check_training_map = scene == Some("dungeon_loading") && self.client_log.needs_training_map();
        let native_world = self
            .roster
            .zip(scene)
            .filter(|(_, scene)| *scene == "town" || dungeon_entry.is_some() || check_training_map)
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
        let town_appearance = native_world.as_ref().and_then(|world| world.town_appearance.as_ref());
        let position = native_world.as_ref().and_then(|world| world.position.clone());
        let scene = if dungeon_entry.is_some() {
            Some("dungeon")
        } else {
            scene
        };
        let last_monster_death = (scene == Some("dungeon"))
            .then(|| self.client_log.last_monster_death(map_index))
            .flatten();
        let room_visit = cell.and_then(|_| self.client_log.room_visit());
        Ok(Snapshot {
            scene: scene.unwrap_or("unknown").into(),
            modal: Some("unknown".into()),
            position,
            details: json!({
                "client_window": window::snapshot(),
                "character_select_entered": character_select_entered,
                "character_roster_ready": scene.map(|current| current == "character_select"
                    && self.roster.is_some_and(|binding| binding.ready())),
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
        })
    }

    fn supports_state_sample_times(&self) -> bool {
        true
    }

    fn state_with_sample_times(
        &mut self,
        _fresh_after: Option<Instant>,
    ) -> DriverResult<(Snapshot, StateSampleTimes)> {
        let sampled_at = Instant::now();
        let snapshot = self.state()?;
        let times = StateSampleTimes {
            position: snapshot.position.is_some().then_some(sampled_at),
            client_window: Some(sampled_at),
            scene: (snapshot.scene != "unknown").then_some(sampled_at),
            ..StateSampleTimes::default()
        };
        Ok((snapshot, times))
    }

    fn tree(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        self.menu_button = None;
        self.hud_menu = None;
        self.awakening_notice = None;
        if let Some((pending, roster)) = self.pending_learning.as_mut().zip(self.roster) {
            if pending.learning.visible(roster)? {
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
                            actions: vec!["click".into()],
                            ..UiNode::default()
                        }])
                    }
                    Some(id) if id == pending.node => Ok(Vec::new()),
                    Some(_) => Err(learning_dialog::stale()),
                };
            }
            self.pending_learning = None;
        }
        self.client_log.refresh();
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
        if self.training.refresh(&mut self.client_log, self.roster)? {
            return self.training.tree(parent);
        }
        if let Some(binding) = self.roster.filter(|_| !self.client_log.room_input_blocked()
            && self.client_log.dungeon_entry().is_none())
        {
            let button = window_thread::call(move || {
                Ok((binding.scene() == Some("town")).then(game_menu::HudButton::active).flatten())
            })?;
            if let Some(button) = button.filter(|_| parent.is_none()) {
                self.hud_epoch += 1;
                let id = format!("{}{}", game_menu::HUD_PREFIX, self.hud_epoch);
                self.hud_menu = Some((id.clone(), button));
                return Ok(vec![UiNode {
                    id,
                    role: "button".into(),
                    control_name: Some("main_menu".into()),
                    text: Some("游戏菜单".into()),
                    visible: Some(true),
                    enabled: Some(true),
                    actions: vec!["click".into()],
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
            self.training.refresh(&mut self.client_log, self.roster)?;
            return self.training.read(node_id);
        }
        Err(DriverError::new("unsupported", "This S9A5 control cannot be read"))
    }

    fn act(&mut self, action: Action) -> DriverResult<ActionOutcome> {
        if self.room.running() && !matches!(action, Action::Close) {
            return Err(room_automation::busy());
        }
        match action {
            Action::Close => {
                self.room.cancel();
                close()
            }
            Action::WearInventoryItem {
                character_id,
                container,
                bag_slot,
                bag_item_id,
                worn_slot,
                worn_item_id,
            } => {
                let scene = self.roster.ok_or_else(inventory::unavailable)?;
                let container = inventory::WearContainer::parse(&container).ok_or_else(|| {
                    DriverError::new("invalid_params", "Unknown S9A5 wearable inventory")
                })?;
                let detail = inventory::wear_item(
                    scene,
                    inventory::WearItem {
                        character: character_id,
                        container,
                        bag_slot: usize::from(bag_slot),
                        bag_id: bag_item_id,
                        part: worn_slot,
                        worn_id: worn_item_id,
                    },
                )?;
                Ok(ActionOutcome {
                    status: ActionPhase::Dispatched,
                    detail,
                })
            }
            Action::SelectDungeon {
                dungeon_id,
                difficulty_index,
            }
            | Action::EnterSelectedDungeon {
                dungeon_id,
                difficulty_index,
            } => {
                let binding = self
                    .roster
                    .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
                let confirm = matches!(action, Action::EnterSelectedDungeon { .. });
                dungeon_select::act(binding, dungeon_id, difficulty_index, confirm)
            }
            Action::Click { node } => {
                if node.starts_with(game_menu::HUD_PREFIX) {
                    self.client_log.refresh();
                    let (_, button) = self.hud_menu.take()
                        .filter(|(id, _)| *id == node)
                        .ok_or_else(game_menu::stale)?;
                    let binding = self.roster.filter(|_| !self.client_log.room_input_blocked()
                        && self.client_log.dungeon_entry().is_none()).ok_or_else(game_menu::stale)?;
                    return window_thread::call(move || {
                        if binding.scene() != Some("town") {
                            return Err(game_menu::stale());
                        }
                        button.dispatch()
                    });
                }
                if node.starts_with(training::PREFIX) {
                    return self.training.click(&mut self.client_log, self.roster, &node);
                }
                if node.starts_with("s9a5:skill_learning:") {
                    let roster = self.roster.ok_or_else(learning_dialog::stale)?;
                    if !self
                        .pending_learning
                        .as_ref()
                        .is_some_and(|pending| pending.listed && pending.node == node)
                    {
                        return Err(learning_dialog::stale());
                    }
                    let pending = self
                        .pending_learning
                        .take()
                        .ok_or_else(learning_dialog::stale)?;
                    return pending.learning.confirm(roster);
                }
                if node.starts_with("s9a5:awakening_notice:") {
                    self.client_log.refresh();
                    let (epoch, notice) = self
                        .awakening_notice
                        .take()
                        .ok_or_else(awakening_notice::stale)?;
                    if self.client_log.awakening_notice_epoch() != Some(epoch)
                        || node != awakening_notice::button_id(epoch)
                    {
                        return Err(awakening_notice::stale());
                    }
                    let binding = self.roster.ok_or_else(awakening_notice::stale)?;
                    return window_thread::call(move || {
                        if binding.scene() != Some("town") {
                            return Err(awakening_notice::stale());
                        }
                        notice.dispatch()
                    });
                }
                let (epoch, binding, dungeon) = self.menu_context().ok_or_else(game_menu::stale)?;
                let (_, button) = self
                    .menu_button
                    .filter(|(seen, button)| *seen == epoch && node == button.destination.button_id(epoch))
                    .ok_or_else(game_menu::stale)?;
                self.menu_button = None;
                window_thread::call(move || {
                    if game_menu::Destination::for_scene(binding.scene(), dungeon) != Some(button.destination) {
                        return Err(game_menu::stale());
                    }
                    button.dispatch()
                })
            }
            Action::Key { key } => keyboard::tap(&key),
            Action::PressKey {
                engine_key_index,
                duration_ms,
            } => keyboard::press_key(engine_key_index, duration_ms),
            Action::PressBinding {
                binding_id,
                duration_ms,
            } => {
                let ordinary = training::ordinary_visit(&mut self.client_log).is_some();
                keyboard::press_observed_binding(binding_id, duration_ms, ordinary)
            }
            Action::PressBindingChord { binding_ids, duration_ms, lead_frames, gait } => {
                let run = gait == driver_dnf::MovementGait::Run;
                let binding = self.roster
                    .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
                keyboard::press_binding_chord(binding_ids, duration_ms, lead_frames, run, binding)
            }
            Action::Move {
                direction,
                duration_ms,
                gait,
            } => {
                let binding = self
                    .roster
                    .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
                town_move::walk(binding, direction, duration_ms, gait)
            }
            Action::SelectCharacter { name } => {
                let binding = self.ready_roster()?;
                let slot = window_thread::call(move || binding.select(&name))?;
                Ok(ActionOutcome {
                    status: ActionPhase::Dispatched,
                    detail: json!({"slot": slot, "transport":"native_ui"}),
                })
            }
            _ => Err(DriverError::new(
                "unsupported",
                "S9A5 action is unavailable",
            )),
        }
    }

    fn panels(&self) -> Vec<PanelCapability> {
        if self.roster.is_some() && self.client_log.available() && inventory::supported() {
            inventory::panels()
        } else {
            Vec::new()
        }
    }

    fn panel_read(&mut self, panel: PanelKind) -> DriverResult<PanelSnapshot> {
        self.panel_read_slots(panel, &[])
    }

    fn panel_read_slots(&mut self, panel: PanelKind, slots: &[String]) -> DriverResult<PanelSnapshot> {
        self.panel_sample(&[(panel, slots.to_vec())])
            .map(|mut panels| panels.remove(0))
    }

    fn panel_sample(
        &mut self,
        queries: &[(PanelKind, Vec<String>)],
    ) -> DriverResult<Vec<PanelSnapshot>> {
        if !inventory::supported()
            || queries.iter().any(|(panel, _)| {
                !matches!(panel, PanelKind::Inventory | PanelKind::Equipment | PanelKind::Avatar)
            })
        {
            return Err(DriverError::new("unsupported", "S9A5 panel is unavailable"));
        }
        let scene = self
            .roster
            .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
        inventory::sample(scene, queries.to_vec())
    }

    fn extension(&mut self, name: &str, params: Value) -> DriverResult<Value> {
        if name == "s9a5.ordinary_vigilante" {
            if params != json!({}) {
                return Err(DriverError::new("invalid_params", "Expected an empty object"));
            }
            return training::ordinary_vigilante(&mut self.client_log, self.roster);
        }
        if name == training::monster::NAME {
            let id = driver_dnf::training_monster::parse(params)?;
            return training::monster::request(&mut self.client_log, self.roster, id);
        }
        if name == training::critical::NAME {
            let checked = driver_dnf::training_critical::parse(params)?;
            return training::critical::request(&mut self.client_log, self.roster, checked);
        }
        if name == training::hp::NAME {
            let selection = driver_dnf::training_hp::parse(params)?;
            return training::hp::request(&mut self.client_log, self.roster, selection);
        }
        if name == "s9a5.training_109" {
            if params != json!({}) {
                return Err(DriverError::new("invalid_params", "Expected an empty object"));
            }
            return training::cutting_shadow(&mut self.client_log, self.roster);
        }
        if name == "s9a5.training_icons" {
            if params != json!({}) {
                return Err(DriverError::new("invalid_params", "Expected an empty object"));
            }
            return training::shortcut_icons(&mut self.client_log, self.roster);
        }
        if name == "s9a5.training_objects" {
            let templates = driver_dnf::training_objects::templates(&params)?;
            return training::skill_objects(&mut self.client_log, self.roster, templates);
        }
        if name == "s9a5.training_113" {
            if params != json!({}) {
                return Err(DriverError::new("invalid_params", "Expected an empty object"));
            }
            return training::skill_objects(&mut self.client_log, self.roster, driver_dnf::training_objects::ARROWS_113);
        }
        if matches!(name, "s9a5.training_tp" | "s9a5.training_115") {
            if params != json!({}) {
                return Err(DriverError::new("invalid_params", "Expected an empty object"));
            }
            return training::idle_read(&mut self.client_log, self.roster, name == "s9a5.training_115");
        }
        if name == training::DIAGNOSTIC {
            if params != json!({}) {
                return Err(DriverError::new("invalid_params", "Expected an empty object"));
            }
            return training::diagnostic(&mut self.client_log, self.roster);
        }
        if name == town_walk::NAME {
            let binding = self.roster.ok_or_else(|| DriverError::new("not_loaded", "No town actor"))?;
            return town_walk::walk(binding, params);
        }
        if name == town_travel::NAME {
            let binding = self.roster.ok_or_else(|| DriverError::new("not_loaded", "No town actor"))?;
            return town_travel::travel(binding, params);
        }
        if matches!(
            name,
            quest_panel::READ | quest_panel::CLICK | quest_panel::BOOK | quest_panel::CLICK_BOOK
        ) {
            let binding = self.roster.ok_or_else(|| {
                DriverError::new("not_loaded", "S9A5 quest dialogue is unavailable")
            })?;
            return quest_panel::invoke(name, binding, params);
        }
        if name == character_create::EXTENSION {
            return character_create::run(self.ready_roster()?, params);
        }
        if name == dungeon_result::EXTENSION {
            let binding = self.roster.filter(|_| dungeon_result::supported()).ok_or_else(|| {
                DriverError::new("unsupported", "S9A5 dungeon result is unavailable for this client")
            })?;
            return dungeon_result::query(&mut self.client_log, binding, params);
        }
        match name {
            room_automation::OPERATION => return self.room.status(params),
            room_automation::ROOM | room_automation::CLEAR | room_automation::DAMAGE | room_automation::MOVE => {
                let binding = self.roster.filter(|_| room_automation::supported()).ok_or_else(|| {
                    DriverError::new("unsupported", "S9A5 room automation is unavailable for this client")
                })?;
                return if name == room_automation::ROOM {
                    room_automation::query(&mut self.client_log, binding, params)
                } else {
                    self.room.start(name, &mut self.client_log, binding, params)
                };
            }
            inventory::WEAR_EXTENSION | skill_panel::LEARN_EXTENSION | skill_panel::SELECT_EXTENSION
            | skill_panel::DRAFT_EXTENSION | skill_bar::drag::EXTENSION if self.room.running() => {
                return Err(room_automation::busy());
            }
            _ => (),
        }
        if name == inventory::WEARABLES_EXTENSION {
            let scene = self.roster.ok_or_else(inventory::unavailable)?;
            return inventory::wearables(scene, params);
        }
        if matches!(name, npc_menu::LIST | npc_menu::OPEN | npc_menu::MENU | npc_menu::SELECT) {
            let binding = self.roster.filter(|_| npc_menu::supported()).ok_or_else(|| {
                DriverError::new("unsupported", "S9A5 NPC menus are unavailable for this client")
            })?;
            return npc_menu::invoke(name, binding, params);
        }
        if name == inventory::WEAR_EXTENSION {
            let scene = self
                .roster
                .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
            return inventory::wear(scene, params);
        }
        if name == inventory::WAREHOUSE_EXTENSION {
            if !params.as_object().is_some_and(|args| args.is_empty()) {
                return Err(DriverError::new("invalid_params", "Expected an empty object"));
            }
            let scene = self
                .roster
                .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
            return inventory::warehouses(scene);
        }
        if name == skill_panel::LEARN_EXTENSION {
            let roster = self
                .roster
                .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
            let (result, learning) = skill_panel::request_learn(roster, params)?;
            self.pending_learning = learning.map(|learning| {
                self.learning_sequence += 1;
                PendingLearning {
                    learning,
                    node: format!("s9a5:skill_learning:{}:confirm", self.learning_sequence),
                    listed: false,
                }
            });
            return Ok(result);
        }
        if name == skill_panel::DRAFT_EXTENSION {
            let roster = self
                .roster
                .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
            return skill_panel::draft(roster, params);
        }
        if name == skill_panel::SELECT_EXTENSION {
            let roster = self
                .roster
                .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
            return skill_panel::select(roster, params);
        }
        if name == skill_panel::EXTENSION {
            let roster = self
                .roster
                .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
            return skill_panel::scroll(roster, params);
        }
        if name == ground_items::EXTENSION {
            if !params.as_object().is_some_and(|args| args.is_empty()) {
                return Err(DriverError::new(
                    "invalid_params",
                    "Expected an empty object",
                ));
            }
            self.client_log.refresh();
            let unavailable =
                || DriverError::new("not_loaded", "S9A5 dungeon entry is unavailable");
            let roster = self.roster.ok_or_else(unavailable)?;
            let dungeon = self
                .client_log
                .dungeon_entry()
                .and_then(|entry| entry["dungeonId"].as_u64())
                .and_then(|id| u32::try_from(id).ok())
                .ok_or_else(unavailable)?;
            return ground_items::query(roster, dungeon);
        }
        if name == dungeon_select::EXTENSION {
            if !params.as_object().is_some_and(|args| args.is_empty()) {
                return Err(DriverError::new(
                    "invalid_params",
                    "Expected an empty object",
                ));
            }
            let roster = self
                .roster
                .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
            return dungeon_select::catalogue(roster);
        }
        if name == skill_bar::drag::EXTENSION {
            self.client_log.refresh();
            let roster = self
                .roster
                .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
            return skill_bar::drag::drag(roster, params);
        }
        if name == skill_bar::EXTENSION || name == skill_bar::LAYOUT_EXTENSION {
            if !params.as_object().is_some_and(|args| args.is_empty()) {
                return Err(DriverError::new(
                    "invalid_params",
                    "Expected an empty object",
                ));
            }
            self.client_log.refresh();
            let roster = self
                .roster
                .ok_or_else(|| DriverError::new("not_loaded", "S9A5 scene is unavailable"))?;
            if name == skill_bar::LAYOUT_EXTENSION {
                return skill_bar::layout(roster);
            }
            return skill_bar::query(roster, self.client_log.dungeon_entry().is_some());
        }
        if name == action_binding::EXTENSION {
            let binding = params
                .as_object()
                .filter(|params| params.len() == 1)
                .and_then(|params| params.get("bindingId"))
                .and_then(Value::as_str)
                .ok_or_else(|| DriverError::new("invalid_params", "Expected one bindingId"))?;
            return keyboard::binding_details(binding.to_owned());
        }
        if name != roster::EXTENSION {
            return Err(DriverError::new("unsupported", "Unknown S9A5 extension"));
        }
        if !params.as_object().is_some_and(|params| params.is_empty()) {
            return Err(DriverError::new(
                "invalid_params",
                "Expected an empty object",
            ));
        }
        let binding = self.ready_roster()?;
        window_thread::call(move || binding.list())
    }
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
        detail: json!({"message":"WM_CLOSE","target":"main_window","pid":std::process::id()}),
    })
}
