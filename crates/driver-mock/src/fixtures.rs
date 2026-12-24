//! Explicit test setup and event injection. Each write has its own closed input schema.
use super::*;
use crate::modules::{bind, observed, parse, DUNGEON, TOWN, WORLD};
use driver_dnf_core::{sample, Registry};

pub(super) fn register(r: &mut Registry<MockDriver>) {
    r.query("fixture.identity", &[], |d, _| {
        let info = d.info();
        Ok(sample(
            json!({"identity":"mock","driver":info.driver,"build":info.build,
            "instance":d.instance.to_string(),"layout":d.inventory_layout()}),
            json!({"scene":d.scene(),"character":d.character}),
            true,
        ))
    });
    let mut action = |kind, scenes, write| bind(r, kind, scenes, ActionEvidence::Observed, write);
    action("dnf.fixture.select_character", &[], |d, mut a| {
        d.load_character(parse(a["name"].take())?)
    });
    action("dnf.fixture.return_to_characters", &[], |d, _| {
        d.return_to_characters()
    });
    action("dnf.fixture.navigation", &[], MockDriver::set_navigation);
    action("dnf.fixture.use_consumable", WORLD, |d, _| {
        d.adjust_consumable(false)
    });
    action("dnf.fixture.pickup_consumable", DUNGEON, |d, _| {
        d.adjust_consumable(true)
    });
    action("dnf.fixture.open_settings", TOWN, MockDriver::open_settings);
    action("dnf.fixture.open_combo", TOWN, MockDriver::open_combo);
    action("dnf.fixture.open_list", TOWN, MockDriver::open_list);
    action("dnf.fixture.open_edit", TOWN, MockDriver::open_edit);
    action("dnf.fixture.open_modal", WORLD, MockDriver::open_modal);
    action(
        "dnf.fixture.clear_dungeon",
        DUNGEON,
        MockDriver::clear_dungeon,
    );
    action(
        "dnf.fixture.update_room_enemy",
        DUNGEON,
        MockDriver::update_room_enemy,
    );
    action("dnf.fixture.set_vital", DUNGEON, MockDriver::set_vital);
    action("dnf.fixture.manual_cast", WORLD, MockDriver::manual_cast);
    action(
        "dnf.fixture.set_skill_slot",
        WORLD,
        MockDriver::set_skill_slot,
    );
    action(
        "dnf.fixture.set_skill_binding",
        WORLD,
        MockDriver::set_skill_binding,
    );
    action(
        "dnf.fixture.set_skill_level",
        WORLD,
        MockDriver::set_skill_level,
    );
    action(
        "dnf.fixture.set_skill_points",
        WORLD,
        MockDriver::set_skill_points,
    );
    action(
        "dnf.fixture.duplicate_weapon_template",
        WORLD,
        MockDriver::duplicate_weapon_template,
    );
    action("dnf.fixture.repair_weapon", TOWN, MockDriver::repair_weapon);
    action(
        "dnf.fixture.set_sort_lock",
        WORLD,
        MockDriver::set_sort_lock,
    );
    action(
        "dnf.fixture.set_stack_count",
        WORLD,
        MockDriver::set_stack_count,
    );
    action(
        "dnf.fixture.redistribute_stack",
        WORLD,
        MockDriver::redistribute_stack,
    );
    action(
        "dnf.fixture.relocate_bag_equipment",
        WORLD,
        MockDriver::relocate_bag_equipment,
    );
    action(
        "dnf.fixture.consume_pet_food",
        WORLD,
        MockDriver::consume_pet_food,
    );

    action("dnf.fixture.equip", WORLD, MockDriver::equip);
    action("dnf.fixture.equip_avatar", WORLD, MockDriver::equip_avatar);
}

impl MockDriver {
    fn set_navigation(&mut self, args: Value) -> DriverResult<ActionOutcome> {
        if self.character.is_none() {
            return Err(DriverError::new("not_ready", "Select a character first"));
        }
        let scene = args["scene"]
            .as_str()
            .ok_or_else(|| DriverError::new("invalid_params", "Expected scene"))?;
        self.navigate(scene)?;
        observed(json!({"scene":scene}))
    }

    fn adjust_consumable(&mut self, pickup: bool) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        let character = self
            .character
            .as_deref()
            .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
        let (scene, run_id, room) = match &self.navigation {
            Some(NavigationFixture::Dungeon(run)) => ("dungeon", Some(run.id), Some(run.room)),
            _ if pickup => return Err(DriverError::new("not_ready", "Enter a dungeon first")),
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
        observed(json!({"changed":true}))
    }

    fn equip(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        let run = self.run_id();
        self.world_character()?;
        let character = self.character.as_deref().expect("loaded character");
        self.events.extend(self.panels.equip(character, run)?);
        observed(json!({"changed":true}))
    }

    fn equip_avatar(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        let run = self.run_id();
        self.world_character()?;
        let character = self.character.as_deref().expect("loaded character");
        self.events.extend(self.panels.equip_avatar(character, run));
        observed(json!({"changed":true}))
    }

    fn open_settings(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        self.require_town()?;
        self.settings = Some(Settings {
            root: format!("{}/settings/{}", self.instance, uuid::Uuid::new_v4()),
            checked: false,
            slider: 0,
            spin: 0,
            radio_choice: 0,
        });
        observed(json!({"loaded":true}))
    }

    fn open_combo(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        self.require_town()?;
        let id = format!("{}/combo/{}", self.instance, uuid::Uuid::new_v4());
        self.combo = Some((id.clone(), 0));
        observed(json!({"nodeId":id}))
    }

    fn open_list(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        self.require_town()?;
        let id = format!("{}/list/{}", self.instance, uuid::Uuid::new_v4());
        self.list = Some((id.clone(), [false; TABS.len()]));
        observed(json!({"nodeId":id}))
    }

    fn open_edit(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        self.require_town()?;
        let id = format!("{}/edit/{}", self.instance, uuid::Uuid::new_v4());
        self.edit = Some((id.clone(), "搜索".into()));
        observed(json!({"nodeId":id}))
    }

    fn open_modal(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        if self.modal.is_none() {
            self.modal = Some(format!("{}/modal/{}", self.instance, uuid::Uuid::new_v4()));
        }
        observed(json!({"nodeId":self.modal}))
    }

    fn clear_dungeon(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        let Some(NavigationFixture::Dungeon(run)) = &mut self.navigation else {
            return Err(DriverError::new("wrong_scene", "Enter a dungeon first"));
        };
        let changed = run.clear_room.is_none();
        if changed {
            run.clear_room = Some(run.room);
            let data = run.report("dungeon", self.character.as_deref());
            let snapshot = run.enemies.clear().then(|| {
                run.enemies
                    .snapshot(run.id, run.room, self.character.as_deref())
            });
            self.record("scene.dungeon_cleared", data);
            if let Some(snapshot) = snapshot {
                self.record(enemies::CHANGED, snapshot);
            }
        }
        observed(json!({"changed":changed}))
    }

    fn update_room_enemy(&mut self, params: Value) -> DriverResult<ActionOutcome> {
        let Some(NavigationFixture::Dungeon(run)) = &mut self.navigation else {
            return Err(DriverError::new("room_mismatch", "Enter a dungeon first"));
        };
        let (changed, settled) = run.enemies.update(&params)?;
        if changed {
            let snapshot = run
                .enemies
                .snapshot(run.id, run.room, self.character.as_deref());
            if settled {
                let mut archived = snapshot.clone();
                archived["enemyId"] = params["enemyId"].clone();
                self.record(enemies::SETTLED, archived);
            }
            self.record(enemies::CHANGED, snapshot);
        }
        observed(json!({"changed":changed}))
    }

    fn set_vital(&mut self, params: Value) -> DriverResult<ActionOutcome> {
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
                current <= vital.max && params.as_object().is_some_and(|object| object.len() == 2)
            })
            .ok_or_else(invalid)?;
        let mut changed = false;
        for (resource, before, after) in before.changes(run.vitals) {
            let data = json!({"character":self.character,"scene":"dungeon","resource":resource,"runId":run.id,
        "dungeonId":DUNGEON_ID,"mapIndex":run.room,"before":before,"after":after});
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
        observed(json!({"changed":changed}))
    }

    fn manual_cast(&mut self, params: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        if params != json!({"skillId":511}) || self.skill_ids.contains(&Some(511)) {
            return Err(DriverError::new(
                "invalid_params",
                "Use the unassigned fixture skill 511",
            ));
        }
        let now = Instant::now();
        self.advance_cooldowns(now);
        if self.manual_cast.is_some() {
            return Err(DriverError::new(
                "cooldown",
                "The manual fixture skill is cooling down",
            ));
        }
        self.manual_cast = Some(self.start_cooldown(511, None, now));
        observed(json!({"skillId":511}))
    }

    fn set_skill_slot(&mut self, params: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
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
        let character = self.character.as_deref().expect("loaded character");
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
        observed(json!({"changed":before!=id}))
    }

    fn set_skill_binding(&mut self, params: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Update {
            slot: usize,
            binding: Value,
        }
        let update: Update = serde_json::from_value(params)
            .map_err(|err| DriverError::new("invalid_params", err.to_string()))?;
        let character = self.character.as_deref().expect("loaded character");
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
        observed(json!({"changed":changed}))
    }

    fn set_skill_level(&mut self, params: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        let character = self.character.as_deref().expect("loaded character");
        let event = self
            .panels
            .set_skill_level(params, character, &self.skill_ids)?;
        let changed = event.is_some();
        self.events.extend(event);
        observed(json!({"changed":changed}))
    }

    fn set_skill_points(&mut self, params: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Points {
            sp: u32,
            tp: u32,
        }
        let Points { sp, tp } = serde_json::from_value(params)
            .map_err(|err| DriverError::new("invalid_params", err.to_string()))?;
        let (before_sp, before_tp) = std::mem::replace(&mut self.skill_points, (sp, tp));
        let changed = (sp, tp) != (before_sp, before_tp);
        if changed {
            self.events.push(DriverEvent {
                kind: "skill.points_changed".into(),
                data: json!({"character":self.character,"characterId":null,"scene":self.scene(),"page":0,
                    "before":{"page":0,"sp":before_sp,"tp":before_tp},"after":{"page":0,"sp":sp,"tp":tp}}),
            });
        }
        observed(json!({"changed":changed}))
    }

    fn duplicate_weapon_template(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        self.panels.duplicate_weapon_template()?;
        observed(json!({"loaded":true}))
    }

    fn repair_weapon(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        self.require_town()?;
        let character = self.character.as_deref().expect("loaded character");
        let event = self.panels.repair_weapon(character);
        let changed = event.is_some();
        if changed {
            self.events.push(DriverEvent {
                kind: "equipment.repair_confirmed".into(),
                data: json!({"character":character,"scene":"town","runId":null,"mapIndex":null,
            "evidence":"mock_equipment_repair_ack"}),
            });
            self.events.extend(event);
        }
        observed(json!({"changed":changed}))
    }

    fn set_sort_lock(&mut self, params: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        let character = self.character.as_deref().expect("loaded character");
        let value = params["sortLocked"]
            .as_bool()
            .filter(|value| params == json!({"sortLocked":value}))
            .ok_or_else(|| DriverError::new("invalid_params", "Expected sortLocked boolean"))?;
        let event = self.panels.set_sort_lock(value, character);
        let changed = event.is_some();
        self.events.extend(event);
        observed(json!({"changed":changed}))
    }

    fn set_stack_count(&mut self, params: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        let character = self.character.as_deref().expect("loaded character");
        let event = self.panels.set_stack_count(params, character)?;
        let changed = event.is_some();
        self.events.extend(event);
        observed(json!({"changed":changed}))
    }

    fn redistribute_stack(&mut self, params: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        let character = self.character.as_deref().expect("loaded character");
        self.events
            .extend(self.panels.redistribute_stack(params, character)?);
        observed(json!({"changed":true}))
    }

    fn relocate_bag_equipment(&mut self, params: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        let character = self.character.as_deref().expect("loaded character");
        self.events
            .extend(self.panels.relocate_bag_equipment(params, character)?);
        observed(json!({"changed":true}))
    }

    fn consume_pet_food(&mut self, _: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        let character = self.character.as_deref().expect("loaded character");
        self.events.push(self.panels.consume_pet_food(character)?);
        observed(json!({"slot":"pet:216"}))
    }
}
