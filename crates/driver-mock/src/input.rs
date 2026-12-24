//! One cancellable hold per instance. Stop requests and actual release are separate observations.
use super::*;
use crate::modules::{parse, TOWN, WORLD};
use driver_dnf_core::{DeferredAction, Kind, Registry};

pub(super) struct HeldKey {
    outcome: ActionOutcome,
    until: Instant,
    stop_requested: bool,
}

pub(super) struct Movement {
    direction: Direction,
    gait: MovementGait,
    duration_ms: u32,
    pub(super) started: Instant,
    stopped_at: Option<Duration>,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Motion {
    direction: Direction,
    duration_ms: u32,
    #[serde(default, skip_serializing_if = "is_walk")]
    gait: MovementGait,
}

fn is_walk(gait: &MovementGait) -> bool {
    *gait == MovementGait::Walk
}

pub(super) fn register(r: &mut Registry<MockDriver>) {
    for kind in ["dnf.input.move", "dnf.fixture.move"] {
        r.deferred_action(
            kind.strip_prefix("dnf.").unwrap(),
            "1.0",
            ActionCapability {
                kind,
                scenes: WORLD,
                evidence: ActionEvidence::Observed,
                transport: "mock",
            },
            DeferredAction {
                holds_input: true,
                begin: MockDriver::start_move,
                stop: Some(MockDriver::stop_movement),
                poll: MockDriver::poll_move,
            },
        );
    }
    for (kind, evidence, begin) in [
        (
            "dnf.input.press_key",
            ActionEvidence::DispatchOnly,
            MockDriver::press_key as fn(&mut MockDriver, &Value) -> DriverResult<()>,
        ),
        (
            "dnf.input.press_binding",
            ActionEvidence::DispatchOnly,
            MockDriver::press_binding,
        ),
        (
            "dnf.input.tap_key",
            ActionEvidence::Observed,
            MockDriver::tap_key,
        ),
    ] {
        r.deferred_action(
            kind.strip_prefix("dnf.").unwrap(),
            "1.0",
            ActionCapability {
                kind,
                scenes: TOWN,
                evidence,
                transport: "mock",
            },
            DeferredAction {
                holds_input: true,
                begin,
                stop: Some(MockDriver::stop_key),
                poll: MockDriver::poll_key,
            },
        );
    }
    r.limits(
        Kind::Action,
        "input.press_key",
        "1.0",
        json!({"engineKeyIndex":{"const":1}}),
    );
    r.limits(
        Kind::Action,
        "input.press_binding",
        "1.0",
        json!({"bindingId":{"const":"I04"}}),
    );
    r.options(
        Kind::Action,
        "input.tap_key",
        "1.0",
        json!({"keys":["i","inventory"],"caseInsensitive":true}),
    );
    r.check_action_args("input.tap_key", "1.0", |args| {
        args["key"].as_str().is_some_and(|key| {
            key.eq_ignore_ascii_case("i") || key.eq_ignore_ascii_case("inventory")
        })
    });
}

impl MockDriver {
    fn tap_key(&mut self, args: &Value) -> DriverResult<()> {
        self.require_town()?;
        self.require_unblocked()?;
        // The publication changes the panel. Stopping the hold cannot roll that effect back.
        let mut outcome = self.set_inventory_open(!self.inventory);
        outcome.detail["key"] = args["key"].clone();
        self.hold_key(80, outcome);
        Ok(())
    }

    fn press_binding(&mut self, args: &Value) -> DriverResult<()> {
        self.press(parse(args["durationMs"].clone())?, true)
    }

    fn press_key(&mut self, args: &Value) -> DriverResult<()> {
        self.press(parse(args["durationMs"].clone())?, false)
    }

    fn press(&mut self, duration_ms: u32, by_binding: bool) -> DriverResult<()> {
        self.require_town()?;
        self.require_unblocked()?;
        let mut detail = json!({"engineKeyIndex":1,"scanCode":1});
        if by_binding {
            detail["binding"] = json!({"actionId":"I04","engineKeyIndex":1,"scanCode":1,"mode":0});
        }
        self.hold_key(
            duration_ms,
            ActionOutcome {
                status: ActionPhase::Dispatched,
                detail,
            },
        );
        Ok(())
    }

    fn hold_key(&mut self, duration_ms: u32, mut outcome: ActionOutcome) {
        outcome.detail["transport"] = json!("mock");
        outcome.detail["durationMs"] = json!(duration_ms);
        outcome.detail["keyPublished"] = json!(true);
        self.held_key = Some(HeldKey {
            outcome,
            until: Instant::now() + Duration::from_millis(duration_ms.into()),
            stop_requested: false,
        });
    }

    fn stop_key(&mut self) -> bool {
        let Some(held) = &mut self.held_key else {
            return false;
        };
        if Instant::now() >= held.until {
            return false;
        }
        held.stop_requested = true;
        true
    }

    fn poll_key(&mut self) -> Option<DriverResult<ActionOutcome>> {
        let held = self.held_key.as_ref()?;
        if !held.stop_requested && Instant::now() < held.until {
            return None;
        }
        let HeldKey {
            mut outcome,
            stop_requested,
            ..
        } = self.held_key.take()?;
        if stop_requested {
            outcome.detail["stopRequested"] = json!(true);
        }
        outcome.detail["releaseInterrupted"] = json!(stop_requested);
        outcome.detail["released"] = json!(true);
        Some(Ok(outcome))
    }

    fn start_move(&mut self, args: &Value) -> DriverResult<()> {
        self.world_character()?;
        self.require_unblocked()?;
        let Motion {
            direction,
            duration_ms,
            gait,
        } = parse(args.clone())?;
        let movement = self.prepare_movement(direction, duration_ms, gait)?;
        self.motion_event("actor.movement_started");
        self.movement = Some(movement);
        Ok(())
    }

    fn poll_move(&mut self) -> Option<DriverResult<ActionOutcome>> {
        let movement = self.movement.as_ref()?;
        if movement.stopped_at.is_none()
            && movement.started.elapsed() < Duration::from_millis(movement.duration_ms.into())
        {
            return None;
        }
        let movement = self.movement.take().unwrap();
        Some(Ok(self.finish_movement(movement)))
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
                Some(DUNGEON_ID),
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

    fn prepare_movement(
        &self,
        direction: Direction,
        duration_ms: u32,
        gait: MovementGait,
    ) -> DriverResult<Movement> {
        if gait == MovementGait::Run
            && (!matches!(self.navigation, Some(NavigationFixture::Dungeon(_)))
                || direction.axes().0 == 0)
        {
            return Err(DriverError::new(
                "invalid_params",
                "Running requires a horizontal direction in a dungeon",
            ));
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
        outcome.detail["released"] = json!(true);
        outcome.detail["keyPublished"] = json!(true);
        outcome.detail["gait"] = json!(movement.gait);
        outcome.detail["actualGait"] = json!(movement.gait);
        if let Some(held) = movement.stopped_at {
            outcome.detail["stopRequested"] = json!(true);
            outcome.detail["heldMs"] = json!(held.as_millis());
        }
        let mut learned_layout = None;
        if let Some(navigation) = &mut self.navigation {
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
                        run.enemies =
                            enemies::RoomEnemies::new(self.instance, self.last_room_visit);
                        // The same run and hotbar keep their cooldown ownership across rooms.
                        (
                            "scene.room_changed",
                            json!({"scene":"dungeon","character":self.character,"runId":run.id,"dungeonId":DUNGEON_ID,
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

    pub(super) fn position_at(&self, start: &Position, elapsed: Duration) -> Position {
        let elapsed_ms = elapsed
            .min(self.stopped_at.unwrap_or(elapsed))
            .as_secs_f64()
            * 1_000.0;
        let distance = elapsed_ms.min(f64::from(self.duration_ms)) / 10.0;
        let (x, y) = self.direction.axes();
        let horizontal_speed = if self.gait == MovementGait::Run {
            2.0
        } else {
            1.0
        };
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
    fn movement_defaults_to_walk_and_uses_both_axes_until_stopped() {
        let args = json!({"direction":"right","durationMs":120});
        let walk: Motion = parse(args.clone()).unwrap();
        assert_eq!(walk.gait, MovementGait::Walk);
        assert_eq!(json!(walk), args);
        let Motion {
            direction,
            duration_ms,
            gait,
        } = parse(json!({
            "direction":"down_left","durationMs":120,"gait":"run"
        }))
        .unwrap();
        let mut movement = Movement::new(direction, duration_ms, gait).unwrap();
        let start = Position { x: 80.0, y: 80.0 };
        movement.stopped_at = Some(Duration::from_millis(60));
        let end = movement.position_at(&start, Duration::from_millis(120));
        assert_eq!((end.x, end.y), (68.0, 86.0));
    }

    #[test]
    fn releasing_movement_uses_the_stop_instant_and_consumes_the_hold_once() {
        let mut d = MockDriver::default();
        d.load_character("Fixture".into()).unwrap();
        d.start_move(&json!({"direction":"right","durationMs":2000}))
            .unwrap();
        let start = Instant::now() - Duration::from_millis(100);
        d.movement.as_mut().unwrap().started = start;
        let mid = d.snapshot(start + Duration::from_millis(50));
        assert_eq!(mid.position.as_ref().unwrap().x, 5.0);
        assert_eq!(mid.details["actor_motion"]["moving"], true);
        assert!(d.stop_movement());
        let stopped = d.snapshot(start + Duration::from_secs(3)).position.unwrap();
        let outcome = d.poll_move().unwrap().unwrap();
        assert_eq!(outcome.detail["to"], json!(stopped));
        assert_eq!(outcome.detail["released"], true);
        assert_eq!(outcome.detail["stopRequested"], true);
        assert!(d.poll_move().is_none());
        assert!(!d.stop_movement());
    }

    #[test]
    fn natural_key_release_cannot_be_stopped_or_replayed() {
        let mut d = MockDriver::default();
        d.load_character("Fixture".into()).unwrap();
        d.press_binding(&json!({"bindingId":"I04","durationMs":2000}))
            .unwrap();
        assert!(d.poll_key().is_none());
        d.held_key.as_mut().unwrap().until = Instant::now();
        assert!(!d.stop_key());
        let outcome = d.poll_key().unwrap().unwrap();
        assert_eq!(outcome.detail["binding"]["actionId"], "I04");
        assert_eq!(outcome.detail["releaseInterrupted"], false);
        assert_eq!(outcome.detail["released"], true);
        assert!(d.poll_key().is_none());
    }

    #[test]
    fn room_changes_retain_cast_origin_and_replace_enemies_on_each_visit() {
        let mut d = MockDriver::default();
        d.load_character("Fixture".into()).unwrap();
        let cross = |d: &mut MockDriver, direction| {
            let movement = Movement::new(direction, 500, MovementGait::Walk).unwrap();
            let result = d.finish_movement(movement);
            assert_eq!(result.detail["released"], true);
            assert!(result.detail.get("stopRequested").is_none());
        };
        d.navigate("town").unwrap();
        cross(&mut d, Direction::Up);
        assert_eq!(d.snapshot(Instant::now()).details["town_area_id"], 1);
        assert!(d.poll().iter().any(|e| e.kind == "scene.town_area_changed"));
        d.navigate("dungeon").unwrap();
        let first = d.poll();
        let enemy = first
            .iter()
            .find(|e| e.kind == enemies::CHANGED)
            .unwrap()
            .data["enemies"][0]["enemyId"]
            .clone();
        let cast = d.cast(0).unwrap();
        d.action_completed("cast-room-1", &cast);
        cross(&mut d, Direction::Up);
        let state = d.snapshot(Instant::now());
        assert_eq!(state.details["map_index"], 901);
        assert_eq!(state.details["dungeon_room_visit_id"], 2);
        let events = d.poll();
        assert!(events.iter().any(|e| e.kind == "scene.room_changed"));
        assert!(events.iter().any(|e| e.kind == DUNGEON_MAP_CHANGED));
        d.advance_cooldowns(Instant::now() + COOLDOWN);
        let events = d.poll();
        assert_eq!(events.len(), 1);
        let end = &events[0];
        assert_eq!(end.kind, "skill.cooldown_ended");
        assert_eq!(end.data["actionId"], "cast-room-1");
        assert_eq!(end.data["mapIndex"], 900);
        assert_eq!(end.data["runId"], 1);
        cross(&mut d, Direction::Down);
        let events = d.poll();
        assert!(!events.iter().any(|e| e.kind == DUNGEON_MAP_CHANGED));
        let room = events.iter().find(|e| e.kind == enemies::CHANGED).unwrap();
        assert_eq!(room.data["mapIndex"], 900);
        assert_eq!(room.data["visitId"], 3);
        assert_ne!(room.data["enemies"][0]["enemyId"], enemy);
        d.cast(0).unwrap();
        d.navigate("dungeon").unwrap();
        d.advance_cooldowns(Instant::now() + COOLDOWN);
        assert!(!d.poll().iter().any(|e| e.kind == "skill.cooldown_ended"));
    }

    #[test]
    fn tap_publishes_once_before_release_and_stop_never_reverses_effect() {
        let mut d = MockDriver::default();
        d.load_character("Fixture".into()).unwrap();
        d.tap_key(&json!({"key":"inventory"})).unwrap();
        assert!(d.inventory);
        let held = d.held_key.as_ref().unwrap();
        assert_eq!(held.outcome.detail["durationMs"], 80);
        d.held_key.as_mut().unwrap().until = Instant::now() + Duration::from_secs(1);
        assert!(d.stop_key());
        let outcome = d.poll_key().unwrap().unwrap();
        assert_eq!(outcome.detail["releaseInterrupted"], true);
        assert_eq!(outcome.detail["released"], true);
        assert!(d.inventory);
        assert_eq!(
            d.poll()
                .iter()
                .filter(|e| e.kind == "ui.panel_opened")
                .count(),
            1
        );
    }
}
