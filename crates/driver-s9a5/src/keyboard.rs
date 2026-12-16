use crate::{
    action_binding, command_input,
    native::{image, pointer, read},
    roster, world,
};
use driver_dnf::{ActionOutcome, ActionPhase, DriverError, DriverResult};
use driver_dnf::run_gesture::{RUN_PRELUDE_LIMIT, RunEdges, RunFrame};
use serde_json::json;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Mutex, OnceLock,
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
const KEY_COUNT: usize = 134;
const TAP: Duration = Duration::from_millis(80);

struct Publisher {
    base: usize,
    original: unsafe extern "system" fn(usize),
    poll: unsafe extern "system" fn(usize),
    table: [usize; TABLE_ENTRIES],
}

struct Tap {
    keyboard: usize,
    logical: u32,
    scan: usize,
    deadline: Instant,
    duration: Duration,
    started: Option<Instant>,
    command_frame: bool,
    command_released: bool,
    chord: Option<Chord>,
    held_actor: Option<((usize, usize), Option<roster::Binding>)>,
    actions: driver_dnf::HeldActionSamples,
    result: mpsc::SyncSender<Option<Release>>,
}

struct Release {
    held: Duration,
    actions: driver_dnf::HeldActionSamples,
    command_frame: bool,
    chord: Option<Chord>,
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
        *self.frame.get_or_insert_with(|| self.edges.advance(now, true, down, free, down, free))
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
    fn finished(&self, now: Instant) -> bool {
        let prelude = self.chord.and_then(|c| c.run).is_some_and(|run| !run.sustained());
        now >= self.deadline
            || (!prelude && self.started.is_some_and(|start| now.duration_since(start) >= self.duration))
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
    binding().is_some_and(|base| read(base + PUBLISH + 0x3e)
        == Some(*b"\x48\x8d\xb7\x15\x01\x00\x00\x48\x8d\x9f\x15\x02\x00\x00"))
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
    if tap.started.is_some() { return None; }
    let (actor, None) = tap.held_actor? else { return None };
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
    if tap.finished(now) {
        tap.command_released = true;
        return;
    }
    if let Some((second, run)) = tap.chord.as_mut()
        .and_then(|c| Some((c.scan, c.run.as_mut()?)))
        .filter(|(_, run)| !run.sustained())
    {
        let Some([current]) = read(keyboard + CURRENT + tap.scan) else { return };
        let free = read(keyboard + 8).is_some_and(|[enabled]| enabled != 0)
            && read(keyboard + PHYSICAL + tap.scan) == Some([0])
            && read(keyboard + PHYSICAL + second) == Some([0])
            && read(keyboard + CURRENT + second) == Some([0]);
        let prior = *run;
        let frame = run.prepare(now, current != 0, free);
        if matches!(frame, RunFrame::Wait | RunFrame::Up) { return; }
        if tap.command_frame && !command_input::set_pressed(publisher.base, tap.logical) {
            *run = prior;
            return;
        }
        if frame != RunFrame::Sustain { return; }
        tap.started = Some(now);
        tap.deadline = now + tap.duration + Duration::from_millis(700);
    } else if tap.command_frame {
        // The command path precedes scan publication. A failed poll must not
        // leave behind a sample for a later successful press.
        let before = first_air_sample(tap, publisher.base);
        if !command_input::set_pressed(publisher.base, tap.logical) { return; }
        if tap.started.is_none() { tap.actions.air_before = before; }
    }
    if let Some(chord) = &mut tap.chord {
        chord.poll_ready = !chord.due() || !chord.command_frame
            || command_input::set_pressed(publisher.base, chord.logical);
    }
    if tap.command_frame || tap.chord.is_some_and(|c| c.command_frame && c.poll_ready && c.due()) {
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
    if tap.finished(now) {
        // When the background poll did not refresh this slot, restore the client's physical sample.
        let second = tap.chord.filter(|c| c.second_at.is_some());
        for scan in [Some(tap.scan), second.map(|c| c.scan)].into_iter().flatten() {
            let slot = keyboard + CURRENT + scan;
            if let Some([physical]) = read(keyboard + PHYSICAL + scan)
                .filter(|_| elapsed.is_some() && read(slot) == Some([0x80]))
            {
                unsafe { (slot as *mut u8).write(physical) };
            }
        }
        let command_frame = tap.command_frame || second.is_some_and(|c| c.command_frame);
        if command_frame && elapsed.is_some() && !tap.command_released {
            return;
        }
        let _ = tap.result.try_send(elapsed.map(|held| Release {
            held,
            actions: tap.actions,
            command_frame,
            chord: tap.chord,
        }));
        *pending = None;
    } else if let Some(run) = tap.chord.as_mut().and_then(|c| c.run.as_mut()).filter(|r| !r.sustained()) {
        let frame = run.frame.take();
        if !read(keyboard + 8).is_some_and(|[enabled]| enabled != 0)
            || read(keyboard + PHYSICAL + tap.scan) != Some([0]) { return; }
        match frame {
            Some(RunFrame::FirstDown | RunFrame::KeepFirstDown) => {
                unsafe { (address as *mut u8).write(0x80) };
                tap.started.get_or_insert(now);
            }
            Some(RunFrame::Up) if read(keyboard + PREVIOUS + tap.scan) == Some([0x80]) => {
                if read(address) == Some([0x80]) {
                    unsafe { (address as *mut u8).write(0) };
                }
                if read(address) == Some([0]) { run.edges.record_up(now); }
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
        if let Some(chord) = &mut tap.chord {
            if chord.publish() {
                unsafe { ((keyboard + CURRENT + chord.scan) as *mut u8).write(0x80) };
            }
        }
        let start = *tap.started.get_or_insert(now);
        if let Some((actor, ordinary)) = tap.held_actor {
            tap.actions.observe_guard_hp(now.saturating_duration_since(start), || {
                if let Some(roster) = ordinary {
                    if crate::training::ordinary_actor(publisher.base, roster)? != actor { return None; }
                }
                world::held_action_state(publisher.base, actor)
            }, |state| crate::training::held_movement(publisher.base, actor, state),
            |state| (state == 139).then(|| crate::training::held_guard(publisher.base, actor))?,
            || crate::training::held_hp(publisher.base, actor));
        }
    }
}

pub(crate) fn tap(key: &str) -> DriverResult<ActionOutcome> {
    press(RequestedKey::Scan(crate::window::key_scan(key)?), TAP, None)
}

pub(crate) fn press_key(index: u16, duration_ms: u32) -> DriverResult<ActionOutcome> {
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
    )
}

pub(crate) fn press_binding(binding: String, duration_ms: u32) -> DriverResult<ActionOutcome> {
    press_observed_binding(binding, duration_ms, false)
}

pub(crate) fn press_observed_binding(binding: String, duration_ms: u32, ordinary: bool) -> DriverResult<ActionOutcome> {
    press(
        RequestedKey::Binding(binding, ordinary),
        key_duration(duration_ms)?,
        None,
    )
}

pub(crate) fn press_binding_chord(
    ids: [String; 2],
    duration_ms: u32,
    lead_frames: u16,
    run: bool,
    binding: roster::Binding,
) -> DriverResult<ActionOutcome> {
    if run && (!matches!(ids[0].as_str(), "I02" | "I04") || lead_frames == 0) {
        return Err(DriverError::new("invalid_input", "A run chord requires horizontal movement and a lead"));
    }
    if run && !supports_run_chord() {
        return Err(DriverError::new("unsupported_build", "Native movement chords are unavailable"));
    }
    let duration = key_duration(duration_ms)?;
    let cell = world::sample(binding, "dungeon_loading")
        .filter(|s| s.position.is_some())
        .and_then(|s| s.cell)
        .ok_or_else(|| DriverError::new("wrong_scene", "Wait for a dungeon room to load"))?;
    press(RequestedKey::Chord(ids, lead_frames, run), duration, Some((binding, cell)))
}

pub(crate) fn press_room_binding(
    id: &str,
    duration_ms: u32,
    binding: roster::Binding,
    cell: world::DungeonCell,
) -> DriverResult<ActionOutcome> {
    press(
        RequestedKey::Binding(id.to_owned(), false),
        key_duration(duration_ms)?,
        Some((binding, cell)),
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

fn scan_code(keys: &[u8], logical: usize) -> Option<u8> {
    let offset = logical.checked_mul(4)?;
    let code = u32::from_le_bytes(keys.get(offset..offset + 4)?.try_into().ok()?);
    u8::try_from(code).ok().filter(|&code| code != 0)
}

pub(crate) fn binding_details(id: String) -> DriverResult<serde_json::Value> {
    crate::window_thread::call(move || {
        let current = action_binding::resolve(id)?;
        let Some(logical) = current.logical else {
            return Ok(json!({"binding": null}));
        };
        let keys = binding()
            .and_then(|base| pointer(base + KEYBOARD))
            .and_then(|keyboard| read::<{ KEY_COUNT * 4 }>(keyboard + SCAN_TABLE))
            .ok_or_else(|| DriverError::new("not_loaded", "S9A5 keyboard is unavailable"))?;
        Ok(json!({"binding":scan_code(&keys, logical).map(|scan| current.describe(scan))}))
    })
}

fn press(
    key: RequestedKey,
    duration: Duration,
    room: Option<(roster::Binding, world::DungeonCell)>,
) -> DriverResult<ActionOutcome> {
    let (send, result) = mpsc::sync_channel(1);
    let (logical, scan, details) = crate::window_thread::call(move || {
        let unavailable = || DriverError::new("not_loaded", "S9A5 keyboard is unavailable");
        let base = binding().ok_or_else(unavailable)?;
        if let Some((roster, cell)) = room {
            if roster.scene() != Some("dungeon_loading")
                || world::dungeon_cell(base, roster) != Some(cell)
            {
                return Err(DriverError::new(
                    "room_changed",
                    "The original dungeon room is no longer active",
                ));
            }
        }
        let keyboard = pointer(base + KEYBOARD).ok_or_else(unavailable)?;
        let keys = read::<{ KEY_COUNT * 4 }>(keyboard + SCAN_TABLE).ok_or_else(unavailable)?;
        let unbound = || DriverError::new("key_unbound", "The S9A5 key has no engine binding");
        let mut chord = None;
        let resolve = |id| {
            let current = action_binding::resolve(id)?;
            let logical = current.logical.ok_or_else(unbound)?;
            let scan = scan_code(&keys, logical).ok_or_else(unbound)?;
            Ok::<_, DriverError>((logical, scan, current.describe(scan)))
        };
        let held_actor = if let RequestedKey::Binding(_, ordinary) = &key {
            roster::Binding::resolve().and_then(|binding| {
                if world::room_index(base, binding)? == crate::training::MAP {
                    Some((world::dungeon_actor(base)?, None))
                } else if *ordinary {
                    Some((crate::training::ordinary_actor(base, binding)?, Some(binding)))
                } else { None }
            })
        } else { None };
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
                let (logical, scan, description) = resolve(id)?;
                (logical, scan, Some(description))
            }
            RequestedKey::Chord([first, second], requested, run) => {
                let (logical, scan, a) = resolve(first)?;
                let (other, other_scan, b) = resolve(second)?;
                if logical == other || scan == other_scan {
                    return Err(DriverError::new("invalid_input", "Choose two distinct bound keys"));
                }
                chord = Some(Chord {
                    logical: other as u32,
                    scan: other_scan.into(),
                    command_frame: command_input::registered(base, other as u32),
                    requested,
                    frames: 0,
                    poll_ready: false,
                    second_at: None,
                    run: run.then(RunTap::default),
                });
                (logical, scan, Some(json!([a, b])))
            }
        };
        let mut pending = PENDING.lock().map_err(|_| unavailable())?;
        if pending.as_ref().is_some_and(|tap| tap.keyboard == keyboard) {
            return Err(DriverError::new("busy", "An S9A5 key is still pending"));
        }
        install(base, keyboard).ok_or_else(unavailable)?;
        *pending = Some(Tap {
            keyboard,
            logical: logical as u32,
            scan: scan.into(),
            deadline: Instant::now() + if chord.is_some_and(|c| c.run.is_some()) {
                RUN_PRELUDE_LIMIT
            } else { duration + Duration::from_millis(700) },
            duration,
            started: None,
            command_frame: command_input::registered(base, logical as u32),
            command_released: false,
            chord,
            held_actor,
            actions: Default::default(),
            result: send,
        });
        Ok((logical, scan, details))
    })?;
    let release = result
        .recv_timeout(duration + Duration::from_secs(1))
        .map_err(|_| DriverError::new("outcome_unknown", "S9A5 key release was not confirmed"))?
        .ok_or_else(|| DriverError::new("not_loaded", "The S9A5 input frame was inactive"))?;
    let mut detail = json!({"engineKeyIndex":logical,"scanCode":scan,"heldMs":release.held.as_millis() as u64,
        "transport":"native_key_frame","keyPublished":true,"commandFramePublished":release.command_frame,
        "released":true,"releaseInterrupted":release.held < duration});
    release.actions.append_to(&mut detail);
    let mut status = ActionPhase::Dispatched;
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
        if chord.second_at.is_none() {
            status = ActionPhase::Rejected;
            detail["keyPublished"] = json!(false);
            detail["firstKeyPublished"] = json!(true);
            detail["reason"] = json!(if chord.run.is_some_and(|r| !r.sustained()) {
                "run_gesture_incomplete"
            } else { "lead_frames_timeout" });
        }
    } else if let Some(binding) = details {
        detail["binding"] = binding;
    }
    Ok(ActionOutcome { status, detail })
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
        assert!(matches!(run.prepare(at(0), false, true), RunFrame::FirstDown));
        assert!(matches!(run.prepare(at(65), true, true), RunFrame::FirstDown));
        run.frame.take();
        assert!(matches!(run.prepare(at(66), true, true), RunFrame::Up));
        run.edges.record_up(at(66));
        run.frame.take();
        assert!(matches!(run.prepare(at(161), true, true), RunFrame::Wait));
        run.frame.take();
        assert!(matches!(run.prepare(at(162), false, true), RunFrame::Sustain));
        assert!(run.sustained());
    }

    fn chord(requested: u16) -> Chord {
        Chord { logical: 5, scan: 45, command_frame: true, requested, frames: 0, poll_ready: false, second_at: None, run: None }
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
