use driver_api::{UiNode, UiRange};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
mod inventory;
pub use inventory::{inventory_equipment_relocations, inventory_stack_redistributions};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vital {
    pub current: u64,
    pub max: u64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vitals {
    pub hp: Option<Vital>,
    pub mp: Option<Vital>,
}

impl Vitals {
    pub fn health_transition(before: Vital, after: Vital) -> Option<&'static str> {
        match (before.current == 0, after.current == 0) {
            (false, true) => Some("actor.hp_depleted"),
            (true, false) => Some("actor.hp_restored"),
            _ => None,
        }
    }

    /// Compare only quantities readable in both samples.
    pub fn changes(self, after: Self) -> impl Iterator<Item = (&'static str, Vital, Vital)> {
        [("hp", self.hp, after.hp), ("mp", self.mp, after.mp)]
            .into_iter()
            .filter_map(|(name, before, after)| {
                let (before, after) = before.zip(after)?;
                (before != after).then_some((name, before, after))
            })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub scene: String,
    pub character: Option<String>,
    pub position: Option<Position>,
    pub current_action: Option<String>,
    pub windows: Vec<String>,
    pub modal: Option<String>,
    pub details: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UiContent {
    pub node: UiNode,
    pub value: Option<Value>,
    pub checked: Option<bool>,
    pub range: Option<UiRange>,
    pub panel: Option<PanelKind>,
    pub slot: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PanelKind {
    Equipment,
    Inventory,
    Avatar,
    Skillbar,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PanelCapability {
    pub panel: PanelKind,
    pub fields: Vec<String>,
    pub scenes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PanelSnapshot {
    pub panel: PanelKind,
    pub character: Option<String>,
    pub status: PanelStatus,
    pub source: Option<String>,
    pub slots: Vec<PanelSlot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub containers: BTreeMap<String, PanelStatus>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PanelStatus {
    Loaded,
    NotLoaded,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Occupancy {
    Occupied,
    Empty,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PanelSlot {
    pub slot: String,
    pub occupancy: Occupancy,
    pub item_id: Option<u32>,
    pub instance_id: Option<String>,
    pub part: Option<String>,
    pub container: Option<String>,
    pub category: Option<String>,
    pub count: Option<u32>,
    pub equipped: Option<bool>,
    pub locked: Option<bool>,
    pub sort_locked: Option<bool>,
    pub bound: Option<bool>,
    pub sealed: Option<bool>,
    pub durability: Option<u32>,
    pub max_durability: Option<u32>,
    pub reinforcement: Option<u8>,
    pub refinement: Option<u8>,
    pub amplify_type: Option<u8>,
    pub amplify_value: Option<u32>,
    pub skill_id: Option<u32>,
    pub learned_level: Option<u8>,
    pub page: Option<u32>,
    pub binding: Option<String>,
    pub has_binding: Option<bool>,
    pub ready: Option<bool>,
    pub cooldown_ms: Option<u64>,
    pub cooldown_ready: Option<bool>,
}

impl PanelSlot {
    pub const FIELDS: &'static [&'static str] = &[
        "slot",
        "occupancy",
        "itemId",
        "instanceId",
        "part",
        "container",
        "category",
        "count",
        "equipped",
        "locked",
        "sortLocked",
        "bound",
        "sealed",
        "durability",
        "maxDurability",
        "reinforcement",
        "refinement",
        "amplifyType",
        "amplifyValue",
        "skillId",
        "learnedLevel",
        "page",
        "binding",
        "hasBinding",
        "ready",
        "cooldownMs",
        "cooldownReady",
    ];

    /// Fields changed between two readings of the same item slot. A missing
    /// value on an occupied slot represents an unavailable reading.
    pub fn changed_item_fields(&self, after: &Self) -> Vec<&'static str> {
        if self.slot != after.slot {
            return Vec::new();
        }

        let mut fields = Vec::new();
        if self.occupancy != Occupancy::Unknown
            && after.occupancy != Occupancy::Unknown
            && self.occupancy != after.occupancy
        {
            fields.push("occupancy");
        }
        let became_empty = after.occupancy == Occupancy::Empty;
        let was_empty = self.occupancy == Occupancy::Empty;
        if known_difference(self.count, after.count)
            || (self.count.is_some() && became_empty)
            || (was_empty && after.count.is_some())
        {
            fields.push("count");
        }
        if known_difference(self.item_id, after.item_id)
            || (self.item_id.is_some() && became_empty)
            || (was_empty && after.item_id.is_some())
        {
            fields.push("itemId");
        }
        if known_difference(self.instance_id.as_deref(), after.instance_id.as_deref())
            || (self.instance_id.is_some() && became_empty)
            || (was_empty && after.instance_id.is_some())
        {
            fields.push("instanceId");
        }
        for (name, before, after) in [
            ("equipped", self.equipped, after.equipped),
            ("locked", self.locked, after.locked),
            ("sortLocked", self.sort_locked, after.sort_locked),
            ("bound", self.bound, after.bound),
            ("sealed", self.sealed, after.sealed),
        ] {
            if known_difference(before, after) {
                fields.push(name);
            }
        }
        for (name, before, after) in [
            ("durability", self.durability, after.durability),
            ("maxDurability", self.max_durability, after.max_durability),
            ("amplifyValue", self.amplify_value, after.amplify_value),
        ] {
            if known_difference(before, after) {
                fields.push(name);
            }
        }
        for (name, before, after) in [
            ("reinforcement", self.reinforcement, after.reinforcement),
            ("refinement", self.refinement, after.refinement),
            ("amplifyType", self.amplify_type, after.amplify_type),
        ] {
            if known_difference(before, after) {
                fields.push(name);
            }
        }
        if known_difference(self.has_binding, after.has_binding) {
            fields.push("hasBinding");
            if self.binding != after.binding {
                fields.push("binding");
            }
        } else if known_difference(self.binding.as_deref(), after.binding.as_deref()) {
            fields.push("binding");
        }
        fields
    }
}

fn known_difference<T: PartialEq>(before: Option<T>, after: Option<T>) -> bool {
    matches!((before, after), (Some(before), Some(after)) if before != after)
}

pub fn event_category(kind: &str) -> Option<&'static str> {
    let (category, _) = kind.split_once('.')?;
    match category {
        "equipment" => Some("equipment"),
        "inventory" => Some("inventory"),
        "avatar" => Some("avatar"),
        "skill" => Some("skill"),
        "scene" => Some("scene"),
        "action" => Some("action"),
        "ui" => Some("ui"),
        "state" => Some("state"),
        "actor" => Some("actor"),
        "events" => Some("events"),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
    UpLeft,
    UpRight,
    DownLeft,
    DownRight,
}

impl Direction {
    pub fn axes(&self) -> (i8, i8) {
        match self {
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
            Self::Up => (0, -1),
            Self::Down => (0, 1),
            Self::UpLeft => (-1, -1),
            Self::UpRight => (1, -1),
            Self::DownLeft => (-1, 1),
            Self::DownRight => (1, 1),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MovementGait {
    #[default]
    Walk,
    Run,
}

impl MovementGait {
    fn is_walk(&self) -> bool {
        *self == Self::Walk
    }
}

fn is_zero_u16(value: &u16) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Action {
    Close,
    SetPanelOpen {
        panel: Panel,
        open: bool,
    },
    Click {
        node: String,
    },
    SetText {
        node: String,
        text: String,
    },
    SelectEntry {
        node: String,
        index: u32,
    },
    SelectEntryText {
        node: String,
        text: String,
    },
    SetEntrySelected {
        node: String,
        index: u32,
        selected: bool,
    },
    SelectTreeEntry {
        node: String,
        index: u32,
        expected_text: String,
        expected_path: Vec<u32>,
    },
    SetTreeEntryExpanded {
        node: String,
        index: u32,
        expected_text: String,
        expected_path: Vec<u32>,
        expanded: bool,
    },
    SetChecked {
        node: String,
        checked: bool,
    },
    SetValue {
        node: String,
        value: i32,
    },
    Move {
        direction: Direction,
        duration_ms: u32,
        #[serde(default, skip_serializing_if = "MovementGait::is_walk")]
        gait: MovementGait,
    },
    StopMove {
        target_action_id: String,
    },
    StopAction {
        target_action_id: String,
    },
    Cast {
        slot: u8,
    },
    CastSkill {
        skill_id: u32,
    },
    UseItemShortcut {
        slot: String,
        expected_item_id: u32,
    },
    EquipInventoryItem {
        slot: String,
        expected_item_id: u32,
        expected_reinforcement: u8,
        expected_refinement: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_worn_slot: Option<String>,
    },
    UnequipWeapon {
        expected_item_id: u32,
        expected_reinforcement: u8,
        expected_refinement: u8,
    },
    WearInventoryItem {
        character_id: u32,
        container: String,
        bag_slot: u16,
        #[serde(deserialize_with = "Option::deserialize")]
        bag_item_id: Option<u32>,
        worn_slot: String,
        #[serde(deserialize_with = "Option::deserialize")]
        worn_item_id: Option<u32>,
    },
    AbandonDungeon {
        expected_run_id: u64,
    },
    ConfirmAbandonDungeon {
        expected_run_id: u64,
    },
    SelectClearCard {
        expected_run_id: u64,
        card_index: u8,
    },
    ReturnToTown {
        expected_run_id: u64,
    },
    RetryDungeon {
        expected_run_id: u64,
    },
    ReturnToDungeonSelection {
        expected_run_id: u64,
    },
    SelectDungeon {
        dungeon_id: u32,
        difficulty_index: u8,
    },
    EnterSelectedDungeon {
        dungeon_id: u32,
        difficulty_index: u8,
    },
    Key {
        key: String,
    },
    PressKey {
        engine_key_index: u16,
        duration_ms: u32,
    },
    PressBindingChord {
        binding_ids: [String; 2],
        duration_ms: u32,
        #[serde(default, skip_serializing_if = "is_zero_u16")]
        lead_frames: u16,
        #[serde(default, skip_serializing_if = "MovementGait::is_walk")]
        gait: MovementGait,
    },
    PressBinding {
        binding_id: String,
        duration_ms: u32,
    },
    SelectCharacter {
        name: String,
    },
    ReturnToCharacterSelection {
        expected_character: String,
    },
    SetHudWindowOpen {
        window: String,
        open: bool,
    },
    CloseXuiWindow {
        window_ref: String,
    },
    SelectChannelTab {
        tab_index: u8,
    },
    SelectChannelRow {
        channel_id: u32,
    },
    ConfirmChannelSwitch {
        expected_channel_id: u32,
    },
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Panel {
    Inventory,
}
