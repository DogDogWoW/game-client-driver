use crate::{
    action_binding, command_input,
    native::{image, pointer, read},
    roster, world,
};
use dnf_input::scan_code;
pub(crate) use dnf_input::KEY_COUNT;
use dnf_native::run_gesture::{RunEdges, RunFrame, RUN_PRELUDE_LIMIT};
use dnf_native::{ActionOutcome, ActionPhase, DriverError, DriverResult};
use serde_json::json;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

const KEYBOARD: usize = 0xD5C_9D28;
const TABLE: usize = 0x9EF_BFE8;
const PUBLISH: usize = 0x64F_0C40;
const PUBLISH_SLOT: usize = 12;
const TABLE_ENTRIES: usize = 16; // RTTI locator followed by fifteen methods.
const CURRENT: usize = 0x115;
const PREVIOUS: usize = 0x215;
const PHYSICAL: usize = 0xD38;
const SCAN_TABLE: usize = 0x318;
const TAP: Duration = Duration::from_millis(80);

struct Publisher {
    base: usize,
    original: unsafe extern "system" fn(usize),
    poll: unsafe extern "system" fn(usize),
    table: [usize; TABLE_ENTRIES],
}

struct Tap {
    keyboard: usize,
    stop: Arc<AtomicBool>,
    interrupted: bool,
    room: Option<(roster::Binding, world::DungeonCell, (usize, usize))>,
    logical: u32,
    scan: usize,
    deadline: Instant,
    duration: Duration,
    started: Option<Instant>,
    scan_published: bool,
    command_frame: bool,
    command_released: bool,
    chord: Option<Chord>,
    held_actor: Option<((usize, usize), Option<roster::Binding>)>,
    actions: dnf_native::HeldActionSamples,
    result: mpsc::SyncSender<Option<Release>>,
}

struct Release {
    held: Duration,
    scan_published: bool,
    actions: dnf_native::HeldActionSamples,
    command_frame: bool,
    chord: Option<Chord>,
    released: bool,
}

#[derive(Clone, Copy, Default)]
struct RunTap {
    edges: RunEdges,
    frame: Option<RunFrame>,
}

impl RunTap {
    fn sustained(self) -> bool {
        self.frame == Some(RunFrame::Sustain)
    }

    // The next native publish copies CURRENT to PREVIOUS. Repeated polls
    // before that copy must not advance the gesture or count a lead frame.
    fn prepare(&mut self, now: Instant, down: bool, free: bool) -> RunFrame {
        *self
            .frame
            .get_or_insert_with(|| self.edges.advance(now, true, down, free, down, free))
    }
}

// Count completed keyboard samples, not timers or repeated publishes of one poll.
#[derive(Clone, Copy)]
struct Chord {
    logical: u32,
    scan: usize,
    command_frame: bool,
    requested: u16,
    frames: u32,
    poll_ready: bool,
    command_published: bool,
    second_at: Option<u32>,
    run: Option<RunTap>,
}

impl Chord {
    fn due(&self) -> bool {
        self.frames >= u32::from(self.requested)
    }

    fn publish(&mut self) -> bool {
        if !std::mem::take(&mut self.poll_ready) {
            return self.second_at.is_some();
        }
        let due = self.due();
        self.frames += 1;
        if due {
            self.second_at.get_or_insert(self.frames);
        }
        due
    }
}

impl Tap {
    fn finished(&mut self, base: usize, now: Instant) -> bool {
        // The original polling routine runs before both callbacks. Stop
        // publishing as soon as a physical key or the room changes owner.
        if !self.interrupted && !self.stop.load(Ordering::Acquire) && now < self.deadline {
            let free = |scan| read(self.keyboard + PHYSICAL + scan) == Some([0]);
            if pointer(base + KEYBOARD) != Some(self.keyboard)
                || !free(self.scan)
                || self.chord.is_some_and(|other| !free(other.scan))
                || self.room.is_some_and(|(roster, cell, actor)| {
                    roster.scene() != Some("dungeon_loading")
                        || world::player_actor(base) != Some(actor)
                        || world::dungeon_cell(base, roster) != Some(cell)
                })
            {
                // A cell change ends this key, not the parent gate operation.
                self.interrupted = true;
            }
        }
        if self.interrupted || self.stop.load(Ordering::Acquire) {
            return true;
        }

        let prelude = self
            .chord
            .and_then(|c| c.run)
            .is_some_and(|run| !run.sustained());
        now >= self.deadline
            || (!prelude
                && self
                    .started
                    .is_some_and(|start| now.duration_since(start) >= self.duration))
    }
}

enum RequestedKey {
    Scan(u8),
    Logical(usize),
    Binding(String, bool),
    Chord([String; 2], u16, bool),
}

static PUBLISHER: OnceLock<Publisher> = OnceLock::new();
static PENDING: Mutex<Option<Tap>> = Mutex::new(None);

fn binding() -> Option<usize> {
    let base = image()?;
    (read(base + PUBLISH) == Some(*b"\x40\x56\x57\x41\x56\x48\x83\xec\x30\x48\xc7\x44\x24\x20\xfe")
        && read(base + 0x639_DAA8)
            == Some(*b"\x8b\x84\xbb\x18\x03\x00\x00\x0f\xb6\x84\x18\x15\x01\x00\x00")
        && command_input::matches(base, base + TABLE)
        && pointer(base + TABLE + PUBLISH_SLOT * size_of::<usize>()) == Some(base + PUBLISH))
    .then_some(base)
}

pub(crate) fn supported() -> bool {
    binding().is_some()
}

pub(crate) fn supports_run_chord() -> bool {
    binding().is_some_and(|base| {
        read(base + PUBLISH + 0x3e)
            == Some(*b"\x48\x8d\xb7\x15\x01\x00\x00\x48\x8d\x9f\x15\x02\x00\x00")
    })
}

fn install(base: usize, keyboard: usize) -> Option<()> {
    let native = base + TABLE;
    if PUBLISHER.get().is_none() {
        let bytes = read::<{ TABLE_ENTRIES * size_of::<usize>() }>(native - size_of::<usize>())?;
        let mut table = std::array::from_fn(|i| {
            let start = i * size_of::<usize>();
            usize::from_le_bytes(bytes[start..start + size_of::<usize>()].try_into().unwrap())
        });
        table[PUBLISH_SLOT + 1] = publish as *const () as usize;
        table[command_input::SLOT + 1] = poll as *const () as usize;
        let original = unsafe {
            std::mem::transmute::<usize, unsafe extern "system" fn(usize)>(base + PUBLISH)
        };
        let poll = unsafe {
            std::mem::transmute::<usize, unsafe extern "system" fn(usize)>(
                base + command_input::POLL,
            )
        };
        let _ = PUBLISHER.set(Publisher {
            base,
            original,
            poll,
            table,
        });
    }
    let replacement = PUBLISHER.get()?.table.as_ptr().wrapping_add(1) as usize;
    let current = pointer(keyboard)?;
    if current != replacement {
        if current != native {
            return None;
        }
        let table = unsafe { &*(keyboard as *const AtomicUsize) };
        table
            .compare_exchange(native, replacement, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
    }
    Some(())
}

fn first_air_sample(tap: &Tap, base: usize) -> Option<([f32; 2], Option<bool>)> {
    if tap.started.is_some() {
        return None;
    }
    let (actor, None) = tap.held_actor? else {
        return None;
    };
    crate::training::air_before(base, actor)
}

unsafe extern "system" fn poll(keyboard: usize) {
    let Some(publisher) = PUBLISHER.get() else {
        return;
    };
    unsafe { (publisher.poll)(keyboard) };
    let Ok(mut pending) = PENDING.lock() else {
        return;
    };
    let Some(tap) = pending
        .as_mut()
        .filter(|tap| tap.keyboard == keyboard && (tap.command_frame || tap.chord.is_some()))
    else {
        return;
    };
    let now = Instant::now();
    if tap.finished(publisher.base, now) {
        tap.command_released = true;
        return;
    }
    if let Some((second, run)) = tap
        .chord
        .as_mut()
        .and_then(|c| Some((c.scan, c.run.as_mut()?)))
        .filter(|(_, run)| !run.sustained())
    {
        let Some([current]) = read(keyboard + CURRENT + tap.scan) else {
            return;
        };
        let free = read(keyboard + 8).is_some_and(|[enabled]| enabled != 0)
            && read(keyboard + PHYSICAL + tap.scan) == Some([0])
            && read(keyboard + PHYSICAL + second) == Some([0])
            && read(keyboard + CURRENT + second) == Some([0]);
        let prior = *run;
        let frame = run.prepare(now, current != 0, free);
        if matches!(frame, RunFrame::Wait | RunFrame::Up) {
            return;
        }
        if tap.command_frame && !command_input::set_pressed(publisher.base, tap.logical) {
            *run = prior;
            return;
        }
        if tap.command_frame {
            tap.started.get_or_insert(now);
        }
        if frame != RunFrame::Sustain {
            return;
        }
        tap.started = Some(now);
        tap.deadline = now + tap.duration + Duration::from_millis(700);
    } else if tap.command_frame {
        // The command path precedes scan publication. A failed poll must not
        // leave behind a sample for a later successful press.
        let before = first_air_sample(tap, publisher.base);
        if !command_input::set_pressed(publisher.base, tap.logical) {
            return;
        }
        if tap.started.is_none() {
            tap.actions.air_before = before;
        }
    }
    if let Some(chord) = &mut tap.chord {
        chord.poll_ready = !chord.due()
            || !chord.command_frame
            || command_input::set_pressed(publisher.base, chord.logical);
        chord.command_published |= chord.due() && chord.command_frame && chord.poll_ready;
    }
    if tap.command_frame
        || tap
            .chord
            .is_some_and(|c| c.command_frame && c.poll_ready && c.due())
    {
        tap.started.get_or_insert(now);
    }
}

unsafe extern "system" fn publish(keyboard: usize) {
    let Some(publisher) = PUBLISHER.get() else {
        return;
    };
    unsafe { (publisher.original)(keyboard) };
    let Ok(mut pending) = PENDING.lock() else {
        return;
    };
    let Some(tap) = pending.as_mut().filter(|tap| tap.keyboard == keyboard) else {
        return;
    };
    let now = Instant::now();
    let elapsed = tap
        .started
        .map(|start| now.saturating_duration_since(start));
    let address = keyboard + CURRENT + tap.scan;
    if tap.finished(publisher.base, now) {
        // When the background poll did not refresh this slot, restore the client's physical sample.
        let second = tap.chord.filter(|c| c.second_at.is_some());
        let mut released = true;
        if tap.scan_published {
            for scan in [Some(tap.scan), second.map(|c| c.scan)]
                .into_iter()
                .flatten()
            {
                let slot = keyboard + CURRENT + scan;
                match (read::<1>(slot), read::<1>(keyboard + PHYSICAL + scan)) {
                    (Some([0x80]), Some([physical])) => {
                        unsafe { (slot as *mut u8).write(physical) };
                        released &= read(slot) == Some([physical]);
                    }
                    (Some([v]), Some([physical])) if v == 0 || v == physical => (),
                    _ => released = false,
                }
            }
        }
        let command_frame = tap.command_frame || tap.chord.is_some_and(|c| c.command_published);
        if command_frame && elapsed.is_some() && !tap.command_released {
            return;
        }
        let _ = tap.result.try_send(elapsed.map(|held| Release {
            held,
            scan_published: tap.scan_published,
            actions: tap.actions,
            command_frame,
            chord: tap.chord,
            released,
        }));
        *pending = None;
    } else if let Some(run) = tap
        .chord
        .as_mut()
        .and_then(|c| c.run.as_mut())
        .filter(|r| !r.sustained())
    {
        let frame = run.frame.take();
        if !read(keyboard + 8).is_some_and(|[enabled]| enabled != 0)
            || read(keyboard + PHYSICAL + tap.scan) != Some([0])
        {
            return;
        }
        match frame {
            Some(RunFrame::FirstDown | RunFrame::KeepFirstDown) => {
                unsafe { (address as *mut u8).write(0x80) };
                tap.scan_published = true;
                tap.started.get_or_insert(now);
            }
            Some(RunFrame::Up) if read(keyboard + PREVIOUS + tap.scan) == Some([0x80]) => {
                if read(address) == Some([0x80]) {
                    unsafe { (address as *mut u8).write(0) };
                }
                if read(address) == Some([0]) {
                    run.edges.record_up(now);
                }
            }
            _ => {}
        }
    } else if (!tap.command_frame || tap.started.is_some())
        && read(keyboard + 8).is_some_and(|[enabled]| enabled != 0)
    {
        if !tap.command_frame && tap.started.is_none() {
            tap.actions.air_before = first_air_sample(tap, publisher.base);
        }
        unsafe { (address as *mut u8).write(0x80) };
        tap.scan_published = true;
        if let Some(chord) = &mut tap.chord {
            if chord.publish() {
                unsafe { ((keyboard + CURRENT + chord.scan) as *mut u8).write(0x80) };
            }
        }
        let start = *tap.started.get_or_insert(now);
        if let Some((actor, ordinary)) = tap.held_actor {
            tap.actions.observe_guard_hp(
                now.saturating_duration_since(start),
                || {
                    if let Some(roster) = ordinary {
                        if crate::training::ordinary_actor(publisher.base, roster)? != actor {
                            return None;
                        }
                    }
                    world::held_action_state(publisher.base, actor)
                },
                |state| crate::training::held_movement(publisher.base, actor, state),
                |state| {
                    (state == 139).then(|| crate::training::held_guard(publisher.base, actor))?
                },
                || crate::training::held_hp(publisher.base, actor),
            );
        }
    }
}

pub(crate) fn tap(key: &str, stop: Arc<AtomicBool>) -> DriverResult<ActionOutcome> {
    press(
        RequestedKey::Scan(crate::window::key_scan(key)?),
        TAP,
        None,
        stop,
        None,
    )
}

pub(crate) fn press_key(
    index: u16,
    duration_ms: u32,
    stop: Arc<AtomicBool>,
) -> DriverResult<ActionOutcome> {
    if usize::from(index) >= KEY_COUNT {
        return Err(DriverError::new(
            "invalid_input",
            "S9A5 press_key requires an index from 0 to 133",
        ));
    }
    press(
        RequestedKey::Logical(index.into()),
        key_duration(duration_ms)?,
        None,
        stop,
        None,
    )
}

pub(crate) fn press_observed_binding(
    binding: String,
    duration_ms: u32,
    ordinary: bool,
    stop: Arc<AtomicBool>,
) -> DriverResult<ActionOutcome> {
    press(
        RequestedKey::Binding(binding, ordinary),
        key_duration(duration_ms)?,
        None,
        stop,
        None,
    )
}

pub(crate) fn press_binding_chord(
    ids: [String; 2],
    duration_ms: u32,
    lead_frames: u16,
    run: bool,
    binding: roster::Binding,
    stop: Arc<AtomicBool>,
) -> DriverResult<ActionOutcome> {
    if run && !dnf_input::run_lead(&ids[0], lead_frames.into()) {
        return Err(DriverError::new(
            "invalid_input",
            "A run chord requires horizontal movement and a lead",
        ));
    }
    if run && !supports_run_chord() {
        return Err(DriverError::new(
            "unsupported_build",
            "Native movement chords are unavailable",
        ));
    }
    let duration = key_duration(duration_ms)?;
    let cell = world::sample(binding, "dungeon_loading")
        .filter(|s| s.position.is_some())
        .and_then(|s| s.cell)
        .ok_or_else(|| DriverError::new("wrong_scene", "Wait for a dungeon room to load"))?;
    press(
        RequestedKey::Chord(ids, lead_frames, run),
        duration,
        Some((binding, cell)),
        stop,
        None,
    )
}

pub(crate) fn press_room_binding(
    id: &str,
    duration_ms: u32,
    binding: roster::Binding,
    cell: world::DungeonCell,
    stop: Arc<AtomicBool>,
    guard: Option<crate::room_automation::WalkGuard>,
) -> DriverResult<ActionOutcome> {
    press(
        RequestedKey::Binding(id.to_owned(), false),
        key_duration(duration_ms)?,
        Some((binding, cell)),
        stop,
        guard,
    )
}

fn key_duration(duration_ms: u32) -> DriverResult<Duration> {
    if !(1..=2000).contains(&duration_ms) {
        return Err(DriverError::new(
            "invalid_input",
            "S9A5 key duration must be 1–2000 ms",
        ));
    }
    Ok(Duration::from_millis(duration_ms.into()))
}

fn key_table() -> Option<[u8; KEY_COUNT * 4]> {
    let keyboard = pointer(binding()? + KEYBOARD)?;
    read(keyboard + SCAN_TABLE)
}

pub(crate) fn key_bindings(ids: Option<Vec<usize>>) -> DriverResult<serde_json::Value> {
    if ids
        .as_ref()
        .is_some_and(|keys| keys.len() > KEY_COUNT || keys.iter().any(|id| *id >= KEY_COUNT))
    {
        return Err(DriverError::new(
            "invalid_params",
            "Expected up to 134 logical keys",
        ));
    }
    crate::window_thread::call(move || Ok(dnf_input::key_bindings(key_table().as_ref(), ids)))
}

fn describe(keys: &[u8], current: action_binding::Binding) -> serde_json::Value {
    json!(current
        .logical
        .and_then(|logical| scan_code(keys, logical))
        .map(|scan| current.describe(scan)))
}

pub(crate) fn binding_details(id: String) -> DriverResult<serde_json::Value> {
    crate::window_thread::call(move || {
        let keys = key_table()
            .ok_or_else(|| DriverError::new("not_loaded", "S9A5 keyboard is unavailable"))?;
        let [current] = action_binding::resolve([id.clone()])?;
        Ok(
            json!({"bindingId":id,"source":"native_action_binding","binding":describe(&keys,current)}),
        )
    })
}

pub(crate) fn movement_bindings() -> DriverResult<serde_json::Value> {
    use dnf_native::Direction;
    crate::window_thread::call(move || {
        let keys = key_table()
            .ok_or_else(|| DriverError::new("not_loaded", "S9A5 keyboard is unavailable"))?;
        let directions = [
            ("up", Direction::Up),
            ("down", Direction::Down),
            ("left", Direction::Left),
            ("right", Direction::Right),
        ];
        let names = directions.each_ref().map(|(name, _)| *name);
        let ids =
            directions.map(|(_, dir)| crate::town_move::walk_input(dir).unwrap().1.to_owned());
        let mut rows = json!({});
        for (name, current) in names.into_iter().zip(action_binding::resolve(ids)?) {
            rows[name] = describe(&keys, current);
        }
        Ok(json!({"source":"native_action_binding","bindings":rows}))
    })
}

fn press(
    key: RequestedKey,
    duration: Duration,
    room: Option<(roster::Binding, world::DungeonCell)>,
    stop: Arc<AtomicBool>,
    guard: Option<crate::room_automation::WalkGuard>,
) -> DriverResult<ActionOutcome> {
    let (send, result) = mpsc::sync_channel(1);
    let signal = stop.clone();
    let armed = crate::window_thread::call(move || {
        let unavailable = || DriverError::new("not_loaded", "S9A5 keyboard is unavailable");
        let base = binding().ok_or_else(unavailable)?;
        let room = if let Some((roster, cell)) = room {
            if roster.scene() != Some("dungeon_loading")
                || world::dungeon_cell(base, roster) != Some(cell)
            {
                return Err(DriverError::new(
                    "room_changed",
                    "The original dungeon room is no longer active",
                ));
            }
            let actor = world::player_actor(base).ok_or_else(unavailable)?;
            if let Some(guard) = guard {
                guard.check(actor)?;
            }
            Some((roster, cell, actor))
        } else {
            None
        };
        let keyboard = pointer(base + KEYBOARD).ok_or_else(unavailable)?;
        let keys = read::<{ KEY_COUNT * 4 }>(keyboard + SCAN_TABLE).ok_or_else(unavailable)?;
        let unbound = || DriverError::new("key_unbound", "The S9A5 key has no engine binding");
        let mut chord = None;
        let bound = |current: action_binding::Binding| {
            let logical = current.logical.ok_or_else(unbound)?;
            let scan = scan_code(&keys, logical).ok_or_else(unbound)?;
            Ok::<_, DriverError>((logical, scan, current.describe(scan)))
        };
        // Scope held samples to the same cell and player as the press. Room
        // walking supplied its own stronger guard before entering this path.
        let observed = if let RequestedKey::Binding(_, ordinary) = &key {
            roster::Binding::resolve().and_then(|binding| {
                let cell = world::dungeon_cell(base, binding)?;
                let (actor, source) = if cell.map_index == crate::training::MAP {
                    (world::dungeon_actor(base)?, None)
                } else if *ordinary {
                    (
                        crate::training::ordinary_actor(base, binding)?,
                        Some(binding),
                    )
                } else {
                    return None;
                };
                Some(((binding, cell, actor), (actor, source)))
            })
        } else {
            None
        };
        let room = room.or_else(|| observed.map(|(target, _)| target));
        let held_actor = observed.map(|(_, source)| source);
        let (logical, scan, details) = match key {
            RequestedKey::Scan(scan) => {
                let logical = keys
                    .chunks_exact(4)
                    .position(|code| code == u32::from(scan).to_le_bytes())
                    .ok_or_else(unbound)?;
                (logical, scan, None)
            }
            RequestedKey::Logical(logical) => {
                let scan = scan_code(&keys, logical).ok_or_else(unbound)?;
                (logical, scan, None)
            }
            RequestedKey::Binding(id, _) => {
                let [current] = action_binding::resolve([id])?;
                let (logical, scan, description) = bound(current)?;
                (logical, scan, Some(description))
            }
            RequestedKey::Chord(ids, requested, run) => {
                let [first, second] = action_binding::resolve(ids)?;
                let (logical, scan, a) = bound(first)?;
                let (other, other_scan, b) = bound(second)?;
                if logical == other || scan == other_scan {
                    return Err(DriverError::new(
                        "invalid_input",
                        "Choose two distinct bound keys",
                    ));
                }
                chord = Some(Chord {
                    logical: other as u32,
                    scan: other_scan.into(),
                    command_frame: command_input::registered(base, other as u32),
                    requested,
                    frames: 0,
                    poll_ready: false,
                    command_published: false,
                    second_at: None,
                    run: run.then(RunTap::default),
                });
                (logical, scan, Some(json!([a, b])))
            }
        };
        let mut pending = PENDING.lock().map_err(|_| unavailable())?;
        if signal.load(Ordering::Acquire) {
            return Err(DriverError::new(
                "ACTION_CANCELLED",
                "Input was cancelled before dispatch",
            ));
        }
        if pending.is_some()
            || [Some(usize::from(scan)), chord.map(|c| c.scan)]
                .into_iter()
                .flatten()
                .any(|i| {
                    read(keyboard + PHYSICAL + i) != Some([0])
                        || read(keyboard + CURRENT + i) != Some([0])
                })
        {
            return Err(DriverError::new("busy", "An S9A5 key is still pending"));
        }
        install(base, keyboard).ok_or_else(unavailable)?;
        *pending = Some(Tap {
            keyboard,
            stop: signal,
            room,
            interrupted: false,
            logical: logical as u32,
            scan: scan.into(),
            deadline: Instant::now()
                + if chord.is_some_and(|c| c.run.is_some()) {
                    RUN_PRELUDE_LIMIT
                } else {
                    duration + Duration::from_millis(700)
                },
            duration,
            started: None,
            scan_published: false,
            command_frame: command_input::registered(base, logical as u32),
            command_released: false,
            chord,
            held_actor,
            actions: Default::default(),
            result: send,
        });
        Ok((logical, scan, details))
    });
    // A callback that already took the request must not install a late key.
    let (logical, scan, details) = armed.inspect_err(|e| {
        if e.code.eq_ignore_ascii_case("OUTCOME_UNKNOWN") {
            stop.store(true, Ordering::Release);
        }
    })?;
    let release = match result.recv_timeout(duration + Duration::from_secs(1)) {
        Ok(Some(release)) => release,
        Ok(None) if stop.load(Ordering::Acquire) => {
            return Ok(crate::input_task::cancelled_before_input())
        }
        Ok(None) if room.is_some() => {
            return Err(DriverError::new(
                "room_changed",
                "The original room input was not published",
            ))
        }
        Ok(None) => {
            return Err(DriverError::new(
                "not_loaded",
                "The S9A5 input frame was inactive",
            ))
        }
        Err(_) => {
            stop.store(true, Ordering::Release);
            return Err(crate::modules::unknown(
                "S9A5 key release was not confirmed",
            ));
        }
    };
    Ok(receipt(logical, scan, details, duration, release))
}

fn receipt(
    logical: usize,
    scan: u8,
    details: Option<serde_json::Value>,
    duration: Duration,
    release: Release,
) -> ActionOutcome {
    let mut detail = json!({"engineKeyIndex":logical,"scanCode":scan,"heldMs":release.held.as_millis() as u64,
        "transport":"native_key_frame","keyPublished":release.scan_published,"commandFramePublished":release.command_frame,
        "dispatched":true,"released":release.released,"releaseInterrupted":!release.released || release.held < duration});
    release.actions.append_to(&mut detail);
    if !release.released || !release.scan_published {
        detail["partial"] = json!(true);
        detail["code"] = json!("OUTCOME_UNKNOWN");
    }
    if let Some(chord) = release.chord {
        detail["bindings"] = json!(details);
        detail["durationMs"] = json!(duration.as_millis() as u64);
        detail["leadFrames"] = json!({
            "requested":chord.requested,"observed":chord.frames.min(u32::from(chord.requested)),
            "freshFrames":chord.frames,"secondAtFrame":chord.second_at,"source":"native_keyboard_poll"
        });
        if let Some(run) = chord.run {
            let mut gesture = json!(run.edges);
            gesture["source"] = json!("native_keyboard_previous_state");
            detail["runGesture"] = gesture;
        }
        detail["firstKeyPublished"] = json!(release.scan_published);
        detail["secondKeyPublished"] = json!(chord.second_at.is_some());
        detail["secondCommandPublished"] = json!(chord.command_published);
        if chord.second_at.is_none() {
            detail["partial"] = json!(true);
            detail["code"] = json!("OUTCOME_UNKNOWN");
            detail["reason"] = json!(if chord.run.is_some_and(|r| !r.sustained()) {
                "run_gesture_incomplete"
            } else {
                "lead_frames_timeout"
            });
        }
    } else if let Some(binding) = details {
        detail["binding"] = binding;
    }
    ActionOutcome {
        status: ActionPhase::Dispatched,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::{Chord, RunFrame, RunTap};
    use std::time::{Duration, Instant};

    #[test]
    fn chord_run_requires_an_up_sample_before_starting_the_lead() {
        let mut run = RunTap::default();
        let first = Instant::now();
        let at = |ms| first + Duration::from_millis(ms);
        assert!(matches!(
            run.prepare(at(0), false, true),
            RunFrame::FirstDown
        ));
        assert!(matches!(
            run.prepare(at(65), true, true),
            RunFrame::FirstDown
        ));
        run.frame.take();
        assert!(matches!(run.prepare(at(66), true, true), RunFrame::Up));
        run.edges.record_up(at(66));
        run.frame.take();
        assert!(matches!(run.prepare(at(161), true, true), RunFrame::Wait));
        run.frame.take();
        assert!(matches!(
            run.prepare(at(162), false, true),
            RunFrame::Sustain
        ));
        assert!(run.sustained());
    }

    #[test]
    fn s9a5_first_binding_survives_incomplete_chord_and_unknown_release() {
        for released in [true, false] {
            let value = super::receipt(
                1,
                2,
                None,
                Duration::from_millis(80),
                super::Release {
                    held: Duration::from_millis(31),
                    scan_published: true,
                    actions: Default::default(),
                    command_frame: true,
                    chord: Some(chord(3)),
                    released,
                },
            );
            assert!(matches!(value.status, super::ActionPhase::Dispatched));
            assert_eq!(value.detail["partial"], true);
            assert_eq!(value.detail["firstKeyPublished"], true);
            assert_eq!(value.detail["secondKeyPublished"], false);
            assert_eq!(value.detail["released"], released);
            assert_eq!(value.detail["code"], "OUTCOME_UNKNOWN");
        }
    }

    #[test]
    fn s9a5_command_frame_can_precede_scan_and_must_not_claim_both_keys() {
        let mut keys = chord(0);
        keys.command_published = true;
        let result = super::receipt(
            1,
            2,
            None,
            Duration::from_millis(80),
            super::Release {
                held: Duration::from_millis(1),
                scan_published: false,
                actions: Default::default(),
                command_frame: true,
                chord: Some(keys),
                released: true,
            },
        );
        assert_eq!(result.detail["keyPublished"], false);
        assert_eq!(result.detail["secondKeyPublished"], false);
        assert_eq!(result.detail["secondCommandPublished"], true);
        assert_eq!(result.detail["code"], "OUTCOME_UNKNOWN");
    }

    #[test]
    fn s9a5_ending_a_native_frame_does_not_cancel_its_room_operation() {
        use super::*;
        let cancel = Arc::new(AtomicBool::new(false));
        let mut task = Tap {
            keyboard: 0,
            logical: 1,
            scan: 2,
            stop: cancel.clone(),
            room: None,
            interrupted: true,
            deadline: Instant::now() + Duration::from_secs(1),
            duration: Duration::from_millis(80),
            started: None,
            scan_published: false,
            command_frame: false,
            command_released: false,
            chord: None,
            held_actor: None,
            actions: Default::default(),
            result: mpsc::sync_channel(1).0,
        };
        assert!(task.finished(0, Instant::now()));
        assert!(!cancel.load(Ordering::Acquire));
        task.interrupted = false;
        cancel.store(true, Ordering::Release);
        assert!(task.finished(0, Instant::now()));
    }

    fn chord(requested: u16) -> Chord {
        Chord {
            logical: 5,
            scan: 45,
            command_frame: true,
            requested,
            frames: 0,
            poll_ready: false,
            command_published: false,
            second_at: None,
            run: None,
        }
    }

    #[test]
    fn chord_requires_a_fresh_poll_per_lead_frame() {
        let mut keys = chord(2);
        for frame in 1..=4 {
            keys.poll_ready = true;
            assert_eq!(keys.publish(), frame >= 3);
            assert_eq!(keys.publish(), frame >= 3);
            assert_eq!(keys.frames, frame);
        }
        assert_eq!(keys.second_at, Some(3));
    }

    #[test]
    fn chord_simultaneous_and_incomplete_are_distinct() {
        let mut keys = chord(0);
        assert!(!keys.publish());
        keys.poll_ready = true;
        assert!(keys.publish());
        assert_eq!(keys.second_at, Some(1));
        let mut waiting = chord(8);
        waiting.poll_ready = true;
        assert!(!waiting.publish());
        assert_eq!(waiting.second_at, None);
    }
}
