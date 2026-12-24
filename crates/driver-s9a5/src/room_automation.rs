use crate::{
    action_binding,
    client_log::ClientLog,
    direct_room_move, keyboard, native,
    room_enemies::{self, CombatSample, EnemyStatus},
    room_gates::{self, Gate},
    room_test,
    roster::Binding,
    town_move, training, window_thread,
    world::{self, DungeonCell},
};
use dnf_native::{Direction, Position};
use driver_api::{ActionOutcome, ActionPhase, ActionWaker, DriverError, DriverResult};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) fn can_walk() -> bool {
    room_gates::supported() && keyboard::supported() && action_binding::supported()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Room {
    dungeon: u32,
    run: u64,
    visit: u64,
    cell: DungeonCell,
    actor: (usize, usize),
}

impl Room {
    fn describe(self) -> Value {
        json!({"dungeonId":self.dungeon,"runId":self.run,"mapIndex":self.cell.map_index,
            "cell":[self.cell.x,self.cell.y],"visitId":self.visit})
    }

    fn matches(&self, sample: &CombatSample) -> bool {
        self.cell == sample.cell && self.actor == (sample.player_object, sample.player_owner)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Request {
    expected_run_id: u64,
    expected_map_index: u32,
    expected_visit_id: u64,
    timeout_ms: Option<u32>,
}

impl Request {
    fn duration(&self) -> DriverResult<Duration> {
        let timeout = self.timeout_ms.unwrap_or(20_000);
        if !(1..=120_000).contains(&timeout)
            || self.expected_run_id == 0
            || self.expected_visit_id == 0
            || self.expected_map_index == 0
        {
            return Err(DriverError::new(
                "invalid_params",
                "Expected a room identity and timeoutMs from 1 to 120000",
            ));
        }
        Ok(Duration::from_millis(timeout.into()))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Targets {
    monster_uids: Option<Vec<u32>>,
    all_ordinary: Option<bool>,
}

impl Targets {
    pub(crate) fn validate(&self, scripted: bool) -> bool {
        match (&self.monster_uids, self.all_ordinary) {
            (None, Some(true)) => !scripted,
            (Some(ids), None) => {
                (1..=2048).contains(&ids.len())
                    && !ids.contains(&0)
                    && ids.iter().collect::<BTreeSet<_>>().len() == ids.len()
            }
            _ => false,
        }
    }
}

pub(crate) enum Command {
    Walk(Option<Direction>),
    QuickMove(Option<Direction>),
    Damage {
        amount: i64,
        targets: Targets,
        scripted: bool,
    },
    Kill(Targets),
    Clear,
}

impl Command {
    fn validate(&self) -> DriverResult<()> {
        let valid = match self {
            Self::Damage {
                amount,
                targets,
                scripted,
            } => *amount > 0 && targets.validate(*scripted),
            Self::Kill(targets) => targets.validate(false),
            Self::Clear => true,
            Self::Walk(direction) | Self::QuickMove(direction) => matches!(
                direction,
                None | Some(Direction::Left | Direction::Right | Direction::Up | Direction::Down)
            ),
        };
        if !valid {
            return Err(DriverError::new(
                "invalid_params",
                "Expected one explicit room target scope and a supported operation",
            ));
        }
        if !matches!(self, Self::Walk(_)) && !room_test::enabled() {
            return Err(disabled());
        }
        if matches!(self, Self::QuickMove(_)) && !direct_room_move::supported() {
            return Err(unavailable());
        }
        if matches!(self, Self::Walk(_)) && !can_walk() {
            return Err(unavailable());
        }
        Ok(())
    }
}

fn disabled() -> DriverError {
    DriverError::new(
        "test_room_disabled",
        "Room validation requires an enabled local S9A5 Debug client",
    )
}

#[derive(Default)]
pub(crate) struct Automation {
    current: Option<Job>,
    last_hop: Option<(Room, Room)>,
}

struct Job {
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    stop_requested: AtomicBool,
    completed: Arc<AtomicBool>,
    thread: thread::JoinHandle<DriverResult<Completion>>,
}

struct Completion {
    value: Value,
    hop: Option<(Room, Room)>,
}

#[derive(Default)]
struct Progress {
    from: Value,
    operation: &'static str,
    transport: &'static str,
    direction: Option<Direction>,
    target_room: Option<[u32; 2]>,
    alive: Option<usize>,
    target: Option<u32>,
    position: Option<Position>,
    planned: BTreeSet<u32>,
    submitted: BTreeSet<u32>,
    observed: BTreeSet<u32>,
    confirmed_deaths: BTreeSet<u32>,
    lethal_hits: BTreeSet<u32>,
    hits: Vec<Value>,
    direct_sent: bool,
    inputs: u32,
    last_input: Option<Value>,
    release_pending: bool,
    uncertain: bool,
}

impl Progress {
    fn snapshot(&self, stopping: bool) -> Value {
        let waiting: Vec<_> = self.submitted.difference(&self.observed).collect();
        let untouched: Vec<_> = self.planned.difference(&self.submitted).collect();
        let awaiting_death: Vec<_> = self
            .lethal_hits
            .difference(&self.confirmed_deaths)
            .collect();
        json!({"from":self.from,"targetCell":self.target_room,"aliveCount":self.alive,
            "operation":self.operation,"transport":self.transport,"direction":self.direction,
            "targetUid":self.target,"position":self.position,"stopRequested":stopping,
            "submittedUids":self.submitted,"observedUids":self.observed,"pendingUids":waiting,
            "notExecutedUids":untouched,"confirmedDeathUids":self.confirmed_deaths,
            "pendingDeathUids":awaiting_death,
            "hits":self.hits,"inputCount":self.inputs,"lastInput":self.last_input,
            "roomRequestSubmitted":self.direct_sent,"released":!self.release_pending,
            "dispatched":self.direct_sent || self.inputs != 0 || !self.submitted.is_empty()})
    }

    fn finish(&self, result: DriverResult<Completion>, stopping: bool) -> ActionOutcome {
        let mut detail = self.snapshot(stopping);
        let status = match result {
            Ok(done) => {
                detail["result"] = done.value;
                ActionPhase::Observed
            }
            Err(error) => {
                let partial =
                    self.uncertain || self.release_pending || detail["dispatched"] == true;
                detail["partial"] = json!(partial);
                detail["notExecuted"] = json!(!partial);
                let code = if partial {
                    if detail["dispatched"] == false {
                        detail.as_object_mut().unwrap().remove("dispatched");
                    }
                    "OUTCOME_UNKNOWN"
                } else if error.code == "cancelled" {
                    "ACTION_CANCELLED"
                } else if error.code.eq_ignore_ascii_case("OUTCOME_UNKNOWN") {
                    // Only a read callback was outstanding. The write guard
                    // is closed and no native operation crossed it.
                    "observation_unknown"
                } else {
                    &error.code
                };
                detail["code"] = json!(code);
                detail["reason"] = json!(error.code);
                detail["error"] = json!(error);
                if partial {
                    ActionPhase::Dispatched
                } else {
                    ActionPhase::Rejected
                }
            }
        };
        ActionOutcome { status, detail }
    }
}

impl Job {
    fn spawn(
        progress: Arc<Mutex<Progress>>,
        cancel: Arc<AtomicBool>,
        wake: Option<ActionWaker>,
        run: impl FnOnce(Arc<AtomicBool>) -> DriverResult<Completion> + Send + 'static,
    ) -> DriverResult<Self> {
        let completed = Arc::new(AtomicBool::new(false));
        let done = completed.clone();
        let stop = cancel.clone();
        let thread = thread::Builder::new()
            .name("s9a5-room".into())
            .spawn(move || {
                let result = run(stop.clone());
                // A claimed callback may outlive its reply deadline. Close the
                // write guard and publish completion before notifying the runtime.
                stop.store(true, Ordering::Release);
                done.store(true, Ordering::Release);
                if let Some(wake) = wake {
                    wake();
                }
                result
            })
            .map_err(|error| DriverError::new("worker_unavailable", error.to_string()))?;
        Ok(Self {
            progress,
            cancel,
            completed,
            thread,
            stop_requested: AtomicBool::new(false),
        })
    }

    fn ready(&self) -> bool {
        // A panicking worker still needs to be joined for its partial receipt.
        self.completed.load(Ordering::Acquire) || self.thread.is_finished()
    }
}

impl Automation {
    pub(crate) fn running(&self) -> bool {
        self.current.is_some()
    }

    pub(crate) fn cancel(&self) {
        if let Some(job) = &self.current {
            job.stop_requested.store(true, Ordering::Release);
            job.cancel.store(true, Ordering::Release);
            job.thread.thread().unpark();
        }
    }

    pub(crate) fn progress(&self) -> Option<Value> {
        let job = self.current.as_ref()?;
        Some(
            job.progress
                .lock()
                .ok()?
                .snapshot(job.stop_requested.load(Ordering::Acquire)),
        )
    }

    pub(crate) fn poll(&mut self) -> Option<ActionOutcome> {
        if !self.current.as_ref()?.ready() {
            return None;
        }
        let job = self.current.take()?;
        job.cancel.store(true, Ordering::Release);
        let result = job.thread.join().unwrap_or_else(|_| {
            let mut progress = job
                .progress
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            progress.uncertain = true;
            Err(DriverError::new(
                "worker_failed",
                "The room worker terminated unexpectedly",
            ))
        });
        if let Ok(Completion { hop: Some(hop), .. }) = &result {
            self.last_hop = Some(*hop);
        }
        let progress = job
            .progress
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Some(progress.finish(result, job.stop_requested.load(Ordering::Acquire)))
    }

    pub(crate) fn start(
        &mut self,
        log: &mut ClientLog,
        binding: Binding,
        request: Request,
        command: Command,
        wake: Option<ActionWaker>,
    ) -> DriverResult<()> {
        if self.running() {
            return Err(DriverError::new(
                "ACTION_BUSY",
                "A room operation is still pending",
            ));
        }
        let deadline = Instant::now() + request.duration()?;
        command.validate()?;
        log.refresh();
        let Some((dungeon, visit, false)) = log.room_progress() else {
            return Err(unavailable());
        };
        if visit != request.expected_visit_id || log.dungeon_run() != Some(request.expected_run_id)
        {
            return Err(changed());
        }
        let epoch = log.control_epoch();
        let mut observer = log.room_observer().ok_or_else(unavailable)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let (operation, transport) = match &command {
            Command::Walk(_) => ("move", "native_key_frame"),
            Command::QuickMove(_) => ("move", "native_room_request"),
            Command::Damage { .. } => ("damage", "native_monster_hp"),
            Command::Kill(_) => ("kill", "native_monster_hp"),
            Command::Clear => ("clear", "native_monster_hp"),
        };
        let progress = Arc::new(Mutex::new(Progress {
            operation,
            transport,
            from: json!({"dungeonId":dungeon,"runId":request.expected_run_id,
                "visitId":visit,"mapIndex":request.expected_map_index}),
            ..Progress::default()
        }));
        let previous = self.last_hop;
        let state = progress.clone();
        // The runtime owns the action ID, session and queued replacements.
        self.current = Some(Job::spawn(progress, cancel, wake, move |stop| {
            check_deadline(&stop, deadline)?;
            let moving = matches!(command, Command::Walk(_) | Command::QuickMove(_));
            let scripted = matches!(command, Command::Damage { scripted: true, .. });
            let (from, combat, gates) = ready_frame(&mut observer, binding, moving, scripted)?;
            if from.run != request.expected_run_id
                || from.visit != visit
                || from.cell.map_index != request.expected_map_index
                || observer.control_epoch() != epoch
            {
                return Err(changed());
            }
            check_playable(&observer, &combat)?;
            state.lock().unwrap().from = from.describe();
            let mut worker = Worker {
                from,
                binding,
                observer: Arc::new(Mutex::new(observer)),
                epoch,
                progress: state,
                cancel: stop.clone(),
                deadline,
            };
            worker.execute(command, combat, gates, previous)
        })?);
        Ok(())
    }
}

impl Drop for Automation {
    fn drop(&mut self) {
        self.cancel();
        if let Some(job) = self.current.take() {
            // Wake retry waits and let the bounded native input path release its own key.
            let _ = job.thread.join();
        }
    }
}

fn check_deadline(cancel: &AtomicBool, deadline: Instant) -> DriverResult<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(DriverError::new(
            "cancelled",
            "The room operation was stopped",
        ));
    }
    if Instant::now() >= deadline {
        return Err(DriverError::new(
            "room_timeout",
            "The room operation exceeded its deadline",
        ));
    }
    Ok(())
}

pub(crate) fn query(log: &mut ClientLog, binding: Binding) -> DriverResult<Value> {
    let test_room = room_test::enabled();
    log.refresh();
    let run = log.dungeon_run().ok_or_else(unavailable)?;
    // The training scene has one cell and no room transfer gates. A missing
    // exit grid must not prevent a read-only sample of the training targets.
    let (room, combat, gates) = if let Some((training::DUNGEON, visit, false)) = log.room_progress()
    {
        let combat = window_thread::call(move || {
            let base = native::image().ok_or_else(unavailable)?;
            if world::room_index(base, binding) != Some(training::MAP) {
                return Err(changed());
            }
            room_enemies::training_sample(base, binding, test_room)
        })?;
        log.refresh();
        if combat.cell.map_index != training::MAP
            || log.dungeon_run() != Some(run)
            || log.room_progress() != Some((training::DUNGEON, visit, false))
        {
            return Err(changed());
        }
        (
            Room {
                dungeon: training::DUNGEON,
                run,
                visit,
                cell: combat.cell,
                actor: (combat.player_object, combat.player_owner),
            },
            combat,
            Some(Vec::new()),
        )
    } else {
        ready_frame(log, binding, true, test_room)?
    };
    let exits = gates.map(|gates| gates.iter().map(|gate| json!({"direction":gate.direction,"to":gate.to,"position":gate.position,
        "trigger":{"x":gate.trigger.x,"y":gate.trigger.y,"width":gate.trigger.width,"height":gate.trigger.height}})).collect::<Vec<_>>());
    let mut result = json!({"room":room.describe(),"player":{"position":combat.player_position,"alive":combat.player_alive,"hp":combat.player_hp,"singlePlayer":combat.single_player},
        "enemies":combat.enemies,"exits":exits,"revivalWindow":combat.revival_window});
    if test_room && combat.single_player {
        result["scriptedEnemies"] = json!(combat.scripted_enemies);
        result["scriptedComplete"] = json!(combat.scripted_complete);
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
    let run = log.dungeon_run().ok_or_else(unavailable)?;
    let (dungeon, visit, false) = log.room_progress().ok_or_else(unavailable)? else {
        return Err(unavailable());
    };
    let (combat, gates) = frame(binding, gates, include_scripted)?;
    log.refresh();
    if log.dungeon_run() != Some(run) || log.room_progress() != Some((dungeon, visit, false)) {
        return Err(changed());
    }
    Ok((
        Room {
            dungeon,
            run,
            actor: (combat.player_object, combat.player_owner),
            visit,
            cell: combat.cell,
        },
        combat,
        gates,
    ))
}

fn frame(
    binding: Binding,
    gates: bool,
    include_scripted: bool,
) -> DriverResult<(CombatSample, Option<Vec<Gate>>)> {
    window_thread::call(move || {
        let base = native::image().ok_or_else(unavailable)?;
        let combat =
            room_enemies::sample(base, binding, include_scripted).ok_or_else(unavailable)?;
        let gates = if gates {
            room_gates::sample(base, binding)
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
    observer: Arc<Mutex<ClientLog>>,
    epoch: u64,
    binding: Binding,
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
}

// These checks run on the owning window thread. No nested native dispatch.
pub(crate) struct WalkGuard {
    from: Room,
    observer: Arc<Mutex<ClientLog>>,
    epoch: u64,
    stop: Arc<AtomicBool>,
    deadline: Instant,
}

impl WalkGuard {
    pub(crate) fn check(&self, actor: (usize, usize)) -> DriverResult<()> {
        if self.from.actor != actor {
            return Err(changed());
        }
        self.check_context()
    }

    fn check_context(&self) -> DriverResult<()> {
        check_deadline(&self.stop, self.deadline)?;
        let mut log = self.observer.lock().unwrap();
        log.refresh();
        if log.dungeon_run() != Some(self.from.run)
            || log.room_progress() != Some((self.from.dungeon, self.from.visit, false))
            || log.control_epoch() != self.epoch
            || log.room_input_blocked()
        {
            return Err(changed());
        }
        check_deadline(&self.stop, self.deadline)
    }
}

#[derive(Clone, Copy)]
struct EnemyTarget {
    object: usize,
    scripted: bool,
}

fn select_targets(
    combat: &CombatSample,
    scope: Targets,
    include_scripted: bool,
) -> DriverResult<BTreeMap<u32, EnemyTarget>> {
    if scope.all_ordinary == Some(true)
        && combat
            .enemies
            .iter()
            .any(|enemy| enemy.status == EnemyStatus::Unknown)
    {
        return Err(unavailable());
    }
    let mut alive = BTreeMap::new();
    for (enemies, scripted) in [(&combat.enemies, false), (&combat.scripted_enemies, true)] {
        if scripted && !include_scripted {
            continue;
        }
        for enemy in enemies.iter().filter(|e| e.status == EnemyStatus::Alive) {
            if alive
                .insert(
                    enemy.uid,
                    EnemyTarget {
                        object: enemy.object,
                        scripted,
                    },
                )
                .is_some()
            {
                return Err(changed());
            }
        }
    }
    if let Some(uids) = scope.monster_uids {
        let selected: BTreeSet<_> = uids.into_iter().collect();
        alive.retain(|uid, _| selected.contains(uid));
        if alive.len() != selected.len() {
            return Err(DriverError::new(
                "invalid_monster_selection",
                "Every UID must identify a distinct living enemy in this visit",
            ));
        }
    }
    Ok(alive)
}

impl Worker {
    fn execute(
        &mut self,
        command: Command,
        combat: CombatSample,
        gates: Option<Vec<Gate>>,
        previous: Option<(Room, Room)>,
    ) -> DriverResult<Completion> {
        self.publish(&combat, None);
        command.validate()?;
        let direct = matches!(command, Command::QuickMove(_));
        let (amount, scope, scripted, clear) = match command {
            Command::Walk(direction) | Command::QuickMove(direction) => {
                let back = previous
                    .filter(|(_, to)| *to == self.from)
                    .map(|(room, _)| [room.cell.x, room.cell.y]);
                let gate = choose_gate(gates.ok_or_else(unavailable)?, direction.as_ref(), back)?;
                {
                    let mut progress = self.progress.lock().unwrap();
                    progress.target_room = Some(gate.to);
                    progress.direction = Some(gate.direction.clone());
                }
                if direct {
                    check_room_cleared(&combat)?;
                }
                let to = self.move_room(&gate, direct)?;
                let transport = if direct {
                    "native_room_request"
                } else {
                    "native_key_frame"
                };
                return Ok(Completion {
                    value: json!({"to":to.describe(),"direction":gate.direction,
                        "evidence":"native_room_and_load_ack","transport":transport}),
                    hop: Some((self.from, to)),
                });
            }
            Command::Damage {
                amount,
                targets,
                scripted,
            } => (Some(amount), targets, scripted, false),
            Command::Kill(targets) => (None, targets, false, false),
            Command::Clear => (
                None,
                Targets {
                    monster_uids: None,
                    all_ordinary: Some(true),
                },
                false,
                true,
            ),
        };
        let targets = select_targets(&combat, scope, scripted)?;
        self.progress
            .lock()
            .unwrap()
            .planned
            .extend(targets.keys().copied());
        let value = self.damage(amount, targets, clear)?;
        Ok(Completion { value, hop: None })
    }

    fn check(&self) -> DriverResult<(u64, bool)> {
        check_deadline(&self.cancel, self.deadline)?;
        let mut observer = self.observer.lock().unwrap();
        observer.refresh();
        let (dungeon, visit, loading) = observer.room_progress().ok_or_else(changed)?;
        if observer.dungeon_run() != Some(self.from.run) || dungeon != self.from.dungeon {
            return Err(changed());
        }
        Ok((visit, loading))
    }

    fn pause(&self) {
        thread::park_timeout(
            Duration::from_millis(80).min(self.deadline.saturating_duration_since(Instant::now())),
        );
    }

    fn guard(&self) -> WalkGuard {
        WalkGuard {
            from: self.from,
            observer: self.observer.clone(),
            epoch: self.epoch,
            stop: self.cancel.clone(),
            deadline: self.deadline,
        }
    }

    // Capture only this operation. The last check runs inside the callback,
    // after any wait for the game thread and immediately before native submission.
    fn submit_guard(&self, uid: Option<u32>) -> impl FnOnce() -> DriverResult<()> + Send + 'static {
        let guard = self.guard();
        let progress = self.progress.clone();
        move || {
            guard.check_context()?;
            if uid.is_some_and(|uid| {
                guard
                    .observer
                    .lock()
                    .unwrap()
                    .room_death_confirmation(
                        guard.from.dungeon,
                        guard.from.cell.map_index,
                        guard.from.visit,
                        uid,
                    )
                    .is_some()
            }) {
                return Err(DriverError::new(
                    "enemy_changed",
                    "A previous death receipt already covers this UID",
                ));
            }
            if !room_test::enabled() {
                return Err(disabled());
            }
            let mut state = progress.lock().unwrap();
            check_deadline(&guard.stop, guard.deadline)?;
            if let Some(uid) = uid {
                if !state.submitted.insert(uid) {
                    return Err(changed());
                }
            } else {
                if state.direct_sent {
                    return Err(changed());
                }
                state.direct_sent = true;
            }
            Ok(())
        }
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
        mut targets: BTreeMap<u32, EnemyTarget>,
        clear_room: bool,
    ) -> DriverResult<Value> {
        let mut killed = BTreeSet::new();
        let mut scripted_hit = false;
        let mut empty_once = false;
        let settlement_marker = {
            let mut observer = self.observer.lock().unwrap();
            observer.refresh();
            observer.begin_room_death_batch();
            if clear_room {
                observer.room_settlement_marker()
            } else {
                None
            }
        };
        loop {
            let combat = self.current_combat()?;
            self.publish(&combat, targets.first_key_value().map(|(&id, _)| id));
            if let Some((uid, target)) = targets.pop_first() {
                check_playable(&self.observer.lock().unwrap(), &combat)?;
                let (before, after) = self.damage_one(uid, target, amount)?;
                let mut hit = json!({"uid":uid,"hpBefore":before,"hpAfter":after,"damage":before.saturating_sub(after).max(0)});
                if target.scripted {
                    hit["scripted"] = json!(true);
                    scripted_hit = true;
                } else if after == 0 {
                    killed.insert(uid);
                }
                let mut progress = self.progress.lock().unwrap();
                if after == 0 {
                    progress.lethal_hits.insert(uid);
                }
                progress.observed.insert(uid);
                progress.hits.push(hit);
                empty_once = false;
                continue;
            }
            if clear_room {
                // New waves are covered by clear only. A late frame still showing
                // an acknowledged monster must never cause a duplicate submission.
                {
                    let mut progress = self.progress.lock().unwrap();
                    for enemy in combat
                        .enemies
                        .iter()
                        .filter(|enemy| enemy.status == EnemyStatus::Alive)
                    {
                        if !progress.planned.contains(&enemy.uid) {
                            if progress.planned.len() >= 2048 {
                                return Err(changed());
                            }
                            progress.planned.insert(enemy.uid);
                            targets.insert(
                                enemy.uid,
                                EnemyTarget {
                                    object: enemy.object,
                                    scripted: false,
                                },
                            );
                        }
                    }
                }
                let empty = combat
                    .enemies
                    .iter()
                    .all(|enemy| enemy.status == EnemyStatus::Dead);
                if !empty || !empty_once {
                    empty_once = empty;
                    self.pause();
                    continue;
                }
            }
            let remaining = combat
                .enemies
                .iter()
                .filter(|enemy| enemy.status == EnemyStatus::Alive)
                .count();
            // Death acknowledgements and settlement prove different facts.
            // Never turn a missing UID into an individual death confirmation.
            let mut confirmed_by_batch = false;
            let confirmed_by_settlement = loop {
                let mut waiting = false;
                for &uid in &killed {
                    waiting |= !self.death_confirmed(uid)?;
                }
                if !waiting {
                    break false;
                }
                if self.batch_confirmed(&killed) {
                    self.current_combat()?;
                    if self.batch_confirmed(&killed) {
                        confirmed_by_batch = true;
                        break false;
                    }
                }
                let settled = settlement_marker.is_some_and(|marker| {
                    self.observer.lock().unwrap().room_settled_after(
                        self.from.dungeon,
                        self.from.visit,
                        marker,
                    )
                });
                if settled
                    && self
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
                self.pause();
                if self.check()? != (self.from.visit, false) {
                    return Err(changed());
                }
            };
            let evidence = if confirmed_by_settlement {
                "native_dungeon_settlement"
            } else if confirmed_by_batch {
                "native_monster_death_batch"
            } else if !killed.is_empty() {
                "native_monster_death_receipt"
            } else if clear_room {
                "native_room_empty_twice"
            } else if scripted_hit {
                "native_scripted_monster_hp"
            } else {
                "native_monster_hp"
            };
            return Ok(
                json!({"killedUids":killed,"aliveCount":remaining,"evidence":evidence,
                "emptyTwice":clear_room,"deathBatchConfirmed":confirmed_by_batch,
                "settlementConfirmed":confirmed_by_settlement}),
            );
        }
    }

    fn current_combat(&self) -> DriverResult<CombatSample> {
        if self.check()? != (self.from.visit, false) {
            return Err(changed());
        }
        let (combat, _) = frame(self.binding, false, false)?;
        if !self.from.matches(&combat) || self.check()? != (self.from.visit, false) {
            return Err(changed());
        }
        Ok(combat)
    }

    fn batch_confirmed(&self, killed: &BTreeSet<u32>) -> bool {
        self.observer.lock().unwrap().room_death_batch_confirmed(
            self.from.dungeon,
            self.from.visit,
            killed,
        )
    }

    fn death_confirmed(&self, uid: u32) -> DriverResult<bool> {
        match self.observer.lock().unwrap().room_death_confirmation(
            self.from.dungeon,
            self.from.cell.map_index,
            self.from.visit,
            uid,
        ) {
            Some(false) => Err(DriverError::new(
                "monster_death_rejected",
                format!("The server rejected the death report for monster {uid}"),
            )),
            Some(true) => {
                self.progress.lock().unwrap().confirmed_deaths.insert(uid);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn damage_one(
        &self,
        uid: u32,
        target: EnemyTarget,
        amount: Option<i64>,
    ) -> DriverResult<(i64, i64)> {
        let binding = self.binding;
        let origin = self.from;
        let guard = self.submit_guard(Some(uid));
        let (before, expected) = window_thread::call(move || {
            let base = native::image().ok_or_else(unavailable)?;
            if !room_test::enabled() {
                return Err(disabled());
            }
            let combat =
                room_enemies::sample(base, binding, target.scripted).ok_or_else(unavailable)?;
            if !origin.matches(&combat) || !combat.player_alive || !combat.single_player {
                return Err(changed());
            }
            let enemies = if target.scripted {
                &combat.scripted_enemies
            } else {
                &combat.enemies
            };
            if !enemies
                .iter()
                .any(|enemy| enemy.uid == uid && enemy.object == target.object)
            {
                return Err(changed());
            }
            let (object, before, expected) =
                room_test::apply(base, &combat, uid, amount, target.scripted, guard)?;
            if !target.scripted {
                return Ok((before, expected));
            }
            let observed = room_enemies::sample(base, binding, true)
                .filter(|sample| origin.matches(sample))
                .and_then(|sample| {
                    sample.scripted_enemies.into_iter().find(|enemy| {
                        enemy.uid == uid
                            && enemy.object == object
                            && enemy.status == EnemyStatus::Alive
                            && enemy.hp == expected
                    })
                })
                .ok_or_else(|| {
                    DriverError::new(
                        "damage_unobserved",
                        format!("The requested HP of scripted monster {uid} was not observed"),
                    )
                })?;
            Ok((before, observed.hp))
        })?;
        if target.scripted {
            return Ok((before, expected));
        }
        let verification_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let current = self.current_combat()?;
            let enemy = current.enemies.iter().find(|enemy| enemy.uid == uid);
            if enemy.is_some_and(|enemy| enemy.object != target.object) {
                return Err(changed());
            }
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
            self.pause();
        }
    }

    fn move_room(&self, gate: &Gate, direct: bool) -> DriverResult<Room> {
        let failures = self.observer.lock().unwrap().room_move_failures();
        let mut sent = false;
        loop {
            let (visit, loading) = self.check()?;
            if self.observer.lock().unwrap().room_move_failures() != failures {
                return Err(DriverError::new(
                    "move_rejected",
                    "The client reported a rejected room transition",
                ));
            }
            if loading || (sent && visit == self.from.visit) {
                self.pause();
                continue;
            }
            if visit != self.from.visit {
                if visit != self.from.visit + 1
                    || (!sent && self.progress.lock().unwrap().inputs == 0)
                {
                    return Err(changed());
                }
                let (binding, actor) = (self.binding, self.from.actor);
                let cell = window_thread::call(move || {
                    let base = native::image().ok_or_else(unavailable)?;
                    if world::player_actor(base) != Some(actor) {
                        return Err(changed());
                    }
                    Ok(world::dungeon_cell(base, binding))
                })?;
                match cell {
                    Some(cell) if [cell.x, cell.y] == gate.to => {
                        if self.check()? != (visit, false) {
                            return Err(changed());
                        }
                        return Ok(Room {
                            cell,
                            visit,
                            ..self.from
                        });
                    }
                    Some(cell) if cell != self.from.cell => return Err(changed()),
                    _ => self.pause(),
                }
                continue;
            }
            let (combat, exits) = match frame(self.binding, !direct, false) {
                Ok(sample) => sample,
                Err(error) if error.code == "room_not_ready" => {
                    self.pause();
                    continue;
                }
                Err(error) => return Err(error),
            };
            if self.check()? != (self.from.visit, false) {
                continue;
            }
            if !self.from.matches(&combat) {
                return Err(changed());
            }
            self.publish(&combat, None);
            {
                let observer = self.observer.lock().unwrap();
                check_playable(&observer, &combat)?;
                if observer.control_epoch() != self.epoch {
                    return Err(changed());
                }
            }
            if direct {
                self.request_room(gate)?;
                sent = true;
                continue;
            }
            let exit = exits
                .and_then(|rows| {
                    rows.into_iter()
                        .find(|exit| exit.direction == gate.direction && exit.to == gate.to)
                })
                .ok_or_else(changed)?;
            let (direction, ms) = toward_gate(&combat.player_position, &exit);
            if let Err(error) = self.walk(direction, ms) {
                if error.code != "room_changed" || self.check()? == (self.from.visit, false) {
                    return Err(error);
                }
            }
        }
    }

    fn request_room(&self, gate: &Gate) -> DriverResult<()> {
        let (binding, from, direction, target) =
            (self.binding, self.from, gate.direction.clone(), gate.to);
        let guard = self.submit_guard(None);
        window_thread::call(move || {
            let base = native::image().ok_or_else(unavailable)?;
            let combat = room_enemies::sample(base, binding, false)
                .filter(|sample| from.matches(sample))
                .ok_or_else(changed)?;
            if !room_test::enabled() || !combat.player_alive || !combat.single_player {
                return Err(changed());
            }
            check_room_cleared(&combat)?;
            direct_room_move::dispatch(binding, from.cell, &direction, target, guard)
        })
    }

    fn walk(&self, direction: Direction, ms: u32) -> DriverResult<()> {
        let (_, id) = town_move::walk_input(direction).ok_or_else(changed)?;
        if self.check()? != (self.from.visit, false) {
            return Err(changed());
        }
        {
            let log = self.observer.lock().unwrap();
            if log.control_epoch() != self.epoch || log.room_input_blocked() {
                return Err(changed());
            }
        }
        let remaining = self
            .deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        let ms = remaining.min(u128::from(ms)) as u32;
        if ms == 0 {
            return Err(DriverError::new(
                "room_timeout",
                "No time left to hold input",
            ));
        }
        self.progress.lock().unwrap().release_pending = true;
        let result = keyboard::press_room_binding(
            id,
            ms,
            self.binding,
            self.from.cell,
            self.cancel.clone(),
            Some(self.guard()),
        );
        let mut state = self.progress.lock().unwrap();
        match result {
            Ok(outcome) => {
                state.release_pending = outcome.detail["released"] != true;
                let published =
                    outcome.detail["keyPublished"] == true || outcome.detail["dispatched"] == true;
                if published {
                    state.inputs += 1;
                }
                let interrupted = outcome.detail["partial"] == true
                    || outcome.detail["code"] == "OUTCOME_UNKNOWN";
                state.uncertain |= interrupted;
                state.last_input = Some(outcome.detail);
                if state.release_pending || interrupted {
                    return Err(DriverError::new(
                        "OUTCOME_UNKNOWN",
                        "Room movement input was not fully confirmed",
                    ));
                }
                if !published && self.cancel.load(Ordering::Acquire) {
                    return Err(DriverError::new(
                        "cancelled",
                        "Room movement stopped before a key was published",
                    ));
                }
                if !published || outcome.status == ActionPhase::Rejected {
                    return Err(DriverError::new(
                        "input_rejected",
                        "The movement binding was not accepted",
                    ));
                }
                Ok(())
            }
            Err(error) => {
                state.release_pending = error.code.eq_ignore_ascii_case("OUTCOME_UNKNOWN");
                Err(error)
            }
        }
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
    if combat
        .enemies
        .iter()
        .any(|enemy| enemy.status != EnemyStatus::Dead)
    {
        return Err(DriverError::new(
            "room_not_cleared",
            "The current room still has unconfirmed enemies",
        ));
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> CombatSample {
        let enemy = |uid| room_enemies::Enemy {
            uid,
            object: 70 + uid as usize,
            template_id: None,
            position: None,
            status: EnemyStatus::Alive,
            hp: 17,
        };
        CombatSample {
            cell: DungeonCell {
                map_index: 352,
                x: 6,
                y: 4,
            },
            player_position: Position { x: 123.0, y: 43.0 },
            player_alive: true,
            player_hp: 120,
            revival_window: None,
            player_object: 7,
            player_owner: 3,
            single_player: true,
            enemies: vec![enemy(11), enemy(12)],
            scripted_enemies: vec![enemy(13)],
            scripted_complete: true,
        }
    }

    #[test]
    fn scripted_damage_requires_explicit_targets_and_a_positive_damage_amount() {
        let combat = sample();
        let all = || Targets {
            monster_uids: None,
            all_ordinary: Some(true),
        };
        let only = |ids| Targets {
            monster_uids: Some(ids),
            all_ordinary: None,
        };
        assert!(!all().validate(true));
        assert!(!only(vec![13, 13]).validate(true));
        assert!(!only(vec![]).validate(true));
        assert!(only(vec![13]).validate(true));
        for amount in [-1, 0] {
            let operation = Command::Damage {
                amount,
                targets: only(vec![13]),
                scripted: true,
            };
            assert_eq!(operation.validate().unwrap_err().code, "invalid_params");
        }
        assert!(select_targets(&combat, only(vec![13]), false).is_err());
        assert!(select_targets(&combat, only(vec![14]), true).is_err());
        let ordinary = select_targets(&combat, all(), false).unwrap();
        assert_eq!(ordinary.keys().copied().collect::<Vec<_>>(), vec![11, 12]);
        let selected = select_targets(&combat, only(vec![12, 13]), true).unwrap();
        assert!(!selected[&12].scripted);
        assert!(selected[&13].scripted);
        let mut incomplete = sample();
        incomplete.enemies[1].status = EnemyStatus::Unknown;
        assert!(select_targets(&incomplete, all(), false).is_err());
        assert!(select_targets(&incomplete, only(vec![11]), false).is_ok());
    }

    #[test]
    fn room_command_deadlines_and_actor_ownership_are_bound_to_the_original_visit() {
        let mut request = Request {
            expected_run_id: 2,
            expected_visit_id: 5,
            expected_map_index: 352,
            timeout_ms: None,
        };
        assert_eq!(request.duration().unwrap(), Duration::from_secs(20));
        for ms in [0, 1, 120_000, 120_001] {
            request.timeout_ms = Some(ms);
            assert_eq!(request.duration().is_ok(), (1..=120_000).contains(&ms));
        }
        let combat = sample();
        let room = Room {
            dungeon: 545,
            run: 2,
            visit: 5,
            cell: combat.cell,
            actor: (7, 3),
        };
        assert!(room.matches(&combat));
        assert!(!Room {
            actor: (7, 4),
            ..room
        }
        .matches(&combat));
        assert_ne!(
            room,
            Room {
                run: 6,
                visit: 6,
                ..room
            }
        );
        assert_ne!(room, Room { visit: 7, ..room });
        let stop = AtomicBool::new(false);
        assert_eq!(
            check_deadline(&stop, Instant::now()).unwrap_err().code,
            "room_timeout"
        );
        stop.store(true, Ordering::Release);
        assert_eq!(
            check_deadline(&stop, Instant::now()).unwrap_err().code,
            "cancelled"
        );
    }

    #[test]
    fn first_input_frame_rechecks_owner_stop_and_deadline() {
        let guard = WalkGuard {
            from: Room {
                dungeon: 41,
                run: 5,
                visit: 6,
                cell: sample().cell,
                actor: (7, 3),
            },
            observer: Default::default(),
            epoch: 0,
            stop: Default::default(),
            deadline: Instant::now(),
        };
        assert_eq!(guard.check((7, 4)).unwrap_err().code, "room_changed");
        assert_eq!(guard.check((7, 3)).unwrap_err().code, "room_timeout");
        guard.stop.store(true, Ordering::Release);
        assert_eq!(guard.check((7, 3)).unwrap_err().code, "cancelled");
    }

    #[test]
    fn interrupted_room_retains_each_target_and_separates_release_from_effect() {
        let mut progress = Progress {
            planned: BTreeSet::from([3, 7, 9]),
            submitted: BTreeSet::from([3, 7]),
            observed: BTreeSet::from([3]),
            lethal_hits: BTreeSet::from([3]),
            hits: vec![json!({"uid":3,"hpBefore":41,"hpAfter":0})],
            ..Progress::default()
        };
        let stopped = || Err(DriverError::new("cancelled", "stop"));
        let outcome = progress.finish(stopped(), true);
        assert_eq!(outcome.status, ActionPhase::Dispatched);
        assert_eq!(outcome.detail["observedUids"], json!([3]));
        assert_eq!(outcome.detail["hits"][0]["hpAfter"], 0);
        assert_eq!(outcome.detail["pendingDeathUids"], json!([3]));
        assert_eq!(outcome.detail["pendingUids"], json!([7]));
        assert_eq!(outcome.detail["notExecutedUids"], json!([9]));
        assert_eq!(outcome.detail["partial"], true);
        assert_eq!(outcome.detail["code"], "OUTCOME_UNKNOWN");
        assert_eq!(outcome.detail["released"], true);
        progress.release_pending = true;
        assert_eq!(progress.finish(stopped(), true).detail["released"], false);
        let cancelled = Progress::default().finish(stopped(), true);
        assert_eq!(cancelled.status, ActionPhase::Rejected);
        assert_eq!(cancelled.detail["notExecuted"], true);
        assert_eq!(cancelled.detail["code"], "ACTION_CANCELLED");
        let pending = Progress {
            release_pending: true,
            ..Progress::default()
        }
        .finish(
            Err(DriverError::new("OUTCOME_UNKNOWN", "missing release")),
            false,
        );
        assert_eq!(pending.detail["released"], false);
        assert_eq!(pending.detail["partial"], true);
        assert_eq!(pending.detail["notExecuted"], false);
        assert!(pending.detail.get("dispatched").is_none());
    }

    fn waiting_job() -> Automation {
        let job = Job::spawn(Default::default(), Default::default(), None, |stop| {
            while !stop.load(Ordering::Acquire) {
                thread::park();
            }
            Err(DriverError::new("cancelled", "operation stopped"))
        })
        .unwrap();
        Automation {
            current: Some(job),
            last_hop: None,
        }
    }

    #[test]
    fn s9a5_room_completion_is_visible_when_notified_before_the_thread_exits() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let wake: ActionWaker = Arc::new(move || {
            tx.send(()).unwrap();
            thread::park_timeout(Duration::from_secs(3));
        });
        let job = Job::spawn(Default::default(), Default::default(), Some(wake), |_| {
            Err(changed())
        })
        .unwrap();
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!job.thread.is_finished());
        assert!(job.ready());
        assert!(job.cancel.load(Ordering::Acquire));
        job.thread.thread().unpark();
        let mut room = Automation {
            current: Some(job),
            last_hop: None,
        };
        assert!(room.poll().is_some());
        assert!(room.poll().is_none());
    }

    #[test]
    fn stop_is_a_request_until_the_worker_exits_and_the_receipt_is_consumed_once() {
        let mut room = waiting_job();
        assert!(room.running());
        assert_eq!(room.progress().unwrap()["stopRequested"], false);
        assert!(room.poll().is_none());
        room.cancel();
        assert_eq!(room.progress().unwrap()["stopRequested"], true);
        let limit = Instant::now() + Duration::from_secs(2);
        let result = loop {
            if let Some(outcome) = room.poll() {
                break outcome;
            }
            assert!(Instant::now() < limit);
            thread::yield_now();
        };
        assert_eq!(result.detail["reason"], "cancelled");
        assert_eq!(result.detail["notExecuted"], true);
        assert!(room.poll().is_none());
        assert!(room.progress().is_none());
        let room = waiting_job();
        let flag = room.current.as_ref().unwrap().cancel.clone();
        drop(room);
        assert!(flag.load(Ordering::Acquire));
    }

    #[test]
    fn gate_choice_uses_live_cells_and_explicit_backtracking() {
        let gate = |direction, to| Gate {
            direction,
            to,
            position: Position { x: 88., y: 72. },
            trigger: room_gates::Trigger {
                x: 60,
                y: 60,
                width: 56,
                height: 24,
            },
        };
        for x in [3, 25] {
            let exits = || {
                vec![
                    gate(Direction::Left, [x - 1, 3]),
                    gate(Direction::Right, [x + 1, 3]),
                ]
            };
            assert_eq!(
                choose_gate(exits(), None, Some([x - 1, 3])).unwrap().to,
                [x + 1, 3]
            );
            assert_eq!(
                choose_gate(exits(), Some(&Direction::Left), Some([x - 1, 3]))
                    .unwrap()
                    .to,
                [x - 1, 3]
            );
            assert!(choose_gate(exits(), Some(&Direction::UpRight), None).is_err());
        }
    }
}
