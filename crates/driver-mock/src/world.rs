//! In-world queries, active skill bar, map visits and guarded settlement.
use super::*;
use crate::modules::{bind, dispatched, observed, parse, DUNGEON, SELECT, WORLD};
use driver_dnf_core::{sample, Kind, Registry};

pub(super) fn register(r: &mut Registry<MockDriver>) {
    use ActionEvidence::{DispatchOnly, Observed};
    r.query("dungeon.map", DUNGEON, MockDriver::map);
    r.query("combat.room_enemies", DUNGEON, MockDriver::room_enemies);
    r.limits(
        Kind::Query,
        "combat.room_enemies",
        "1.0",
        json!({"includeCareerObjects":{"const":false}}),
    );
    r.query("inventory.pet_slots", WORLD, MockDriver::pet_slots);
    r.query("skill.learned_list", WORLD, MockDriver::learned_list);
    bind(r, "dnf.combat.cast_slot", WORLD, Observed, |d, mut args| {
        d.cast(parse(args["slot"].take())?)
    });
    r.limits(
        Kind::Action,
        "combat.cast_slot",
        "1.0",
        json!({"slot":{"maximum":DEFAULT_SKILLS.len()-1}}),
    );
    bind(
        r,
        "dnf.combat.cast_skill",
        WORLD,
        Observed,
        MockDriver::cast_skill,
    );
    bind(
        r,
        "dnf.inventory.use_shortcut",
        WORLD,
        DispatchOnly,
        MockDriver::use_shortcut,
    );
    r.limits(
        Kind::Action,
        "inventory.use_shortcut",
        "1.0",
        json!({"slot":{"enum":["3","4"]}}),
    );
    bind(
        r,
        "dnf.dungeon.select_by_id",
        SELECT,
        Observed,
        MockDriver::select_dungeon,
    );
    bind(
        r,
        "dnf.dungeon.enter_selected",
        SELECT,
        DispatchOnly,
        MockDriver::enter_selected,
    );
    for id in ["dungeon.select_by_id", "dungeon.enter_selected"] {
        // The two-room sample has a single catalogue entry. Do not change the common schema.
        r.limits(
            Kind::Action,
            id,
            "1.0",
            json!({"dungeonId":{"const":DUNGEON_ID},"difficultyIndex":{"const":DIFFICULTY_INDEX}}),
        );
    }
    bind(r, "dnf.settlement.retry", DUNGEON, DispatchOnly, |d, a| {
        d.settle(a, "dungeon")
    });
    bind(
        r,
        "dnf.settlement.reselect",
        DUNGEON,
        DispatchOnly,
        |d, a| d.settle(a, "dungeon_select"),
    );
    bind(
        r,
        "dnf.settlement.return_for_run",
        DUNGEON,
        DispatchOnly,
        |d, a| d.settle(a, "town"),
    );
}

pub(super) enum NavigationFixture {
    Town(u16),
    DungeonSelect,
    Dungeon(DungeonRun),
}

pub(super) struct DungeonRun {
    pub(super) id: u64,
    pub(super) room: u32,
    pub(super) clear_room: Option<u32>,
    pub(super) vitals: Vitals,
    pub(super) enemies: enemies::RoomEnemies,
    pub(super) visited_second_room: bool,
    pub(super) location_revision: u64,
}

impl DungeonRun {
    pub(super) fn cell(room: u32) -> Value {
        json!({"x":0,"y":if room == 900 { 1 } else { 0 }})
    }

    pub(super) fn layout(&self, character: Option<&str>) -> Value {
        json!({"character":character,"dungeonId":DUNGEON_ID,"runId":self.id,
        "revision":if self.visited_second_room { 2 } else { 1 },
        "coverage":"complete","width":1,"height":2,"source":"mock",
        "rooms":[
            {"cell":Self::cell(901),"mapIndex":self.visited_second_room.then_some(901),
                "doors":[{"direction":"down","to":Self::cell(900)}]},
            {"cell":Self::cell(900),"mapIndex":900,
                "doors":[{"direction":"up","to":Self::cell(901)}]}
        ]})
    }

    pub(super) fn location(&self, character: Option<&str>, x: f64, y: f64) -> Value {
        json!({"character":character,"dungeonId":DUNGEON_ID,"runId":self.id,"mapIndex":self.room,
            "visitId":self.enemies.visit,"cell":Self::cell(self.room),"ready":true,
            "position":{"x":x,"y":y},"revision":self.location_revision})
    }

    pub(super) fn report(&self, scene: &str, character: Option<&str>) -> Value {
        let mut data = json!({"runId":self.id,"character":character,"scene":scene,
            "dungeonId":DUNGEON_ID,"mapIndex":self.room});
        if let Some(room) = self.clear_room {
            data["clearMapIndex"] = json!(room);
        }
        data
    }
}

impl MockDriver {
    fn map(&mut self, args: Value) -> DriverResult<Value> {
        let Some(NavigationFixture::Dungeon(run)) = &self.navigation else {
            return Err(DriverError::new("room_mismatch", "No active dungeon map"));
        };
        if args["expectedRunId"] != run.id {
            return Err(DriverError::new("room_mismatch", "Dungeon run changed"));
        }
        let character = self.character.as_deref();
        let position = self
            .position(Instant::now())
            .ok_or_else(|| DriverError::new("not_ready", "Unknown location"))?;
        let value = json!({"layout":run.layout(character),"location":run.location(character,position.x,position.y)});
        Ok(sample(value, self.room_scope(run), true))
    }

    fn room_scope(&self, run: &DungeonRun) -> Value {
        json!({"scene":"dungeon","character":self.character,"runId":run.id,"mapIndex":run.room,"visitId":run.enemies.visit})
    }

    fn room_enemies(&mut self, args: Value) -> DriverResult<Value> {
        let Some(NavigationFixture::Dungeon(run)) = &self.navigation else {
            return Err(DriverError::new("room_mismatch", "Enter a dungeon first"));
        };
        run.enemies.expected(run.id, run.room, &args)?;
        Ok(sample(
            run.enemies
                .snapshot(run.id, run.room, self.character.as_deref()),
            self.room_scope(run),
            true,
        ))
    }

    fn learned_list(&mut self, params: Value) -> DriverResult<Value> {
        let scope = json!({"scene":self.scene(),"character":self.character,"runId":self.run_id()});
        let Some(character) = self.world_character().ok() else {
            return Ok(sample(
                json!({"status":"not_loaded","character":self.character,
                "page":null,"skills":[],"source":"mock"}),
                scope,
                false,
            ));
        };
        let filter: Option<u32> = parse(params["skillId"].clone())?;
        let dungeon = self.run_id().is_some();
        let now = Instant::now();
        let skills = self
            .panels
            .learned_skills(filter, &self.skill_ids, |id, slot| {
                dungeon.then(|| {
                    let start = self
                        .manual_cast
                        .as_ref()
                        .filter(|cast| cast.data["skillId"] == id)
                        .or_else(|| slot.and_then(|index| self.cooldowns[index].as_ref()))
                        .map(|cast| cast.started);
                    panels::cooldown_ms(start, now)
                })
            });
        Ok(sample(
            json!({"status":"loaded","character":character,"page":0,"skills":skills,"source":"mock"}),
            scope,
            true,
        ))
    }

    fn pet_slots(&mut self, args: Value) -> DriverResult<Value> {
        const TOTAL: usize = 272;
        let (indices, next) = if let Some(slots) = args["slots"].as_array() {
            if args.get("offset").is_some() || args.get("limit").is_some() {
                return Err(DriverError::new(
                    "invalid_params",
                    "Specify either pet slots or a page",
                ));
            }
            let ids = slots
                .iter()
                .map(|slot| {
                    let index = slot.as_str()?.strip_prefix("pet:")?.parse::<usize>().ok()?;
                    (index < TOTAL && *slot == format!("pet:{index}")).then_some(index)
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| DriverError::new("invalid_params", "Expected a valid pet slot"))?;
            (ids, None)
        } else {
            let start = args["offset"].as_u64().unwrap_or(0) as usize;
            let end = TOTAL.min(start + args["limit"].as_u64().unwrap_or(32) as usize);
            ((start..end).collect(), (end < TOTAL).then_some(end))
        };
        let scope = json!({"scene":self.scene(),"character":self.character,"runId":self.run_id()});
        let mut result = json!({"status":"not_loaded","character":self.character,"source":"mock","slots":[],
            "totalSlots":null,"nextOffset":null});
        if self.world_character().is_err() {
            return Ok(sample(result, scope, false));
        }
        let rows: Vec<_> = indices
            .into_iter()
            .map(|index| {
                if index == 216 {
                    return self.panels.pet_food.clone();
                }
                let mut row = PanelSlot {
                    slot: format!("pet:{index}"),
                    container: Some("pet".into()),
                    ..Default::default()
                };
                match index {
                    0 => {
                        row.category = Some("pet".into());
                        row.occupancy = Occupancy::Occupied;
                        row.item_id = Some(400991013);
                        row.equipped = Some(false);
                    }
                    160 => {
                        row.category = Some("pet_artifact".into());
                        row.occupancy = Occupancy::Empty;
                    }
                    _ => {} // Unmodelled slots stay unknown, never empty.
                }
                row
            })
            .collect();
        let complete = rows.iter().all(|row| row.occupancy != Occupancy::Unknown);
        result["status"] = json!("loaded");
        result["totalSlots"] = json!(TOTAL);
        result["nextOffset"] = json!(next);
        result["slots"] = json!(rows);
        Ok(sample(result, scope, complete))
    }

    fn cast_skill(&mut self, mut args: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        let skill_id: u32 = parse(args["skillId"].take())?;
        let slot = (0..self.cooldowns.len() as u8)
            .find(|&slot| self.skill_ids[usize::from(slot)] == Some(skill_id))
            .ok_or_else(|| {
                DriverError::new(
                    "skill_not_equipped",
                    "The skill is not equipped on the active hotbar",
                )
            })?;

        self.cast(slot)
    }

    pub(super) fn cast(&mut self, slot: u8) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        self.require_unblocked()?;
        let index = usize::from(slot);
        let rejected = |reason: &str| {
            Ok(ActionOutcome {
                status: ActionPhase::Rejected,
                detail: json!({"reason":reason,"notExecuted":true,"released":true,"keyPublished":false}),
            })
        };
        let Some(skill_id) = self.skill_ids[index] else {
            return rejected("empty_skill_slot");
        };
        if self.skill_keys[index].is_none() {
            return Err(DriverError::new(
                "skill_unbound",
                "The skill has no active key",
            ));
        }
        let now = Instant::now();
        self.advance_cooldowns(now);
        if self.cooldowns[index].is_some() {
            return rejected("cooldown");
        }
        self.cast = Some((slot, now));
        self.cooldowns[index] = Some(self.start_cooldown(skill_id, Some(slot), now));
        let mut outcome = self.record("skill.started", json!({"slot":slot}));
        outcome.detail["skillId"] = json!(skill_id);
        outcome.detail["released"] = json!(true);
        outcome.detail["keyPublished"] = json!(true);
        if let Some(run) = self.run_id() {
            outcome.detail["runId"] = json!(run);
        }
        Ok(outcome)
    }

    fn use_shortcut(&mut self, mut args: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        self.require_unblocked()?;
        let slot: String = parse(args["slot"].take())?;
        let expected_item_id: u32 = parse(args["expectedItemId"].take())?;
        let character = self.character.as_deref().expect("character checked above");
        let change = self
            .panels
            .use_item_shortcut(&slot, expected_item_id, character)?;
        let (scene, run_id, room) = match &self.navigation {
            Some(NavigationFixture::Dungeon(run)) => ("dungeon", Some(run.id), Some(run.room)),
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

    fn select_dungeon(&mut self, args: Value) -> DriverResult<ActionOutcome> {
        self.require_gate()?;
        self.dungeon_selection = Some(parse(args["dungeonId"].clone())?);
        observed(
            json!({"transport":"mock","dungeonId":args["dungeonId"],"difficultyIndex":args["difficultyIndex"]}),
        )
    }

    fn require_gate(&self) -> DriverResult<()> {
        if self.character.is_none()
            || !matches!(self.navigation, Some(NavigationFixture::DungeonSelect))
        {
            return Err(DriverError::new(
                "wrong_scene",
                "Enter the ordinary dungeon gate first",
            ));
        }
        self.require_unblocked()
    }

    fn enter_selected(&mut self, args: Value) -> DriverResult<ActionOutcome> {
        self.require_gate()?;
        let dungeon_id: u32 = parse(args["dungeonId"].clone())?;
        if self.dungeon_selection != Some(dungeon_id) || args["difficultyIndex"] != DIFFICULTY_INDEX
        {
            return Err(DriverError::new(
                "selection_mismatch",
                "The selected dungeon or difficulty has changed",
            ));
        }
        self.record("scene.dungeon_selected",json!({"character":self.character,"scene":"dungeon_select",
            "selection":{"id":dungeon_id,"difficulty":"普通级","difficultyIndex":DIFFICULTY_INDEX,"infiniteDifficulty":0}}));
        self.navigate("dungeon")?;
        dispatched(
            json!({"transport":"mock","dungeonId":dungeon_id,"difficultyIndex":DIFFICULTY_INDEX}),
        )
    }

    fn settle(&mut self, args: Value, scene: &str) -> DriverResult<ActionOutcome> {
        let expected_run_id: u64 = parse(args["expectedRunId"].clone())?;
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

        self.require_unblocked()?;
        self.navigate(scene)?;
        Ok(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: json!({"transport":"mock","keyPublished":true,"released":true,
                        "runId":expected_run_id,"clearMapIndex":clear_room}),
        })
    }

    pub(super) fn navigate(&mut self, scene: &str) -> DriverResult<()> {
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
                    enemies: enemies::RoomEnemies::new(self.instance, self.last_room_visit),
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
            _ => {
                return Err(DriverError::new(
                    "invalid_params",
                    "Unknown mock navigation scene",
                ))
            }
        };
        if scene != self.scene() || scene == "dungeon" {
            self.retire_controls();
            self.clear_skill_activity();
        }
        let previous = self.navigation.replace(navigation);
        self.dungeon_selection = None;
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
    pub(super) fn record_room_ready(&mut self) {
        let Some(NavigationFixture::Dungeon(run)) = &self.navigation else {
            return;
        };
        let mut ready = run.report("dungeon", self.character.as_deref());
        ready["visitId"] = json!(run.enemies.visit);
        ready["cell"] = DungeonRun::cell(run.room);
        ready["evidence"] = json!("mock_room_loaded");
        let snapshot = run
            .enemies
            .snapshot(run.id, run.room, self.character.as_deref());
        self.record("scene.room_ready", ready);
        self.record(enemies::CHANGED, snapshot);
    }

    pub(super) fn record_dungeon_location(&mut self) {
        if let Some(NavigationFixture::Dungeon(run)) = &self.navigation {
            let data = run.location(self.character.as_deref(), self.x, self.y);
            self.record(DUNGEON_LOCATION_CHANGED, data);
        }
    }

    pub(super) fn start_cooldown(
        &mut self,
        skill_id: u32,
        slot: Option<u8>,
        started: Instant,
    ) -> Cooldown {
        let mut data = json!({"character":self.character,"skillId":skill_id,"page":0});
        if let Some(slot) = slot {
            data["slot"] = json!(slot.to_string());
        }
        if let Some(NavigationFixture::Dungeon(run)) = &self.navigation {
            data["scene"] = json!("dungeon");
            data["runId"] = json!(run.id);
            data["dungeonId"] = json!(DUNGEON_ID);
            data["mapIndex"] = json!(run.room);
        }

        data["cooldownMs"] = json!(COOLDOWN.as_millis());
        for kind in ["skill.cast", "skill.cooldown_started"] {
            self.events.push(DriverEvent {
                kind: kind.into(),
                data: data.clone(),
            });
        }
        Cooldown { started, data }
    }

    pub(super) fn advance_cooldowns(&mut self, now: Instant) {
        for channel in self
            .cooldowns
            .iter_mut()
            .chain(std::iter::once(&mut self.manual_cast))
        {
            if let Some(mut cast) =
                channel.take_if(|cast| now.saturating_duration_since(cast.started) >= COOLDOWN)
            {
                cast.data["cooldownMs"] = json!(0);
                self.events.push(DriverEvent {
                    kind: "skill.cooldown_ended".into(),
                    data: cast.data,
                });
            }
        }
    }
}
