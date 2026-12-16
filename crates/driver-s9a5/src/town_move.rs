use crate::{keyboard, native, roster::Binding, window_thread, world};
use driver_dnf::{ActionOutcome, ActionPhase, Direction, DriverError, DriverResult, MovementGait};
use serde_json::json;
use std::{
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
            if world::sample(binding, scene)
                .is_some_and(|sample| sample.position.is_some() && sample.cell.is_some()) =>
        {
            return keyboard::press_binding(direction_binding.to_owned(), duration_ms);
        }
        Some("town") if supported() => (),
        _ => return Err(unavailable()),
    }
    let actor = window_thread::call(move || apply(binding, None, axes))?.ok_or_else(unavailable)?;
    let start = Instant::now();
    let deadline = start + Duration::from_millis(duration_ms.into());
    let interrupted = loop {
        let delay = deadline.saturating_duration_since(Instant::now());
        if delay.is_zero() {
            break window_thread::call(move || apply(binding, Some(actor), NEUTRAL))?.is_none();
        }
        thread::sleep(delay.min(Duration::from_millis(16)));
        if Instant::now() < deadline
            && window_thread::call(move || apply(binding, Some(actor), axes))?.is_none()
        {
            break true;
        }
    };
    Ok(ActionOutcome {
        status: ActionPhase::Dispatched,
        detail: json!({"transport":"direct","heldMs":start.elapsed().as_millis() as u64,
            "released":true,"releaseInterrupted":interrupted}),
    })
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
        address.write(NEUTRAL);
    }
    Ok(Some(actor))
}

#[cfg(test)]
mod tests {
    use super::*;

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
