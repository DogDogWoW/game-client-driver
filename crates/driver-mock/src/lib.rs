use driver_dnf::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

mod enemies;
mod panels;

const COOLDOWN: Duration = Duration::from_secs(1);
const DUNGEON_MAP_READ: &str = "mock.dungeon_map";
const DUNGEON_MAP_CHANGED: &str = "scene.dungeon_map_changed";
const DUNGEON_LOCATION_CHANGED: &str = "scene.dungeon_location_changed";
const DEFAULT_SKILLS: [Option<u32>; 12] = [
    Some(258),
    Some(67),
    Some(102),
    None,
    Some(104),
    Some(105),
    Some(106),
    Some(107),
    Some(108),
    Some(109),
    Some(110),
    Some(111),
];

enum NavigationFixture {
    Town(u16),
    DungeonSelect,
    Dungeon(DungeonRun),
}

struct DungeonRun {
    id: u64,
    room: u32,
    clear_room: Option<u32>,
    vitals: Vitals,
    enemies: enemies::RoomEnemies,
    visited_second_room: bool,
    location_revision: u64,
}

impl DungeonRun {
    fn cell(room: u32) -> Value {
        json!({"x":0,"y":if room == 900 { 1 } else { 0 }})
    }

    fn layout(&self, character: Option<&str>) -> Value {
        json!({"character":character,"dungeonId":200,"runId":self.id,
            "revision":if self.visited_second_room { 2 } else { 1 },
            "coverage":"complete","width":1,"height":2,"source":"mock",
            "rooms":[
                {"cell":Self::cell(901),"mapIndex":self.visited_second_room.then_some(901),
                    "doors":[{"direction":"down","to":Self::cell(900)}]},
                {"cell":Self::cell(900),"mapIndex":900,
                    "doors":[{"direction":"up","to":Self::cell(901)}]}
            ]})
    }

    fn location(&self, character: Option<&str>, x: f64, y: f64) -> Value {
        json!({"character":character,"dungeonId":200,"runId":self.id,"mapIndex":self.room,
            "visitId":self.enemies.visit,"cell":Self::cell(self.room),"ready":true,
            "position":{"x":x,"y":y},"revision":self.location_revision})
    }

    fn report(&self, scene: &str, character: Option<&str>) -> Value {
        let mut data = json!({"runId":self.id,"character":character,"scene":scene,
            "dungeonId":200,"mapIndex":self.room});
        if let Some(room) = self.clear_room {
            data["clearMapIndex"] = json!(room);
        }
        data
    }
}

struct HeldKey {
    action: Action,
    until: Instant,
    stop_requested: bool,
}

struct Movement {
    direction: Direction,
    gait: MovementGait,
    duration_ms: u32,
    started: Instant,
    stopped_at: Option<Duration>,
}

struct Settings {
    root: String,
    checked: bool,
    slider: i32,
    spin: i32,
    radio_choice: usize,
}

const RADIO_OPTIONS: [&str; 2] = ["模式一", "模式二"];

pub struct MockDriver {
    alternate: bool,
    instance: uuid::Uuid,
    character: Option<String>,
    previous_character: Option<String>,
    inventory: bool,
    selected: usize,
    generation: u64,
    x: f64,
    y: f64,
    movement: Option<Movement>,
    held_key: Option<HeldKey>,
    cast: Option<(u8, Instant)>,
    cooldowns: [Option<Instant>; 12],
    cast_action_ids: [Option<String>; 12],
    manual_cast: Option<(u32, Instant)>,
    skill_ids: [Option<u32>; 12],
    skill_keys: [Option<&'static str>; 12],
    skill_points: (u32, u32),
    panel_generation: u64,
    panels: panels::FixturePanels,
    events: Vec<DriverEvent>,
    navigation: Option<NavigationFixture>,
    dungeon_selection: Option<u32>,
    last_dungeon_run: u64,
    last_room_visit: u64,
    modal: Option<String>,
    edit: Option<(String, String)>,
    combo: Option<(String, usize)>,
    list: Option<(String, [bool; TABS.len()])>,
    settings: Option<Settings>,
}

impl Default for MockDriver {
    fn default() -> Self {
        Self {
            alternate: false,
            instance: uuid::Uuid::new_v4(),
            character: None,
            previous_character: None,
            inventory: false,
            selected: 0,
            generation: 0,
            x: 0.0,
            y: 0.0,
            movement: None,
            held_key: None,
            cast: None,
            cooldowns: [None; 12],
            cast_action_ids: Default::default(),
            manual_cast: None,
            skill_ids: DEFAULT_SKILLS,
            skill_keys: panels::SKILL_KEYS,
            skill_points: (120, 8),
            panel_generation: 0,
            panels: panels::FixturePanels::default(),
            events: vec![DriverEvent {
                kind: "scene.character_select_ready".into(),
                data: json!({"scene":"character_select","previousCharacter":null}),
            }],
            navigation: None,
            dungeon_selection: None,
            last_dungeon_run: 0,
            last_room_visit: 0,
            modal: None,
            edit: None,
            combo: None,
            list: None,
            settings: None,
        }
    }
}

const TABS: [&str; 3] = ["装备", "消耗品", "材料"];
const ALT_TABS: [&str; 3] = ["Bag", "Wardrobe", "Companions"];
const INVENTORY_LAYOUT: &str = "ui/inventory/iteminventorywindow_2021.xui";
const ALT_LAYOUT: &str = "fixture-alt/inventory/storage.xui";
const ALT_STATE: &str = "mock_alt.storage_state";
const LOGICAL_PANELS: [(&str, PanelKind); 4] = [
    ("mock.skillbar:", PanelKind::Skillbar),
    ("mock.equipment:", PanelKind::Equipment),
    ("mock.avatar:", PanelKind::Avatar),
    ("mock.inventory_model:", PanelKind::Inventory),
];

fn logical_panel(node: &str) -> Option<(&'static str, PanelKind)> {
    LOGICAL_PANELS
        .into_iter()
        .find(|(prefix, _)| node.starts_with(prefix))
}

impl MockDriver {
    pub fn alternate() -> Self {
        Self { alternate: true, ..Self::default() }
    }

    fn inventory_layout(&self) -> &'static str {
        if self.alternate { ALT_LAYOUT } else { INVENTORY_LAYOUT }
    }

    fn inventory_label(&self, index: usize) -> &'static str {
        if self.alternate { ALT_TABS[index] } else { TABS[index] }
    }

    fn panel_id(&self, prefix: &str) -> String {
        format!("{prefix}{}/{}", self.instance, self.panel_generation)
    }

    fn with_panel_view<T>(
        &mut self,
        (prefix, panel): (&str, PanelKind),
        read: impl FnOnce(PanelView<'_>) -> DriverResult<T>,
    ) -> DriverResult<T> {
        let snapshot = self.panel_read(panel)?;
        if snapshot.status != PanelStatus::Loaded {
            return Err(DriverError::new(
                "stale_node",
                "Refresh the active character panel",
            ));
        }
        read(PanelView {
            id: &self.panel_id(prefix),
            page: (panel == PanelKind::Skillbar).then_some(0),
            snapshot: &snapshot,
        })
    }

    fn setting_node(&self, suffix: &str) -> Option<UiNode> {
        let settings = self.settings.as_ref()?;
        let (role, text, action, selected) = match suffix {
            "check" => ("button", "启用选项", "set_checked", Some(settings.checked)),
            "slider" => ("slider", "数值", "set_value", None),
            "spin" => ("spin_button", "数量", "set_value", None),
            _ => return None,
        };
        Some(UiNode {
            id: format!("{}/{suffix}", settings.root),
            role: role.into(),
            text: Some(text.into()),
            visible: Some(true),
            enabled: Some(true),
            selected,
            actions: vec![action.into()],
            ..Default::default()
        })
    }

    fn radio_node(&self, index: usize) -> Option<UiNode> {
        let settings = self.settings.as_ref()?;
        Some(UiNode {
            id: format!("{}/radio/{index}", settings.root),
            role: "button".into(),
            text: Some(RADIO_OPTIONS[index].into()),
            visible: Some(true),
            enabled: Some(true),
            selected: Some(settings.radio_choice == index),
            actions: vec!["click".into()],
            ..Default::default()
        })
    }

    fn combo_node(&self) -> Option<UiNode> {
        let (id, selected) = self.combo.as_ref()?;
        Some(UiNode {
            id: id.clone(),
            role: "combo_box".into(),
            text: Some(TABS[*selected].into()),
            visible: Some(true),
            enabled: Some(true),
            actions: vec!["select_entry".into(), "select_entry_text".into()],
            ..Default::default()
        })
    }

    fn list_node(&self) -> Option<UiNode> {
        let (id, _) = self.list.as_ref()?;
        Some(UiNode {
            id: id.clone(),
            role: "list".into(),
            text: Some("测试多选列表".into()),
            visible: Some(true),
            enabled: Some(true),
            actions: vec!["set_entry_selected".into()],
            ..Default::default()
        })
    }

    fn edit_node(&self) -> Option<UiNode> {
        let (id, value) = self.edit.as_ref()?;
        Some(UiNode {
            id: id.clone(),
            role: "input".into(),
            text: Some(value.clone()),
            visible: Some(true),
            enabled: Some(true),
            actions: vec!["set_text".into()],
            ..Default::default()
        })
    }

    fn modal_node(&self, button: bool) -> Option<UiNode> {
        let root = self.modal.as_ref()?;
        Some(UiNode {
            id: if button {
                format!("{root}/confirm")
            } else {
                root.clone()
            },
            role: if button { "button" } else { "window" }.into(),
            text: Some(if button { "确定" } else { "测试确认" }.into()),
            visible: Some(true),
            enabled: Some(true),
            has_children: !button,
            actions: if button {
                vec!["click".into()]
            } else {
                Vec::new()
            },
            ..Default::default()
        })
    }

    fn root(&self) -> String {
        if self.alternate {
            return format!("storage/{}", self.generation);
        }
        format!("{}/inventory/{}", self.instance, self.generation)
    }

    fn node(&self, index: Option<usize>) -> UiNode {
        let root = self.root();
        match index {
            Some(i) => UiNode {
                id: format!("{root}/tab/{i}"),
                role: "tab".into(),
                text: Some(self.inventory_label(i).into()),
                selected: Some(i == self.selected),
                enabled: Some(true),
                visible: Some(true),
                actions: vec!["click".into()],
                ..Default::default()
            },
            None => UiNode {
                id: root,
                role: "window".into(),
                text: Some(if self.alternate { "Storage" } else { "背包" }.into()),
                visible: Some(true),
                enabled: Some(true),
                has_children: true,
                ..Default::default()
            },
        }
    }

    fn set_inventory_open(&mut self, open: bool) -> ActionOutcome {
        let data = json!({"panel":"inventory","open":open,"inventory":open});
        if self.inventory != open {
            let previous = (self.root(), self.selected);
            self.generation += 1;
            self.inventory = open;
            self.selected = 0;
            let (node, tab) = if open {
                (self.root(), self.selected)
            } else {
                previous
            };
            self.events.push(DriverEvent {
                kind: if open {
                    "ui.panel_opened"
                } else {
                    "ui.panel_closed"
                }
                .into(),
                data: json!({"panel":"inventory","character":self.character,
                    "nodeId":node,"selectedIndex":tab}),
            });
            return self.record("ui.changed", data);
        }
        ActionOutcome {
            status: ActionPhase::Observed,
            detail: data,
        }
    }

    fn record(&mut self, kind: &str, data: Value) -> ActionOutcome {
        self.events.push(DriverEvent {
            kind: kind.into(),
            data: data.clone(),
        });
        ActionOutcome {
            status: ActionPhase::Observed,
            detail: data,
        }
    }

    fn reset_character_state(&mut self) {
        self.inventory = false;
        self.movement = None;
        self.clear_skill_activity();
        self.skill_ids = DEFAULT_SKILLS;
        self.skill_keys = panels::SKILL_KEYS;
        self.skill_points = (120, 8);
        self.panel_generation += 1;
        self.panels = panels::FixturePanels::default();
        self.navigation = None;
        self.dungeon_selection = None;
        self.modal = None;
        self.edit = None;
        self.combo = None;
        self.list = None;
        self.settings = None;
        self.x = 0.0;
        self.y = 0.0;
    }

    fn clear_skill_activity(&mut self) {
        self.cast = None;
        self.cooldowns.fill(None);
        self.cast_action_ids.fill(None);
        self.manual_cast = None;
    }

    fn panel_snapshot(&self, panel: PanelKind, sampled_at: Instant) -> PanelSnapshot {
        let character = self.character.clone();
        let loaded = character.is_some();
        let status = if loaded {
            PanelStatus::Loaded
        } else {
            PanelStatus::NotLoaded
        };
        PanelSnapshot {
            panel,
            character,
            status,
            source: loaded.then(|| "mock".into()),
            slots: if loaded {
                self.panels.slots(
                    panel,
                    &self.cooldowns,
                    &self.skill_ids,
                    &self.skill_keys,
                    sampled_at,
                )
            } else {
                Vec::new()
            },
            containers: if panel == PanelKind::Avatar {
                [("worn".into(), status), ("bag".into(), status)].into()
            } else {
                Default::default()
            },
        }
    }
}

impl DnfDriver for MockDriver {
    fn action_completed(&mut self, action_id: &str, outcome: &ActionOutcome) {
        let Some(slot) = outcome.detail["slot"].as_u64().map(|slot| slot as usize) else {
            return;
        };
        if outcome.status != ActionPhase::Observed
            || outcome.detail["skillId"].is_null()
            || slot >= self.cast_action_ids.len()
        {
            return;
        }
        self.cast_action_ids[slot] = Some(action_id.into());
        for event in self
            .events
            .iter_mut()
            .rev()
            .filter(|event| {
                matches!(event.kind.as_str(), "skill.cast" | "skill.cooldown_started")
                    && event.data["slot"]
                        .as_str()
                        .and_then(|slot| slot.parse().ok())
                        == Some(slot)
                    && event.data["skillId"] == outcome.detail["skillId"]
                    && event.data["runId"] == outcome.detail["runId"]
                    && event.data.get("actionId").is_none()
            })
            .take(2)
        {
            event.data["actionId"] = json!(action_id);
        }
    }

    fn ui_read_capabilities(&self) -> &'static [UiReadCapability] {
        &[
            SKILLBAR_UI_READ_CAPABILITIES[0],
            SKILLBAR_UI_READ_CAPABILITIES[1],
            ITEM_PANEL_UI_READ_CAPABILITIES[0],
            ITEM_PANEL_UI_READ_CAPABILITIES[1],
            ITEM_PANEL_UI_READ_CAPABILITIES[2],
            ITEM_PANEL_UI_READ_CAPABILITIES[3],
            ITEM_PANEL_UI_READ_CAPABILITIES[4],
            ITEM_PANEL_UI_READ_CAPABILITIES[5],
            UiReadCapability {
                role: "window",
                fields: &[
                    "node.text",
                    "node.visible",
                    "node.hasChildren",
                    "value",
                    "panel",
                ],
            },
            UiReadCapability {
                role: "tab",
                fields: &["node.text", "node.selected", "node.actions", "panel"],
            },
            UiReadCapability {
                role: "list",
                fields: &["value.itemCount", "value.selectedCount", "value.items"],
            },
            UiReadCapability {
                role: "spin_button",
                fields: &["value", "range"],
            },
        ]
    }

    fn action_capabilities(&self) -> &'static [ActionCapability] {
        &[
            ActionCapability {
                kind: "move",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town", "dungeon"],
            },
            ActionCapability {
                kind: "stop_move",
                evidence: ActionEvidence::DispatchOnly,
                transport: "mock",
                scenes: &["town", "dungeon"],
            },
            ActionCapability {
                kind: "cast",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "cast_skill",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "close",
                evidence: ActionEvidence::DispatchOnly,
                transport: "mock",
                scenes: &[],
            },
            ActionCapability {
                kind: "select_character",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &[],
            },
            ActionCapability {
                kind: "return_to_character_selection",
                evidence: ActionEvidence::DispatchOnly,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "click",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "key",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "press_key",
                evidence: ActionEvidence::DispatchOnly,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "press_binding",
                evidence: ActionEvidence::DispatchOnly,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "use_item_shortcut",
                evidence: ActionEvidence::DispatchOnly,
                transport: "mock",
                scenes: &["town", "dungeon"],
            },
            ActionCapability {
                kind: "retry_dungeon",
                evidence: ActionEvidence::DispatchOnly,
                transport: "mock",
                scenes: &["dungeon"],
            },
            ActionCapability {
                kind: "return_to_dungeon_selection",
                evidence: ActionEvidence::DispatchOnly,
                transport: "mock",
                scenes: &["dungeon"],
            },
            ActionCapability {
                kind: "select_dungeon",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["dungeon_select"],
            },
            ActionCapability {
                kind: "enter_selected_dungeon",
                evidence: ActionEvidence::DispatchOnly,
                transport: "mock",
                scenes: &["dungeon_select"],
            },
            ActionCapability {
                kind: "return_to_town",
                evidence: ActionEvidence::DispatchOnly,
                transport: "mock",
                scenes: &["dungeon"],
            },
            ActionCapability {
                kind: "set_panel_open",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "set_text",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "select_entry",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "select_entry_text",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "set_entry_selected",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "set_checked",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
            ActionCapability {
                kind: "set_value",
                evidence: ActionEvidence::Observed,
                transport: "mock",
                scenes: &["town"],
            },
        ]
    }

    fn event_kinds(&self) -> &'static [&'static str] {
        &[
            "scene.changed",
            "scene.character_select_ready",
            "scene.character_entered",
            "scene.dungeon_selected",
            "scene.room_ready",
            "scene.dungeon_entered",
            "scene.dungeon_cleared",
            "scene.dungeon_exited",
            "scene.dungeon_returned",
            "scene.town_area_changed",
            "scene.room_changed",
            DUNGEON_MAP_CHANGED,
            DUNGEON_LOCATION_CHANGED,
            enemies::CHANGED,
            enemies::SETTLED,
            "ui.changed",
            "ui.selected",
            "ui.panel_opened",
            "ui.panel_closed",
            "ui.panel_tab_changed",
            "actor.moved",
            "actor.movement_started",
            "actor.movement_stopped",
            "actor.vital_changed",
            "actor.hp_depleted",
            "actor.hp_restored",
            "skill.started",
            "equipment.changed",
            "equipment.repair_confirmed",
            "equipment.equipped",
            "equipment.unequipped",
            "inventory.slot_changed",
            "inventory.move_confirmed",
            "inventory.use_confirmed",
            "inventory.pickup_confirmed",
            "inventory.stack_redistributed",
            "inventory.equipment_relocated",
            "avatar.slot_changed",
            "avatar.equipped",
            "avatar.unequipped",
            "skill.cast",
            "skill.slot_changed",
            "skill.binding_changed",
            "skill.learned_level_changed",
            "skill.points_changed",
            "skill.cooldown_started",
            "skill.cooldown_ended",
        ]
    }

    fn event_scenes(&self, kind: &str) -> &'static [&'static str] {
        match kind {
            "scene.character_select_ready" => return &["character_select"],
            "scene.dungeon_selected" => return &["dungeon_select"],
            "scene.town_area_changed" | "scene.character_entered" | "scene.dungeon_returned" => {
                return &["town"];
            }
            "inventory.move_confirmed" | "inventory.use_confirmed" => return &["town", "dungeon"],
            "skill.points_changed" => return &["town", "dungeon"],
            "scene.room_changed"
            | "scene.room_ready"
            | DUNGEON_MAP_CHANGED
            | DUNGEON_LOCATION_CHANGED
            | enemies::CHANGED
            | enemies::SETTLED
            | "scene.dungeon_entered"
            | "scene.dungeon_cleared"
            | "inventory.pickup_confirmed"
            | "actor.hp_depleted"
            | "actor.hp_restored"
            | "actor.vital_changed" => {
                return &["dungeon"];
            }
            _ => {}
        }
        match event_category(kind) {
            Some("inventory" | "equipment" | "avatar" | "skill") => &["town"],
            _ => &[],
        }
    }

    fn info(&self) -> DriverInfo {
        let mut info = DriverInfo {
            driver: if self.alternate { "mock-alt" } else { "mock" }.into(),
            build: if self.alternate { "fixture-alt-v1" } else { "fixture-v1" }.into(),
            api: DRIVER_API_VERSION,
            capabilities: [
                "state",
                "state.position",
                "state.vitals",
                "state.skill_points",
                "state.dungeon_clear",
                "act.move.observed",
                "act.cast.observed",
                "ui.tree",
                "ui.tree.entries",
                "ui.find",
                "ui.read",
                driver_dnf::XUI_SNAPSHOT_V1,
                driver_dnf::XUI_GUARDED_ACTIONS_V1,
                "panel.read",
                "panels.read.equipmentInventory",
                "panels.read.sameFrame",
                "act.click",
                "act.move",
                "act.move.diagonal",
                "act.move.run_observed",
                "act.cast",
                "act.key",
                "act.select_character",
                "act.close",
                "act.set_panel_open",
            ]
            .map(String::from)
            .into(),
            extensions: vec![
                driver_dnf::xui_snapshot_extension(&[self.inventory_layout()]),
                Extension {
                    name: "mock.identity".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"string"}),
                },
                Extension {
                    name: "mock.return_to_characters".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","required":["scene","previousCharacter"]}),
                },
                Extension {
                    name: "mock.equip".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["inventorySlot","equipmentSlot"],
                        "properties":{"inventorySlot":{"type":"string"},
                            "equipmentSlot":{"type":"string"}},"additionalProperties":false}),
                    result: json!({"type":"object","properties":{"changed":{"type":"boolean"}}}),
                },
                Extension {
                    name: "mock.duplicate_weapon_template".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","required":["loaded"],
                        "properties":{"loaded":{"type":"boolean"}}}),
                },
                Extension {
                    name: "mock.consumable_operation".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["operation"],"additionalProperties":false,
                        "properties":{"operation":{"enum":["use","pickup"]}}}),
                    result: json!({"type":"object","required":["changed"]}),
                },
                Extension {
                    name: "mock.repair_weapon".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","required":["changed"]}),
                },
                Extension {
                    name: "mock.set_sort_lock".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["sortLocked"],"additionalProperties":false,
                        "properties":{"sortLocked":{"type":"boolean"}}}),
                    result: json!({"type":"object","required":["changed"]}),
                },
                Extension {
                    name: "mock.set_stack_count".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false,
                    "required":["slot","count"],"properties":{
                        "slot":{"type":"string"},"count":{"type":"integer","minimum":1}
                    }}),
                    result: json!({"type":"object","required":["changed"],
                        "properties":{"changed":{"type":"boolean"}}}),
                },
                Extension {
                    name: "mock.redistribute_stack".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false,
                        "required":["from","to","count"],"properties":{
                        "from":{"enum":["0","3"]},"to":{"enum":["0","3"]},"count":{"type":"integer","minimum":1}}}),
                    result: json!({"type":"object","properties":{"changed":{"type":"boolean"}}}),
                },
                Extension {
                    name: "mock.relocate_bag_equipment".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["from","to"],"additionalProperties":false,
                        "properties":{"from":{"enum":["1","2"]},"to":{"enum":["1","2"]}}}),
                    result: json!({"type":"object","required":["changed"]}),
                },
                Extension {
                    name: "mock.pet_inventory".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["slots"],"additionalProperties":false,
                        "properties":{"slots":{"type":"array","items":{"enum":["pet:0","pet:160","pet:216"]}}}}),
                    result: json!({"type":"object","required":["status","character","source","slots","totalSlots","nextOffset"]}),
                },
                Extension {
                    name: "mock.consume_pet_food".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","required":["slot"]}),
                },
                Extension {
                    name: "mock.equip_avatar".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","properties":{"changed":{"type":"boolean"}}}),
                },
                Extension {
                    name: "mock.set_skill_slot".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["slot","skillId"],"additionalProperties":false,
                        "properties":{"slot":{"type":"integer","minimum":0,"maximum":11},"skillId":{"type":["integer","null"],"minimum":1}}}),
                    result: json!({"type":"object","properties":{"changed":{"type":"boolean"}}}),
                },
                Extension {
                    name: "mock.set_skill_binding".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["slot","binding"],"additionalProperties":false,
                        "properties":{"slot":{"enum":[0,1]},"binding":{"enum":["A","S","Z",null]}}}),
                    result: json!({"type":"object","properties":{"changed":{"type":"boolean"}}}),
                },
                Extension {
                    name: "mock.set_skill_level".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["skillId","learnedLevel"],
                        "additionalProperties":false,"properties":{
                        "skillId":{"enum":[258,67,102,511]},
                        "learnedLevel":{"type":"integer","minimum":0,"maximum":255}}}),
                    result: json!({"type":"object","properties":{"changed":{"type":"boolean"}}}),
                },
                Extension {
                    name: "mock.learned_skills".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false,
                        "properties":{"skillId":{"type":"integer","minimum":0}}}),
                    result: json!({"type":"object","required":["status","character","page","skills","source"]}),
                },
                Extension {
                    name: "mock.set_skill_points".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["sp","tp"],"additionalProperties":false,
                        "properties":{"sp":{"type":"integer","minimum":0},"tp":{"type":"integer","minimum":0}}}),
                    result: json!({"type":"object","properties":{"changed":{"type":"boolean"}}}),
                },
                Extension {
                    name: "mock.manual_cast".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false,"required":["skillId"],
                        "properties":{"skillId":{"const":511}}}),
                    result: json!({"type":"object","required":["skillId"],"properties":{"skillId":{"type":"integer"}}}),
                },
                Extension {
                    name: "mock.open_settings".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","properties":{"loaded":{"type":"boolean"}}}),
                },
                Extension {
                    name: "mock.open_combo".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","properties":{"nodeId":{"type":"string"}}}),
                },
                Extension {
                    name: "mock.open_list".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","properties":{"nodeId":{"type":"string"}}}),
                },
                Extension {
                    name: "mock.open_edit".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","properties":{"nodeId":{"type":"string"}}}),
                },
                Extension {
                    name: "mock.open_modal".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","properties":{"nodeId":{"type":"string"}}}),
                },
                Extension {
                    name: "mock.navigation".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["scene"],"additionalProperties":false,
                        "properties":{"scene":{"enum":["town","dungeon_select","dungeon"]}}}),
                    result: json!({"type":"object","properties":{"scene":{"type":"string"}}}),
                },
                Extension {
                    name: "mock.clear_dungeon".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","additionalProperties":false}),
                    result: json!({"type":"object","required":["changed"]}),
                },
                Extension {
                    name: DUNGEON_MAP_READ.into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["expectedRunId"],"additionalProperties":false,
                        "properties":{"expectedRunId":{"type":"integer","minimum":1}}}),
                    result: json!({"type":"object","required":["layout","location"]}),
                },
                Extension {
                    name: enemies::READ.into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["expectedRunId","expectedMapIndex","expectedVisitId"],
                        "additionalProperties":false,"properties":{"expectedRunId":{"type":"integer"},
                            "expectedMapIndex":{"type":"integer"},"expectedVisitId":{"type":"integer"}}}),
                    result: json!({"type":"object","required":["character","dungeonId","runId","mapIndex",
                        "visitId","revision","coverage","aliveCount","enemies"]}),
                },
                Extension {
                    name: enemies::UPDATE.into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["enemyId"],"additionalProperties":false,
                        "properties":{"enemyId":{"type":"string"},"position":{"type":"object","required":["x","y"],
                            "properties":{"x":{"type":"number"},"y":{"type":"number"}}},
                            "status":{"enum":["dead"]},"settlement":{"enum":["confirmed"]}}}),
                    result: json!({"type":"object","required":["changed"]}),
                },
                Extension {
                    name: "mock.set_vital".into(),
                    version: ApiVersion::V1,
                    params: json!({"type":"object","required":["resource","current"],"additionalProperties":false,
                        "properties":{"resource":{"enum":["hp","mp"]},"current":{"type":"integer","minimum":0}}}),
                    result: json!({"type":"object","required":["changed"]}),
                },
            ],
        };
        if self.alternate {
            info.extensions.push(Extension {
                name: ALT_STATE.into(),
                version: ApiVersion::V1,
                params: json!({"type":"object","additionalProperties":false}),
                result: json!({"type":"object","required":["open","windowRef"],
                    "properties":{"open":{"type":"boolean"},"windowRef":{"type":["string","null"]}}}),
            });
        }
        info
    }

    fn supports_state_sample_times(&self) -> bool {
        true
    }
    fn state_with_sample_times(
        &mut self,
        _fresh_after: Option<Instant>,
    ) -> DriverResult<(Snapshot, driver_dnf::StateSampleTimes)> {
        let at = Instant::now();
        let snapshot = self.state()?;
        let times = driver_dnf::StateSampleTimes {
            position: snapshot.position.as_ref().map(|_| at),
            moving: snapshot.details["actor_motion"]["moving"]
                .as_bool()
                .map(|_| at),
            ..Default::default()
        };
        Ok((snapshot, times))
    }

    fn state(&mut self) -> DriverResult<Snapshot> {
        let casting = self.cast.filter(|(_, t)| t.elapsed() < COOLDOWN);
        let position = self
            .character
            .as_ref()
            .filter(|_| !matches!(self.navigation, Some(NavigationFixture::DungeonSelect)))
            .map(|_| {
                let start = Position {
                    x: self.x,
                    y: self.y,
                };
                self.movement.as_ref().map_or_else(
                    || start.clone(),
                    |movement| movement.position_at(&start, movement.started.elapsed()),
                )
            });
        let (scene, mut details) = match &self.navigation {
            Some(NavigationFixture::Town(area)) => (
                "town",
                json!({"source":"mock","town_id":39,"town_area_id":area}),
            ),
            Some(NavigationFixture::DungeonSelect) => ("dungeon_select", json!({"source":"mock"})),
            Some(NavigationFixture::Dungeon(run)) => (
                "dungeon",
                json!({"source":"mock","dungeon_id":200,"map_index":run.room,
                    "dungeon_run_id":run.id,"dungeon_clear_map_index":run.clear_room,"vitals":run.vitals,
                    "dungeon_room_ready":true,"dungeon_room_cell":DungeonRun::cell(run.room),
                    "dungeon_room_visit_id":run.enemies.visit}),
            ),
            None if self.character.is_some() => ("town", json!({"source":"mock"})),
            None => (
                "character_select",
                json!({"source":"mock","character_roster_ready":true}),
            ),
        };
        details["actor_motion"] = json!({"source":"mock",
            "moving":self.character.as_ref().map(|_| self.movement.is_some())});
        let (sp, tp) = self.skill_points;
        details["skill_points"] = if self.character.is_some() && matches!(scene, "town" | "dungeon")
        {
            json!({"page":0,"sp":sp,"tp":tp})
        } else {
            Value::Null
        };
        Ok(Snapshot {
            scene: scene.into(),
            character: self.character.clone(),
            position,
            current_action: if self.movement.is_some() {
                Some("move".into())
            } else {
                casting.map(|(slot, _)| format!("cast:{slot}"))
            },
            windows: if self.inventory {
                self.modal.iter().cloned().chain([self.root()]).collect()
            } else {
                self.modal.iter().cloned().collect()
            },
            modal: self.modal.clone(),
            details,
            ..Default::default()
        })
    }

    fn tree(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        match parent {
            None => Ok(self
                .modal_node(false)
                .into_iter()
                .chain(self.inventory.then(|| self.node(None)))
                .collect()),
            Some(id) if self.modal.as_deref() == Some(id) => {
                Ok(self.modal_node(true).into_iter().collect())
            }
            Some(id) if self.modal_node(true).is_some_and(|node| node.id == id) => Ok(Vec::new()),
            Some(id) if self.inventory && id == self.root() => {
                Ok((0..TABS.len()).map(|i| self.node(Some(i))).collect())
            }
            Some(id) if self.inventory && (0..TABS.len()).any(|i| self.node(Some(i)).id == id) => {
                Ok(vec![])
            }
            _ => Err(DriverError::new(
                "stale_node",
                "Control is no longer present",
            )),
        }
    }

    fn tree_with_control_roles(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        if let Some(parent) = parent {
            if let Some(panel) = logical_panel(parent) {
                return self.with_panel_view(panel, |view| view.child_nodes(parent, 0, u32::MAX));
            }
        }
        let controls = [
            self.edit_node(),
            self.combo_node(),
            self.list_node(),
            self.setting_node("check"),
            self.setting_node("slider"),
            self.setting_node("spin"),
            self.radio_node(0),
            self.radio_node(1),
        ]
        .into_iter()
        .flatten();
        if parent.is_none() {
            let mut nodes = self.tree(None)?;
            nodes.extend(controls);
            if self.character.is_some() {
                nodes.extend(LOGICAL_PANELS.into_iter().map(|(prefix, panel)| {
                    let count = (panel == PanelKind::Skillbar).then_some(self.skill_ids.len());
                    PanelView::root_node(&self.panel_id(prefix), panel, count)
                }));
            }
            return Ok(nodes);
        }
        if controls
            .into_iter()
            .any(|node| parent == Some(node.id.as_str()))
        {
            return Ok(Vec::new());
        }
        self.tree(parent)
    }

    fn ui_read(&mut self, node_id: &str) -> DriverResult<UiContent> {
        if let Some(panel) = logical_panel(node_id) {
            return self.with_panel_view(panel, |view| view.read(node_id));
        }
        if let Some(node) = self.list_node().filter(|node| node.id == node_id) {
            let (_, selected) = self.list.as_ref().unwrap();
            let count = selected.iter().filter(|selected| **selected).count();
            return Ok(UiContent {
                node,
                value: Some(
                    json!({"itemCount":TABS.len(),"selectedIndex":null,"selectedCount":count}),
                ),
                ..Default::default()
            });
        }
        if let Some(node) = [
            self.setting_node("check"),
            self.radio_node(0),
            self.radio_node(1),
        ]
        .into_iter()
        .flatten()
        .find(|node| node.id == node_id)
        {
            return Ok(UiContent {
                checked: node.selected,
                node,
                ..Default::default()
            });
        }
        if let Some(settings) = &self.settings {
            for (suffix, value, range) in [
                ("slider", settings.slider, 0..=100),
                ("spin", settings.spin, -80_000..=80_000),
            ] {
                if let Some(node) = self.setting_node(suffix).filter(|node| node.id == node_id) {
                    return Ok(UiContent {
                        value: Some(json!(value)),
                        range: Some(UiRange {
                            min: f64::from(*range.start()),
                            max: f64::from(*range.end()),
                        }),
                        node,
                        ..Default::default()
                    });
                }
            }
        }
        if let Some(node) = self.combo_node().filter(|node| node.id == node_id) {
            return Ok(UiContent {
                node,
                value: Some(
                    json!({"itemCount":TABS.len(),"selectedIndex":self.combo.as_ref().map(|(_, selected)| *selected)}),
                ),
                ..Default::default()
            });
        }
        if let Some(node) = self.edit_node().filter(|node| node.id == node_id) {
            return Ok(UiContent {
                value: Some(json!(node.text)),
                node,
                ..Default::default()
            });
        }
        if let Some(node) = [self.modal_node(false), self.modal_node(true)]
            .into_iter()
            .flatten()
            .find(|node| node.id == node_id)
        {
            return Ok(UiContent {
                node,
                ..Default::default()
            });
        }
        if !self.inventory {
            return Err(DriverError::new("stale_node", "Inventory is closed"));
        }
        if node_id == self.root() {
            return Ok(UiContent {
                node: self.node(None),
                value: Some(json!(self.inventory_label(self.selected))),
                panel: Some(PanelKind::Inventory),
                ..Default::default()
            });
        }
        let node = (0..TABS.len())
            .map(|i| self.node(Some(i)))
            .find(|node| node.id == node_id)
            .ok_or_else(|| DriverError::new("stale_node", "Tab no longer exists"))?;
        Ok(UiContent {
            node,
            panel: Some(PanelKind::Inventory),
            ..Default::default()
        })
    }

    fn ui_read_entries(
        &mut self,
        node_id: &str,
        offset: u32,
        limit: u32,
    ) -> DriverResult<UiContent> {
        if let Some(panel) = logical_panel(node_id) {
            return self.with_panel_view(panel, |view| view.read_entries(node_id, offset, limit));
        }
        let mut result = self.ui_read(node_id)?;
        if !matches!(result.node.role.as_str(), "combo_box" | "list") {
            return Err(DriverError::new(
                "unsupported",
                "This control has no readable entries",
            ));
        }
        let items: Vec<_> = TABS
            .iter()
            .enumerate()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|(index, text)| {
                let mut item = json!({"index":index,"text":text});
                if result.node.role == "list" {
                    item["selected"] = json!(self.list.as_ref().unwrap().1[index]);
                }
                item
            })
            .collect();
        let value = result.value.as_mut().unwrap();
        value["offset"] = json!(offset);
        value["items"] = json!(items);
        Ok(result)
    }

    fn ui_read_children_page(
        &mut self,
        parent: &str,
        offset: u32,
        limit: u32,
    ) -> Option<DriverResult<Vec<UiContent>>> {
        logical_panel(parent)
            .map(|panel| self.with_panel_view(panel, |view| view.children(parent, offset, limit)))
    }

    fn panels(&self) -> Vec<PanelCapability> {
        panels::capabilities()
    }

    fn panel_read(&mut self, panel: PanelKind) -> DriverResult<PanelSnapshot> {
        self.advance_cooldowns();
        Ok(self.panel_snapshot(panel, Instant::now()))
    }

    fn equipment_inventory_sample(
        &mut self,
        equipment_slots: &[String],
        inventory_slots: &[String],
    ) -> DriverResult<[PanelSnapshot; 2]> {
        self.panel_sample(&[
            (PanelKind::Equipment, equipment_slots.to_vec()),
            (PanelKind::Inventory, inventory_slots.to_vec()),
        ])
        .map(|snapshots| snapshots.try_into().expect("one snapshot per panel"))
    }

    fn panel_sample(
        &mut self,
        queries: &[(PanelKind, Vec<String>)],
    ) -> DriverResult<Vec<PanelSnapshot>> {
        self.advance_cooldowns();
        let sampled_at = Instant::now();
        Ok(queries
            .iter()
            .map(|(panel, slots)| {
                let mut snapshot = self.panel_snapshot(*panel, sampled_at);
                snapshot.slots.retain(|row| slots.contains(&row.slot));
                snapshot
            })
            .collect())
    }

    fn act(&mut self, action: Action) -> DriverResult<ActionOutcome> {
        if action == Action::Close {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(150));
                std::process::exit(0)
            });
            return Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: json!({"closing":true}),
            });
        }
        if let Action::SelectCharacter { name } = action {
            if name.trim().is_empty() {
                return Err(DriverError::new(
                    "invalid_params",
                    "Character name is empty",
                ));
            }
            self.reset_character_state();
            self.character = Some(name.clone());
            let previous = self.previous_character.take();
            let outcome = self.record("scene.changed", json!({"scene":"town","character":name}));
            self.record(
                "scene.character_entered",
                json!({"scene":"town","character":name,"previousCharacter":previous,
                    "slot":null,"characterId":null}),
            );
            return Ok(outcome);
        }
        if let Action::ReturnToCharacterSelection { expected_character } = action {
            if self.character.is_none()
                || matches!(
                    self.navigation,
                    Some(NavigationFixture::Dungeon(_) | NavigationFixture::DungeonSelect)
                )
            {
                return Err(DriverError::new(
                    "wrong_scene",
                    "Return to the roster from town",
                ));
            }
            if self.character.as_deref() != Some(expected_character.as_str()) {
                return Err(DriverError::new(
                    "character_mismatch",
                    "The current character has changed",
                ));
            }
            if self.modal.is_some() {
                return Err(DriverError::new(
                    "modal_open",
                    "Close the current dialog before returning to the roster",
                ));
            }
            self.extension("mock.return_to_characters", json!({}))?;
            return Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: json!({"transport":"mock","character":expected_character,"target":"character_select"}),
            });
        }
        if self.character.is_none() {
            return Err(DriverError::new("not_ready", "Select a character first"));
        }
        if let Action::SelectDungeon {
            dungeon_id,
            difficulty_index,
        }
        | Action::EnterSelectedDungeon {
            dungeon_id,
            difficulty_index,
        } = action
        {
            if !matches!(self.navigation, Some(NavigationFixture::DungeonSelect)) {
                return Err(DriverError::new(
                    "wrong_scene",
                    "Enter the ordinary dungeon gate first",
                ));
            }
            if difficulty_index > 4 {
                return Err(DriverError::new(
                    "invalid_input",
                    "Use a difficulty index from 0 to 4",
                ));
            }
            let status = if matches!(action, Action::SelectDungeon { .. }) {
                if dungeon_id != 200 || difficulty_index != 0 {
                    return Err(DriverError::new(
                        "dungeon_unavailable",
                        "The fixture offers dungeon 200 at difficulty 0",
                    ));
                }
                self.dungeon_selection = Some(dungeon_id);
                ActionPhase::Observed
            } else {
                if self.dungeon_selection != Some(dungeon_id) || difficulty_index != 0 {
                    return Err(DriverError::new(
                        "selection_mismatch",
                        "The selected dungeon or difficulty has changed",
                    ));
                }
                self.record("scene.dungeon_selected", json!({"character":self.character,"scene":"dungeon_select",
                    "selection":{"id":dungeon_id,"difficulty":"普通级","difficultyIndex":0,"infiniteDifficulty":0}}));
                self.navigate("dungeon")?;
                ActionPhase::Dispatched
            };
            return Ok(ActionOutcome {
                status,
                detail: json!({"transport":"mock","dungeonId":dungeon_id,"difficultyIndex":difficulty_index}),
            });
        }
        if matches!(self.navigation, Some(NavigationFixture::DungeonSelect)) {
            return Err(DriverError::new(
                "wrong_scene",
                "A loaded world is required for this action",
            ));
        }
        match action {
            Action::CastSkill { skill_id } => {
                if skill_id == 0 {
                    return Err(DriverError::new("invalid_input", "Use a positive skill ID"));
                }
                let slot = (0..self.cooldowns.len() as u8)
                    .find(|&slot| self.skill_ids[usize::from(slot)] == Some(skill_id))
                    .ok_or_else(|| {
                        DriverError::new(
                            "skill_not_equipped",
                            "The skill is not equipped on the active hotbar",
                        )
                    })?;
                if self.skill_keys[usize::from(slot)].is_none() {
                    return Err(DriverError::new(
                        "skill_unbound",
                        "The skill has no active key",
                    ));
                }
                let mut outcome = self.act(Action::Cast { slot })?;
                outcome.detail["skillId"] = json!(skill_id);
                outcome.detail["slot"] = json!(slot);
                Ok(outcome)
            }
            Action::SetChecked { node, checked } => {
                let settings = self
                    .settings
                    .as_mut()
                    .filter(|settings| node == format!("{}/check", settings.root))
                    .ok_or_else(|| {
                        DriverError::new("stale_node", "The fixture check box is unavailable")
                    })?;
                settings.checked = checked;
                Ok(ActionOutcome {
                    status: ActionPhase::Observed,
                    detail: json!({"nodeId":node,"checked":checked,"readbackMatched":true,"transport":"mock"}),
                })
            }
            Action::SetValue { node, value } => {
                let settings = self.settings.as_mut().ok_or_else(|| {
                    DriverError::new("stale_node", "The fixture numeric control is unavailable")
                })?;
                let (level, range) = if node == format!("{}/slider", settings.root) {
                    (&mut settings.slider, 0..=100)
                } else if node == format!("{}/spin", settings.root) {
                    (&mut settings.spin, -80_000..=80_000)
                } else {
                    return Err(DriverError::new(
                        "stale_node",
                        "The fixture numeric control is unavailable",
                    ));
                };
                if !range.contains(&value) {
                    return Err(DriverError::new(
                        "invalid_input",
                        "The value is outside the current control range",
                    ));
                }
                *level = value;
                Ok(ActionOutcome {
                    status: ActionPhase::Observed,
                    detail: json!({"nodeId":node,"value":value,"readbackMatched":true,"transport":"mock"}),
                })
            }
            Action::SelectEntryText { node, text } => {
                if text.encode_utf16().take(4097).count() > 4096 || text.contains('\0') {
                    return Err(DriverError::new(
                        "invalid_input",
                        "Entry text must contain at most 4096 UTF-16 units and no NUL",
                    ));
                }
                let index = TABS
                    .iter()
                    .position(|label| label.eq_ignore_ascii_case(&text))
                    .ok_or_else(|| {
                        DriverError::new("entry_not_found", "No entry matches the text")
                    })?;
                self.act(Action::SelectEntry {
                    node,
                    index: index as u32,
                })
            }
            Action::SelectEntry { node, index } => {
                let (_, selected) = self
                    .combo
                    .as_mut()
                    .filter(|(id, _)| id == &node)
                    .ok_or_else(|| {
                        DriverError::new("stale_node", "The fixture combo box is unavailable")
                    })?;
                if index as usize >= TABS.len() {
                    return Err(DriverError::new(
                        "invalid_input",
                        "The entry index is outside the current control",
                    ));
                }
                *selected = index as usize;
                Ok(ActionOutcome {
                    status: ActionPhase::Observed,
                    detail: json!({"nodeId":node,"selectedIndex":index,"transport":"mock"}),
                })
            }
            Action::SetEntrySelected {
                node,
                index,
                selected,
            } => {
                let (_, entries) = self
                    .list
                    .as_mut()
                    .filter(|(id, _)| *id == node)
                    .ok_or_else(|| {
                        DriverError::new("stale_node", "The fixture list is unavailable")
                    })?;
                let entry = entries.get_mut(index as usize).ok_or_else(|| {
                    DriverError::new(
                        "invalid_input",
                        "The entry index is outside the current control",
                    )
                })?;
                *entry = selected;
                Ok(ActionOutcome {
                    status: ActionPhase::Observed,
                    detail: json!({"nodeId":node,"index":index,"selected":selected,"transport":"mock"}),
                })
            }
            Action::SetText { node, text } => {
                let (_, value) = self
                    .edit
                    .as_mut()
                    .filter(|(id, _)| id == &node)
                    .ok_or_else(|| {
                        DriverError::new("stale_node", "The fixture edit control is unavailable")
                    })?;
                if text.encode_utf16().take(4097).count() > 4096 || text.contains('\0') {
                    return Err(DriverError::new(
                        "invalid_input",
                        "Text must contain at most 4096 UTF-16 units and no NUL",
                    ));
                }
                *value = text;
                Ok(ActionOutcome {
                    status: ActionPhase::Observed,
                    detail: json!({"nodeId":node,"readbackMatched":true,"transport":"mock"}),
                })
            }
            Action::PressBinding {
                binding_id,
                duration_ms,
            } if binding_id == "I04" => {
                let mut outcome = self.act(Action::PressKey {
                    engine_key_index: 1,
                    duration_ms,
                })?;
                outcome.detail["binding"] =
                    json!({"actionId":binding_id,"engineKeyIndex":1,"scanCode":1,"mode":0});
                Ok(outcome)
            }
            Action::PressBinding { .. } => Err(DriverError::new(
                "binding_unavailable",
                "The fixture has only binding I04",
            )),
            Action::UseItemShortcut {
                slot,
                expected_item_id,
            } => {
                let character = self.character.as_deref().expect("character checked above");
                let change = self
                    .panels
                    .use_item_shortcut(&slot, expected_item_id, character)?;
                let (scene, run_id, room) = match &self.navigation {
                    Some(NavigationFixture::Dungeon(run)) => {
                        ("dungeon", Some(run.id), Some(run.room))
                    }
                    _ => ("town", None, None),
                };
                self.events.push(DriverEvent {
                    kind: "inventory.use_confirmed".into(),
                    data: json!({"character":character,"scene":scene,"runId":run_id,
                        "mapIndex":room,"evidence":"mock_item_use_ack"}),
                });
                self.events.push(change);
                Ok(ActionOutcome {
                    status: ActionPhase::Dispatched,
                    detail: json!({"transport":"mock","slot":slot,"expectedItemId":expected_item_id,
                        "keyPublished":true,"released":true,"releaseInterrupted":false}),
                })
            }
            Action::ReturnToTown { expected_run_id }
            | Action::RetryDungeon { expected_run_id }
            | Action::ReturnToDungeonSelection { expected_run_id } => {
                let Some(NavigationFixture::Dungeon(run)) = &self.navigation else {
                    return Err(DriverError::new(
                        "wrong_scene",
                        "Enter an ordinary dungeon first",
                    ));
                };
                if run.id != expected_run_id {
                    return Err(DriverError::new(
                        "run_mismatch",
                        "The current dungeon run has changed",
                    ));
                }
                let clear_room = run.clear_room.ok_or_else(|| {
                    DriverError::new(
                        "dungeon_not_cleared",
                        "The current run has not reported a clear",
                    )
                })?;
                if self.modal.is_some() {
                    return Err(DriverError::new(
                        "modal_open",
                        "Close the current dialog before choosing a dungeon settlement action",
                    ));
                }
                let scene = match action {
                    Action::ReturnToTown { .. } => "town",
                    Action::RetryDungeon { .. } => "dungeon",
                    _ => "dungeon_select",
                };
                self.navigate(scene)?;
                Ok(ActionOutcome {
                    status: ActionPhase::Dispatched,
                    detail: json!({"transport":"mock","keyPublished":true,"released":true,
                        "runId":expected_run_id,"clearMapIndex":clear_room}),
                })
            }
            Action::PressKey {
                engine_key_index: 1,
                duration_ms,
            } if (1..=2000).contains(&duration_ms) => Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: json!({"engineKeyIndex":1,"scanCode":1,"durationMs":duration_ms,
                        "transport":"mock","released":true,"keyPublished":true,"releaseInterrupted":false}),
            }),
            Action::PressKey { .. } => Err(DriverError::new(
                "invalid_input",
                "The fixture accepts engine key 1 for 1 to 2000 ms",
            )),
            Action::Key { key }
                if key.eq_ignore_ascii_case("i") || key.eq_ignore_ascii_case("inventory") =>
            {
                Ok(self.set_inventory_open(!self.inventory))
            }
            Action::SetPanelOpen {
                panel: Panel::Inventory,
                open,
            } => Ok(self.set_inventory_open(open)),
            Action::Click { node } => {
                if let Some(tab) = node.strip_prefix(driver_dnf::XUI_GUARDED_CLICK_PREFIX) {
                    if self.modal.is_some() || !self.inventory ||
                        !(0..TABS.len()).any(|i| self.node(Some(i)).id == tab) {
                        return Err(DriverError::new("stale_node", "Guarded inventory tab changed"));
                    }
                    return self.act(Action::Click { node: tab.to_owned() });
                }
                if let Some(index) = (0..RADIO_OPTIONS.len()).find(|&index| {
                    self.radio_node(index)
                        .is_some_and(|option| option.id == node)
                }) {
                    self.settings.as_mut().unwrap().radio_choice = index;
                    return Ok(ActionOutcome {
                        status: ActionPhase::Dispatched,
                        detail: json!({"transport":"direct","message":"BN_CLICKED","selectionObserved":true}),
                    });
                }
                if self
                    .modal_node(true)
                    .is_some_and(|button| button.id == node)
                {
                    self.modal = None;
                    return Ok(ActionOutcome {
                        status: ActionPhase::Observed,
                        detail: json!({"nodeId":node}),
                    });
                }
                let index = (0..TABS.len())
                    .find(|i| self.inventory && self.node(Some(*i)).id == node)
                    .ok_or_else(|| DriverError::new("stale_node", "Tab no longer exists"))?;
                if self.selected != index {
                    self.events.push(DriverEvent {
                        kind: "ui.panel_tab_changed".into(),
                        data: json!({"panel":"inventory","character":self.character,
                            "nodeId":self.root(),"before":{"index":self.selected},"after":{"index":index}}),
                    });
                }
                self.selected = index;
                Ok(self.record("ui.selected", json!({"node":node,"selected":true})))
            }
            Action::Move {
                direction,
                duration_ms,
                gait,
            } => {
                let movement = self.prepare_movement(direction, duration_ms, gait)?;
                self.motion_event("actor.movement_started");
                Ok(self.finish_movement(movement))
            }
            Action::StopMove { target_action_id } => {
                if !self.stop_movement() {
                    return Err(DriverError::new(
                        "MOVE_NOT_PENDING",
                        "The movement key is no longer active",
                    ));
                }
                Ok(ActionOutcome {
                    status: ActionPhase::Dispatched,
                    detail: json!({"targetActionId":target_action_id,"stopRequested":true}),
                })
            }
            Action::Cast { slot }
                if self
                    .skill_ids
                    .get(usize::from(slot))
                    .is_some_and(Option::is_some)
                    && self.skill_keys[usize::from(slot)].is_none() =>
            {
                Err(DriverError::new(
                    "skill_unbound",
                    "The skill has no active key",
                ))
            }
            Action::Cast { slot }
                if self
                    .skill_ids
                    .get(usize::from(slot))
                    .is_some_and(Option::is_some) =>
            {
                self.advance_cooldowns();
                if self.cooldowns[usize::from(slot)].is_some() {
                    return Ok(ActionOutcome {
                        status: ActionPhase::Rejected,
                        detail: json!({"reason":"cooldown"}),
                    });
                }
                let now = Instant::now();
                self.cast = Some((slot, now));
                self.cooldowns[usize::from(slot)] = Some(now);
                let mut detail =
                    self.skill_event_data(self.skill_ids[usize::from(slot)].unwrap(), Some(slot));
                detail["cooldownMs"] = json!(COOLDOWN.as_millis());
                self.record("skill.cast", detail.clone());
                self.record("skill.cooldown_started", detail);
                let mut outcome = self.record("skill.started", json!({"slot":slot}));
                outcome.detail["skillId"] = json!(self.skill_ids[usize::from(slot)]);
                if let Some(NavigationFixture::Dungeon(run)) = &self.navigation {
                    outcome.detail["runId"] = json!(run.id);
                }
                Ok(outcome)
            }
            Action::Cast { slot } if usize::from(slot) < self.skill_ids.len() => {
                Ok(ActionOutcome {
                    status: ActionPhase::Rejected,
                    detail: json!({"reason":"empty_skill_slot"}),
                })
            }
            _ => Err(DriverError::new(
                "unsupported",
                "Action unavailable in this fixture",
            )),
        }
    }

    fn defer_action(&mut self, action: &Action) -> Option<DriverResult<()>> {
        let duration = match action {
            Action::PressKey {
                engine_key_index: 1,
                duration_ms,
            } => Some(*duration_ms),
            Action::PressBinding {
                binding_id,
                duration_ms,
            } if binding_id == "I04" => Some(*duration_ms),
            _ => None,
        };
        if let Some(duration_ms) = duration.filter(|duration| (1..=2000).contains(duration)) {
            if self.character.is_some() {
                self.held_key = Some(HeldKey {
                    action: action.clone(),
                    until: Instant::now() + Duration::from_millis(duration_ms.into()),
                    stop_requested: false,
                });
                return Some(Ok(()));
            }
        }
        let Action::Move {
            direction,
            duration_ms,
            gait,
        } = action
        else {
            return None;
        };
        if self.character.is_none() {
            return Some(Err(DriverError::new(
                "not_ready",
                "Select a character first",
            )));
        }
        if matches!(self.navigation, Some(NavigationFixture::DungeonSelect)) {
            return Some(Err(DriverError::new(
                "wrong_scene",
                "A loaded world is required to move",
            )));
        }
        Some(
            self.prepare_movement(direction.clone(), *duration_ms, *gait).map(|movement| {
                self.motion_event("actor.movement_started");
                self.movement = Some(movement);
            }),
        )
    }

    fn poll_action(&mut self) -> Option<DriverResult<ActionOutcome>> {
        if let Some(held) = &self.held_key {
            if !held.stop_requested && Instant::now() < held.until {
                return None;
            }
            let held = self.held_key.take().unwrap();
            return Some(self.act(held.action).map(|mut outcome| {
                if held.stop_requested {
                    outcome.detail["stopRequested"] = json!(true);
                    outcome.detail["releaseInterrupted"] = json!(true);
                }
                outcome
            }));
        }
        let movement = self.movement.as_ref()?;
        if movement.stopped_at.is_none()
            && movement.started.elapsed() < Duration::from_millis(movement.duration_ms.into())
        {
            return None;
        }
        let movement = self.movement.take().unwrap();
        Some(Ok(self.finish_movement(movement)))
    }

    fn request_action_stop(&mut self, action: &Action) -> bool {
        if matches!(action, Action::Move { .. }) {
            return self.stop_movement();
        }
        let Some(held) = self.held_key.as_mut() else {
            return false;
        };
        if &held.action != action || Instant::now() >= held.until {
            return false;
        }
        held.stop_requested = true;
        true
    }

    fn poll(&mut self) -> Vec<DriverEvent> {
        self.advance_cooldowns();
        std::mem::take(&mut self.events)
    }

    fn extension(&mut self, name: &str, params: Value) -> DriverResult<Value> {
        match name {
            ALT_STATE if self.alternate => {
                if !params.as_object().is_some_and(|object| object.is_empty()) {
                    return Err(DriverError::new("invalid_params", "Expected an empty object"));
                }
                Ok(json!({"open":self.inventory,"windowRef":self.inventory.then(|| self.root())}))
            }
            driver_dnf::XUI_SNAPSHOT_V1 => {
                let layout = self.inventory_layout();
                if driver_dnf::xui_snapshot_layout(&params)? != layout {
                    return Err(DriverError::new("invalid_params", "Unregistered XUI fixture layout"));
                }
                if !self.inventory {
                    return Ok(json!({"layout":layout,"nodes":[],
                        "consistency":"atomic","complete":false,"reason":"inventory_unavailable"}));
                }
                let (order, labels, keys) = if self.alternate {
                    ([2, 0, 1], ALT_TABS, ["bag", "wardrobe", "companions"])
                } else {
                    ([0, 1, 2], ["物品", "装扮", "宠物"], ["inventory_main_tab01", "inventory_main_tab02", "inventory_main_tab03"])
                };
                let tabs = order.into_iter().enumerate().map(|(position, index)| {
                    let mut tab = self.node(Some(index));
                    tab.text = Some(labels[index].into());
                    (position, tab, keys[index].into())
                });
                Ok(driver_dnf::xui_tab_snapshot(
                    layout, self.node(None), tabs, self.generation, true, "atomic",
                ))
            }
            "mock.pet_inventory" => {
                let slots = params["slots"]
                    .as_array()
                    .filter(|_| params.as_object().is_some_and(|fields| fields.len() == 1))
                    .filter(|slots| {
                        slots.iter().all(|slot| {
                            matches!(slot.as_str(), Some("pet:0" | "pet:160" | "pet:216"))
                        })
                    })
                    .ok_or_else(|| {
                        DriverError::new(
                            "invalid_params",
                            "Use the three pet inventory fixture slots",
                        )
                    })?;
                let mut result = json!({"status":"not_loaded","character":self.character,"source":"mock",
                    "slots":[],"totalSlots":null,"nextOffset":null});
                if self.character.is_some()
                    && !matches!(self.navigation, Some(NavigationFixture::DungeonSelect))
                {
                    let known = [
                        ("pet:0", "pet", Some(400991013)),
                        ("pet:160", "pet_artifact", None),
                    ];
                    let rows: Vec<_> = known
                        .into_iter()
                        .filter(|(slot, _, _)| slots.contains(&json!(slot)))
                        .map(|(slot, category, item_id)| PanelSlot {
                            slot: slot.into(),
                            container: Some("pet".into()),
                            category: Some(category.into()),
                            occupancy: if item_id.is_some() {
                                Occupancy::Occupied
                            } else {
                                Occupancy::Empty
                            },
                            item_id,
                            equipped: item_id.map(|_| false),
                            ..Default::default()
                        })
                        .chain(
                            slots
                                .contains(&json!("pet:216"))
                                .then(|| self.panels.pet_food.clone()),
                        )
                        .collect();
                    result["status"] = json!("loaded");
                    result["slots"] = json!(rows);
                    result["totalSlots"] = json!(272);
                }
                Ok(result)
            }
            "mock.consume_pet_food" if params == json!({}) => {
                let character = self
                    .character
                    .as_deref()
                    .filter(|_| !matches!(self.navigation, Some(NavigationFixture::DungeonSelect)))
                    .ok_or_else(|| DriverError::new("not_ready", "Load a character first"))?;
                self.events.push(self.panels.consume_pet_food(character)?);
                Ok(json!({"slot":"pet:216"}))
            }
            "mock.identity" if params == json!({}) => Ok(json!("mock")),
            "mock.return_to_characters" if params == json!({}) => {
                let previous = self
                    .character
                    .take()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                self.reset_character_state();
                self.previous_character = Some(previous);
                self.record(
                    "scene.changed",
                    json!({"scene":"character_select","character":null}),
                );
                Ok(self.record(
                    "scene.character_select_ready",
                    json!({"scene":"character_select","previousCharacter":self.previous_character}),
                ).detail)
            }
            "mock.return_to_characters" => {
                Err(DriverError::new("invalid_params", "Expected empty object"))
            }
            "mock.manual_cast" => {
                if self.character.is_none() {
                    return Err(DriverError::new("not_ready", "Select a character first"));
                }
                if params != json!({"skillId":511}) || self.skill_ids.contains(&Some(511)) {
                    return Err(DriverError::new(
                        "invalid_params",
                        "Use the unassigned fixture skill 511",
                    ));
                }
                self.advance_cooldowns();
                if self.manual_cast.is_some() {
                    return Err(DriverError::new(
                        "cooldown",
                        "The manual fixture skill is cooling down",
                    ));
                }
                self.manual_cast = Some((511, Instant::now()));
                let mut detail = self.skill_event_data(511, None);
                detail["cooldownMs"] = json!(COOLDOWN.as_millis());
                self.record("skill.cast", detail.clone());
                self.record("skill.cooldown_started", detail);
                Ok(json!({"skillId":511}))
            }
            "mock.set_skill_slot" => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                struct Update {
                    slot: usize,
                    skill_id: Value,
                }
                let update: Update = serde_json::from_value(params)
                    .map_err(|err| DriverError::new("invalid_params", err.to_string()))?;
                let id: Option<u32> = serde_json::from_value(update.skill_id)
                    .map_err(|err| DriverError::new("invalid_params", err.to_string()))?;
                let character = self
                    .character
                    .as_deref()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                let current = self
                    .skill_ids
                    .get_mut(update.slot)
                    .filter(|_| id != Some(0))
                    .ok_or_else(|| {
                        DriverError::new(
                            "invalid_params",
                            "Use a valid slot and a positive or null skill ID",
                        )
                    })?;
                let before = std::mem::replace(current, id);
                if before != id {
                    self.cooldowns[update.slot] = None;
                    self.cast_action_ids[update.slot] = None;
                    if self
                        .cast
                        .is_some_and(|(slot, _)| usize::from(slot) == update.slot)
                    {
                        self.cast = None;
                    }
                    self.events.push(DriverEvent {
                        kind: "skill.slot_changed".into(),
                        data: json!({"character":character,"slot":update.slot.to_string(),"page":0,
                        "before":{"skillId":before},"after":{"skillId":id}}),
                    });
                }
                Ok(json!({"changed":before!=id}))
            }
            "mock.set_skill_binding" => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Update {
                    slot: usize,
                    binding: Value,
                }
                let update: Update = serde_json::from_value(params)
                    .map_err(|err| DriverError::new("invalid_params", err.to_string()))?;
                let character = self
                    .character
                    .as_deref()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                let binding = match update.binding.as_str() {
                    Some("A") => Some("A"),
                    Some("S") => Some("S"),
                    Some("Z") => Some("Z"),
                    None if update.binding.is_null() => None,
                    _ => return Err(DriverError::new("invalid_params", "Use A, S, Z or null")),
                };
                let binding_id = ["I21", "I22"]
                    .get(update.slot)
                    .ok_or_else(|| DriverError::new("invalid_params", "Use fixture slot 0 or 1"))?;
                let before = std::mem::replace(&mut self.skill_keys[update.slot], binding);
                let changed = before != binding;
                if changed {
                    self.events.push(DriverEvent {
                        kind: "skill.binding_changed".into(),
                        data: json!({"character":character,"slot":update.slot.to_string(),"bindingId":binding_id,
                            "before":{"binding":before,"hasBinding":before.is_some()},
                            "after":{"binding":binding,"hasBinding":binding.is_some()}}),
                    });
                }
                Ok(json!({"changed":changed}))
            }
            "mock.learned_skills" => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                struct Filter {
                    skill_id: Option<u32>,
                }
                let filter: Filter = serde_json::from_value(params)
                    .map_err(|error| DriverError::new("invalid_params", error.to_string()))?;
                match self.character.as_deref() {
                    Some(character)
                        if !matches!(self.navigation, Some(NavigationFixture::DungeonSelect)) =>
                    {
                        let dungeon =
                            matches!(self.navigation, Some(NavigationFixture::Dungeon(_)));
                        let now = Instant::now();
                        let skills = self.panels.learned_skills(
                            filter.skill_id,
                            &self.skill_ids,
                            |id, slot| {
                                dungeon.then(|| {
                                    let start = self
                                        .manual_cast
                                        .filter(|(skill, _)| *skill == id)
                                        .map(|(_, started)| started)
                                        .or_else(|| slot.and_then(|index| self.cooldowns[index]));
                                    panels::cooldown_ms(start, now)
                                })
                            },
                        );
                        Ok(
                            json!({"status":"loaded","character":character,"page":0,"skills":skills,"source":"mock"}),
                        )
                    }
                    character => Ok(json!({"status":"not_loaded","character":character,
                        "page":null,"skills":[],"source":"mock"})),
                }
            }
            "mock.set_skill_level" => {
                let character = self
                    .character
                    .as_deref()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                let event = self
                    .panels
                    .set_skill_level(params, character, &self.skill_ids)?;
                let changed = event.is_some();
                self.events.extend(event);
                Ok(json!({"changed":changed}))
            }
            "mock.set_skill_points" => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Points {
                    sp: u32,
                    tp: u32,
                }
                let Points { sp, tp } = serde_json::from_value(params)
                    .map_err(|err| DriverError::new("invalid_params", err.to_string()))?;
                let state = self.state()?;
                if state.details["skill_points"].is_null() {
                    return Err(DriverError::new("not_ready", "Load a character first"));
                }
                let (before_sp, before_tp) = std::mem::replace(&mut self.skill_points, (sp, tp));
                let changed = (sp, tp) != (before_sp, before_tp);
                if changed {
                    self.events.push(DriverEvent {
                        kind: "skill.points_changed".into(),
                        data: json!({"character":state.character,"characterId":null,"scene":state.scene,"page":0,
                            "before":{"page":0,"sp":before_sp,"tp":before_tp},"after":{"page":0,"sp":sp,"tp":tp}}),
                    });
                }
                Ok(json!({"changed":changed}))
            }
            "mock.open_settings" if params == json!({}) => {
                self.settings = Some(Settings {
                    root: format!("{}/settings/{}", self.instance, uuid::Uuid::new_v4()),
                    checked: false,
                    slider: 0,
                    spin: 0,
                    radio_choice: 0,
                });
                Ok(json!({"loaded":true}))
            }
            "mock.open_settings" => {
                Err(DriverError::new("invalid_params", "Expected empty object"))
            }
            "mock.open_combo" if params == json!({}) => {
                let id = format!("{}/combo/{}", self.instance, uuid::Uuid::new_v4());
                self.combo = Some((id.clone(), 0));
                Ok(json!({"nodeId":id}))
            }
            "mock.open_combo" => Err(DriverError::new("invalid_params", "Expected empty object")),
            "mock.open_list" if params == json!({}) => {
                let id = format!("{}/list/{}", self.instance, uuid::Uuid::new_v4());
                self.list = Some((id.clone(), [false; TABS.len()]));
                Ok(json!({"nodeId":id}))
            }
            "mock.open_list" => Err(DriverError::new("invalid_params", "Expected empty object")),
            "mock.open_edit" if params == json!({}) => {
                let id = format!("{}/edit/{}", self.instance, uuid::Uuid::new_v4());
                self.edit = Some((id.clone(), "搜索".into()));
                Ok(json!({"nodeId":id}))
            }
            "mock.open_edit" => Err(DriverError::new("invalid_params", "Expected empty object")),
            "mock.open_modal" if params == json!({}) => {
                if self.modal.is_none() {
                    self.modal = Some(format!("{}/modal/{}", self.instance, uuid::Uuid::new_v4()));
                }
                Ok(json!({"nodeId":self.modal}))
            }
            "mock.open_modal" => Err(DriverError::new("invalid_params", "Expected empty object")),
            "mock.navigation" => {
                if self.character.is_none() {
                    return Err(DriverError::new("not_ready", "Select a character first"));
                }
                if self.movement.is_some() {
                    return Err(DriverError::new(
                        "action_busy",
                        "Wait for the current movement",
                    ));
                }
                let scene = params["scene"].as_str().ok_or_else(|| {
                    DriverError::new("invalid_params", "Expected a navigation scene")
                })?;
                if !matches!(scene, "town" | "dungeon_select" | "dungeon")
                    || params != json!({"scene":scene})
                {
                    return Err(DriverError::new(
                        "invalid_params",
                        "Expected scene town, dungeon_select or dungeon",
                    ));
                }
                self.navigate(scene)?;
                Ok(json!({"scene":scene}))
            }
            DUNGEON_MAP_READ => {
                let expected = params["expectedRunId"].as_u64().filter(|id| *id > 0)
                    .filter(|_| params.as_object().is_some_and(|fields| fields.len() == 1))
                    .ok_or_else(|| DriverError::new("INVALID_PARAMS", "Expected a positive run ID"))?;
                let Some(NavigationFixture::Dungeon(run)) = &self.navigation else {
                    return Err(DriverError::new("room_mismatch", "No active dungeon map"));
                };
                if run.id != expected {
                    return Err(DriverError::new("room_mismatch", "Dungeon run changed"));
                }
                let character = self.character.as_deref();
                Ok(json!({"layout":run.layout(character), "location":run.location(character, self.x, self.y)}))
            }
            enemies::READ => {
                let Some(NavigationFixture::Dungeon(run)) = &self.navigation else {
                    return Err(DriverError::new("room_mismatch", "Enter a dungeon first"));
                };
                run.enemies.expected(run.id, run.room, &params)?;
                Ok(run.enemies.snapshot(run.id, run.room, self.character.as_deref()))
            }
            enemies::UPDATE => {
                let Some(NavigationFixture::Dungeon(run)) = &mut self.navigation else {
                    return Err(DriverError::new("room_mismatch", "Enter a dungeon first"));
                };
                let (changed, settled) = run.enemies.update(&params)?;
                if changed {
                    let snapshot = run.enemies.snapshot(run.id, run.room, self.character.as_deref());
                    if settled {
                        let mut archived = snapshot.clone();
                        archived["enemyId"] = params["enemyId"].clone();
                        self.record(enemies::SETTLED, archived);
                    }
                    self.record(enemies::CHANGED, snapshot);
                }
                Ok(json!({"changed":changed}))
            }
            "mock.clear_dungeon" if params == json!({}) => {
                let Some(NavigationFixture::Dungeon(run)) = &mut self.navigation else {
                    return Err(DriverError::new("wrong_scene", "Enter a dungeon first"));
                };
                let changed = run.clear_room.is_none();
                if changed {
                    run.clear_room = Some(run.room);
                    let data = run.report("dungeon", self.character.as_deref());
                    let snapshot = run.enemies.clear().then(|| {
                        run.enemies.snapshot(run.id, run.room, self.character.as_deref())
                    });
                    self.record("scene.dungeon_cleared", data);
                    if let Some(snapshot) = snapshot {
                        self.record(enemies::CHANGED, snapshot);
                    }
                }
                Ok(json!({"changed":changed}))
            }
            "mock.clear_dungeon" => {
                Err(DriverError::new("invalid_params", "Expected empty object"))
            }
            "mock.set_vital" => {
                let Some(NavigationFixture::Dungeon(run)) = &mut self.navigation else {
                    return Err(DriverError::new("wrong_scene", "Enter a dungeon first"));
                };
                let invalid = || {
                    DriverError::new(
                        "invalid_params",
                        "Use hp or mp and a current value within its limit",
                    )
                };
                let before = run.vitals;
                let vital = match params["resource"].as_str() {
                    Some("hp") => &mut run.vitals.hp,
                    Some("mp") => &mut run.vitals.mp,
                    _ => return Err(invalid()),
                }
                .as_mut()
                .ok_or_else(invalid)?;
                vital.current = params["current"]
                    .as_u64()
                    .filter(|&current| {
                        current <= vital.max
                            && params.as_object().is_some_and(|object| object.len() == 2)
                    })
                    .ok_or_else(invalid)?;
                let mut changed = false;
                for (resource, before, after) in before.changes(run.vitals) {
                    let data = json!({"character":self.character,"scene":"dungeon","resource":resource,"runId":run.id,
                        "dungeonId":200,"mapIndex":run.room,"before":before,"after":after});
                    if let Some(kind) = (resource == "hp")
                        .then(|| Vitals::health_transition(before, after))
                        .flatten()
                    {
                        self.events.push(DriverEvent {
                            kind: kind.into(),
                            data: data.clone(),
                        });
                    }
                    self.events.push(DriverEvent {
                        kind: "actor.vital_changed".into(),
                        data,
                    });
                    changed = true;
                }
                Ok(json!({"changed":changed}))
            }
            "mock.consumable_operation" => {
                let character = self
                    .character
                    .as_deref()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                let pickup = match params["operation"].as_str() {
                    Some("use") if params == json!({"operation":"use"}) => false,
                    Some("pickup") if params == json!({"operation":"pickup"}) => true,
                    _ => {
                        return Err(DriverError::new(
                            "invalid_params",
                            "Expected operation use or pickup",
                        ))
                    }
                };
                let (scene, run_id, room) = match &self.navigation {
                    Some(NavigationFixture::Dungeon(run)) => {
                        ("dungeon", Some(run.id), Some(run.room))
                    }
                    _ if pickup => {
                        return Err(DriverError::new("not_ready", "Enter a dungeon first"))
                    }
                    _ => ("town", None, None),
                };
                let change = self.panels.adjust_consumable(pickup, character)?;
                let (kind, evidence) = if pickup {
                    ("inventory.pickup_confirmed", "mock_ground_pickup_ack")
                } else {
                    ("inventory.use_confirmed", "mock_item_use_ack")
                };
                self.events.push(DriverEvent {
                    kind: kind.into(),
                    data: json!({"character":character,"scene":scene,"runId":run_id,
                        "mapIndex":room,"evidence":evidence}),
                });
                self.events.push(change);
                Ok(json!({"changed":true}))
            }
            "mock.repair_weapon" if params == json!({}) => {
                let character = self
                    .character
                    .as_deref()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                if matches!(self.navigation, Some(NavigationFixture::Dungeon(_))) {
                    return Err(DriverError::new("wrong_scene", "Return to town first"));
                }
                let event = self.panels.repair_weapon(character);
                let changed = event.is_some();
                if changed {
                    self.events.push(DriverEvent { kind: "equipment.repair_confirmed".into(),
                        data: json!({"character":character,"scene":"town","runId":null,"mapIndex":null,
                            "evidence":"mock_equipment_repair_ack"}) });
                    self.events.extend(event);
                }
                Ok(json!({"changed":changed}))
            }
            "mock.repair_weapon" => Err(DriverError::new(
                "invalid_params",
                "Expected an empty object",
            )),
            "mock.set_sort_lock" => {
                let character = self
                    .character
                    .as_deref()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                let value = params["sortLocked"]
                    .as_bool()
                    .filter(|value| params == json!({"sortLocked":value}))
                    .ok_or_else(|| {
                        DriverError::new("invalid_params", "Expected sortLocked boolean")
                    })?;
                let event = self.panels.set_sort_lock(value, character);
                let changed = event.is_some();
                self.events.extend(event);
                Ok(json!({"changed":changed}))
            }
            "mock.set_stack_count" => {
                let character = self
                    .character
                    .as_deref()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                let event = self.panels.set_stack_count(params, character)?;
                let changed = event.is_some();
                self.events.extend(event);
                Ok(json!({"changed":changed}))
            }
            "mock.redistribute_stack" => {
                let character = self
                    .character
                    .as_deref()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                self.events
                    .extend(self.panels.redistribute_stack(params, character)?);
                Ok(json!({"changed":true}))
            }
            "mock.relocate_bag_equipment" => {
                let character = self
                    .character
                    .as_deref()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                self.events
                    .extend(self.panels.relocate_bag_equipment(params, character)?);
                Ok(json!({"changed":true}))
            }
            "mock.duplicate_weapon_template" if params == json!({}) => {
                if self.character.is_none() {
                    return Err(DriverError::new("not_ready", "Select a character first"));
                }
                self.panels.duplicate_weapon_template();
                Ok(json!({"loaded":true}))
            }
            "mock.duplicate_weapon_template" => {
                Err(DriverError::new("invalid_params", "Expected empty object"))
            }
            "mock.equip" | "mock.equip_avatar" => {
                let character = self
                    .character
                    .as_deref()
                    .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
                let run_id = match &self.navigation {
                    Some(NavigationFixture::Dungeon(run)) => Some(run.id),
                    _ => None,
                };
                self.events
                    .extend(self.panels.equip(name, params, character, run_id)?);
                Ok(json!({"changed":true}))
            }
            "mock.identity" => Err(DriverError::new("invalid_params", "Expected empty object")),
            _ => Err(DriverError::new("unsupported", name)),
        }
    }
}

impl MockDriver {
    fn navigate(&mut self, scene: &str) -> DriverResult<()> {
        if self.movement.is_some() {
            return Err(DriverError::new(
                "action_busy",
                "Wait for the current movement",
            ));
        }
        let navigation = match scene {
            "town" => NavigationFixture::Town(0),
            "dungeon_select" => NavigationFixture::DungeonSelect,
            "dungeon" => {
                self.last_dungeon_run += 1;
                self.last_room_visit += 1;
                NavigationFixture::Dungeon(DungeonRun {
                    id: self.last_dungeon_run,
                    room: 900,
                    clear_room: None,
                    enemies: enemies::RoomEnemies::new(self.last_room_visit),
                    visited_second_room: false,
                    location_revision: 1,
                    vitals: Vitals {
                        hp: Some(Vital {
                            current: 1200,
                            max: 1200,
                        }),
                        mp: Some(Vital {
                            current: 500,
                            max: 500,
                        }),
                    },
                })
            }
            _ => unreachable!("validated fixture scene"),
        };
        let previous = self.navigation.replace(navigation);
        self.dungeon_selection = None;
        if scene == "dungeon" || matches!(previous, Some(NavigationFixture::Dungeon(_))) {
            self.clear_skill_activity();
        }
        if let Some(NavigationFixture::Dungeon(run)) = previous {
            let exit_scene = if scene == "town" {
                "town_loading"
            } else {
                "dungeon_select"
            };
            self.record(
                "scene.dungeon_exited",
                run.report(exit_scene, self.character.as_deref()),
            );
            if scene == "town" {
                self.record(
                    "scene.dungeon_returned",
                    run.report("town", self.character.as_deref()),
                );
            }
        }
        self.x = 0.0;
        self.y = 0.0;
        if let Some(NavigationFixture::Dungeon(run)) = &self.navigation {
            let data = run.report("dungeon", self.character.as_deref());
            let layout = run.layout(self.character.as_deref());
            self.record("scene.dungeon_entered", data);
            self.record(DUNGEON_MAP_CHANGED, layout);
            self.record_room_ready();
            self.record_dungeon_location();
        }
        Ok(())
    }

    fn motion_event(&mut self, kind: &str) {
        let (scene, run_id, dungeon, room, town, area) = match &self.navigation {
            Some(NavigationFixture::Town(area)) => ("town", None, None, None, Some(39), Some(area)),
            Some(NavigationFixture::DungeonSelect) => {
                ("dungeon_select", None, None, None, None, None)
            }
            Some(NavigationFixture::Dungeon(run)) => (
                "dungeon",
                Some(run.id),
                Some(200),
                Some(run.room),
                None,
                None,
            ),
            None => ("town", None, None, None, None, None),
        };
        self.events.push(DriverEvent {
            kind: kind.into(),
            data: json!({"scene":scene,"character":self.character,"runId":run_id,"dungeonId":dungeon,
                "mapIndex":room,"townId":town,"townAreaId":area,"position":{"x":self.x,"y":self.y}}),
        });
    }

    fn prepare_movement(&self, direction: Direction, duration_ms: u32, gait: MovementGait) -> DriverResult<Movement> {
        if gait == MovementGait::Run && (!matches!(self.navigation, Some(NavigationFixture::Dungeon(_)))
            || direction.axes().0 == 0) {
            return Err(DriverError::new("invalid_params", "Running requires a horizontal direction in a dungeon"));
        }
        Movement::new(direction, duration_ms, gait)
    }

    fn finish_movement(&mut self, movement: Movement) -> ActionOutcome {
        let from = Position {
            x: self.x,
            y: self.y,
        };
        let to = movement.position_at(&from, Duration::from_millis(movement.duration_ms.into()));
        self.x = to.x;
        self.y = to.y;
        let mut outcome = self.record(
            "actor.moved",
            json!({"x":self.x,"y":self.y,"from":from,"to":to,
            "direction":movement.direction,"durationMs":movement.duration_ms}),
        );
        outcome.detail["gait"] = json!(movement.gait);
        outcome.detail["actualGait"] = json!(movement.gait);
        if let Some(held) = movement.stopped_at {
            outcome.detail["released"] = json!(true);
            outcome.detail["stopRequested"] = json!(true);
            outcome.detail["heldMs"] = json!(held.as_millis());
        }
        let mut learned_layout = None;
        if let Some(navigation) = &mut self.navigation {
            outcome.detail["released"] = json!(true);
            let crossed_door = match navigation {
                NavigationFixture::Dungeon(run) if run.room == 901 => from.y < 50.0 && to.y >= 50.0,
                _ => from.y > -50.0 && to.y <= -50.0,
            };
            if crossed_door {
                let (kind, data) = match navigation {
                    NavigationFixture::Town(area) => {
                        let before = *area;
                        *area = if before == 0 { 1 } else { 0 };
                        (
                            "scene.town_area_changed",
                            json!({"scene":"town","character":self.character,
                            "before":{"townId":39,"areaId":before},"after":{"townId":39,"areaId":area}}),
                        )
                    }
                    NavigationFixture::Dungeon(run) => {
                        let before = run.room;
                        run.room = if before == 900 { 901 } else { 900 };
                        if !run.visited_second_room {
                            run.visited_second_room = true;
                            learned_layout = Some(run.layout(self.character.as_deref()));
                        }
                        self.last_room_visit += 1;
                        run.enemies = enemies::RoomEnemies::new(self.last_room_visit);
                        self.cast_action_ids.fill(None);
                        (
                            "scene.room_changed",
                            json!({"scene":"dungeon","character":self.character,"runId":run.id,"dungeonId":200,
                            "before":{"mapIndex":before},"after":{"mapIndex":run.room}}),
                        )
                    }
                    NavigationFixture::DungeonSelect => {
                        unreachable!("movement requires a loaded world")
                    }
                };
                self.y = 0.0;
                self.record(kind, data);
                if let Some(layout) = learned_layout {
                    self.record(DUNGEON_MAP_CHANGED, layout);
                }
                self.record_room_ready();
            }
        }
        if (from.x, from.y) != (to.x, to.y) {
            if let Some(NavigationFixture::Dungeon(run)) = &mut self.navigation {
                run.location_revision += 1;
            }
            self.record_dungeon_location();
        }
        self.motion_event("actor.movement_stopped");
        outcome
    }

    fn record_room_ready(&mut self) {
        let Some(NavigationFixture::Dungeon(run)) = &self.navigation else {
            return;
        };
        let mut ready = run.report("dungeon", self.character.as_deref());
        ready["visitId"] = json!(run.enemies.visit);
        ready["cell"] = DungeonRun::cell(run.room);
        ready["evidence"] = json!("mock_room_loaded");
        let snapshot = run.enemies.snapshot(run.id, run.room, self.character.as_deref());
        self.record("scene.room_ready", ready);
        self.record(enemies::CHANGED, snapshot);
    }

    fn record_dungeon_location(&mut self) {
        if let Some(NavigationFixture::Dungeon(run)) = &self.navigation {
            let data = run.location(self.character.as_deref(), self.x, self.y);
            self.record(DUNGEON_LOCATION_CHANGED, data);
        }
    }

    fn stop_movement(&mut self) -> bool {
        let Some(movement) = self.movement.as_mut() else {
            return false;
        };
        let held = movement.started.elapsed();
        if held >= Duration::from_millis(movement.duration_ms.into()) {
            return false;
        }
        movement.stopped_at.get_or_insert(held);
        true
    }

    fn skill_event_data(&self, skill_id: u32, slot: Option<u8>) -> Value {
        let mut data = json!({"character":self.character,"skillId":skill_id,"page":0});
        if let Some(slot) = slot {
            data["slot"] = json!(slot.to_string());
        }
        if let Some(NavigationFixture::Dungeon(run)) = &self.navigation {
            data["scene"] = json!("dungeon");
            data["runId"] = json!(run.id);
            data["dungeonId"] = json!(200);
            data["mapIndex"] = json!(run.room);
        }
        data
    }

    fn advance_cooldowns(&mut self) {
        for slot in 0..self.cooldowns.len() {
            if self.cooldowns[slot].is_some_and(|start| start.elapsed() >= COOLDOWN) {
                self.cooldowns[slot] = None;
                let Some(skill_id) = self.skill_ids[slot] else {
                    continue;
                };
                let mut data = self.skill_event_data(skill_id, Some(slot as u8));
                data["cooldownMs"] = json!(0);
                if let Some(action_id) = self.cast_action_ids[slot].take() {
                    data["actionId"] = json!(action_id);
                }
                self.record("skill.cooldown_ended", data);
            }
        }
        if let Some((skill_id, _)) = self
            .manual_cast
            .filter(|(_, start)| start.elapsed() >= COOLDOWN)
        {
            self.manual_cast = None;
            let mut data = self.skill_event_data(skill_id, None);
            data["cooldownMs"] = json!(0);
            self.record("skill.cooldown_ended", data);
        }
    }
}

impl Movement {
    fn new(direction: Direction, duration_ms: u32, gait: MovementGait) -> DriverResult<Self> {
        if !(1..=5000).contains(&duration_ms) {
            return Err(DriverError::new(
                "invalid_params",
                "Duration must be 1..5000 ms",
            ));
        }
        Ok(Self {
            direction,
            gait,
            duration_ms,
            started: Instant::now(),
            stopped_at: None,
        })
    }

    fn position_at(&self, start: &Position, elapsed: Duration) -> Position {
        let elapsed_ms = elapsed
            .min(self.stopped_at.unwrap_or(elapsed))
            .as_secs_f64()
            * 1_000.0;
        let distance = elapsed_ms.min(f64::from(self.duration_ms)) / 10.0;
        let (x, y) = self.direction.axes();
        let horizontal_speed = if self.gait == MovementGait::Run { 2.0 } else { 1.0 };
        Position {
            x: start.x + distance * f64::from(x) * horizontal_speed,
            y: start.y + distance * f64::from(y),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movement_keeps_legacy_walk_and_uses_both_axes_until_stopped() {
        let old = json!({"kind":"move","direction":"right","durationMs":120});
        let walk: Action = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(walk).unwrap(), old);

        let run: Action = serde_json::from_value(json!({
            "kind":"move","direction":"down_left","durationMs":120,"gait":"run"
        })).unwrap();
        let Action::Move { direction, duration_ms, gait } = run else {
            panic!("expected motion action");
        };
        let mut movement = Movement::new(direction, duration_ms, gait).unwrap();
        let start = Position { x: 80.0, y: 80.0 };
        movement.stopped_at = Some(Duration::from_millis(60));
        let end = movement.position_at(&start, Duration::from_millis(120));
        assert_eq!((end.x, end.y), (68.0, 86.0));
    }

    fn select(driver: &mut MockDriver, name: &str) {
        driver
            .act(Action::SelectCharacter { name: name.into() })
            .unwrap();
    }

    #[test]
    fn return_to_town_requires_the_cleared_run_and_preserves_its_events() {
        let mut driver = MockDriver::default();
        select(&mut driver, "Fixture");
        let request = Action::ReturnToTown { expected_run_id: 1 };
        assert_eq!(driver.act(request.clone()).unwrap_err().code, "wrong_scene");
        driver
            .extension("mock.navigation", json!({"scene":"dungeon"}))
            .unwrap();
        assert_eq!(
            driver.act(request.clone()).unwrap_err().code,
            "dungeon_not_cleared"
        );
        driver.extension("mock.clear_dungeon", json!({})).unwrap();
        let enemies = driver.extension(enemies::READ, json!({
            "expectedRunId":1,"expectedMapIndex":900,"expectedVisitId":1
        })).unwrap();
        assert_eq!(enemies["aliveCount"], 0);
        assert_eq!(enemies["enemies"][0]["status"], "dead");
        assert_eq!(enemies["enemies"][0]["settlement"], "unknown");
        assert_eq!(
            driver
                .act(Action::ReturnToTown { expected_run_id: 2 })
                .unwrap_err()
                .code,
            "run_mismatch"
        );
        driver.extension("mock.open_modal", json!({})).unwrap();
        assert_eq!(driver.act(request.clone()).unwrap_err().code, "modal_open");
        driver.modal = None;
        driver.poll();
        let outcome = driver.act(request).unwrap();
        assert_eq!(outcome.status, ActionPhase::Dispatched);
        assert_eq!(outcome.detail["runId"], 1);
        let events = driver.poll();
        assert_eq!(events.len(), 2);
        for (event, (kind, scene)) in events.iter().zip([
            ("scene.dungeon_exited", "town_loading"),
            ("scene.dungeon_returned", "town"),
        ]) {
            assert_eq!(event.kind, kind);
            assert_eq!(
                event.data,
                json!({"runId":1,"character":"Fixture","scene":scene,
                "dungeonId":200,"mapIndex":900,"clearMapIndex":900})
            );
        }
        assert_eq!(driver.state().unwrap().scene, "town");
    }

    #[test]
    fn item_shortcut_rejects_a_changed_target_and_can_consume_the_last_item() {
        let mut driver = MockDriver::default();
        select(&mut driver, "Fixture");
        driver.poll();
        let use_slot = |slot: &str, expected_item_id| Action::UseItemShortcut {
            slot: slot.into(),
            expected_item_id,
        };
        assert_eq!(
            driver.act(use_slot("4", 9)).unwrap_err().code,
            "item_mismatch"
        );
        assert_eq!(
            driver.act(use_slot("9", 100003)).unwrap_err().code,
            "invalid_input"
        );
        assert!(driver.poll().is_empty());
        for _ in 0..2 {
            assert_eq!(
                driver.act(use_slot("4", 100003)).unwrap().status,
                ActionPhase::Dispatched
            );
        }
        let events = driver.poll();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "inventory.use_confirmed")
                .count(),
            2
        );
        assert_eq!(events.last().unwrap().data["after"]["occupancy"], "empty");
        assert_eq!(
            driver.act(use_slot("4", 100003)).unwrap_err().code,
            "slot_empty"
        );
    }

    #[test]
    fn panel_reads_do_not_open_inventory_and_swap_events_track_both_slots() {
        let mut driver = MockDriver::default();
        assert_eq!(
            driver.panel_read(PanelKind::Equipment).unwrap().status,
            PanelStatus::NotLoaded
        );
        select(&mut driver, "Fixture");
        assert_eq!(
            driver.panel_read(PanelKind::Equipment).unwrap().slots[0].locked,
            Some(true)
        );
        assert!(driver.tree(None).unwrap().is_empty());
        assert!(driver
            .poll()
            .iter()
            .all(|event| event.kind != "equipment.equipped"));
        driver
            .extension(
                "mock.equip",
                json!({"inventorySlot":"1","equipmentSlot":"weapon"}),
            )
            .unwrap();
        let events = driver.poll();
        assert_eq!(
            events
                .iter()
                .map(|event| event.kind.as_str())
                .collect::<Vec<_>>(),
            [
                "equipment.changed",
                "equipment.unequipped",
                "equipment.equipped",
                "inventory.slot_changed",
                "inventory.move_confirmed",
            ]
        );
        assert_eq!(events[0].data["before"]["itemId"], 100001);
        assert_eq!(events[0].data["after"]["itemId"], 100004);
        assert_eq!(events[0].data["changeId"], events[3].data["changeId"]);
        assert_eq!(
            events[4].data,
            json!({"character":"Fixture","scene":"town","runId":null,
                "first":{"panel":"inventory","container":"main","slot":"1"},
                "second":{"panel":"equipment","container":"equipment","slot":"weapon"},
                "reportedCount":1,"evidence":"mock_item_move_ack"})
        );
        assert_eq!(
            driver.panel_read(PanelKind::Equipment).unwrap().slots[0].locked,
            Some(false)
        );
        select(&mut driver, "Other");
        let equipment = driver.panel_read(PanelKind::Equipment).unwrap();
        assert_eq!(equipment.character.as_deref(), Some("Other"));
        assert_eq!(equipment.slots[0].item_id, Some(100001));
    }

    #[test]
    fn cooldown_emits_one_end_and_never_crosses_characters() {
        let mut driver = MockDriver::default();
        select(&mut driver, "Fixture");
        driver.act(Action::Cast { slot: 0 }).unwrap();
        assert_eq!(
            driver.act(Action::Cast { slot: 0 }).unwrap().status,
            ActionPhase::Rejected
        );
        assert_eq!(
            driver
                .poll()
                .iter()
                .filter(|event| event.kind == "skill.cast")
                .count(),
            1
        );
        driver.cooldowns[0] = Some(Instant::now() - COOLDOWN);
        assert_eq!(
            driver.panel_read(PanelKind::Skillbar).unwrap().slots[0].ready,
            Some(true)
        );
        let events = driver.poll();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "skill.cooldown_ended");
        assert_eq!(events[0].data["skillId"], 258);
        assert!(driver.poll().is_empty());
        driver.act(Action::Cast { slot: 0 }).unwrap();
        driver.poll();
        select(&mut driver, "Other");
        assert!(driver
            .poll()
            .iter()
            .all(|event| event.kind != "skill.cooldown_ended"));
    }

    #[test]
    fn combat_observations_keep_their_dungeon_run() {
        let mut driver = MockDriver::default();
        select(&mut driver, "Fixture");
        driver
            .extension("mock.navigation", json!({"scene":"dungeon"}))
            .unwrap();
        let run_id = driver.state().unwrap().details["dungeon_run_id"].clone();
        driver.act(Action::Cast { slot: 0 }).unwrap();
        driver
            .extension("mock.set_vital", json!({"resource":"hp","current":10}))
            .unwrap();
        let events = driver.poll();
        let observed: Vec<_> = events
            .iter()
            .filter(|event| {
                matches!(
                    event.kind.as_str(),
                    "scene.dungeon_entered"
                        | "skill.cast"
                        | "skill.cooldown_started"
                        | "actor.vital_changed"
                )
            })
            .collect();
        assert_eq!(observed.len(), 4);
        assert!(observed.iter().all(|event| event.data["runId"] == run_id));

        driver
            .extension("mock.navigation", json!({"scene":"dungeon"}))
            .unwrap();
        let second_run = driver.state().unwrap().details["dungeon_run_id"].clone();
        assert_ne!(run_id, second_run);
        assert!(driver.cooldowns.iter().all(Option::is_none));
        driver
            .extension("mock.set_vital", json!({"resource":"hp","current":10}))
            .unwrap();
        let events = driver.poll();
        assert_eq!(events[0].kind, "scene.dungeon_exited");
        assert_eq!(events[0].data["runId"], run_id);
        assert!(events[1..].iter().all(|event| event.data["runId"] == second_run));
        let vital = events.iter().find(|event| event.kind == "actor.vital_changed").unwrap();
        assert_eq!(vital.data["before"]["current"], 1200);
        assert_eq!(vital.data["after"]["current"], 10);
    }

    #[test]
    fn fresh_instance_rejects_previous_inventory_references() {
        fn open_inventory() -> (MockDriver, String, String) {
            let mut driver = MockDriver::default();
            driver
                .act(Action::SelectCharacter {
                    name: "Fixture".into(),
                })
                .unwrap();
            driver
                .act(Action::SetPanelOpen {
                    panel: Panel::Inventory,
                    open: true,
                })
                .unwrap();
            let root = driver.tree(None).unwrap().remove(0).id;
            let tab = driver.tree(Some(&root)).unwrap().remove(0).id;
            (driver, root, tab)
        }

        let (_, old_root, old_tab) = open_inventory();
        let (mut fresh, root, tab) = open_inventory();
        assert_ne!(old_root, root);
        assert_ne!(old_tab, tab);
        assert_eq!(fresh.tree(Some(&old_root)).unwrap_err().code, "stale_node");
        assert_eq!(
            fresh.act(Action::Click { node: old_tab }).unwrap_err().code,
            "stale_node"
        );
        assert_eq!(
            fresh.act(Action::Click { node: tab }).unwrap().status,
            ActionPhase::Observed
        );
    }

    #[test]
    fn guarded_xui_inventory_click_rejects_replaced_binding() {
        let mut driver = MockDriver::default();
        select(&mut driver, "Fixture");
        driver.set_inventory_open(true);
        let args = json!({"layout":driver.inventory_layout()});
        let capture = driver.extension(driver_dnf::XUI_SNAPSHOT_V1, args.clone()).unwrap();
        let pet = &capture["nodes"][4];
        assert_eq!(pet["node"]["text"], "宠物");
        assert_eq!(pet["node"]["selected"], false);
        assert_eq!(pet["guarded"], true);

        driver.set_inventory_open(false);
        driver.set_inventory_open(true);
        driver.poll();
        let guarded = |tab: &Value| Action::Click {
            node: format!("{}{}", driver_dnf::XUI_GUARDED_CLICK_PREFIX,
                          tab["node"]["id"].as_str().unwrap()),
        };
        assert_eq!(driver.act(guarded(pet)).unwrap_err().code, "stale_node");
        assert_eq!(driver.selected, 0);
        assert!(driver.poll().iter().all(|event| event.kind != "ui.panel_tab_changed"));

        let after = driver.extension(driver_dnf::XUI_SNAPSHOT_V1, args.clone()).unwrap();
        let replacement = &after["nodes"][4];
        assert_ne!(pet["generation"], replacement["generation"]);
        assert_eq!(driver.act(guarded(replacement)).unwrap().status, ActionPhase::Observed);
        let independent = driver.ui_read(replacement["node"]["id"].as_str().unwrap()).unwrap();
        assert_eq!(independent.node.selected, Some(true));
    }
}
