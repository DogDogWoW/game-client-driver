use super::{
    capture, hud, layout_binding, pointer, read, slot_rect, word, Binding, Layout, Rectangle,
    Shortcuts, Window, PAGE_SKILLS, SLOT_COUNT,
};
use crate::window_thread;
use driver_api::{ActionOutcome, ActionPhase, DriverError, DriverResult};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

const ROOT_TABLE: usize = 0x9B4_B648;
const ROOT_UPDATE: usize = 0x636_ABA0;
const TOWN_TABLE: usize = 0x9AF_2410;
const TOWN_UPDATE: usize = 0x61A_4320;
const POINT: usize = 0xD59_5CC0;
const FRAME: usize = 0xC5B_7A50;
const LEFT_BUTTON: usize = 0xD59_5C80;
const TASK: usize = 0xD59_5D08;
const HOVER: usize = 0xC08_C2AC;
const BUTTON_EDGE: usize = 0x636_7930;
const DEADLINE: Duration = Duration::from_millis(850);

struct Hooks {
    base: usize,
    original_root: unsafe extern "system" fn(usize) -> i32,
    original_town: unsafe extern "system" fn(usize),
    edge: unsafe extern "system" fn(u32),
    root_table: [usize; 66],
    town_table: [usize; 59],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    CheckTarget,
    CheckSource,
    Down,
    Up,
    Finished,
}

struct PointSample {
    frame: u32,
    previous: u64,
    published: u64,
}

struct Drag {
    scene: Binding,
    root: usize,
    town: usize,
    manager: usize,
    request: Request,
    sample: Shortcuts,
    stop: Arc<AtomicBool>,
    down_sent: bool,
    released: bool,
    hud: usize,
    source: Rectangle,
    target: Rectangle,
    released_to_target: bool,
    original_point: Option<PointSample>,
    phase: Phase,
    expires: Instant,
    outcome: Option<&'static str>,
    native_hit: Option<u32>,
    picked: bool,
    trace: Vec<Value>,
    send: mpsc::SyncSender<Value>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    character: String,
    window_ref: String,
    page: u32,
    source_slot: usize,
    target_slot: usize,
    #[serde(rename = "skillId")]
    source_skill: u32,
    level: u32,
    #[serde(rename = "targetSkillId")]
    target_skill: Option<u32>,
    target_level: Option<u32>,
}

pub(crate) struct Command {
    request: Request,
    expected: Layout,
}

impl Request {
    pub(crate) fn valid(&self) -> bool {
        self.page < 2
            && dnf_skill::valid_move(
                self.source_slot as u64,
                self.target_slot as u64,
                self.source_skill.into(),
                self.level.into(),
                SLOT_COUNT,
                PAGE_SKILLS,
            )
            && dnf_skill::valid_target(
                self.source_skill,
                self.target_skill.map(u64::from),
                self.target_level.map(u64::from),
                PAGE_SKILLS,
            )
    }

    fn matches(&self, current: &Shortcuts) -> bool {
        self.valid()
            && current.sample.page == self.page
            && current.sample.skills[self.source_slot] == Some(self.source_skill)
            && current.levels[self.source_slot] == Some(self.level)
            && current.sample.skills[self.target_slot] == self.target_skill
            && current.levels[self.target_slot] == self.target_level
    }

    fn same_source(&self, before: &Shortcuts, current: &Shortcuts) -> bool {
        let slot = self.source_slot;
        before.sample.actor == current.sample.actor
            && before.sample.page == current.sample.page
            && before.sample.shortcuts == current.sample.shortcuts
            && before.sample.skills[slot] == current.sample.skills[slot]
            && before.links[slot] == current.links[slot]
            && before.levels[slot] == current.levels[slot]
    }

    fn moved(&self, before: Shortcuts, current: &Shortcuts) -> bool {
        if !self.matches(&before) {
            return false;
        }
        let mut expected = before;
        expected
            .sample
            .skills
            .swap(self.source_slot, self.target_slot);
        expected.levels.swap(self.source_slot, self.target_slot);
        expected.links.swap(self.source_slot, self.target_slot);
        expected == *current
    }

    pub(crate) fn bind(self, window: &mut Window, epoch: u64) -> DriverResult<Command> {
        if !self.valid() {
            return Err(DriverError::new(
                "invalid_params",
                "Expected distinct slots and complete skill/level pairs",
            ));
        }
        let stale = || {
            DriverError::new(
                "binding_changed",
                "Refresh both shortcut endpoints and the current window",
            )
        };
        let layout = window.current.as_ref().ok_or_else(stale)?;
        if self.window_ref != format!("s9a5:shortcuts:{}", window.sequence)
            || layout.epoch != epoch
            || layout.character.as_deref() != Some(self.character.as_str())
            || !self.matches(&layout.shortcuts)
        {
            return Err(stale());
        }
        Ok(Command {
            request: self,
            expected: window.current.take().ok_or_else(stale)?,
        })
    }

    fn terminal(&self, mut detail: Value) -> ActionOutcome {
        detail["page"] = json!(self.page);
        detail["sourceRef"] = json!(self.window_ref);
        detail["sourceSlot"] = json!(self.source_slot);
        detail["targetSlot"] = json!(self.target_slot);
        detail["skillId"] = json!(self.source_skill);
        detail["level"] = json!(self.level);
        if let Some((id, level)) = self.target_skill.zip(self.target_level) {
            detail["targetSkillId"] = json!(id);
            detail["targetLevel"] = json!(level);
        }
        detail["dispatchPath"] = json!("native_shortcut_drag");
        let status = if detail["released"] == true
            && detail["status"] == "observed"
            && detail["picked"] == true
            && detail["delivered"] == true
        {
            detail["observed"] = json!(true);
            detail["dispatched"] = json!(true);
            ActionPhase::Observed
        } else if detail["released"] == true && detail["downSent"] == false {
            detail["notExecuted"] = json!(true);
            detail["dispatched"] = json!(false);
            if detail["stopRequested"] == true {
                detail["code"] = json!("ACTION_CANCELLED");
            }
            ActionPhase::Rejected
        } else {
            if detail["delivered"] == true {
                detail["dispatched"] = json!(true);
            }
            detail["partial"] = json!(true);
            detail["pending"] = json!(true);
            detail["code"] = json!("OUTCOME_UNKNOWN");
            ActionPhase::Dispatched
        };
        ActionOutcome { status, detail }
    }
}

fn control_id(slot: usize) -> u32 {
    if slot < 7 {
        0x144 + slot as u32
    } else {
        0x13c + (slot - 7) as u32
    }
}

fn center(rect: Rectangle) -> Option<u64> {
    let x = u32::try_from(rect.x.checked_add(rect.width / 2)?).ok()?;
    let y = u32::try_from(rect.y.checked_add(rect.height / 2)?).ok()?;
    Some(u64::from(x) | (u64::from(y) << 32))
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();
static PENDING: Mutex<Option<Drag>> = Mutex::new(None);

fn root(base: usize, hud: usize) -> Option<usize> {
    slot_rect(base, hud, 0)?;
    let mut child = pointer(hud + 0x100)?;
    for id in [0x143, 0x136, 0x120, 0x113, 0x37, 0xf17] {
        let owner = pointer(child + 0x180)?;
        let parent = pointer(child + 0x178)?;
        if word(owner + 8)? == 0 || word(parent + 0x258)? != id {
            return None;
        }
        child = parent;
    }
    (read(child + 0x178)? == [0; 16]
        && read(child + 0x200)? == [0; 8]
        && read(child + 0x23a)? == [1])
    .then_some(child)
}

fn town(base: usize) -> Option<usize> {
    let modules = pointer(base + 0xC59_8F58)?;
    (word(modules + 0x1d0)? == 1).then_some(())?;
    pointer(modules + 0x1e0)
}

pub(crate) fn supported() -> bool {
    layout_binding().is_some_and(|base| matched(base).is_some())
}

fn matched(base: usize) -> Option<(usize, usize)> {
    let rt = base + ROOT_TABLE;
    let tt = base + TOWN_TABLE;
    if read(base + ROOT_UPDATE)? != *b"\x40\x53\x48\x83\xec\x20\x80\xb9\x3a\x02\x00\x00\x00\x48\x8b\xd9\x74\x46"
        || pointer(rt - 8)? != base + 0xA67_4458
        || pointer(rt + 7 * 8)? != base + ROOT_UPDATE
        || pointer(rt + 65 * 8)? != base + 0xA67_4480
        || pointer(tt - 8)? != base + 0xA66_6280
        || pointer(tt + 8)? != base + TOWN_UPDATE
        || pointer(tt + 58 * 8)? != base + 0xA66_6328
        || read(base + 0x61A_4365)? != *b"\xe8\xe6\x89\xd5\xfe"
        || read(base + 0x4EE_1385)? != *b"\x49\x63\x86\xd0\x01\x00\x00\x49\x8b\x8c\xc6\xd8\x01\x00\x00\x48\x8b\x01\xff\x50\x08"
        || read(base + BUTTON_EDGE)? != *b"\xc6\x05\x55\xe3\x22\x07\x00\x89\x0d\x2b\xe3\x22\x07\x83\xf9\x01"
        || read(base + 0x636_6E3C)? != *b"\x48\x8b\x05\x7d\xee\x22\x07"
    { return None; }
    Some((rt, tt))
}

fn checked_hooks(base: usize) -> Option<&'static Hooks> {
    let (rt, tt) = matched(base)?;
    if HOOKS.get().is_none() {
        let root = read::<{ 66 * 8 }>(rt - 8)?;
        let scene = read::<{ 59 * 8 }>(tt - 8)?;
        let mut root_table = std::array::from_fn(|i| {
            usize::from_le_bytes(root[i * 8..(i + 1) * 8].try_into().unwrap())
        });
        let mut town_table = std::array::from_fn(|i| {
            usize::from_le_bytes(scene[i * 8..(i + 1) * 8].try_into().unwrap())
        });
        root_table[8] = root_update as *const () as usize;
        town_table[2] = town_update as *const () as usize;
        let _ = HOOKS.set(Hooks {
            base,
            original_root: unsafe {
                std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> i32>(
                    base + ROOT_UPDATE,
                )
            },
            original_town: unsafe {
                std::mem::transmute::<usize, unsafe extern "system" fn(usize)>(base + TOWN_UPDATE)
            },
            edge: unsafe {
                std::mem::transmute::<usize, unsafe extern "system" fn(u32)>(base + BUTTON_EDGE)
            },
            root_table,
            town_table,
        });
    }
    HOOKS.get()
}

fn swap_table(object: usize, old: usize, new: usize) -> bool {
    unsafe { &*(object as *const AtomicUsize) }
        .compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

fn payload(manager: usize) -> Option<[u32; 3]> {
    let bytes = read::<12>(manager + 0x2bc80)?;
    Some(std::array::from_fn(|i| {
        u32::from_le_bytes(bytes[i * 4..(i + 1) * 4].try_into().unwrap())
    }))
}

pub(super) fn available(base: usize, manager: usize) -> bool {
    PENDING.try_lock().is_ok_and(|pending| pending.is_none()) && idle(base, manager)
}

fn idle(base: usize, manager: usize) -> bool {
    read(base + LEFT_BUTTON) == Some([0])
        && read(manager + 0x2bcb8) == Some([0])
        && read(manager + 0x2bca8) == Some([0; 8])
        && word(base + TASK) == Some(0)
        && payload(manager) == Some([47, 0, 0])
}

fn state(base: usize, probe: &Drag, phase: &str) -> Value {
    json!({"phase":phase, "frame":word(base+FRAME), "hover":probe.native_hit,
        "mouse_task":word(base+TASK), "payload":payload(probe.manager),
        "left_button":read::<1>(base+LEFT_BUTTON).map(|byte|byte[0]),
        "manager_button":read::<1>(probe.manager+0x2bcb8).map(|byte|byte[0]),
        "idle":idle(base,probe.manager)})
}

fn finish(probe: &mut Drag, status: &'static str) {
    probe.phase = Phase::Finished;
    probe.outcome = Some(status);
}

fn restore_point(base: usize, point: PointSample) {
    if word(base + FRAME) == Some(point.frame)
        && read(base + POINT).map(u64::from_le_bytes) == Some(point.published)
    {
        unsafe { ((base + POINT) as *mut u64).write(point.previous) };
    }
}

fn settle(hooks: &Hooks, transaction: &mut Option<Drag>) {
    let Some(status) = transaction.as_ref().and_then(|probe| probe.outcome) else {
        return;
    };
    let Some(probe) = transaction.take() else {
        return;
    };
    let base = hooks.base;
    if let Some(point) = probe.original_point {
        restore_point(base, point);
    }
    let root_active = hud(base).and_then(|(_, current)| root(base, current)) == Some(probe.root);
    let town_active = town(base) == Some(probe.town);
    // Both restorations must run, even when the first one failed.
    let root_restored = root_active
        && swap_table(
            probe.root,
            hooks.root_table.as_ptr().wrapping_add(1) as usize,
            base + ROOT_TABLE,
        );
    let town_restored = town_active
        && swap_table(
            probe.town,
            hooks.town_table.as_ptr().wrapping_add(1) as usize,
            base + TOWN_TABLE,
        );
    let restored = root_restored && town_restored;
    let _ = probe.send.try_send(json!({
        "status":status,"downSent":probe.down_sent,"picked":probe.picked,
        "delivered":probe.released_to_target,"stopRequested":probe.stop.load(Ordering::Acquire),
        "released":restored && (!probe.down_sent || probe.released),"restored":restored,
        "frames":probe.trace,
    }));
}

unsafe extern "system" fn root_update(object: usize) -> i32 {
    let Some(hooks) = HOOKS.get() else {
        return 0;
    };
    let base = hooks.base;
    if let Ok(mut transaction) = PENDING.lock() {
        if let Some(probe) = transaction.as_mut().filter(|probe| {
            probe.root == object && probe.phase != Phase::Finished && probe.original_point.is_none()
        }) {
            let request = &probe.request;
            let expired = Instant::now() >= probe.expires || probe.stop.load(Ordering::Acquire);
            if probe.scene.scene() != Some("town")
                || town(base) != Some(probe.town)
                || hud(base) != Some((probe.manager, probe.hud))
            {
                let status = if probe.down_sent {
                    "outcome_unknown"
                } else {
                    "scene_changed"
                };
                finish(probe, status);
            } else if expired && probe.phase != Phase::Up {
                finish(probe, "cancelled");
            } else if probe.phase == Phase::Down
                && (!idle(base, probe.manager)
                    || capture(base).as_ref() != Some(&probe.sample)
                    || slot_rect(base, probe.hud, request.source_slot) != Some(probe.source)
                    || slot_rect(base, probe.hud, request.target_slot) != Some(probe.target))
            {
                finish(probe, "binding_changed");
            } else {
                let owned = probe.phase == Phase::Up
                    && probe.picked
                    && payload(probe.manager)
                        == Some([1, request.source_skill, request.source_slot as u32])
                    && word(base + TASK) == Some(1)
                    && read(probe.manager + 0x2bcb8) == Some([1]);
                let before_release = (probe.phase == Phase::Up).then(|| capture(base)).flatten();
                let up_at_target = owned
                    && !expired
                    && before_release.as_ref() == Some(&probe.sample)
                    && slot_rect(base, probe.hud, request.source_slot) == Some(probe.source)
                    && slot_rect(base, probe.hud, request.target_slot) == Some(probe.target);
                let rect = if probe.phase == Phase::CheckTarget || up_at_target {
                    Some(probe.target)
                } else if probe.phase == Phase::Up {
                    // Never finish a cancelled drag at the requested destination.
                    // An unrelated live payload must not receive our release edge.
                    let own_press = probe.down_sent
                        && !probe.picked
                        && payload(probe.manager) == Some([47, 0, 0])
                        && word(base + TASK) == Some(0)
                        && read::<1>(base + LEFT_BUTTON) == Some([1]);
                    probe.released = idle(base, probe.manager);
                    if (owned || own_press)
                        && before_release
                            .as_ref()
                            .is_some_and(|now| request.same_source(&probe.sample, now))
                    {
                        slot_rect(base, probe.hud, request.source_slot)
                            .filter(|&rect| rect == probe.source)
                    } else {
                        None
                    }
                } else {
                    Some(probe.source)
                };
                if let (Some(frame), Some(point), Some(center)) = (
                    word(base + FRAME),
                    read(base + POINT),
                    rect.and_then(center),
                ) {
                    probe.original_point = Some(PointSample {
                        frame,
                        previous: u64::from_le_bytes(point),
                        published: center,
                    });
                    // The HUD reads the game-local sample. The town update restores it
                    // after the manager has consumed the button edge.
                    unsafe { ((base + POINT) as *mut u64).write(center) };
                    match probe.phase {
                        Phase::Down => {
                            probe.down_sent = true;
                            unsafe { (hooks.edge)(1) };
                        }
                        Phase::Up => {
                            probe.released_to_target = up_at_target;
                            unsafe { (hooks.edge)(8) };
                        }
                        _ => {}
                    }
                } else {
                    finish(probe, "outcome_unknown");
                }
            }
        }
    }
    let result = unsafe { (hooks.original_root)(object) };
    if let Ok(mut transaction) = PENDING.lock() {
        if let Some(probe) = transaction
            .as_mut()
            .filter(|probe| probe.root == object && probe.original_point.is_some())
        {
            probe.native_hit = word(base + HOVER);
        }
        settle(hooks, &mut transaction);
    }
    result
}

unsafe extern "system" fn town_update(object: usize) {
    let Some(hooks) = HOOKS.get() else {
        return;
    };
    // The natural town update consumes the pointer in the native UI manager.
    unsafe { (hooks.original_town)(object) };
    let base = hooks.base;
    let Ok(mut transaction) = PENDING.lock() else {
        return;
    };
    if let Some(probe) = transaction.as_mut().filter(|probe| probe.town == object) {
        consume_frame(base, probe);
    }
    settle(hooks, &mut transaction);
}

fn consume_frame(base: usize, probe: &mut Drag) {
    let Some(point) = probe.original_point.take() else {
        return;
    };
    let frame = point.frame;
    restore_point(base, point);
    if word(base + FRAME) != Some(frame) {
        if probe.phase == Phase::Down && probe.down_sent {
            // The manager may already own the press. Only unwind this drag.
            probe.stop.store(true, Ordering::Release);
        } else {
            finish(probe, "outcome_unknown");
            return;
        }
    }
    let request = &probe.request;
    match probe.phase {
        Phase::CheckTarget | Phase::CheckSource => {
            let target = probe.phase == Phase::CheckTarget;
            let (label, slot, next) = if target {
                ("check_target", request.target_slot, Phase::CheckSource)
            } else {
                ("check_source", request.source_slot, Phase::Down)
            };
            probe.trace.push(state(base, probe, label));
            if probe.native_hit == Some(control_id(slot)) && idle(base, probe.manager) {
                probe.phase = next;
            } else {
                finish(probe, "endpoint_obscured");
            }
        }
        Phase::Down => {
            probe.trace.push(state(base, probe, "down"));
            probe.picked = word(base + TASK) == Some(1)
                && payload(probe.manager)
                    == Some([1, request.source_skill, request.source_slot as u32])
                && read(probe.manager + 0x2bcb8) == Some([1]);
            probe.phase = Phase::Up;
        }
        Phase::Up => {
            probe.trace.push(state(base, probe, "up"));
            probe.released = idle(base, probe.manager);
            let status = if !probe.released {
                "outcome_unknown"
            } else if !probe.picked || !probe.released_to_target {
                "cancelled"
            } else {
                if hud(base) == Some((probe.manager, probe.hud))
                    && slot_rect(base, probe.hud, request.source_slot) == Some(probe.source)
                    && slot_rect(base, probe.hud, request.target_slot) == Some(probe.target)
                    && capture(base).is_some_and(|sample| request.moved(probe.sample, &sample))
                {
                    "observed"
                } else {
                    "dispatched"
                }
            };
            finish(probe, status);
        }
        Phase::Finished => {}
    }
}

pub(crate) fn drag(
    scene: Binding,
    command: Command,
    stop: Arc<AtomicBool>,
) -> DriverResult<ActionOutcome> {
    let Command { request, expected } = command;
    let receipt = request.clone();
    let signal = stop.clone();
    let unavailable = || DriverError::new("not_loaded", "S9A5 native shortcut drag is unavailable");
    let (send, recv) = mpsc::sync_channel(1);
    let armed = window_thread::call(move || {
        if stop.load(Ordering::Acquire) {
            return Err(DriverError::new(
                "ACTION_CANCELLED",
                "Shortcut drag cancelled before dispatch",
            ));
        }
        if scene.scene() != Some("town") {
            return Err(unavailable());
        }
        let base = layout_binding().ok_or_else(unavailable)?;
        let (manager, hud) = hud(base).ok_or_else(unavailable)?;
        let sample = capture(base).ok_or_else(unavailable)?;
        if sample != expected.shortcuts
            || (manager, hud) != (expected.manager, expected.hud)
            || crate::inventory::character_name(sample.sample.actor.0).as_deref()
                != Some(request.character.as_str())
            || !request.matches(&sample)
        {
            return Err(DriverError::new(
                "binding_changed",
                "Refresh the current skill page and both source and target slots",
            ));
        }
        if !idle(base, manager) {
            return Err(DriverError::new(
                "input_busy",
                "The native pointer is already occupied",
            ));
        }
        let source = slot_rect(base, hud, request.source_slot)
            .filter(|&rect| center(rect).is_some())
            .ok_or_else(unavailable)?;
        let target = slot_rect(base, hud, request.target_slot)
            .filter(|&rect| center(rect).is_some())
            .ok_or_else(unavailable)?;
        if source != expected.rects[request.source_slot]
            || target != expected.rects[request.target_slot]
        {
            return Err(DriverError::new(
                "binding_changed",
                "Shortcut layout changed before press",
            ));
        }
        let root = root(base, hud).ok_or_else(unavailable)?;
        let town = town(base).ok_or_else(unavailable)?;
        let hooks = checked_hooks(base).ok_or_else(unavailable)?;
        let mut transaction = PENDING.lock().map_err(|_| unavailable())?;
        if transaction.is_some()
            || !swap_table(
                town,
                base + TOWN_TABLE,
                hooks.town_table.as_ptr().wrapping_add(1) as usize,
            )
        {
            return Err(unavailable());
        }
        if !swap_table(
            root,
            base + ROOT_TABLE,
            hooks.root_table.as_ptr().wrapping_add(1) as usize,
        ) {
            if !swap_table(
                town,
                hooks.town_table.as_ptr().wrapping_add(1) as usize,
                base + TOWN_TABLE,
            ) {
                return Err(DriverError::new(
                    "OUTCOME_UNKNOWN",
                    "Could not restore the registered input owner",
                ));
            }
            return Err(unavailable());
        }
        *transaction = Some(Drag {
            scene,
            root,
            town,
            manager,
            request,
            sample,
            stop,
            down_sent: false,
            released: false,
            hud,
            source,
            target,
            released_to_target: false,
            original_point: None,
            phase: Phase::CheckTarget,
            expires: Instant::now() + DEADLINE,
            outcome: None,
            native_hit: None,
            picked: false,
            trace: Vec::with_capacity(4),
            send,
        });
        Ok(())
    });
    if let Err(error) = armed {
        if !error.code.eq_ignore_ascii_case("outcome_unknown") {
            return Err(error);
        }
        signal.store(true, Ordering::Release);
        return Ok(receipt.terminal(
            json!({"released":false,"status":"outcome_unknown","reason":error.message}),
        ));
    }
    let detail = recv.recv_timeout(DEADLINE).unwrap_or_else(|_| {
        signal.store(true, Ordering::Release);
        // A stalled pre-press transaction can be withdrawn on its owner
        // thread. Once pressed, the original callback owns the release edge.
        let _ = window_thread::call(move || {
            if let (Some(hooks), Ok(mut pending)) = (HOOKS.get(), PENDING.lock()) {
                if let Some(probe) = pending
                    .as_mut()
                    .filter(|probe| Arc::ptr_eq(&probe.stop, &signal) && !probe.down_sent)
                {
                    finish(probe, "cancelled");
                    settle(hooks, &mut pending);
                }
            }
            Ok(())
        });
        recv.try_recv().unwrap_or_else(
            |_| json!({"released":false,"status":"outcome_unknown","stopRequested":true}),
        )
    });
    Ok(receipt.terminal(detail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skill_bar::Sample;

    fn request() -> Request {
        serde_json::from_value(json!({"character":"QA","windowRef":"s9a5:shortcuts:4",
            "sourceSlot":2,"targetSlot":6,"page":1,"skillId":42,"level":3}))
        .unwrap()
    }

    fn before() -> Shortcuts {
        let mut slots = Shortcuts {
            sample: Sample {
                actor: (20, 21),
                page: 1,
                shortcuts: 22,
                skills: [None; SLOT_COUNT],
            },
            links: [0; SLOT_COUNT],
            levels: [None; SLOT_COUNT],
        };
        slots.sample.skills[2] = Some(42);
        slots.levels[2] = Some(3);
        slots.links[2] = 300;
        slots
    }

    #[test]
    fn shortcut_move_binds_one_owner_and_verifies_both_levels_after_swap() {
        let mut request = request();
        let mut current = before();
        assert!(request.matches(&current));
        current.sample.skills[6] = Some(75);
        current.levels[6] = Some(9);
        current.links[6] = 800;
        assert!(!request.matches(&current));
        request.target_skill = Some(75);
        assert!(!request.valid());
        request.target_level = Some(9);
        assert!(request.matches(&current));
        let mut interrupted = current;
        interrupted.levels[6] = Some(1);
        assert!(!request.matches(&interrupted));
        assert!(request.same_source(&current, &interrupted));
        interrupted.sample.page = 0;
        assert!(!request.same_source(&current, &interrupted));
        interrupted.sample.page = 1;
        interrupted.links[2] += 1;
        assert!(!request.same_source(&current, &interrupted));
        let mut after = current;
        after.sample.skills.swap(2, 6);
        after.links.swap(2, 6);
        assert!(!request.moved(current, &after));
        after.levels.swap(2, 6);
        assert!(request.moved(current, &after));
        let mut unrelated = after;
        unrelated.links[4] ^= 1;
        assert!(!request.moved(current, &unrelated));
        let mut unrelated = after;
        unrelated.sample.skills[4] = Some(75);
        assert!(!request.moved(current, &unrelated));
        after.sample.actor.1 += 1;
        assert!(!request.moved(current, &after));
        after.sample.actor = current.sample.actor;
        after.sample.page = 0;
        assert!(!request.moved(current, &after));
        request.source_slot = 14;
        assert!(!request.matches(&current));
    }

    #[test]
    fn shortcut_reference_expires_on_reopen_and_after_one_use() {
        let rect = Rectangle {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
        let mut window = Window {
            sequence: 4,
            current: Some(Layout {
                epoch: 9,
                manager: 1,
                hud: 2,
                character: Some("QA".into()),
                shortcuts: before(),
                rects: [rect; SLOT_COUNT],
            }),
        };
        assert!(request().bind(&mut window, 10).is_err());
        let mut other = request();
        other.character = "QB".into();
        assert!(other.bind(&mut window, 9).is_err());
        assert!(request().bind(&mut window, 9).is_ok());
        assert!(request().bind(&mut window, 9).is_err());
    }

    #[test]
    fn shortcut_drag_partial_and_cleanup_failures_do_not_claim_execution_or_retry() {
        let input = request();
        let before = input.terminal(
            json!({"status":"cancelled","released":true,"downSent":false,"stopRequested":true}),
        );
        assert_eq!(before.status, ActionPhase::Rejected);
        assert_eq!(before.detail["notExecuted"], true);
        for detail in [
            json!({"status":"cancelled","downSent":true,"released":true}),
            json!({"status":"outcome_unknown","picked":true,"released":false}),
            json!({"status":"observed","picked":true,"delivered":true,"released":false}),
            json!({"status":"dispatched","picked":true,"delivered":true,"released":true}),
        ] {
            let receipt = input.terminal(detail);
            assert_eq!(receipt.detail["code"], "OUTCOME_UNKNOWN");
            assert_eq!(receipt.detail["partial"], true);
            assert_ne!(receipt.detail["notExecuted"], true);
            assert_ne!(receipt.status, ActionPhase::Observed);
        }
        let observed = input
            .terminal(json!({"status":"observed","picked":true,"delivered":true,"released":true}));
        assert_eq!(observed.status, ActionPhase::Observed);
    }
}
