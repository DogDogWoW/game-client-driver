//! A single instance owns simulation state, immutable identities and all event sources.
use dnf_native::*;
use driver_api::DriverV1;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

mod enemies;
mod fixtures;
mod input;
mod modules;
mod panels;
mod ui;
mod world;

use input::{HeldKey, Movement};
use ui::{logical_panel, TABS};
use world::{DungeonRun, NavigationFixture};

#[cfg(test)]
mod tests;

const DUNGEON_ID: u32 = 200;
const DIFFICULTY_INDEX: u32 = 0;
const COOLDOWN: Duration = Duration::from_secs(1);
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

// A cooldown can end after the player has changed rooms. Keep its original
// evidence intact, including the action id supplied by the runtime.
struct Cooldown {
    started: Instant,
    data: Value,
}

struct Settings {
    root: String,
    checked: bool,
    slider: i32,
    spin: i32,
    radio_choice: usize,
}
pub struct MockDriver {
    alternate: bool,
    closing: bool,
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
    cooldowns: [Option<Cooldown>; 12],
    manual_cast: Option<Cooldown>,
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
            closing: false,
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
            cooldowns: Default::default(),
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

const LOGICAL_PANELS: [(&str, PanelKind); 4] = [
    ("mock.skillbar:", PanelKind::Skillbar),
    ("mock.equipment:", PanelKind::Equipment),
    ("mock.avatar:", PanelKind::Avatar),
    ("mock.inventory_model:", PanelKind::Inventory),
];

fn panel_kind(name: &str) -> DriverResult<PanelKind> {
    LOGICAL_PANELS
        .iter()
        .find_map(|(_, kind)| (kind.as_str() == name).then_some(*kind))
        .ok_or_else(|| DriverError::new("INVALID_PARAMS", "Unknown panel"))
}

impl MockDriver {
    pub fn alternate() -> Self {
        Self {
            alternate: true,
            ..Self::default()
        }
    }

    fn scene(&self) -> &'static str {
        match &self.navigation {
            Some(NavigationFixture::Town(_)) => "town",
            Some(NavigationFixture::DungeonSelect) => "dungeon_select",
            Some(NavigationFixture::Dungeon(_)) => "dungeon",
            None if self.character.is_some() => "town",
            None => "character_select",
        }
    }

    fn has_world(&self) -> bool {
        self.character.is_some()
            && !matches!(self.navigation, Some(NavigationFixture::DungeonSelect))
    }

    fn world_character(&self) -> DriverResult<&str> {
        let character = self
            .character
            .as_deref()
            .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
        if matches!(self.navigation, Some(NavigationFixture::DungeonSelect)) {
            return Err(DriverError::new(
                "wrong_scene",
                "A loaded world is required",
            ));
        }
        Ok(character)
    }

    fn require_town(&self) -> DriverResult<&str> {
        if self.scene() != "town" {
            return Err(DriverError::new("wrong_scene", "Expected a town character"));
        }
        self.world_character()
    }

    fn require_unblocked(&self) -> DriverResult<()> {
        if self.modal.is_some() {
            return Err(DriverError::new(
                "modal_open",
                "Close the current dialog first",
            ));
        }
        Ok(())
    }

    fn run_id(&self) -> Option<u64> {
        match &self.navigation {
            Some(NavigationFixture::Dungeon(run)) => Some(run.id),
            _ => None,
        }
    }

    fn position(&self, at: Instant) -> Option<Position> {
        if !self.has_world() {
            return None;
        }
        let start = Position {
            x: self.x,
            y: self.y,
        };
        Some(match &self.movement {
            Some(movement) => {
                movement.position_at(&start, at.saturating_duration_since(movement.started))
            }
            None => start,
        })
    }

    fn snapshot(&self, at: Instant) -> Snapshot {
        let casting = self
            .cast
            .filter(|(_, t)| at.saturating_duration_since(*t) < COOLDOWN);
        let position = self.position(at);
        let scene = self.scene();
        let mut details = match &self.navigation {
            Some(NavigationFixture::Town(area)) => {
                json!({"source":"mock","town_id":39,"town_area_id":area})
            }
            Some(NavigationFixture::Dungeon(run)) => {
                json!({"source":"mock","dungeon_id":DUNGEON_ID,"map_index":run.room,
                    "dungeon_run_id":run.id,"dungeon_clear_map_index":run.clear_room,"vitals":run.vitals,
                    "dungeon_room_ready":true,"dungeon_room_cell":DungeonRun::cell(run.room),
                    "dungeon_room_visit_id":run.enemies.visit})
            }
            None if self.character.is_none() => {
                json!({"source":"mock","character_roster_ready":true})
            }
            _ => json!({"source":"mock"}),
        };
        details["control_epoch"] = json!(self.panel_generation);
        details["inventory_generation"] = json!(self.generation);
        details["actor_motion"] = json!({"source":"mock",
            "moving":self.character.as_ref().map(|_| self.movement.is_some())});
        let (sp, tp) = self.skill_points;
        details["skill_points"] = if self.character.is_some() && matches!(scene, "town" | "dungeon")
        {
            json!({"page":0,"sp":sp,"tp":tp})
        } else {
            Value::Null
        };
        Snapshot {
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

    fn retire_controls(&mut self) {
        self.panel_generation += 1;
        self.generation += u64::from(self.inventory);
        self.inventory = false;
        self.selected = 0;
        self.modal = None;
        self.edit = None;
        self.combo = None;
        self.list = None;
        self.settings = None;
    }

    fn reset_character_state(&mut self) {
        self.retire_controls();
        self.clear_skill_activity();
        self.skill_ids = DEFAULT_SKILLS;
        self.skill_keys = panels::SKILL_KEYS;
        self.skill_points = (120, 8);
        self.panels = panels::FixturePanels::default();
        self.navigation = None;
        self.dungeon_selection = None;
        self.x = 0.0;
        self.y = 0.0;
    }

    fn clear_skill_activity(&mut self) {
        self.cast = None;
        self.cooldowns = Default::default();
        self.manual_cast = None;
    }

    fn sample_slots(
        &self,
        panel: PanelKind,
        slots: &[String],
        now: Instant,
    ) -> driver_api::PanelSnapshot {
        let mut snapshot = self.panel_snapshot(panel, now);
        snapshot.slots.retain(|slot| slots.contains(&slot.slot));
        snapshot.into()
    }

    fn panel_snapshot(&self, panel: PanelKind, sampled_at: Instant) -> PanelSnapshot {
        let character = self.character.clone();
        let loaded = self.has_world();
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

// details already contains the sampled JSON tree, including any dungeon observations.
fn state_value(mut snapshot: Snapshot) -> Value {
    let details = snapshot.details.take();
    let mut state = json!(snapshot);
    state["details"] = details;
    state
}

impl DriverV1 for MockDriver {
    fn validate_action(&self, _: &Value, _: ApiVersion) -> DriverResult<()> {
        Err(DriverError::new(
            "unsupported",
            "Use a registered mock contract",
        ))
    }

    fn act(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        Err(DriverError::new(
            "unsupported",
            "Use a registered mock contract",
        ))
    }

    fn action_completed(&mut self, action_id: &str, outcome: &ActionOutcome) {
        if outcome.status != ActionPhase::Observed || outcome.detail["skillId"].is_null() {
            return;
        }
        let Some(cooldown) = outcome.detail["slot"]
            .as_u64()
            .and_then(|slot| usize::try_from(slot).ok())
            .and_then(|slot| self.cooldowns.get_mut(slot))
            .and_then(Option::as_mut)
        else {
            return;
        };
        if cooldown.data["skillId"] != outcome.detail["skillId"]
            || cooldown.data["runId"] != outcome.detail["runId"]
            || cooldown.data.get("actionId").is_some()
        {
            return;
        }
        for event in self
            .events
            .iter_mut()
            .rev()
            .filter(|event| {
                matches!(event.kind.as_str(), "skill.cast" | "skill.cooldown_started")
                    && event.data == cooldown.data
            })
            .take(2)
        {
            event.data["actionId"] = json!(action_id);
        }
        cooldown.data["actionId"] = json!(action_id);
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
        use modules::{DUNGEON, ROSTER, SELECT, TOWN, WORLD};
        match kind {
            "scene.character_select_ready" => ROSTER,
            "scene.changed" => &["town", "character_select"],
            "scene.dungeon_selected" => SELECT,
            "scene.dungeon_exited" => &["town_loading", "dungeon_select"],
            "scene.town_area_changed"
            | "scene.character_entered"
            | "scene.dungeon_returned"
            | "equipment.repair_confirmed"
            | "ui.changed"
            | "ui.selected"
            | "ui.panel_opened"
            | "ui.panel_closed"
            | "ui.panel_tab_changed" => TOWN,
            "ui.modal_opened" | "ui.modal_closed" => WORLD,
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
            | "actor.vital_changed" => DUNGEON,
            _ => match self.event_category(kind) {
                Some("actor" | "inventory" | "equipment" | "avatar" | "skill") => WORLD,
                _ => &[],
            },
        }
    }

    fn event_category<'a>(&self, kind: &'a str) -> Option<&'a str> {
        let (category, _) = kind.split_once('.')?;
        matches!(
            category,
            "equipment"
                | "inventory"
                | "avatar"
                | "skill"
                | "scene"
                | "action"
                | "ui"
                | "state"
                | "actor"
                | "events"
        )
        .then_some(category)
    }

    fn info(&self) -> DriverInfo {
        DriverInfo {
            driver: if self.alternate { "mock-alt" } else { "mock" }.into(),
            build: if self.alternate {
                "fixture-alt-v1"
            } else {
                "fixture-v1"
            }
            .into(),
            api: DRIVER_API_VERSION,
            capabilities: [
                "state",
                "state.position",
                "state.vitals",
                "state.skill_points",
                "state.dungeon_clear",
                "ui.tree",
                "ui.tree.entries",
                "ui.find",
                "ui.read",
                "act.dnf.ui.click.guard_inventory_generation",
                "act.dnf.input.move.diagonal",
                "act.dnf.input.move.run_observed",
                "panel.read",
                "panels.read.equipmentInventory",
                "panels.read.sameFrame",
            ]
            .map(String::from)
            .into(),
            extensions: vec![],
        }
    }

    fn capability_supported(&self, name: &str, api: ApiVersion) -> bool {
        api.minor >= 2
            || !matches!(
                name,
                "panel.read.inventoryShortcuts" | "panels.read.equipmentInventory"
            )
    }

    fn close_action(&self) -> Option<(&'static str, &'static str)> {
        Some(("dnf.ui.close_client", "1.0"))
    }

    fn action_ready(&self) -> DriverResult<()> {
        if self.closing {
            return Err(DriverError::new(
                "closing",
                "A close request was already dispatched",
            ));
        }
        Ok(())
    }

    fn action_holds_input(&self, action: &Value) -> bool {
        matches!(
            action["kind"].as_str(),
            Some(
                "dnf.combat.cast_slot"
                    | "dnf.combat.cast_skill"
                    | "dnf.inventory.use_shortcut"
                    | "dnf.settlement.retry"
                    | "dnf.settlement.reselect"
                    | "dnf.settlement.return_for_run"
            )
        )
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
            d["inventory_generation"],
            d["town_id"],
            d["town_area_id"],
            d["dungeon_id"],
            d["dungeon_run_id"],
            d["map_index"],
            d["dungeon_room_visit_id"],
            d["dungeon_cinematic_id"]
        ])
    }

    fn action_log_target(&self, action: &Value) -> Option<(&'static str, Value)> {
        modules::log_target(action)
    }

    fn state(&mut self) -> DriverResult<Value> {
        Ok(state_value(self.snapshot(Instant::now())))
    }

    fn supports_state_sample_times(&self) -> bool {
        true
    }
    fn state_with_sample_times(
        &mut self,
        _fresh_after: Option<Instant>,
    ) -> DriverResult<(Value, driver_api::StateSampleTimes)> {
        let at = Instant::now();
        let snapshot = self.snapshot(at);
        let times = StateSampleTimes {
            position: snapshot.position.as_ref().map(|_| at),
            moving: snapshot.details["actor_motion"]["moving"]
                .as_bool()
                .map(|_| at),
            ..Default::default()
        };
        Ok((state_value(snapshot), times.into_origins()))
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
            if self.has_world() {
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

    fn tree_page(&mut self, parent: &str, offset: u32, limit: u32) -> DriverResult<Vec<UiNode>> {
        if let Some(panel) = logical_panel(parent) {
            return self.with_panel_view(panel, |view| view.child_nodes(parent, offset, limit));
        }
        Ok(self
            .tree_with_control_roles(Some(parent))?
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect())
    }

    fn ui_read_children_page(
        &mut self,
        parent: &str,
        offset: u32,
        limit: u32,
    ) -> Option<DriverResult<Vec<driver_api::UiContent>>> {
        logical_panel(parent).map(|panel| {
            self.with_panel_view(panel, |view| {
                view.children(parent, offset, limit)
                    .map(|rows| rows.into_iter().map(Into::into).collect())
            })
        })
    }

    fn ui_read(&mut self, node: &str) -> DriverResult<driver_api::UiContent> {
        self.content(node).map(Into::into)
    }

    fn ui_read_entries(
        &mut self,
        node: &str,
        offset: u32,
        limit: u32,
    ) -> DriverResult<driver_api::UiContent> {
        self.content_entries(node, offset, limit).map(Into::into)
    }

    fn panels(&self) -> Vec<driver_api::PanelCapability> {
        panels::capabilities().into_iter().map(Into::into).collect()
    }

    fn panel_known(&self, panel: &str) -> bool {
        panel_kind(panel).is_ok()
    }

    fn panel_field_known(&self, panel: &str, field: &str) -> bool {
        self.panel_known(panel) && PanelSlot::FIELDS.contains(&field)
    }

    fn panel_read(&mut self, name: &str) -> DriverResult<driver_api::PanelSnapshot> {
        let panel = panel_kind(name)?;
        let now = Instant::now();
        self.advance_cooldowns(now);
        Ok(self.panel_snapshot(panel, now).into())
    }

    fn panel_read_slots(
        &mut self,
        name: &str,
        slots: &[String],
    ) -> DriverResult<driver_api::PanelSnapshot> {
        let panel = panel_kind(name)?;
        let now = Instant::now();
        self.advance_cooldowns(now);
        Ok(self.sample_slots(panel, slots, now))
    }

    fn panel_sample(
        &mut self,
        queries: &[(String, Vec<String>)],
    ) -> DriverResult<Vec<driver_api::PanelSnapshot>> {
        let now = Instant::now();
        self.advance_cooldowns(now);
        queries
            .iter()
            .map(|(panel, slots)| Ok(self.sample_slots(panel_kind(panel)?, slots, now)))
            .collect()
    }

    fn poll(&mut self) -> Vec<DriverEvent> {
        self.advance_cooldowns(Instant::now());
        std::mem::take(&mut self.events)
    }
}
