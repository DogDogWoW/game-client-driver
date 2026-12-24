//! Training picker only. Selection does not imply a summon, an attack or a hit.
use super::{DriverError, DriverResult};
use serde_json::{json, Value};

const SAND: u32 = 107010505;
const GOBLIN: u32 = 70000;
const DWARF_MINER: u32 = 56633;

pub const SUPPORTED_IDS: [u32; 3] = [SAND, GOBLIN, DWARF_MINER];

pub fn supported(id: u32) -> bool {
    SUPPORTED_IDS.contains(&id)
}

#[derive(PartialEq, Debug)]
pub struct Entry {
    pub index: u32,
    pub id: u32,
    pub name: String,
    pub locked: bool,
    // Both flags agree in all 140 matched rows. Keep their individual order unknown.
    pub flags: Option<bool>,
}

// The client uses the 98h stride and +60 name.
// 3F338D4 / 4A5E254 use +4C for the summon ID, +50 for the level.
pub fn entry(
    start: usize,
    end: usize,
    index: u32,
    row: impl FnOnce(usize) -> Option<[u8; 0x98]>,
    text: impl FnOnce(usize) -> Option<String>,
) -> Option<Entry> {
    let bytes = end.checked_sub(start)?;
    if start < 0x10000 || bytes % 0x98 != 0 || bytes / 0x98 > 1024 || index as usize >= bytes / 0x98
    {
        return None;
    }
    let address = start.checked_add(index as usize * 0x98)?;
    let data = row(address)?;
    let id = u32::from_le_bytes(data[0x4c..0x50].try_into().ok()?);
    let name = text(address.checked_add(0x60)?)?;
    if id == 0 || data[0x48] > 1 || name.is_empty() {
        return None;
    }
    let flags = (data[0x80] == data[0x81] && data[0x80] <= 1).then_some(data[0x80] == 1);
    Some(Entry {
        index,
        id,
        name,
        locked: data[0x48] != 0,
        flags,
    })
}

#[derive(PartialEq)]
pub struct Picker {
    pub button: usize,
    pub listener: usize,
    pub tree: usize,
    pub leaf: usize,
    pub open: bool,
}

// 58218D0 / 6407830 map tree nodes to the flat model. Headers carry -1.
// Only confirmed leaves in the first group can be requested.
pub fn leaf(
    tree_data: usize,
    index: u32,
    pointer: impl Fn(usize) -> Option<usize>,
    byte: impl Fn(usize) -> Option<u8>,
) -> Option<usize> {
    let begin = pointer(tree_data.checked_add(0x60)?)?;
    let end = pointer(tree_data.checked_add(0x68)?)?;
    let size = end.checked_sub(begin)?;
    if begin < 0x10000 || size % 8 != 0 || size / 8 > 2048 {
        return None;
    }
    for i in 0..(size / 8).min(32) {
        let item = pointer(begin.checked_add(i * 8)?)?;
        if item < 0x10000 {
            return None;
        }
        if pointer(item.checked_add(0x48)?)? == index as usize && byte(item)? == 0 {
            return Some(item);
        }
    }
    None
}

pub fn request(
    wanted: Option<u32>,
    read: impl Fn(Option<u32>) -> Option<Entry>,
    picker: impl Fn(u32) -> Option<Picker>,
    open: impl FnOnce(&Picker) -> DriverResult<()>,
    choose: impl FnOnce(u32),
) -> DriverResult<Value> {
    let stale = || DriverError::new("stale_node", "Refresh the training monster picker");
    let unknown = || {
        DriverError::new(
            "outcome_unknown",
            "Read the training monster before further operations",
        )
    };
    if wanted.is_some_and(|id| !supported(id)) {
        return Err(DriverError::new(
            "invalid_params",
            "Unsupported training monsterId",
        ));
    }
    let mut current = read(None).ok_or_else(stale)?;
    let mut changed = false;
    if let Some(id) = wanted.filter(|&id| id != current.id) {
        let index = match id {
            SAND => 0,
            GOBLIN => 2,
            DWARF_MINER => 7,
            _ => return Err(stale()),
        };
        let ready = |row: &Entry| {
            matches!(
                (row.index, row.id),
                (0, SAND) | (2, GOBLIN) | (7, DWARF_MINER)
            ) && !row.locked
                && row.flags == Some(false)
        };
        let target = read(Some(index))
            .filter(|row| row.index == index && row.id == id && ready(row))
            .ok_or_else(stale)?;
        let mut ui = picker(index).ok_or_else(stale)?;
        if !ready(&current) || ui.open || read(None).as_ref() != Some(&current) {
            return Err(stale());
        }
        open(&ui)?;
        ui.open = true;
        if picker(index).as_ref() != Some(&ui)
            || read(None).as_ref() != Some(&current)
            || read(Some(index)).as_ref() != Some(&target)
        {
            return Err(unknown());
        }
        choose(index);
        current = read(None).filter(|v| *v == target).ok_or_else(unknown)?;
        ui.open = false;
        if picker(index).as_ref() != Some(&ui) {
            return Err(unknown());
        }
        changed = true;
    }
    Ok(
        json!({"index":current.index,"monsterId":current.id,"monsterName":current.name,
          "locked":current.locked,"changed":changed,"aiOff":current.flags,"procActionOff":current.flags,"active":null}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    #[test]
    fn training_monster_leaf_allows_zero_and_rejects_a_header() {
        let read = |address| match address {
            0x10060 => Some(0x20000),
            0x10068 => Some(0x20010),
            0x20000 => Some(0x30000),
            0x20008 => Some(0x40000),
            0x30048 => Some(usize::MAX),
            0x40048 => Some(0),
            _ => None,
        };
        assert_eq!(leaf(0x10000, 0, read, |_| Some(0)), Some(0x40000));
        assert_eq!(leaf(0x10000, 0, read, |_| Some(1)), None);
        assert_eq!(leaf(0x10000, 2, read, |_| Some(0)), None);
    }

    #[test]
    fn training_monster_rejects_unsupported_or_rebound_targets_before_opening() {
        for (id, code) in [(70001, "invalid_params"), (GOBLIN, "stale_node")] {
            let error = request(
                Some(id),
                |_| {
                    Some(Entry {
                        index: 0,
                        id: SAND,
                        name: "dummy".into(),
                        locked: false,
                        flags: Some(false),
                    })
                },
                |_| unreachable!(),
                |_| unreachable!(),
                |_| unreachable!(),
            )
            .unwrap_err();
            assert_eq!(error.code, code);
        }
    }

    #[test]
    fn training_monster_requires_a_known_unlocked_leaf_and_rereads_selection() {
        assert!(!supported(70001));
        assert!(supported(DWARF_MINER));
        let current = Cell::new(0);
        let open = Cell::new(false);
        let locked = Cell::new(false);
        let miner_flags = Cell::new(Some(false));
        let miner_id = Cell::new(DWARF_MINER);
        let invoke = |id, confirm| {
            request(
                id,
                |index| {
                    let index = index.unwrap_or(current.get());
                    Some(Entry {
                        index,
                        id: match index {
                            0 => SAND,
                            2 => GOBLIN,
                            7 => miner_id.get(),
                            _ => return None,
                        },
                        name: index.to_string(),
                        locked: locked.get(),
                        flags: if index == 7 {
                            miner_flags.get()
                        } else {
                            Some(false)
                        },
                    })
                },
                |_| {
                    Some(Picker {
                        button: 1,
                        listener: 2,
                        tree: 3,
                        leaf: 4,
                        open: open.get(),
                    })
                },
                |_| {
                    assert!(!open.replace(true));
                    Ok(())
                },
                |index| {
                    if confirm {
                        current.set(index);
                        open.set(false);
                    }
                },
            )
        };
        assert_eq!(invoke(None, false).unwrap()["index"], 0);
        locked.set(true);
        assert_eq!(invoke(Some(GOBLIN), true).unwrap_err().code, "stale_node");
        assert_eq!(
            invoke(Some(DWARF_MINER), true).unwrap_err().code,
            "stale_node"
        );
        assert!(!open.get());
        locked.set(false);
        for (id, flags) in [
            (GOBLIN, Some(false)),
            (DWARF_MINER, None),
            (DWARF_MINER, Some(true)),
        ] {
            miner_id.set(id);
            miner_flags.set(flags);
            assert_eq!(
                invoke(Some(DWARF_MINER), true).unwrap_err().code,
                "stale_node"
            );
            assert!(!open.get());
            assert_eq!(current.get(), 0);
        }
        miner_flags.set(Some(false));
        assert_eq!(invoke(Some(DWARF_MINER), true).unwrap()["index"], 7);
        assert_eq!(invoke(None, false).unwrap()["monsterId"], DWARF_MINER);
        assert_eq!(invoke(Some(SAND), true).unwrap()["index"], 0);
        assert_eq!(invoke(None, false).unwrap()["monsterId"], SAND);
        assert_eq!(invoke(Some(GOBLIN), true).unwrap()["index"], 2);
        assert_eq!(invoke(Some(GOBLIN), false).unwrap()["changed"], false);
        assert_eq!(invoke(Some(SAND), true).unwrap()["monsterId"], SAND);
        assert_eq!(
            invoke(Some(GOBLIN), false).unwrap_err().code,
            "outcome_unknown"
        );
    }
}
