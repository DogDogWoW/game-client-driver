use crate::{
    native::{image, pointer, read},
    roster::Binding,
    window_thread, world,
};
use driver_dnf::{DriverError, DriverResult};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(crate) const EXTENSION: &str = "s9a5.dungeon_ground_items";
const ROW_SIZE: usize = 0x18;
const GROUND_TYPE: u32 = 0x121;
const GROUND_TABLE: usize = 0x92F_B468;
const REGISTRY_TABLE: usize = 0x933_2020;
const STAGE_TABLE: usize = 0x933_DD30;

fn binding() -> Option<usize> {
    let base = image()?;
    (read(base + 0x529_086A)? == *b"\x4c\x8b\xb1\xd0\x00\x00\x00\x33\xc0\x48\x8b\xb1\xe0\x00\x00\x00\x45\x8b\xe0\x48\x8b\xb9\xd8\x00\x00\x00"
        && read(base + 0x500_8AB4)? == *b"\xc7\x81\xf4\x01\x00\x00\x21\x01\x00\x00"
        && read(base + 0x504_7E10)? == *b"\x8b\x81\xf4\x01\x00\x00\x23\xc2\x3b\xc2\x0f\x94\xc0\xc3"
        && pointer(base + GROUND_TABLE + 0x80)? == base + 0x504_7E10
        && read(base + 0x500_B1F0)? == *b"\x0f\xb6\x81\x61\x31\x00\x00\xc3"
        && read(base + 0x500_AE20)? == *b"\x0f\xb6\x81\x40\x31\x00\x00\xc3")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    world::supported() && binding().is_some()
}

fn word(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

fn address(at: usize) -> Option<usize> {
    read(at).map(usize::from_le_bytes)
}

fn flag(at: usize) -> Option<bool> {
    match read(at)? {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}

fn row_count(begin: usize, end: usize) -> Option<usize> {
    let size = end.checked_sub(begin)?;
    (begin % 8 == 0 && (begin != 0 || size == 0) && size % ROW_SIZE == 0 && size / ROW_SIZE <= 2048)
        .then_some(size / ROW_SIZE)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Registry {
    actor: (usize, usize),
    stage: usize,
    owner: usize,
    map: u32,
    begin: usize,
    end: usize,
}

fn registry(base: usize, scene: Binding) -> Option<Registry> {
    let actor = world::dungeon_actor(base)?;
    let map_stage = world::dungeon_stage(base, scene)?;
    let owner = pointer(actor.0 + 0x228)?;
    let stage = pointer(actor.0 + 0x230)?;
    if word(owner + 8)? == 0
        || pointer(stage)? != base + REGISTRY_TABLE
        || pointer(map_stage)? != base + STAGE_TABLE
        || pointer(map_stage + 0x1d8)? != owner
        || pointer(map_stage + 0x1e0)? != stage
        || pointer(stage + 0x2c0)? != map_stage
    {
        return None;
    }
    let begin = address(stage + 0xd8)?;
    let end = address(stage + 0xe0)?;
    row_count(begin, end)?;
    let proxy = address(stage + 0xd0)?;
    if proxy != 0 {
        if pointer(proxy)? != stage + 0xd0 {
            return None;
        }
    } else if begin != 0 || end != 0 {
        return None;
    }
    let map = world::room_index(base, scene)?;
    Some(Registry {
        actor,
        stage,
        owner,
        map,
        begin,
        end,
    })
}

fn item(base: usize, row: usize) -> Option<Option<(u32, Value, bool)>> {
    let owner = address(row + 8)?;
    if owner == 0 || word(owner + 8)? == 0 {
        return Some(None);
    }
    let object = pointer(row + 0x10)?.checked_sub(0x30)?;
    let kind = word(object + 0x1f4)?;
    if kind & GROUND_TYPE != GROUND_TYPE {
        return Some(None);
    }
    if kind != GROUND_TYPE || pointer(object)? != base + GROUND_TABLE {
        return None;
    }
    if !flag(object + 0x3a0)? {
        return Some(None);
    }
    let key = word(object + 0x1fc)?;
    if key == 0 {
        return None;
    }
    let candidate = !flag(object + 0x3161)? && !flag(object + 0x3140)?;
    let position = world::object_position(base, object);
    Some(Some((
        key,
        json!({"groundKey":key,"candidate":candidate,"position":position,
        "itemId":null,"count":null}),
        false,
    )))
}

pub(crate) fn query(scene: Binding, dungeon: u32) -> DriverResult<Value> {
    window_thread::call(move || {
        let unavailable = || DriverError::new("not_loaded", "S9A5 ground catalogue is unavailable");
        if scene.scene() != Some("dungeon_loading") {
            return Err(unavailable());
        }
        let base = binding().ok_or_else(unavailable)?;
        let current = registry(base, scene).ok_or_else(unavailable)?;
        let mut rows = BTreeMap::new();
        let mut complete = true;
        for row in (current.begin..current.end).step_by(ROW_SIZE) {
            match item(base, row) {
                Some(Some((key, data, valid))) => {
                    complete &= valid;
                    rows.entry(key)
                        .and_modify(|old| {
                            complete = false;
                            *old = None;
                        })
                        .or_insert(Some(data));
                }
                Some(None) => {}
                None => complete = false,
            }
        }
        if registry(base, scene) != Some(current) {
            return Err(unavailable());
        }
        let items: Vec<_> = rows.into_values().flatten().collect();
        Ok(
            json!({"source":"client_dungeon_ground_objects","coverage":if complete {"complete"} else {"partial"},
            "dungeonId":dungeon,"mapIndex":current.map,"items":items}),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{row_count, ROW_SIZE};

    #[test]
    fn ground_registry_requires_bounded_aligned_rows() {
        assert_eq!(row_count(0, 0), Some(0));
        assert_eq!(row_count(0x1000, 0x1000 + 3 * ROW_SIZE), Some(3));
        assert_eq!(row_count(0, ROW_SIZE), None);
        assert_eq!(row_count(0x1001, 0x1001 + ROW_SIZE), None);
        assert_eq!(row_count(0x1000, 0x1001), None);
        assert_eq!(row_count(0x1000, 0x0ff8), None);
        assert_eq!(row_count(0x1000, 0x1000 + 2049 * ROW_SIZE), None);
    }
}
