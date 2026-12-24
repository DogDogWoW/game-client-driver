use crate::{Cooldown, COOLDOWN};
use dnf_native::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Instant};

fn empty(slot: &str, container: &str) -> PanelSlot {
    PanelSlot {
        slot: slot.into(),
        container: Some(container.into()),
        occupancy: Occupancy::Empty,
        ..Default::default()
    }
}

fn item(slot: &str, container: &str, id: u32, count: u32) -> PanelSlot {
    PanelSlot {
        occupancy: Occupancy::Occupied,
        item_id: Some(id),
        count: Some(count),
        ..empty(slot, container)
    }
}

fn equipment(slot: &str, container: &str, id: u32, instance: &str, locked: bool) -> PanelSlot {
    PanelSlot {
        instance_id: Some(instance.into()),
        equipped: Some(container == "equipment"),
        locked: Some(locked),
        bound: Some(true),
        sealed: Some(false),
        durability: Some(18),
        max_durability: Some(20),
        reinforcement: Some(if container == "equipment" { 10 } else { 0 }),
        refinement: Some(if container == "equipment" { 3 } else { 0 }),
        amplify_type: Some(0),
        amplify_value: Some(0),
        ..item(slot, container, id, 1)
    }
}

pub(crate) struct FixturePanels {
    equipment: Vec<PanelSlot>,
    inventory: Vec<PanelSlot>,
    avatar: Vec<PanelSlot>,
    learned_levels: BTreeMap<u32, u8>,
    pub(crate) pet_food: PanelSlot,
}

impl Default for FixturePanels {
    fn default() -> Self {
        Self {
            learned_levels: [(258, 2), (67, 1), (102, 4), (511, 1)].into(),
            pet_food: PanelSlot {
                category: Some("pet_supplies".into()),
                equipped: Some(false),
                ..item("pet:216", "pet", 24, 110)
            },
            equipment: vec![
                PanelSlot {
                    part: Some("weapon".into()),
                    ..equipment("weapon", "equipment", 100001, "fixture-1", true)
                },
                PanelSlot {
                    part: Some("top".into()),
                    ..equipment("top", "equipment", 100002, "fixture-2", false)
                },
                PanelSlot {
                    slot: "pet".into(),
                    part: Some("pet".into()),
                    occupancy: Occupancy::Occupied,
                    item_id: Some(400951001),
                    equipped: Some(true),
                    ..Default::default()
                },
                PanelSlot {
                    slot: "pet_artifact_red".into(),
                    part: Some("pet_artifact_red".into()),
                    occupancy: Occupancy::Empty,
                    equipped: Some(false),
                    ..Default::default()
                },
            ],
            inventory: vec![
                PanelSlot {
                    category: Some("consumable".into()),
                    ..item("0", "main", 100003, 3)
                },
                PanelSlot {
                    category: Some("equipment".into()),
                    sort_locked: Some(false),
                    ..equipment("1", "main", 100004, "fixture-3", false)
                },
                PanelSlot {
                    category: Some("equipment".into()),
                    ..empty("2", "main")
                },
                PanelSlot {
                    category: Some("consumable".into()),
                    ..empty("3", "main")
                },
                PanelSlot {
                    category: Some("item_shortcut".into()),
                    has_binding: Some(true),
                    binding: Some("2".into()),
                    ..item("4", "main", 100003, 2)
                },
            ],
            avatar: vec![
                PanelSlot {
                    part: Some("hat".into()),
                    equipped: Some(true),
                    instance_id: Some("fixture-4".into()),
                    locked: Some(false),
                    ..item("worn:hat", "worn", 100005, 1)
                },
                PanelSlot {
                    equipped: Some(false),
                    instance_id: Some("fixture-5".into()),
                    locked: Some(false),
                    sort_locked: Some(false),
                    ..item("bag:0", "bag", 100006, 1)
                },
            ],
        }
    }
}

pub(crate) fn capabilities() -> Vec<PanelCapability> {
    let equipment_fields = [
        "instanceId",
        "equipped",
        "locked",
        "bound",
        "sealed",
        "durability",
        "maxDurability",
        "reinforcement",
        "refinement",
        "amplifyType",
        "amplifyValue",
    ];
    let all = [
        (
            PanelKind::Equipment,
            [&["itemId", "part"][..], &equipment_fields].concat(),
        ),
        (
            PanelKind::Inventory,
            [
                &[
                    "itemId",
                    "container",
                    "count",
                    "category",
                    "sortLocked",
                    "hasBinding",
                    "binding",
                ][..],
                &equipment_fields,
            ]
            .concat(),
        ),
        (
            PanelKind::Avatar,
            vec![
                "itemId",
                "instanceId",
                "part",
                "container",
                "equipped",
                "locked",
                "sortLocked",
            ],
        ),
        (
            PanelKind::Skillbar,
            vec![
                "skillId",
                "learnedLevel",
                "page",
                "binding",
                "hasBinding",
                "ready",
                "cooldownMs",
                "cooldownReady",
            ],
        ),
    ];
    all.into_iter()
        .map(|(panel, fields)| PanelCapability {
            panel,
            fields: ["slot", "occupancy"]
                .into_iter()
                .chain(fields)
                .map(String::from)
                .collect(),
            scenes: vec!["town".into(), "dungeon".into()],
        })
        .collect()
}

pub(crate) const SKILL_KEYS: [Option<&str>; 12] = [
    Some("A"),
    Some("S"),
    None,
    None,
    Some("G"),
    Some("H"),
    Some("Q"),
    Some("W"),
    Some("E"),
    Some("R"),
    Some("T"),
    Some("Y"),
];

fn inventory_slot_changed(character: &str, before: &PanelSlot, after: &PanelSlot) -> DriverEvent {
    DriverEvent {
        kind: "inventory.slot_changed".into(),
        data: json!({"character":character,"slot":after.slot,"container":after.container,
            "category":after.category,"changed":before.changed_item_fields(after),
            "before":before,"after":after}),
    }
}

fn adjust_stack(slot: &mut PanelSlot, pickup: bool, character: &str) -> DriverResult<DriverEvent> {
    let before = slot.clone();
    let count = slot.count.unwrap_or(0);
    let count = if pickup {
        count
            .checked_add(1)
            .ok_or_else(|| DriverError::new("invalid_params", "Fixture stack is full"))?
    } else {
        count
            .checked_sub(1)
            .ok_or_else(|| DriverError::new("not_ready", "Fixture consumable slot is empty"))?
    };
    if count == 0 {
        *slot = empty(&before.slot, "main");
        slot.category.clone_from(&before.category);
        slot.has_binding = before.has_binding;
        slot.binding.clone_from(&before.binding);
    } else {
        slot.item_id.get_or_insert(100003);
        slot.occupancy = Occupancy::Occupied;
        slot.count = Some(count);
    }
    Ok(inventory_slot_changed(character, &before, slot))
}

impl FixturePanels {
    pub(crate) fn consume_pet_food(&mut self, character: &str) -> DriverResult<DriverEvent> {
        let before = self.pet_food.clone();
        let count = before
            .count
            .and_then(|count| count.checked_sub(1))
            .ok_or_else(|| DriverError::new("not_ready", "Fixture pet food slot is empty"))?;
        if count == 0 {
            self.pet_food = empty("pet:216", "pet");
            self.pet_food.category.clone_from(&before.category);
        } else {
            self.pet_food.count = Some(count);
        }
        Ok(inventory_slot_changed(character, &before, &self.pet_food))
    }

    pub(crate) fn use_item_shortcut(
        &mut self,
        slot: &str,
        expected_item_id: u32,
        character: &str,
    ) -> DriverResult<DriverEvent> {
        if !matches!(slot, "3" | "4" | "5" | "6" | "7" | "8") || expected_item_id == 0 {
            return Err(DriverError::new(
                "invalid_input",
                "Use a logical item shortcut slot from 3 to 8 and a positive item ID",
            ));
        }
        let slot = self
            .inventory
            .iter_mut()
            .find(|row| row.slot == slot)
            .ok_or_else(|| {
                DriverError::new("not_loaded", "The fixture item shortcut could not be read")
            })?;
        validate_shortcut_item(slot, expected_item_id)?;
        adjust_stack(slot, false, character)
    }

    pub(crate) fn repair_weapon(&mut self, character: &str) -> Option<DriverEvent> {
        let slot = &mut self.equipment[0];
        let before = slot.clone();
        if slot.durability == slot.max_durability {
            return None;
        }
        slot.durability = slot.max_durability;
        Some(DriverEvent {
            kind: "equipment.changed".into(),
            data: json!({"character":character,"slot":slot.slot,"part":slot.part,"container":slot.container,
                "changed":before.changed_item_fields(slot),"before":before,"after":slot}),
        })
    }

    pub(crate) fn set_sort_lock(&mut self, value: bool, character: &str) -> Option<DriverEvent> {
        let slot = &mut self.inventory[1];
        if slot.occupancy != Occupancy::Occupied || slot.sort_locked == Some(value) {
            return None;
        }
        let before = slot.clone();
        slot.sort_locked = Some(value);
        Some(inventory_slot_changed(character, &before, slot))
    }

    pub(crate) fn adjust_consumable(
        &mut self,
        pickup: bool,
        character: &str,
    ) -> DriverResult<DriverEvent> {
        adjust_stack(&mut self.inventory[0], pickup, character)
    }

    pub(crate) fn duplicate_weapon_template(&mut self) -> DriverResult<()> {
        let (worn, bag) = self.weapon_pair()?;
        bag.item_id = worn.item_id;
        bag.locked = worn.locked;
        bag.reinforcement = worn.reinforcement;
        bag.refinement = worn.refinement;
        Ok(())
    }

    pub(crate) fn set_stack_count(
        &mut self,
        params: Value,
        character: &str,
    ) -> DriverResult<Option<DriverEvent>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Update {
            slot: String,
            count: u32,
        }
        let update: Update = serde_json::from_value(params)
            .map_err(|error| DriverError::new("invalid_params", error.to_string()))?;
        let slot = self
            .inventory
            .iter_mut()
            .find(|slot| {
                slot.slot == update.slot
                    && slot.occupancy == Occupancy::Occupied
                    && slot.category.as_deref() == Some("consumable")
            })
            .ok_or_else(|| {
                DriverError::new("invalid_params", "Expected a loaded consumable slot")
            })?;
        if update.count == 0 {
            return Err(DriverError::new(
                "invalid_params",
                "Expected a positive stack count",
            ));
        }
        if slot.count == Some(update.count) {
            return Ok(None);
        }
        let before = slot.clone();
        slot.count = Some(update.count);
        Ok(Some(inventory_slot_changed(character, &before, slot)))
    }

    pub(crate) fn redistribute_stack(
        &mut self,
        params: Value,
        character: &str,
    ) -> DriverResult<Vec<DriverEvent>> {
        let count = params["count"]
            .as_u64()
            .and_then(|count| u32::try_from(count).ok())
            .filter(|&count| count > 0)
            .ok_or_else(|| DriverError::new("invalid_params", "Expected a positive count"))?;
        let invalid = || {
            DriverError::new(
                "invalid_params",
                "Use distinct consumable slots 0 and 3 with sufficient quantity",
            )
        };
        let index = |key: &str| match params[key].as_str() {
            Some("0") => Ok(0),
            Some("3") => Ok(3),
            _ => Err(invalid()),
        };
        let from = index("from")?;
        let to = index("to")?;
        if from == to || params.as_object().is_none_or(|fields| fields.len() != 3) {
            return Err(invalid());
        }
        let original = self.inventory[from]
            .count
            .filter(|&original| original >= count)
            .ok_or_else(invalid)?;
        let target = self.inventory[to]
            .count
            .unwrap_or(0)
            .checked_add(count)
            .ok_or_else(invalid)?;
        let before = self.inventory.clone();
        let item_id = before[from].item_id;
        let remaining = original - count;
        let source = &mut self.inventory[from];
        source.occupancy = if remaining == 0 {
            Occupancy::Empty
        } else {
            Occupancy::Occupied
        };
        source.item_id = (remaining > 0).then_some(item_id).flatten();
        source.count = (remaining > 0).then_some(remaining);
        let destination = &mut self.inventory[to];
        destination.occupancy = Occupancy::Occupied;
        destination.item_id = item_id;
        destination.count = Some(target);
        let mut events: Vec<_> = [from, to]
            .into_iter()
            .map(|index| inventory_slot_changed(character, &before[index], &self.inventory[index]))
            .collect();
        events.extend(inventory_stack_redistributions(
            character,
            &before,
            &self.inventory,
        ));
        Ok(events)
    }

    pub(crate) fn relocate_bag_equipment(
        &mut self,
        params: Value,
        character: &str,
    ) -> DriverResult<Vec<DriverEvent>> {
        let invalid = || {
            DriverError::new(
                "invalid_params",
                "Move an occupied equipment slot to an empty slot (1 or 2)",
            )
        };
        let index = |key| match params[key].as_str() {
            Some("1") => Ok(1),
            Some("2") => Ok(2),
            _ => Err(invalid()),
        };
        let from = index("from")?;
        let to = index("to")?;
        if from == to
            || params.as_object().is_none_or(|fields| fields.len() != 2)
            || self.inventory[from].occupancy != Occupancy::Occupied
            || self.inventory[to].occupancy != Occupancy::Empty
        {
            return Err(invalid());
        }
        let before = self.inventory.clone();
        self.inventory.swap(from, to);
        let (from_id, to_id) = (&before[from].slot, &before[to].slot);
        self.inventory[from].slot.clone_from(from_id);
        self.inventory[to].slot.clone_from(to_id);
        let mut events: Vec<_> = [from, to]
            .into_iter()
            .map(|index| inventory_slot_changed(character, &before[index], &self.inventory[index]))
            .collect();
        events.extend(inventory_equipment_relocations(
            character,
            &before,
            &self.inventory,
        ));
        Ok(events)
    }

    pub(crate) fn slots(
        &self,
        panel: PanelKind,
        cooldowns: &[Option<Cooldown>],
        skills: &[Option<u32>],
        skill_keys: &[Option<&str>],
        sampled_at: Instant,
    ) -> Vec<PanelSlot> {
        match panel {
            PanelKind::Equipment => self.equipment.clone(),
            PanelKind::Inventory => self.inventory.clone(),
            PanelKind::Avatar => self.avatar.clone(),
            PanelKind::Skillbar => cooldowns
                .iter()
                .enumerate()
                .map(|(index, cooldown)| {
                    let slot = index.to_string();
                    let Some(id) = skills[index] else {
                        return PanelSlot {
                            slot,
                            occupancy: Occupancy::Empty,
                            page: Some(0),
                            ..Default::default()
                        };
                    };
                    let binding = skill_keys[index];
                    let remaining =
                        cooldown_ms(cooldown.as_ref().map(|cast| cast.started), sampled_at);
                    PanelSlot {
                        slot,
                        occupancy: Occupancy::Occupied,
                        skill_id: Some(id),
                        learned_level: self.learned_levels.get(&id).copied(),
                        page: Some(0),
                        binding: binding.map(String::from),
                        has_binding: Some(binding.is_some()),
                        ready: Some(remaining == 0),
                        cooldown_ms: Some(remaining),
                        cooldown_ready: Some(remaining == 0),
                        ..Default::default()
                    }
                })
                .collect(),
        }
    }

    pub(crate) fn set_skill_level(
        &mut self,
        params: Value,
        character: &str,
        skills: &[Option<u32>],
    ) -> DriverResult<Option<DriverEvent>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Update {
            skill_id: u32,
            learned_level: u8,
        }
        let update: Update = serde_json::from_value(params)
            .map_err(|err| DriverError::new("invalid_params", err.to_string()))?;
        let slot = skills
            .iter()
            .position(|&skill| skill == Some(update.skill_id));
        let (Some(slot), Some(level)) = (slot, self.learned_levels.get_mut(&update.skill_id))
        else {
            return Err(DriverError::new(
                "invalid_params",
                "Select an equipped fixture skill with a known level",
            ));
        };
        let before = std::mem::replace(level, update.learned_level);
        Ok((before != *level).then(|| DriverEvent {
            kind: "skill.learned_level_changed".into(),
            data: json!({"character":character,"page":0,"slot":slot.to_string(),
                "skillId":update.skill_id,"before":{"learnedLevel":before},"after":{"learnedLevel":*level}}),
        }))
    }

    pub(crate) fn learned_skills(
        &self,
        filter: Option<u32>,
        slots: &[Option<u32>],
        cooldown: impl Fn(u32, Option<usize>) -> Option<u64>,
    ) -> Vec<Value> {
        self.learned_levels
            .iter()
            .filter(|&(&id, &level)| filter.is_none_or(|skill| skill == id) && level > 0)
            .map(|(&id, &level)| {
                let assigned: Vec<_> = slots
                    .iter()
                    .enumerate()
                    .filter(|(_, skill)| **skill == Some(id))
                    .map(|(slot, _)| slot)
                    .collect();
                let remaining = cooldown(id, assigned.first().copied());
                let slots: Vec<_> = assigned.into_iter().map(|slot| slot.to_string()).collect();
                let command_keys = (id == 511).then_some([9, 4]);
                json!({"skillId":id,"learnedLevel":level,"slots":slots,
                    "cooldownMs":remaining,"cooldownReady":remaining.map(|ms| ms == 0),
                    "commandKeys":command_keys})
            })
            .collect()
    }

    fn weapon_pair(&mut self) -> DriverResult<(&mut PanelSlot, &mut PanelSlot)> {
        let (worn, bag) = (&mut self.equipment[0], &mut self.inventory[1]);
        if worn.occupancy != Occupancy::Occupied || bag.occupancy != Occupancy::Occupied {
            return Err(DriverError::new(
                "slot_empty",
                "The worn and backpack weapons must both be present",
            ));
        }
        Ok((worn, bag))
    }

    pub(crate) fn equip(
        &mut self,
        character: &str,
        run_id: Option<u64>,
    ) -> DriverResult<Vec<DriverEvent>> {
        let (worn, bag) = self.weapon_pair()?;
        Ok(Self::swap(worn, bag, character, run_id, false))
    }

    pub(crate) fn equip_avatar(
        &mut self,
        character: &str,
        run_id: Option<u64>,
    ) -> Vec<DriverEvent> {
        let (worn, bag) = self.avatar.split_at_mut(1);
        Self::swap(&mut worn[0], &mut bag[0], character, run_id, true)
    }

    fn swap(
        worn: &mut PanelSlot,
        bag: &mut PanelSlot,
        character: &str,
        run_id: Option<u64>,
        avatar: bool,
    ) -> Vec<DriverEvent> {
        let before_worn = worn.clone();
        let before_bag = bag.clone();
        std::mem::swap(worn, bag);
        worn.slot.clone_from(&before_worn.slot);
        worn.container.clone_from(&before_worn.container);
        worn.part.clone_from(&before_worn.part);
        worn.category.clone_from(&before_worn.category);
        worn.equipped = Some(true);
        worn.sort_locked = None;
        bag.slot.clone_from(&before_bag.slot);
        bag.container.clone_from(&before_bag.container);
        bag.part.clone_from(&before_bag.part);
        bag.category.clone_from(&before_bag.category);
        bag.equipped = Some(false);
        bag.sort_locked = before_bag.sort_locked;

        let change_id = uuid::Uuid::new_v4().to_string();
        let event = |kind: &str, before: &PanelSlot, after: &PanelSlot| DriverEvent {
            kind: kind.into(),
            data: json!({"character":character,"changeId":change_id,"slot":after.slot,
                "part":after.part,"container":after.container,"category":after.category,
                "changed":before.changed_item_fields(after),"before":before,"after":after}),
        };
        let (changed, unequipped, equipped, bag_changed) = if avatar {
            (
                "avatar.slot_changed",
                "avatar.unequipped",
                "avatar.equipped",
                "avatar.slot_changed",
            )
        } else {
            (
                "equipment.changed",
                "equipment.unequipped",
                "equipment.equipped",
                "inventory.slot_changed",
            )
        };
        vec![
            event(changed, &before_worn, worn),
            event(unequipped, &before_worn, worn),
            event(equipped, &before_worn, worn),
            event(bag_changed, &before_bag, bag),
            DriverEvent {
                kind: "inventory.move_confirmed".into(),
                data: json!({"character":character,"scene":if run_id.is_some() { "dungeon" } else { "town" },
                    "runId":run_id,"first":{"panel":if avatar { "avatar" } else { "inventory" },
                        "container":bag.container,"slot":bag.slot},
                    "second":{"panel":if avatar { "avatar" } else { "equipment" },
                        "container":worn.container,"slot":worn.slot},
                    "reportedCount":1,"evidence":"mock_item_move_ack"}),
            },
        ]
    }
}

pub(crate) fn cooldown_ms(start: Option<Instant>, sampled_at: Instant) -> u64 {
    start.map_or(0, |start| {
        COOLDOWN
            .saturating_sub(sampled_at.saturating_duration_since(start))
            .as_nanos()
            .div_ceil(1_000_000) as u64
    })
}
