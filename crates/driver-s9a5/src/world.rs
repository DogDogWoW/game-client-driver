use crate::native::{image, pointer, read};
use crate::roster::Binding;
use dnf_native::{Direction, Position};

const TOWN_ACTOR: usize = 0xCED_8998;
const TOWN_ACTOR_TABLE: usize = 0x930_C310;
const DUNGEON_ACTOR: usize = 0xCED_8968;
const ACTIVE_DUNGEON_ACTOR: usize = 0xCED_8980;
const DUNGEON_ACTOR_TABLE: usize = 0x820_1D10;
const PLAYER_JOB_METHOD: usize = 0x11D8;
const PLAYER_JOB_GETTER: usize = 0x518_1A30;
const PLAYER_OFFHAND_METHOD: usize = 0x24F8;
const PLAYER_OFFHAND_CHECK: usize = 0x518_F6A0;
const COMBAT_STATE_GETTER: usize = 0x4D9_2FC0;
const INLINE_COORDINATES: usize = 0x933_2880;
const DUNGEON_COORDINATES: usize = 0x933_28B8;
const MAIN_GAME_TABLE: usize = 0x9AF_06B0;

pub(crate) struct WorldSample {
    pub(crate) actor: Option<(usize, usize)>,
    pub(crate) position: Option<Position>,
    pub(crate) cell: Option<DungeonCell>,
    pub(crate) combat_action_state: Option<u32>,
    pub(crate) gate_notice: Option<serde_json::Value>,
    pub(crate) town_appearance: Option<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DungeonCell {
    pub(crate) map_index: u32,
    pub(crate) x: u32,
    pub(crate) y: u32,
}

fn combat_state_matches(base: usize) -> bool {
    pointer(base + DUNGEON_ACTOR_TABLE + 0x230) == Some(base + COMBAT_STATE_GETTER)
        && read(base + COMBAT_STATE_GETTER) == Some(*b"\x8b\x81\x64\x49\x00\x00\xc3")
}

pub(crate) fn held_action_state(base: usize, actor: (usize, usize)) -> Option<u32> {
    if !combat_state_matches(base) || dungeon_actor(base)? != actor {
        return None;
    }
    word(actor.0.checked_add(0x4964)?)
}

pub(crate) fn supports_combat_state() -> bool {
    supported() && image().is_some_and(combat_state_matches)
}

pub(crate) fn supported() -> bool {
    image().is_some_and(|base| {
        read(base + 0x3E8_0F00) == Some(*b"\x48\x8b\x0d\x91\x7a\x05\x09")
            && read(base + 0x537_8911) == Some(*b"\x48\x8b\x05\x50\x00\xb6\x07")
            && read(base + 0x504_5E80) == Some(*b"\x48\x8b\x89\x08\x02\x00\x00\x33\xd2")
            && read(base + 0x52A_07F0) == Some(*b"\x48\x63\xc2\xf3\x0f\x10\x44\x81\x08\xc3")
            && read(base + 0x52A_0800) == Some(*b"\x48\x63\xc2\xf3\x0f\x10\x44\x81\x45\xc3")
    })
}

pub(crate) fn sample(binding: Binding, scene: &'static str) -> Option<WorldSample> {
    if !matches!(scene, "town" | "dungeon_loading") || !supported() {
        return None;
    }
    crate::window_thread::call(move || {
        if binding.scene() != Some(scene) {
            return Ok(None);
        }
        let Some(base) = image() else { return Ok(None) };
        let identity = if scene == "town" {
            local_actor(base, TOWN_ACTOR, TOWN_ACTOR_TABLE)
        } else {
            dungeon_actor(base)
        };
        let actor = identity.map(|pair| pair.0);
        let position = actor.and_then(|actor| object_position(base, actor));
        let sample = WorldSample {
            actor: identity,
            gate_notice: position
                .as_ref()
                .filter(|_| scene == "town")
                .and_then(|pos| crate::gate_notice::sample(base, pos))
                .filter(|_| binding.scene() == Some("town")),
            position,
            cell: (scene == "dungeon_loading")
                .then(|| dungeon_cell(base, binding))
                .flatten(),
            town_appearance: actor
                .filter(|_| scene == "town")
                .and_then(|actor| crate::town_appearance::sample(base, actor))
                .filter(|_| binding.scene() == Some("town")),
            combat_action_state: actor
                .filter(|_| scene == "dungeon_loading" && combat_state_matches(base))
                .and_then(|actor| word(actor + 0x4964)),
        };
        Ok(Some(sample))
    })
    .ok()
    .flatten()
}

fn word(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

pub(crate) fn town_actor(base: usize) -> Option<usize> {
    local_actor(base, TOWN_ACTOR, TOWN_ACTOR_TABLE).map(|(actor, _)| actor)
}

fn local_actor(base: usize, slot: usize, table: usize) -> Option<(usize, usize)> {
    let (actor, owner) = actor_pointer(base, slot)?;
    (pointer(actor)? == base + table).then_some((actor, owner))
}

fn actor_pointer(base: usize, slot: usize) -> Option<(usize, usize)> {
    let owner = pointer(base + slot)?;
    if word(owner + 8)? == 0 {
        return None;
    }
    let actor = pointer(base + slot + 8)?.checked_sub(0x30)?;
    Some((actor, owner))
}

fn player_actor_slot(base: usize) -> usize {
    let active = pointer(base + ACTIVE_DUNGEON_ACTOR)
        .is_some_and(|owner| word(owner + 8).is_some_and(|refs| refs != 0))
        && pointer(base + ACTIVE_DUNGEON_ACTOR + 8).is_some();
    if active {
        ACTIVE_DUNGEON_ACTOR
    } else {
        DUNGEON_ACTOR
    }
}

pub(crate) fn dungeon_actor(base: usize) -> Option<(usize, usize)> {
    local_actor(base, player_actor_slot(base), DUNGEON_ACTOR_TABLE)
}

pub(crate) fn player_actor(base: usize) -> Option<(usize, usize)> {
    let (actor, owner) = actor_pointer(base, player_actor_slot(base))?;
    let vtable = pointer(actor)?;
    // Inventory uses the shared player methods across job-specific vtables.
    let layout = [
        (0x230, COMBAT_STATE_GETTER),
        (PLAYER_JOB_METHOD, PLAYER_JOB_GETTER),
        (PLAYER_OFFHAND_METHOD, PLAYER_OFFHAND_CHECK),
    ];
    layout
        .iter()
        .all(|&(method, target)| {
            vtable.checked_add(method).and_then(pointer) == Some(base + target)
        })
        .then_some((actor, owner))
}

pub(crate) fn object_position(base: usize, object: usize) -> Option<Position> {
    let transform = pointer(object + 0x208)?;
    if read::<8>(transform + 0xc0)? != [0; 8] && read(transform + 0xc8)? != [0] {
        return None;
    }
    let external = usize::from_le_bytes(read(transform + 8)?);
    let provider = if external == 0 {
        transform + 0x18
    } else {
        external
    };
    let table = pointer(provider)?;
    let offset = match table.checked_sub(base)? {
        INLINE_COORDINATES => 8,
        DUNGEON_COORDINATES => 0x45,
        _ => return None,
    };
    let pair = read::<8>(provider + offset)?;
    let x = f32::from_le_bytes(pair[..4].try_into().ok()?);
    let y = f32::from_le_bytes(pair[4..].try_into().ok()?);
    (x.is_finite() && y.is_finite()).then_some(Position {
        x: x.into(),
        y: y.into(),
    })
}

pub(crate) fn dungeon_stage(base: usize, binding: Binding) -> Option<usize> {
    let module = binding.main_game()?;
    if pointer(module)? != base + MAIN_GAME_TABLE
        || read(base + 0x25F_A130)? != *b"\x48\x8b\x81\xe0\x00\x00\x00\xc3"
        || read(base + 0x480_F6D0)? != *b"\x48\x8b\x81\xe8\x01\x00\x00\xc3"
    {
        return None;
    }
    pointer(module + 0xe0)
}

pub(crate) fn room_index(base: usize, binding: Binding) -> Option<u32> {
    dungeon_cell(base, binding).map(|cell| cell.map_index)
}

pub(crate) fn dungeon_cell(base: usize, binding: Binding) -> Option<DungeonCell> {
    let maze = maze(base, binding)?;
    let slot = (maze.y * maze.width + maze.x) as usize;
    let row = table_entry(
        pointer(maze.object + 0x208)?,
        pointer(maze.object + 0x210)?,
        0x50,
        slot,
    )?;
    let map_index = word(row).filter(|&map| map != 0 && map != u32::MAX)?;
    Some(DungeonCell {
        map_index,
        x: maze.x,
        y: maze.y,
    })
}

struct Maze {
    object: usize,
    layout: usize,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
}

fn maze(base: usize, binding: Binding) -> Option<Maze> {
    let stage = dungeon_stage(base, binding)?;
    let maze = pointer(stage + 0x1e8)?;
    let x = word(maze + 0x1dd0)?;
    let y = word(maze + 0x1dd4)?;
    let layout = word(maze + 0x1ec4)? as usize;
    let bounds = table_entry(pointer(maze + 0x8e0)?, pointer(maze + 0x8e8)?, 8, layout)?;
    let width = word(bounds)?;
    let height = word(bounds + 4)?;
    if !(1..=256).contains(&width) || !(1..=256).contains(&height) || x >= width || y >= height {
        return None;
    }
    Some(Maze {
        object: maze,
        layout,
        width,
        height,
        x,
        y,
    })
}

pub(crate) fn room_exits(base: usize, binding: Binding) -> Option<Vec<(Direction, [u32; 2])>> {
    let maze = maze(base, binding)?;
    let grid = table_entry(
        pointer(maze.object + 0x900)?,
        pointer(maze.object + 0x908)?,
        0x20,
        maze.layout,
    )?;
    let begin = pointer(grid + 8)?;
    let end = pointer(grid + 0x10)?;
    if end.checked_sub(begin)? != (maze.width * maze.height) as usize * 4 {
        return None;
    }
    let mask_at = |x, y| -> Option<u32> {
        let slot = (y * maze.width + x) as usize;
        word(table_entry(begin, end, 4, slot)?).filter(|&mask| mask <= 15)
    };
    let mask = mask_at(maze.x, maze.y)?;
    let mut exits = Vec::new();
    for (direction, bit, dx, dy, reverse) in [
        (Direction::Right, 1, 1, 0, 4),
        (Direction::Up, 2, 0, -1, 8),
        (Direction::Left, 4, -1, 0, 1),
        (Direction::Down, 8, 0, 1, 2),
    ] {
        if mask & bit == 0 {
            continue;
        }
        let x = maze.x.checked_add_signed(dx)?;
        let y = maze.y.checked_add_signed(dy)?;
        if x >= maze.width || y >= maze.height || mask_at(x, y)? & reverse == 0 {
            return None;
        }
        exits.push((direction, [x, y]));
    }
    Some(exits)
}

fn table_entry(begin: usize, end: usize, stride: usize, slot: usize) -> Option<usize> {
    let len = end.checked_sub(begin)?;
    (len % stride == 0 && slot < len / stride).then(|| begin + slot * stride)
}
