//! Town input for S9A5. Let the normal town update consume a direction
//! in its two existing input queries. Keep direct movement available separately.
use crate::{
    native::{image, pointer, read},
    roster::Binding,
    window_thread, world,
};
use driver_dnf::{ApiVersion, DriverError, DriverResult, Extension};
use serde_json::{Value, json};
use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

pub(crate) const NAME: &str = "s9a5.town_walk";
const INPUT_TABLE: usize = 0x9b05b88;
const QUERY: usize = 0x624d3b0;
const X_GROUP: usize = 0xc601a00;
const Y_GROUP: usize = 0xc601a20;
const NO_INPUT: i32 = -1;
const ENTRIES: usize = 34; // RTTI locator followed by the 33 virtual methods.

pub(crate) fn extension() -> Extension {
    Extension {
        name: NAME.into(),
        version: ApiVersion::V1,
        params: json!({"type":"object","additionalProperties":false,"required":["direction","durationMs"],
            "properties":{"direction":{"enum":["left","right","up","down"]},
            "durationMs":{"type":"integer","minimum":1,"maximum":2000}}}),
        result: json!({"type":"object","required":["status","transport","appliedFrames","heldMs","released","releaseInterrupted"]}),
    }
}

fn params(value: &Value) -> Option<(i32, Duration)> {
    if value.as_object()?.len() != 2 {
        return None;
    }
    let key = match value.get("direction")?.as_str()? {
        "up" => 0,
        "down" => 1,
        "left" => 2,
        "right" => 3,
        _ => return None,
    };
    let ms = value.get("durationMs")?.as_u64()?;
    (1..=2000)
        .contains(&ms)
        .then(|| (key, Duration::from_millis(ms)))
}

fn group(base: usize, offset: usize, expected: [i32; 2]) -> Option<()> {
    let start = pointer(base + offset + 8)?;
    let end = pointer(base + offset + 16)?;
    (end.checked_sub(start)? == 8
        && read::<8>(start)? == expected.map(i32::to_le_bytes).as_flattened())
    .then_some(())
}

pub(crate) fn supported() -> bool {
    image().is_some_and(|b| {
        pointer(b + INPUT_TABLE + 0x48) == Some(b + QUERY)
            && pointer(b + INPUT_TABLE + 32 * 8) == Some(b + 0x624cd10)
            && read(b + 0x509e3db) == Some(*b"\x49\x8b\xce\xe8\x5d\x91\xfd\xff")
            && read(b + 0x507760f)
                == Some(*b"\x48\x8d\x15\xea\xa3\x58\x07\x48\x8b\xc8\x4c\x8b\x00\x41\xff\x50\x48")
            && read(b + 0x507763b)
                == Some(*b"\x48\x8d\x15\xde\xa3\x58\x07\x48\x8b\xc8\x4c\x8b\x00\x41\xff\x50\x48")
            && read(b + 0x507769a) == Some(*b"\x89\x8b\xe4\x11\x00\x00\x89\x83\xe8\x11\x00\x00")
            && read(b + 0x4f00dfd) == Some(*b"\x48\xff\xa2\x48\x22\x00\x00")
            && read(b + 0x517b080) == Some(*b"\x48\x8b\x81\x30\x07\x01\x00\x48\x85\xc0")
            && read(b + 0x624d3cc)
                == Some(
                    *b"\x4c\x8b\x51\x40\x48\xb8\xab\xaa\xaa\xaa\xaa\xaa\xaa\x2a\x4c\x8b\x41\x48",
                )
            && read(b + 0x624d4fb) == Some(*b"\xb8\xff\xff\xff\xff")
            && read(b + 0x624d52f) == Some(*b"\x8b\x04\xc1")
    })
}

struct Methods {
    base: usize,
    original: unsafe extern "system" fn(usize, usize) -> i32,
    table: [usize; ENTRIES],
}
static METHODS: OnceLock<Methods> = OnceLock::new();
static ACTIVE: Mutex<Option<Walk>> = Mutex::new(None);

impl Methods {
    fn instance(base: usize) -> Option<&'static Self> {
        if !supported() {
            return None;
        }
        let bytes = read::<{ ENTRIES * 8 }>(base + INPUT_TABLE - 8)?;
        let methods = METHODS.get_or_init(|| {
            let mut table = std::array::from_fn(|i| {
                usize::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap())
            });
            let original = unsafe {
                std::mem::transmute::<usize, unsafe extern "system" fn(usize, usize) -> i32>(
                    table[10],
                )
            };
            table[10] = query as *const () as usize;
            Self {
                base,
                original,
                table,
            }
        });
        (methods.base == base).then_some(methods)
    }
    fn table(&self) -> usize {
        self.table.as_ptr().wrapping_add(1) as usize
    }
}

fn swap(object: usize, old: usize, new: usize) -> bool {
    // The verified input object belongs to the current player on the window thread.
    if object % 8 != 0 || pointer(object) != Some(old) {
        return false;
    }
    unsafe { &*(object as *const AtomicUsize) }
        .compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

fn controller(base: usize) -> Option<usize> {
    let player = world::player_actor(base)?.0;
    if pointer(pointer(player)? + 0x2248)? != base + 0x517b080 {
        return None;
    }
    pointer(player + 0x10730)
}

struct Walk {
    scene: Binding,
    thread: u32,
    actor: usize,
    model: usize,
    key: i32,
    started: Instant,
    duration: Duration,
    applied: u32,
    interrupted: bool,
    during: Option<Value>,
}

fn eligible(scene: Binding, base: usize, actor: usize) -> bool {
    scene.scene() == Some("town")
        && world::town_actor(base) == Some(actor)
        && read(actor + 0x9f8) == Some([0])
        && read(actor + 0x1f20).is_some_and(|b| u32::from_le_bytes(b) != 0x10)
}

fn direction(key: i32, group: usize, original: i32, elapsed: Duration, duration: Duration) -> i32 {
    if elapsed < duration
        && original == NO_INPUT
        && group == if key < 2 { Y_GROUP } else { X_GROUP }
    {
        key
    } else {
        original
    }
}

unsafe extern "system" fn query(model: usize, list: usize) -> i32 {
    let Some(m) = METHODS.get() else {
        return NO_INPUT;
    };
    let original = unsafe { (m.original)(model, list) };
    let Some(offset @ (X_GROUP | Y_GROUP)) = list.checked_sub(m.base) else {
        return original;
    };
    let Ok(mut active) = ACTIVE.try_lock() else {
        return original;
    };
    let Some(w) = active.as_mut() else {
        return original;
    };
    if w.model != model || w.thread != unsafe { GetCurrentThreadId() } {
        return original;
    }
    if w.interrupted || w.started.elapsed() >= w.duration {
        // The object is still alive on its own query stack. Release even if
        // the separate window message for the receipt has not run yet.
        swap(model, m.table(), m.base + INPUT_TABLE);
        return original;
    }
    if original != NO_INPUT
        || !eligible(w.scene, m.base, w.actor)
        || controller(m.base) != Some(model)
    {
        w.interrupted = true;
        swap(model, m.table(), m.base + INPUT_TABLE);
        return original;
    }
    let result = direction(w.key, offset, original, w.started.elapsed(), w.duration);
    if result != original {
        w.applied += 1;
        if w.applied == 4 {
            w.during = crate::town_appearance::sample(m.base, w.actor);
        }
    }
    result
}

pub(crate) fn walk(scene: Binding, args: Value) -> DriverResult<Value> {
    let (key, duration) = params(&args).ok_or_else(|| {
        DriverError::new(
            "invalid_params",
            "Expected a cardinal direction and durationMs in 1..=2000",
        )
    })?;
    let unavailable =
        || DriverError::new("not_loaded", "Native town direction input is unavailable");
    let start = window_thread::call(move || {
        let b = image().ok_or_else(unavailable)?;
        let actor = world::town_actor(b)
            .filter(|&a| eligible(scene, b, a))
            .ok_or_else(unavailable)?;
        let model = controller(b).ok_or_else(unavailable)?;
        let m = Methods::instance(b).ok_or_else(unavailable)?;
        group(b, X_GROUP, [2, 3])
            .and_then(|_| group(b, Y_GROUP, [0, 1]))
            .ok_or_else(unavailable)?;
        let mut active = ACTIVE.lock().map_err(|_| unavailable())?;
        // A prior caller may have lost its receipt after the time limit.
        if let Some(old) = active
            .as_ref()
            .filter(|w| w.started.elapsed() >= w.duration)
        {
            if old.model == model && pointer(model) == Some(m.table()) {
                swap(model, m.table(), b + INPUT_TABLE);
            }
            *active = None;
        }
        if active.is_some()
            || pointer(model) != Some(b + INPUT_TABLE)
            || [X_GROUP, Y_GROUP]
                .into_iter()
                .any(|g| unsafe { (m.original)(model, b + g) } != NO_INPUT)
        {
            return Err(DriverError::new("busy", "Town movement input is occupied"));
        }
        let started = Instant::now();
        if !swap(model, b + INPUT_TABLE, m.table()) {
            return Err(unavailable());
        }
        *active = Some(Walk {
            scene,
            thread: unsafe { GetCurrentThreadId() },
            actor,
            model,
            key,
            started,
            duration,
            applied: 0,
            interrupted: false,
            during: None,
        });
        Ok(started)
    })?;
    std::thread::sleep(duration.saturating_sub(start.elapsed()));
    // The callback automatically yields at the deadline even when window dispatch is delayed.
    window_thread::call(move || {
        let m = METHODS.get().ok_or_else(unavailable)?;
        let mut active = ACTIVE.lock().map_err(|_| unavailable())?;
        let w = active
            .take_if(|w| w.started == start)
            .ok_or_else(unavailable)?;
        if controller(m.base) != Some(w.model)
            || (pointer(w.model) != Some(m.base + INPUT_TABLE)
                && !swap(w.model, m.table(), m.base + INPUT_TABLE))
        {
            return Err(DriverError::new(
                "outcome_unknown",
                "Town direction expired but controller restoration could not be confirmed",
            ));
        }
        Ok(
            json!({"status":if w.applied>0{"dispatched"}else{"rejected"},"transport":"native_town_direction",
            "heldMs":start.elapsed().as_millis() as u64,"appliedFrames":w.applied,"released":true,
            "during":w.during,"releaseInterrupted":w.interrupted || !eligible(w.scene,m.base,w.actor)}),
        )
    })
}

#[test]
fn town_walk_preserves_other_axes_physical_input_and_timeout() {
    let hold = Duration::from_millis(250);
    for (name, key, axis) in [
        ("up", 0, Y_GROUP),
        ("down", 1, Y_GROUP),
        ("left", 2, X_GROUP),
        ("right", 3, X_GROUP),
    ] {
        assert_eq!(
            params(&json!({"direction":name,"durationMs":250})),
            Some((key, hold))
        );
        assert_eq!(direction(key, axis, -1, Duration::ZERO, hold), key);
        assert_eq!(direction(key, axis, -1, hold, hold), -1);
        assert_eq!(direction(key, axis, 9, Duration::ZERO, hold), 9);
        assert_eq!(
            direction(
                key,
                if axis == X_GROUP { Y_GROUP } else { X_GROUP },
                -1,
                Duration::ZERO,
                hold
            ),
            -1
        );
    }
    assert!(params(&json!({"direction":"down","durationMs":0})).is_none());
    assert!(params(&json!({"direction":"up","durationMs":250,"other":0})).is_none());
}
