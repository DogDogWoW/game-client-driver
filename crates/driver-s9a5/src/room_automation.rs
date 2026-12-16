use crate::{
    action_binding,
    client_log::ClientLog, direct_room_move,
    keyboard, native,
    room_enemies::{self, CombatSample, EnemyStatus},
    room_gates::{self, Gate},
    room_test, training,
    roster::Binding,
    town_move, window_thread,
    world::{self, DungeonCell},
};
use driver_dnf::{ApiVersion, Direction, DriverError, DriverResult, Extension, Position};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const ROOM: &str = "s9a5.room";
pub(crate) const CLEAR: &str = "s9a5.clear_room";
pub(crate) const DAMAGE: &str = "s9a5.damage_monsters";
pub(crate) const MOVE: &str = "s9a5.move_room";
pub(crate) const OPERATION: &str = "s9a5.room_operation";

pub(crate) fn supported() -> bool {
    room_enemies::supported()
        && room_gates::supported()
        && keyboard::supported()
        && action_binding::supported()
}

pub(crate) fn extensions() -> Vec<Extension> {
    let make = |name: &str, params, required| Extension {
        name: name.to_owned(),
        version: ApiVersion::V1,
        params,
        result: json!({"type":"object","required":required}),
    };
    let start = |mut properties: Value| {
        properties["visitId"] = json!({"type":"integer","minimum":1});
        properties["timeoutMs"] = json!({"type":"integer","minimum":1,"maximum":120000});
        json!({"type":"object","additionalProperties":false,"properties":properties})
    };
    let receipt = json!(["operationId", "status", "from"]);
    let test_room = room_test::enabled();
    let mut move_properties = json!({"direction":{"enum":["left","right","up","down"]}});
    if test_room && direct_room_move::supported() {
        move_properties["direct"] = json!({"type":"boolean","default":false});
    }
    let mut room = make(
        ROOM,
        json!({"type":"object","additionalProperties":false}),
        json!(["room", "player", "enemies", "exits"]),
    );
    if test_room {
        room.result["properties"] = json!({"scriptedEnemies":{"type":"array"}});
    }
    let mut extensions = vec![
        room,
        make(
            MOVE,
            start(move_properties),
            receipt.clone(),
        ),
        make(
            OPERATION,
            json!({"type":"object","additionalProperties":false,"required":["operationId"],
            "properties":{"operationId":{"type":"integer","minimum":1},"cancel":{"type":"boolean"}}}),
            receipt.clone(),
        ),
    ];
    if test_room {
        extensions.push(make(CLEAR, start(json!({})), receipt.clone()));
        let mut params = start(
            json!({"damage":{"type":"integer","minimum":1},"kill":{"const":true},
            "includeScripted":{"type":"boolean","default":false},
            "monsterUids":{"type":"array","minItems":1,"maxItems":2048,"uniqueItems":true,"items":{"type":"integer","minimum":1}}}),
        );
        params["oneOf"] = json!([{"required":["damage"]},{"required":["kill"]}]);
        params["if"] = json!({"required":["includeScripted"],"properties":{"includeScripted":{"const":true}}});
        params["then"] = json!({"required":["damage","monsterUids"]});
        extensions.push(make(DAMAGE, params, receipt));
    }
    extensions
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Room {
    dungeon: u32,
    visit: u64,
    cell: DungeonCell,
}

impl Room {
    fn describe(self) -> Value {
        json!({"dungeonId":self.dungeon,"mapIndex":self.cell.map_index,"cell":[self.cell.x,self.cell.y],"visitId":self.visit})
    }
}

#[derive(Default)]
pub(crate) struct Automation {
    sequence: u64,
    current: Option<Job>,
    last_hop: Arc<Mutex<Option<(Room, Room)>>>,
}

struct Job {
    id: u64,
    from: Room,
    operation: &'static str,
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct Progress {
    alive: Option<usize>,
    target: Option<u32>,
    position: Option<Position>,
    outcome: Option<DriverResult<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    visit_id: Option<u64>,
    timeout_ms: Option<u32>,
    damage: Option<i64>,
    kill: Option<bool>,
    monster_uids: Option<Vec<u32>>,
    include_scripted: Option<bool>,
    direction: Option<Direction>,
    #[serde(default)]
    direct: bool,
}

impl Start {
    fn scripted_damage(&self, name: &str) -> DriverResult<bool> {
        let requested = self.include_scripted == Some(true);
        if self.include_scripted.is_some() && name != DAMAGE {
            return Err(DriverError::new("invalid_params", "Only damage_monsters accepts includeScripted"));
        }
        if requested && (!self.damage.is_some_and(|amount| amount > 0)
            || self.kill.is_some()
            || !self.monster_uids.as_ref().is_some_and(|uids| !uids.is_empty()))
        {
            return Err(DriverError::new(
                "invalid_params",
                "includeScripted requires positive damage and explicit monsterUids",
            ));
        }
        Ok(requested)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Status {
    operation_id: u64,
    #[serde(default)]
    cancel: bool,
}

enum Plan {
    Damage {
        damage: Option<i64>,
        targets: BTreeSet<u32>,
        scripted_targets: BTreeSet<u32>,
        clear_room: bool,
    },
    Move { gate: Gate, direct: bool },
}

impl Automation {
    pub(crate) fn running(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|job| job.progress.lock().unwrap().outcome.is_none())
    }

    pub(crate) fn cancel(&self) {
        if let Some(job) = &self.current {
            job.cancel.store(true, Ordering::Release);
        }
    }

    pub(crate) fn status(&self, params: Value) -> DriverResult<Value> {
        let params: Status = decode(params)?;
        let job = self
            .current
            .as_ref()
            .filter(|job| job.id == params.operation_id)
            .ok_or_else(|| {
                DriverError::new(
                    "unknown_operation",
                    "The room operation is not current in this instance",
                )
            })?;
        if params.cancel {
            self.cancel();
        }
        Ok(job.describe())
    }

    pub(crate) fn start(
        &mut self,
        name: &str,
        log: &mut ClientLog,
        binding: Binding,
        params: Value,
    ) -> DriverResult<Value> {
        if self.running() {
            return Err(busy());
        }
        let params: Start = decode(params)?;
        let include_scripted = params.scripted_damage(name)?;
        let moving = name == MOVE;
        if (!moving || params.direct) && !room_test::enabled() {
            return Err(DriverError::new(
                "test_room_disabled",
                "Direct room test operations require an enabled local S9A5 debug client",
            ));
        }
        if (name != DAMAGE
            && (params.damage.is_some() || params.kill.is_some() || params.monster_uids.is_some()))
            || (!moving && (params.direction.is_some() || params.direct))
        {
            return Err(DriverError::new(
                "invalid_params",
                "The selected room operation does not use these parameters",
            ));
        }
        if params.direct && !direct_room_move::supported() {
            return Err(DriverError::new("unsupported", "The native move request is unverified"));
        }
        let timeout = params.timeout_ms.unwrap_or(20000);
        if !(1..=120000).contains(&timeout) {
            return Err(DriverError::new(
                "invalid_params",
                "timeoutMs must be from 1 to 120000",
            ));
        }
        let (from, combat, gates) = ready_frame(log, binding, moving, include_scripted)?;
        if params.visit_id.is_some_and(|visit| visit != from.visit) {
            return Err(changed());
        }
        check_playable(log, &combat)?;
        let plan = if let Some(gates) = gates {
            let previous = self
                .last_hop
                .lock()
                .unwrap()
                .filter(|(_, to)| *to == from)
                .map(|(room, _)| [room.cell.x, room.cell.y]);
            let gate = choose_gate(gates, params.direction.as_ref(), previous)?;
            if params.direct {
                check_room_cleared(&combat)?;
            }
            Plan::Move { gate, direct: params.direct }
        } else {
            let damage = match (name, params.damage, params.kill) {
                (CLEAR, None, None) | (DAMAGE, None, Some(true)) => None,
                (DAMAGE, Some(amount), None) if amount > 0 => Some(amount),
                _ => {
                    return Err(DriverError::new(
                        "invalid_params",
                        "Set a positive damage value or kill:true",
                    ))
                }
            };
            let alive: BTreeSet<_> = combat
                .enemies
                .iter()
                .filter(|enemy| enemy.status == EnemyStatus::Alive)
                .map(|enemy| enemy.uid)
                .collect();
            let mut scripted_targets: BTreeSet<_> = combat.scripted_enemies.iter()
                .filter(|enemy| enemy.status == EnemyStatus::Alive)
                .map(|enemy| enemy.uid).collect();
            let targets = if let Some(uids) = params.monster_uids {
                let count = uids.len();
                let targets: BTreeSet<_> = uids.into_iter().collect();
                if count == 0 || count != targets.len()
                    || targets.iter().any(|uid| !alive.contains(uid) && !scripted_targets.contains(uid))
                {
                    return Err(DriverError::new(
                        "invalid_monster_selection",
                        "Every UID must identify a distinct living enemy in the current room",
                    ));
                }
                targets
            } else {
                alive
            };
            scripted_targets.retain(|uid| targets.contains(uid));
            Plan::Damage {
                damage,
                targets,
                scripted_targets,
                clear_room: name == CLEAR,
            }
        };
        let observer = log.room_observer().ok_or_else(unavailable)?;
        let job = Job {
            id: self.sequence + 1,
            from,
            operation: if moving {
                "move"
            } else if name == CLEAR {
                "clear"
            } else {
                "damage"
            },
            progress: Arc::new(Mutex::new(Progress::default())),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let mut worker = Worker {
            from,
            binding,
            observer,
            progress: Arc::clone(&job.progress),
            cancel: Arc::clone(&job.cancel),
            deadline: Instant::now() + Duration::from_millis(timeout.into()),
        };
        let last_hop = Arc::clone(&self.last_hop);
        thread::Builder::new().name("s9a5-room".into()).spawn(move || {
            let result = match plan {
                Plan::Damage { damage, targets, scripted_targets, clear_room } => {
                    worker.damage(damage, targets, scripted_targets, clear_room)
                }
                Plan::Move { gate, direct } => worker.move_room(&gate, direct).map(|to| {
                    *last_hop.lock().unwrap() = Some((from, to));
                    let transport = if direct { "native_room_request" } else { "native_key_frame" };
                    json!({"to":to.describe(),"direction":gate.direction,"evidence":"native_room_and_load_ack","transport":transport})
                }),
            };
            worker.progress.lock().unwrap().outcome = Some(result);
        }).map_err(|error| DriverError::new("worker_unavailable", error.to_string()))?;
        self.sequence = job.id;
        let initial = job.describe();
        self.current = Some(job);
        Ok(initial)
    }
}

impl Job {
    fn describe(&self) -> Value {
        let progress = self.progress.lock().unwrap();
        let mut receipt = json!({"operationId":self.id,"operation":self.operation,"from":self.from.describe(),
            "aliveCount":progress.alive,"targetUid":progress.target,"position":progress.position,"status":"running"});
        match &progress.outcome {
            Some(Ok(result)) => {
                receipt["status"] = json!("observed");
                receipt["result"] = result.clone();
            }
            Some(Err(error)) => {
                receipt["status"] = json!(if error.code == "cancelled" {
                    "cancelled"
                } else {
                    "failed"
                });
                receipt["error"] = json!(error);
            }
            None => (),
        }
        receipt
    }
}

pub(crate) fn query(log: &mut ClientLog, binding: Binding, params: Value) -> DriverResult<Value> {
    if !params.as_object().is_some_and(|args| args.is_empty()) {
        return Err(DriverError::new(
            "invalid_params",
            "Expected an empty object",
        ));
    }
    let test_room = room_test::enabled();
    log.refresh();
    // The training scene has one cell and no room transfer gates. A missing
    // exit grid must not prevent a read-only sample of the training targets.
    let (room, combat, gates) = if let Some((training::DUNGEON, visit, false)) = log.room_progress() {
        let combat = window_thread::call(move || {
            let base = native::image().ok_or_else(unavailable)?;
            if world::room_index(base, binding) != Some(training::MAP) {
                return Err(changed());
            }
            room_enemies::training_sample(base, binding, test_room)
        })?;
        log.refresh();
        if combat.cell.map_index != training::MAP || log.room_progress() != Some((training::DUNGEON, visit, false)) {
            return Err(changed());
        }
        (Room { dungeon: training::DUNGEON, visit, cell: combat.cell }, combat, None)
    } else {
        ready_frame(log, binding, true, test_room)?
    };
    let exits: Vec<_> = gates.unwrap_or_default().iter().map(|gate| json!({"direction":gate.direction,"to":gate.to,"position":gate.position,
        "trigger":{"x":gate.trigger.x,"y":gate.trigger.y,"width":gate.trigger.width,"height":gate.trigger.height}})).collect();
    let mut result = json!({"room":room.describe(),"player":{"position":combat.player_position,"alive":combat.player_alive,"hp":combat.player_hp,"singlePlayer":combat.single_player},
        "enemies":combat.enemies,"exits":exits,"revivalWindow":combat.revival_window});
    if test_room && combat.single_player {
        result["scriptedEnemies"] = json!(combat.scripted_enemies);
    }
    Ok(result)
}

fn ready_frame(
    log: &mut ClientLog,
    binding: Binding,
    gates: bool,
    include_scripted: bool,
) -> DriverResult<(Room, CombatSample, Option<Vec<Gate>>)> {
    log.refresh();
    let (dungeon, visit, false) = log.room_progress().ok_or_else(unavailable)? else {
        return Err(unavailable());
    };
    let (combat, gates) = frame(binding, gates, include_scripted)?;
    log.refresh();
    if log.room_progress() != Some((dungeon, visit, false)) {
        return Err(changed());
    }
    Ok((
        Room {
            dungeon,
            visit,
            cell: combat.cell,
        },
        combat,
        gates,
    ))
}

fn frame(binding: Binding, gates: bool, include_scripted: bool) -> DriverResult<(CombatSample, Option<Vec<Gate>>)> {
    window_thread::call(move || {
        let base = native::image().ok_or_else(unavailable)?;
        let combat = room_enemies::sample(base, binding, include_scripted).ok_or_else(unavailable)?;
        let gates = if gates {
            Some(room_gates::sample(base, binding).ok_or_else(unavailable)?)
        } else {
            None
        };
        Ok((combat, gates))
    })
}

fn check_playable(log: &ClientLog, combat: &CombatSample) -> DriverResult<()> {
    if !combat.single_player {
        return Err(DriverError::new(
            "party_room",
            "Room automation requires a solo dungeon",
        ));
    }
    if !combat.player_alive {
        return Err(DriverError::new(
            "player_dead",
            "The player must be alive to operate in this room",
        ));
    }
    if log.room_input_blocked() {
        return Err(DriverError::new(
            "room_input_blocked",
            "Close the menu or finish the cutscene before room automation",
        ));
    }
    Ok(())
}

struct Worker {
    from: Room,
    observer: ClientLog,
    binding: Binding,
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
}

impl Worker {
    fn check(&mut self) -> DriverResult<(u64, bool)> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(DriverError::new(
                "cancelled",
                "The room operation was cancelled",
            ));
        }
        if Instant::now() >= self.deadline {
            return Err(DriverError::new(
                "room_timeout",
                "The room operation ended before its result could be observed",
            ));
        }
        self.observer.refresh();
        self.observer
            .room_progress()
            .filter(|&(dungeon, _, _)| dungeon == self.from.dungeon)
            .map(|(_, visit, loading)| (visit, loading))
            .ok_or_else(changed)
    }

    fn publish(&self, combat: &CombatSample, target: Option<u32>) {
        let mut progress = self.progress.lock().unwrap();
        progress.alive = Some(
            combat
                .enemies
                .iter()
                .filter(|enemy| enemy.status == EnemyStatus::Alive)
                .count(),
        );
        progress.target = target;
        progress.position = Some(combat.player_position.clone());
    }

    fn damage(
        &mut self,
        amount: Option<i64>,
        mut targets: BTreeSet<u32>,
        scripted_targets: BTreeSet<u32>,
        clear_room: bool,
    ) -> DriverResult<Value> {
        let mut hits = Vec::new();
        let mut killed = BTreeSet::new();
        let mut empty_once = false;
        self.observer.refresh();
        let settlement_marker = if clear_room {
            self.observer.room_settlement_marker()
        } else {
            None
        };
        self.observer.begin_room_death_batch();
        loop {
            let combat = self.current_combat()?;
            self.publish(&combat, targets.first().copied());
            if let Some(uid) = targets.pop_first() {
                check_playable(&self.observer, &combat)?;
                let scripted = scripted_targets.contains(&uid);
                let (before, after) = self.damage_one(uid, amount, scripted)?;
                let mut hit = json!({"uid":uid,"hpBefore":before,"hpAfter":after,"damage":before.saturating_sub(after).max(0)});
                if scripted {
                    hit["scripted"] = json!(true);
                } else if after == 0 {
                    killed.insert(uid);
                }
                hits.push(hit);
                empty_once = false;
                continue;
            }
            if clear_room {
                targets.extend(
                    combat
                        .enemies
                        .iter()
                        .filter(|enemy| enemy.status == EnemyStatus::Alive)
                        .map(|enemy| enemy.uid),
                );
                let empty = combat
                    .enemies
                    .iter()
                    .all(|enemy| enemy.status == EnemyStatus::Dead);
                if !empty || !empty_once {
                    empty_once = empty;
                    thread::sleep(Duration::from_millis(80));
                    continue;
                }
            }
            let remaining = combat
                .enemies
                .iter()
                .filter(|enemy| enemy.status == EnemyStatus::Alive)
                .count();
            // Zero HP can precede the native C39 acknowledgment by several frames.
            let confirmed_by_settlement = loop {
                let mut waiting = false;
                for &uid in &killed {
                    waiting |= !self.death_confirmed(uid)?;
                }
                if !waiting {
                    break false;
                }
                if self.observer.room_death_batch_confirmed(self.from.dungeon, self.from.visit, &killed) {
                    self.current_combat()?;
                    if self.observer.room_death_batch_confirmed(self.from.dungeon, self.from.visit, &killed) {
                        break false;
                    }
                }
                // Successful settlement proves the server cleared this room, even if the
                // client diagnostic stream lost a monster's individual death details.
                if settlement_marker.is_some_and(|marker| {
                    self.observer
                        .room_settled_after(self.from.dungeon, self.from.visit, marker)
                }) && self
                    .current_combat()?
                    .enemies
                    .iter()
                    .all(|enemy| enemy.status == EnemyStatus::Dead)
                {
                    for &uid in &killed {
                        self.death_confirmed(uid)?;
                    }
                    break true;
                }
                thread::sleep(Duration::from_millis(80));
                if self.check()? != (self.from.visit, false) {
                    return Err(changed());
                }
            };
            let evidence = if confirmed_by_settlement {
                "native_dungeon_settlement"
            } else if !killed.is_empty() {
                "native_monster_death_receipt"
            } else if !scripted_targets.is_empty() {
                "native_scripted_monster_hp"
            } else {
                "native_monster_hp"
            };
            return Ok(json!({"hits":hits,"killedUids":killed,"aliveCount":remaining,"evidence":evidence}));
        }
    }

    fn current_combat(&mut self) -> DriverResult<CombatSample> {
        if self.check()? != (self.from.visit, false) {
            return Err(changed());
        }
        let (combat, _) = frame(self.binding, false, false)?;
        if combat.cell != self.from.cell {
            return Err(changed());
        }
        Ok(combat)
    }

    fn death_confirmed(&self, uid: u32) -> DriverResult<bool> {
        match self.observer.room_death_confirmation(
            self.from.dungeon,
            self.from.cell.map_index,
            self.from.visit,
            uid,
        ) {
            Some(false) => Err(DriverError::new(
                "monster_death_rejected",
                format!("The server rejected the death report for monster {uid}"),
            )),
            confirmation => Ok(confirmation == Some(true)),
        }
    }

    fn damage_one(&mut self, uid: u32, amount: Option<i64>, scripted: bool) -> DriverResult<(i64, i64)> {
        let binding = self.binding;
        let origin = self.from.cell;
        let (before, expected) = window_thread::call(move || {
            let base = native::image().ok_or_else(unavailable)?;
            if scripted && !room_test::enabled() {
                return Err(DriverError::new("test_room_disabled", "Scripted damage requires an enabled local S9A5 debug client"));
            }
            let combat = room_enemies::sample(base, binding, scripted).ok_or_else(unavailable)?;
            if combat.cell != origin {
                return Err(changed());
            }
            if !combat.player_alive || !combat.single_player {
                return Err(DriverError::new(
                    "room_input_blocked",
                    "The local solo player can no longer operate in this room",
                ));
            }
            let (object, before, expected) = room_test::apply(base, &combat, uid, amount, scripted)?;
            if !scripted {
                return Ok((before, expected));
            }
            let observed = room_enemies::sample(base, binding, true).filter(|sample| sample.cell == origin)
                .and_then(|sample| sample.scripted_enemies.into_iter().find(|enemy| {
                    enemy.uid == uid && enemy.object == object && enemy.status == EnemyStatus::Alive
                }))
                .ok_or_else(|| DriverError::new("damage_unobserved", format!("Scripted monster {uid} could not be sampled after the update")))?;
            Ok((before, observed.hp))
        })?;
        if scripted {
            return Ok((before, expected));
        }
        let verification_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let current = self.current_combat()?;
            let enemy = current.enemies.iter().find(|enemy| enemy.uid == uid);
            let matched = if expected == 0 {
                self.death_confirmed(uid)?
                    || enemy.is_some_and(|enemy| enemy.status == EnemyStatus::Dead)
            } else {
                enemy
                    .is_some_and(|enemy| enemy.status == EnemyStatus::Alive && enemy.hp == expected)
            };
            if matched {
                return Ok((before, expected));
            }
            if Instant::now() >= verification_deadline {
                return Err(DriverError::new(
                    "damage_unobserved",
                    format!("Monster {uid} did not reach the requested HP"),
                ));
            }
            thread::sleep(Duration::from_millis(80));
        }
    }

    fn move_room(&mut self, gate: &Gate, direct: bool) -> DriverResult<Room> {
        let failures = self.observer.room_move_failures();
        let mut sent = false;
        loop {
            let (visit, loading) = self.check()?;
            if self.observer.room_move_failures() != failures {
                return Err(DriverError::new(
                    "move_rejected",
                    "The client reported a rejected room transition",
                ));
            }
            if loading || (sent && visit == self.from.visit) {
                thread::sleep(Duration::from_millis(80));
                continue;
            }
            if visit != self.from.visit {
                if visit != self.from.visit + 1 {
                    return Err(changed());
                }
                let binding = self.binding;
                let cell = window_thread::call(move || {
                    Ok(native::image().and_then(|base| world::dungeon_cell(base, binding)))
                })?;
                match cell {
                    Some(cell) if [cell.x, cell.y] == gate.to => {
                        return Ok(Room {
                            cell,
                            visit,
                            ..self.from
                        })
                    }
                    Some(cell) if cell != self.from.cell => return Err(changed()),
                    _ => thread::sleep(Duration::from_millis(80)),
                }
                continue;
            }
            let combat = match frame(self.binding, false, false) {
                Ok((combat, _)) => combat,
                Err(error) if error.code == "room_not_ready" => {
                    thread::sleep(Duration::from_millis(80));
                    continue;
                }
                Err(error) => return Err(error),
            };
            if combat.cell != self.from.cell {
                if self.check()? != (self.from.visit, false) {
                    continue;
                }
                return Err(changed());
            }
            self.publish(&combat, None);
            check_playable(&self.observer, &combat)?;
            if direct {
                self.request_room(gate)?;
                sent = true;
                continue;
            }
            let (direction, ms) = toward_gate(&combat.player_position, gate);
            if let Err(error) = self.walk(direction, ms) {
                if error.code != "room_changed" || self.check()? == (self.from.visit, false) {
                    return Err(error);
                }
            }
        }
    }

    fn request_room(&mut self, gate: &Gate) -> DriverResult<()> {
        if self.check()? != (self.from.visit, false) || self.observer.room_input_blocked() {
            return Err(changed());
        }
        let (binding, from, direction, target) = (self.binding, self.from.cell, gate.direction.clone(), gate.to);
        window_thread::call(move || {
            let base = native::image().ok_or_else(unavailable)?;
            let combat = room_enemies::sample(base, binding, false).filter(|sample| sample.cell == from)
                .ok_or_else(changed)?;
            if !room_test::enabled() || !combat.player_alive || !combat.single_player {
                return Err(changed());
            }
            check_room_cleared(&combat)?;
            direct_room_move::dispatch(binding, from, &direction, target)
        })
    }

    fn walk(&mut self, direction: Direction, ms: u32) -> DriverResult<()> {
        let (_, id) = town_move::walk_input(direction).ok_or_else(changed)?;
        self.input(id, ms)
    }

    fn input(&mut self, id: &str, ms: u32) -> DriverResult<()> {
        if self.check()? != (self.from.visit, false) {
            return Err(changed());
        }
        if self.observer.room_input_blocked() {
            return Err(DriverError::new(
                "room_input_blocked",
                "A menu or cutscene interrupted the operation",
            ));
        }
        keyboard::press_room_binding(id, ms, self.binding, self.from.cell).map(|_| ())
    }
}

fn choose_gate(
    gates: Vec<Gate>,
    direction: Option<&Direction>,
    previous: Option<[u32; 2]>,
) -> DriverResult<Gate> {
    if direction.is_some_and(|direction| {
        !matches!(
            direction,
            Direction::Left | Direction::Right | Direction::Up | Direction::Down
        )
    }) {
        return Err(DriverError::new(
            "invalid_params",
            "Use left, right, up or down for a room exit",
        ));
    }
    let mut gates = gates.into_iter();
    let selected = if let Some(direction) = direction {
        gates.find(|gate| &gate.direction == direction)
    } else {
        gates.find(|gate| Some(gate.to) != previous)
    };
    selected.ok_or_else(|| {
        DriverError::new(
            "no_exit",
            "No matching forward exit. Specify a direction to return to the previous room",
        )
    })
}

fn approach_ms(delta: f64, limit: u32) -> u32 {
    ((delta.abs() * 3.0) as u32).clamp(45, limit)
}

fn toward_gate(player: &Position, gate: &Gate) -> (Direction, u32) {
    let (dx, dy) = (gate.position.x - player.x, gate.position.y - player.y);
    let horizontal = matches!(gate.direction, Direction::Left | Direction::Right);
    let alignment = if horizontal {
        (dy, gate.trigger.height, Direction::Up, Direction::Down)
    } else {
        (dx, gate.trigger.width, Direction::Left, Direction::Right)
    };
    if alignment.0.abs() > (f64::from(alignment.1) / 4.0).clamp(5.0, 24.0) {
        let direction = if alignment.0 < 0.0 {
            alignment.2
        } else {
            alignment.3
        };
        return (direction, approach_ms(alignment.0, 320));
    }
    let parallel = if horizontal { dx } else { dy };
    (gate.direction.clone(), approach_ms(parallel, 380).max(110))
}

fn check_room_cleared(combat: &CombatSample) -> DriverResult<()> {
    if combat.enemies.iter().any(|enemy| enemy.status != EnemyStatus::Dead) {
        return Err(DriverError::new("room_not_cleared", "The current room still has unconfirmed enemies"));
    }
    Ok(())
}

fn decode<T: serde::de::DeserializeOwned>(params: Value) -> DriverResult<T> {
    serde_json::from_value(params)
        .map_err(|error| DriverError::new("invalid_params", error.to_string()))
}

fn changed() -> DriverError {
    DriverError::new(
        "room_changed",
        "The selected dungeon room changed before the operation finished",
    )
}

fn unavailable() -> DriverError {
    DriverError::new(
        "room_not_ready",
        "The native dungeon room and load confirmation are not both available",
    )
}

pub(crate) fn busy() -> DriverError {
    DriverError::new("room_busy", "A room operation is running in this instance")
}

#[cfg(test)]
mod tests {
    use super::{CLEAR, DAMAGE, MOVE, Start, decode};
    use serde_json::json;

    #[test]
    fn scripted_damage_requires_explicit_targets_and_a_positive_damage_amount() {
        for args in [
            json!({"includeScripted":true,"kill":true,"monsterUids":[42]}),
            json!({"includeScripted":true,"damage":1}),
            json!({"includeScripted":true,"damage":0,"monsterUids":[42]}),
            json!({"includeScripted":true,"damage":1,"monsterUids":[]}),
        ] {
            assert!(decode::<Start>(args).unwrap().scripted_damage(DAMAGE).is_err());
        }
        let explicit: Start = decode(json!({"includeScripted":true,"damage":1,"monsterUids":[42]})).unwrap();
        assert!(explicit.scripted_damage(DAMAGE).unwrap());
        assert!(explicit.scripted_damage(CLEAR).is_err());
        assert!(explicit.scripted_damage(MOVE).is_err());
        let regular: Start = decode(json!({"kill":true})).unwrap();
        assert!(!regular.scripted_damage(DAMAGE).unwrap());
    }
}
