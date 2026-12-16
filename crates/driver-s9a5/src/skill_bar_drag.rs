use super::{
    capture, hud, layout_binding, pointer, read, slot_rect, word, Binding, Rectangle, Sample,
};
use crate::window_thread;
use driver_dnf::{DriverError, DriverResult};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Mutex, OnceLock,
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
pub(crate) const EXTENSION: &str = "s9a5.skill_bar_drag";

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
    sample: Sample,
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

#[derive(Clone, Copy)]
struct Request {
    page: u32,
    source_slot: usize,
    target_slot: usize,
    source_skill: u32,
    target_skill: Option<u32>,
}

impl Request {
    fn parse(args: Value) -> Option<Self> {
        let args = args.as_object().filter(|args| args.len() == 5)?;
        let number = |key, limit| args.get(key)?.as_u64().filter(|&value| value < limit);
        let page = number("expected_page", 2)? as u32;
        let source_slot = number("source_slot", 14)? as usize;
        let target_slot = number("target_slot", 14)? as usize;
        let source_skill = number("source_skill_id", 512)? as u32;
        let target_skill = match args.get("target_skill_id")? {
            Value::Null => None,
            _ => Some(number("target_skill_id", 512)? as u32),
        };
        (source_slot != target_slot && Some(source_skill) != target_skill).then_some(Self {
            page,
            source_slot,
            target_slot,
            source_skill,
            target_skill,
        })
    }

    fn matches(self, current: &Sample) -> bool {
        current.page == self.page
            && current.skills[self.source_slot] == Some(self.source_skill)
            && current.skills[self.target_slot] == self.target_skill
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
    if root_active {
        swap_table(
            probe.root,
            hooks.root_table.as_ptr().wrapping_add(1) as usize,
            base + ROOT_TABLE,
        );
    }
    if town_active {
        swap_table(
            probe.town,
            hooks.town_table.as_ptr().wrapping_add(1) as usize,
            base + TOWN_TABLE,
        );
    }
    let _ = probe.send.try_send(json!({
        "status":status,"page":probe.request.page,
        "source_slot":probe.request.source_slot,"target_slot":probe.request.target_slot,
        "picked":probe.picked,"released_to_target":probe.released_to_target,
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
            let request = probe.request;
            let expired = Instant::now() >= probe.expires;
            if probe.scene.scene() != Some("town")
                || town(base) != Some(probe.town)
                || hud(base) != Some((probe.manager, probe.hud))
            {
                let status = if probe.picked {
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
                let up_at_target = probe.phase == Phase::Up
                    && probe.picked
                    && !expired
                    && capture(base).as_ref() == Some(&probe.sample)
                    && slot_rect(base, probe.hud, request.target_slot) == Some(probe.target);
                let rect = if probe.phase == Phase::CheckTarget || up_at_target {
                    Some(probe.target)
                } else if probe.phase == Phase::Up {
                    slot_rect(base, probe.hud, request.source_slot)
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
                        Phase::Down => unsafe { (hooks.edge)(1) },
                        Phase::Up => {
                            probe.released_to_target = up_at_target;
                            unsafe { (hooks.edge)(8) };
                        }
                        _ => {}
                    }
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
        finish(probe, "outcome_unknown");
        return;
    }
    let request = probe.request;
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
            let status = if !idle(base, probe.manager) {
                "outcome_unknown"
            } else if !probe.picked || !probe.released_to_target {
                "cancelled"
            } else {
                let mut expected = probe.sample.skills;
                expected.swap(request.source_slot, request.target_slot);
                if capture(base).is_some_and(|sample| {
                    sample.actor == probe.sample.actor
                        && sample.page == request.page
                        && sample.skills == expected
                }) {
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

pub(crate) fn drag(scene: Binding, args: Value) -> DriverResult<Value> {
    let request = Request::parse(args).ok_or_else(|| {
        DriverError::new(
            "invalid_params",
            "Expected distinct slots, their current skills, and expected_page",
        )
    })?;
    let unavailable = || DriverError::new("not_loaded", "S9A5 native shortcut drag is unavailable");
    let (send, recv) = mpsc::sync_channel(1);
    window_thread::call(move || {
        if scene.scene() != Some("town") {
            return Err(unavailable());
        }
        let base = layout_binding().ok_or_else(unavailable)?;
        let (manager, hud) = hud(base).ok_or_else(unavailable)?;
        let sample = capture(base).ok_or_else(unavailable)?;
        if !request.matches(&sample) {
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
        let root = root(base, hud).ok_or_else(unavailable)?;
        let town = town(base).ok_or_else(unavailable)?;
        let hooks = checked_hooks(base).ok_or_else(unavailable)?;
        let mut transaction = PENDING.lock().map_err(|_| unavailable())?;
        if let Some(pending) = transaction.as_mut() {
            if pending.root != root || pending.town != town || pending.manager != manager {
                finish(pending, "outcome_unknown");
            } else if Instant::now() >= pending.expires
                && pending.phase != Phase::Up
                && pending.original_point.is_none()
            {
                finish(pending, "cancelled");
            }
        }
        settle(hooks, &mut transaction);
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
            swap_table(
                town,
                hooks.town_table.as_ptr().wrapping_add(1) as usize,
                base + TOWN_TABLE,
            );
            return Err(unavailable());
        }
        *transaction = Some(Drag {
            scene,
            root,
            town,
            manager,
            request,
            sample,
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
            trace: Vec::new(),
            send,
        });
        Ok(())
    })?;
    recv.recv_timeout(DEADLINE).map_err(|_| {
        DriverError::new(
            "outcome_unknown",
            "The original hotbar frame did not complete",
        )
    })
}
