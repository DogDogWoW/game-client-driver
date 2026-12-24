use crate::{
    native::{image, pointer, read},
    roster::Binding,
    world::{self, DungeonCell},
};
use dnf_native::Direction;
use driver_api::{DriverError, DriverResult};

const REQUEST_MOVE: usize = 0x533_6CC0;
const MAP_TABLE: usize = 0x8FE_B588;
const STAGE_TABLE: usize = 0x933_DD30;

fn layout() -> Option<usize> {
    let base = image()?;
    (read(base + REQUEST_MOVE)?
        == *b"\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x4c\x89\x74\x24\x20"
        && read(base + 0x533_6D0D)? == *b"\x48\x8b\x8e\x40\x01\x00\x00"
        && read(base + 0x42A_3FC1)? == *b"\x80\xb9\x78\x41\x00\x00\x00"
        && read(base + 0x42A_494F)? == *b"\x41\x88\xbe\x78\x41\x00\x00")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    world::supported() && layout().is_some()
}

// The caller checks room readiness, combat and cutscenes on the owning window thread.
pub(crate) fn dispatch(
    binding: Binding,
    from: DungeonCell,
    direction: &Direction,
    to: [u32; 2],
    before_submit: impl FnOnce() -> DriverResult<()>,
) -> DriverResult<()> {
    if !crate::room_test::enabled() {
        return Err(DriverError::new(
            "test_room_disabled",
            "Room validation is not enabled",
        ));
    }
    let base = layout().ok_or_else(unavailable)?;
    if world::dungeon_cell(base, binding) != Some(from) {
        return Err(DriverError::new("room_changed", "The native room changed"));
    }
    if !world::room_exits(base, binding).is_some_and(|exits| {
        exits
            .iter()
            .any(|(dir, cell)| dir == direction && *cell == to)
    }) {
        return Err(DriverError::new(
            "exit_unavailable",
            "The native exit changed",
        ));
    }
    let (native_direction, mask) = match direction {
        Direction::Left => (0, 4),
        Direction::Right => (1, 1),
        Direction::Up => (2, 2),
        Direction::Down => (3, 8),
        _ => return Err(unavailable()),
    };
    let stage = world::dungeon_stage(base, binding)
        .filter(|&stage| pointer(stage) == Some(base + STAGE_TABLE))
        .ok_or_else(unavailable)?;
    let map = pointer(stage + 0x140)
        .filter(|&map| pointer(map) == Some(base + MAP_TABLE))
        .ok_or_else(unavailable)?;
    if read(map + 0x4178) != Some([0]) {
        return Err(DriverError::new(
            "move_pending",
            "A native room move is already pending",
        ));
    }
    if !read::<1>(map + 0x3dd0).is_some_and(|flags| flags[0] & mask != 0) {
        return Err(DriverError::new(
            "exit_unavailable",
            "The native exit is closed",
        ));
    }

    let submit: unsafe extern "system" fn(usize, i32, u32, u32, u8) =
        unsafe { std::mem::transmute(base + REQUEST_MOVE) };
    // The ordinary wrapper supplies a null transition context and checks the local member.
    before_submit()?;
    unsafe { submit(stage, native_direction, to[0], to[1], 0) };
    if read(map + 0x4178) != Some([1]) {
        return Err(DriverError::new(
            "OUTCOME_UNKNOWN",
            "The native room move was submitted without a confirmed pending state",
        ));
    }
    Ok(())
}

fn unavailable() -> DriverError {
    DriverError::new("room_not_ready", "The native S9A5 room move is unavailable")
}
