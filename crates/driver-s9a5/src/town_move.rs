use crate::{keyboard, native, roster::Binding, window_thread, world};
use dnf_native::{ActionOutcome, ActionPhase, Direction, DriverError, DriverResult, MovementGait};
use serde_json::json;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

const WALK: usize = 0x507_4B70;
const AXES: usize = 0x11e4;
const NEUTRAL: [u32; 2] = [4, 4];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Actor {
    object: usize,
    transform: usize,
}

pub(crate) fn supported() -> bool {
    world::supported()
        && native::image().is_some_and(|base| {
            native::read(base + WALK + 0x1d) == Some(*b"\x8b\x89\xe8\x11\x00\x00")
                && native::read(base + WALK + 0x42) == Some(*b"\x8b\x93\xe4\x11\x00\x00")
        })
}

pub(crate) fn walk(
    binding: Binding,
    direction: Direction,
    duration_ms: u32,
    gait: MovementGait,
    stop: Arc<AtomicBool>,
) -> DriverResult<ActionOutcome> {
    if !(1..=2000).contains(&duration_ms) || gait != MovementGait::Walk {
        return Err(DriverError::new(
            "invalid_input",
            "S9A5 walking requires 1–2000 ms and walk gait",
        ));
    }
    let Some((axes, direction_binding)) = walk_input(direction) else {
        return Err(DriverError::new(
            "invalid_input",
            "Use a cardinal walking direction",
        ));
    };
    match binding.scene() {
        Some(scene @ "dungeon_loading")
            if keyboard::supported() && crate::action_binding::supported() =>
        {
            let cell = world::sample(binding, scene)
                .filter(|sample| sample.position.is_some())
                .and_then(|s| s.cell)
                .ok_or_else(unavailable)?;
            return keyboard::press_room_binding(
                direction_binding,
                duration_ms,
                binding,
                cell,
                stop,
                None,
            );
        }
        Some("town") if supported() => (),
        _ => return Err(unavailable()),
    }
    let signal = stop.clone();
    let actor = window_thread::call(move || {
        if signal.load(Ordering::Acquire) {
            return Ok(None);
        }
        apply(binding, None, axes)?
            .map(Some)
            .ok_or_else(unavailable)
    })
    .inspect_err(|_| stop.store(true, Ordering::Release))?;
    let Some(actor) = actor else {
        return Ok(crate::input_task::cancelled_before_input());
    };
    let start = Instant::now();
    let deadline = start + Duration::from_millis(duration_ms.into());
    let mut interrupted = false;
    let mut frames = 1;
    while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
        thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(16)),
        );
        if Instant::now() >= deadline {
            break;
        }
        let signal = stop.clone();
        match window_thread::call(move || {
            if signal.load(Ordering::Acquire) || Instant::now() >= deadline {
                return Ok(None);
            }
            apply(binding, Some(actor), axes)
        }) {
            Ok(Some(_)) => frames += 1,
            Ok(None) if Instant::now() >= deadline => break,
            Err(e) if e.code.eq_ignore_ascii_case("OUTCOME_UNKNOWN") => {
                stop.store(true, Ordering::Release);
                return Ok(receipt(start, frames, false, true));
            }
            _ => {
                interrupted = true;
                break;
            }
        }
    }
    // Only the same live actor with neutral inputs may receive the final release.
    let released = matches!(
        window_thread::call(move || apply(binding, Some(actor), NEUTRAL)),
        Ok(Some(_))
    );
    Ok(receipt(
        start,
        frames,
        released,
        interrupted || stop.load(Ordering::Acquire),
    ))
}

fn receipt(start: Instant, frames: u32, released: bool, interrupted: bool) -> ActionOutcome {
    let mut detail = json!({"transport":"direct","heldMs":start.elapsed().as_millis() as u64,
            "dispatched":true,"appliedFrames":frames,"released":released,"releaseInterrupted":interrupted || !released});
    if !released {
        detail["code"] = json!("OUTCOME_UNKNOWN");
        detail["partial"] = json!(true);
    }
    ActionOutcome {
        status: ActionPhase::Dispatched,
        detail,
    }
}

pub(crate) fn walk_input(direction: Direction) -> Option<([u32; 2], &'static str)> {
    Some(match direction {
        Direction::Left => ([0, 4], "I02"),
        Direction::Right => ([1, 4], "I04"),
        Direction::Up => ([4, 2], "I01"),
        Direction::Down => ([4, 3], "I03"),
        _ => return None,
    })
}

fn unavailable() -> DriverError {
    DriverError::new(
        "not_loaded",
        "The current S9A5 scene or actor cannot accept a walking intent",
    )
}

fn apply(
    binding: Binding,
    previous_actor: Option<Actor>,
    axes: [u32; 2],
) -> DriverResult<Option<Actor>> {
    let base = native::image().ok_or_else(unavailable)?;
    if binding.scene() != Some("town") {
        return Ok(None);
    }
    let Some(actor) = world::town_actor(base).and_then(|object| {
        Some(Actor {
            object,
            transform: native::pointer(object + 0x208)?,
        })
    }) else {
        return Ok(None);
    };
    if previous_actor.is_some_and(|previous| previous != actor)
        || native::read(actor.object + 0x9f8) != Some([0])
        || !native::read(actor.object + 0x1f20)
            .is_some_and(|state| u32::from_le_bytes(state) != 0x10)
        || native::read(actor.object + AXES) != Some([4, 0, 0, 0, 4, 0, 0, 0])
    {
        return Ok(None);
    }
    let apply_walk: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(base + WALK) };
    let address = (actor.object + AXES) as *mut [u32; 2];
    // Publish the pair only while the original town routine consumes it.
    // Between calls the scene owns both axes and restores ordinary motion.
    unsafe {
        address.write(axes);
        apply_walk(actor.object);
        // Never restore through an expired actor or overwrite a newly acquired axis.
        if world::town_actor(base) != Some(actor.object)
            || native::pointer(actor.object + 0x208) != Some(actor.transform)
        {
            return Err(crate::modules::unknown(
                "Town actor changed during movement",
            ));
        }
        let current = native::read::<8>(actor.object + AXES);
        if current.as_ref().map(|v| v.as_slice()) == Some(axes.map(u32::to_le_bytes).as_flattened())
        {
            address.write(NEUTRAL);
            if native::read(actor.object + AXES) != Some([4, 0, 0, 0, 4, 0, 0, 0]) {
                return Err(crate::modules::unknown(
                    "Town movement axis restoration was not confirmed",
                ));
            }
        } else if current != Some([4, 0, 0, 0, 4, 0, 0, 0]) {
            return Err(crate::modules::unknown(
                "Town movement input ownership changed",
            ));
        }
    }
    Ok(Some(actor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s9a5_town_partial_is_never_reported_as_released() {
        let value = receipt(Instant::now(), 2, false, true).detail;
        assert_eq!(value["code"], "OUTCOME_UNKNOWN");
        assert_eq!(value["released"], false);
        assert_eq!(value["appliedFrames"], 2);
        assert_eq!(value["partial"], true);
    }
    #[test]
    fn cardinal_walk_uses_town_axes_and_native_direction_bindings() {
        assert_eq!(walk_input(Direction::Left), Some(([0, 4], "I02")));
        assert_eq!(walk_input(Direction::Right), Some(([1, 4], "I04")));
        assert_eq!(walk_input(Direction::Up), Some(([4, 2], "I01")));
        assert_eq!(walk_input(Direction::Down), Some(([4, 3], "I03")));
        for direction in [
            Direction::UpLeft,
            Direction::UpRight,
            Direction::DownLeft,
            Direction::DownRight,
        ] {
            assert_eq!(walk_input(direction), None);
        }
    }
}
