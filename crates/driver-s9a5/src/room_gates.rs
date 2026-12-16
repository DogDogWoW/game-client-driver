use crate::{native, roster::Binding, world};
use driver_dnf::{Direction, Position};

const MAP_GETTER: usize = 0x1E_7920;
const GATE_RECT_SETUP: usize = 0x428_452E;
const MAP_TABLE: usize = 0x8FE_B588;
const GATE_POSITIONS: usize = 0x2880;
const GATE_RECTS: usize = 0x3dd8;
const RECT_STRIDE: usize = 0xe8;

pub(crate) struct Gate {
    pub(crate) direction: Direction,
    pub(crate) to: [u32; 2],
    pub(crate) position: Position,
    pub(crate) trigger: Trigger,
}

pub(crate) struct Trigger {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

pub(crate) fn supported() -> bool {
    world::supported() && native::image().is_some_and(layout_matches)
}

fn layout_matches(base: usize) -> bool {
    native::read(base + MAP_GETTER) == Some(*b"\x48\x8b\x81\x40\x01\x00\x00\xc3")
        && native::read(base + GATE_RECT_SETUP) == Some(*b"\x4d\x8d\x85\xa0\x28\x00\x00\x49\x8d\x95\x80\x28\x00\x00\x49\x8d\x8d\xd8\x3d\x00\x00")
}

// The caller samples on the window thread with a ready dungeon visit.
pub(crate) fn sample(base: usize, binding: Binding) -> Option<Vec<Gate>> {
    if !layout_matches(base) {
        return None;
    }
    let exits = world::room_exits(base, binding)?;
    if exits.is_empty() {
        return Some(Vec::new());
    }
    let stage = world::dungeon_stage(base, binding)?;
    let map = native::pointer(stage.checked_add(0x140)?)?;
    if native::pointer(map)? != base + MAP_TABLE {
        return None;
    }
    exits
        .into_iter()
        .map(|(direction, to)| read_gate(map, direction, to))
        .collect()
}

fn read_gate(map: usize, direction: Direction, to: [u32; 2]) -> Option<Gate> {
    let index = match direction {
        Direction::Left => 0,
        Direction::Right => 1,
        Direction::Up => 2,
        Direction::Down => 3,
        _ => return None,
    };
    let pair = native::read::<8>(map.checked_add(GATE_POSITIONS + index * 8)?)?;
    let gate_x = i32::from_le_bytes(pair[..4].try_into().ok()?);
    let gate_y = i32::from_le_bytes(pair[4..].try_into().ok()?);
    let rect = native::read::<16>(map.checked_add(GATE_RECTS + index * RECT_STRIDE)?)?;
    let value = |offset: usize| i32::from_le_bytes(rect[offset..offset + 4].try_into().unwrap());
    let trigger = Trigger {
        x: value(0),
        y: value(4),
        width: value(8),
        height: value(12),
    };
    let right = trigger.x.checked_add(trigger.width)?;
    let bottom = trigger.y.checked_add(trigger.height)?;
    if trigger.width <= 0
        || trigger.height <= 0
        || !(trigger.x..=right).contains(&gate_x)
        || !(trigger.y..=bottom).contains(&gate_y)
    {
        return None;
    }
    Some(Gate {
        direction,
        to,
        position: Position {
            x: gate_x.into(),
            y: gate_y.into(),
        },
        trigger,
    })
}
