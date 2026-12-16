use crate::native::{image, pointer, read};
use driver_dnf::{DriverError, DriverResult};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const MODULE_MANAGER: usize = 0xC59_8F58;
const SCENE_ID: usize = 0x1D0;
const MODULES: usize = 0x1D8;
const ROSTER_VTABLE: usize = 0x813_AC88;
const ROW_BY_SLOT: usize = 0x76_C050;
const SELECT: usize = 0x77_D260;
const SELECTION_PENDING: usize = 0x46C;
const SLOT_MAPS: [usize; 2] = [0x3F0, 0x408];

pub(crate) const EXTENSION: &str = "s9a5.character_roster";

#[derive(Clone, Copy)]
pub(crate) struct Binding(usize);

impl Binding {
    pub(crate) fn resolve() -> Option<Self> {
        let image = image()?;
        (read(image + ROW_BY_SLOT) == Some(*b"\x48\x8b\x81\x08\x04\x00\x00")
            && read(image + SELECT) == Some(*b"\x40\x53\x55\x57\x41\x56\x48\x83\xec\x48"))
        .then_some(Self(image))
    }

    fn manager(&self) -> Option<usize> {
        pointer(self.0 + MODULE_MANAGER)
    }

    fn scene_id(&self, manager: usize) -> Option<u32> {
        read(manager + SCENE_ID).map(u32::from_le_bytes)
    }

    pub(crate) fn scene(&self) -> Option<&'static str> {
        match self.scene_id(self.manager()?)? {
            0 => Some("character_select"),
            1 => Some("town"),
            2 => Some("dungeon_select"),
            3 => Some("dungeon_loading"),
            _ => None,
        }
    }

    pub(crate) fn dungeon_selector(self) -> Option<usize> {
        let manager = self.manager()?;
        (self.scene_id(manager)? == 2).then_some(())?;
        pointer(manager + MODULES + 2 * size_of::<usize>())
    }

    pub(crate) fn main_game(&self) -> Option<usize> {
        let manager = self.manager()?;
        (self.scene_id(manager)? == 3)
            .then(|| pointer(manager + MODULES + 3 * 8))
            .flatten()
    }

    fn module(&self) -> Option<usize> {
        let manager = self.manager()?;
        if self.scene_id(manager)? != 0 {
            return None;
        }
        let module = pointer(manager + MODULES)?;
        (pointer(module)? == self.0 + ROSTER_VTABLE).then_some(module)
    }

    pub(crate) fn ready(&self) -> bool {
        self.module().is_some_and(|module| {
            read(module + SELECTION_PENDING) == Some([0])
                && SLOT_MAPS
                    .into_iter()
                    .all(|offset| pointer(module + offset).is_some())
        })
    }

    fn role_name(&self, module: usize, slot: i32) -> Option<String> {
        // Called only on the thread that owns the active, version-checked module.
        let row: unsafe extern "system" fn(usize, i32, i32) -> usize =
            unsafe { std::mem::transmute(self.0 + ROW_BY_SLOT) };
        let name = pointer(unsafe { row(module, slot, -1) })?;
        let count = u32::from_le_bytes(read(name.checked_sub(4)?)?) as usize;
        if !(4..=128).contains(&count) || count % 2 != 0 {
            return None;
        }
        let units = (0..count / 2)
            .map(|index| read(name + 2 * index).map(u16::from_le_bytes))
            .collect::<Option<Vec<_>>>()?;
        let (&terminator, units) = units.split_last()?;
        if terminator != 0 || units.contains(&0) {
            return None;
        }
        String::from_utf16(units).ok()
    }

    fn roster(&self) -> Option<(usize, Vec<(i32, String)>)> {
        let module = self.module()?;
        let mut slots = BTreeSet::new();
        for offset in SLOT_MAPS {
            let head = pointer(module + offset)?;
            let count = usize::from_le_bytes(read(module + offset + 8)?);
            if count > 128 {
                return None;
            }
            let mut tree = vec![pointer(head + 8)?];
            let mut visited = BTreeSet::new();
            while let Some(node) = tree.pop() {
                if node == head {
                    continue;
                }
                if !visited.insert(node) || visited.len() > count || read(node + 0x19)? != [0] {
                    return None;
                }
                let slot = i32::from_le_bytes(read(node + 0x20)?);
                u16::try_from(slot).ok()?;
                slots.insert(slot);
                tree.extend([pointer(node)?, pointer(node + 0x10)?]);
            }
            if count != visited.len() {
                return None;
            }
        }
        let rows = slots
            .into_iter()
            .map(|slot| Some((slot, self.role_name(module, slot)?)))
            .collect::<Option<Vec<_>>>()?;
        (self.module() == Some(module)).then_some((module, rows))
    }

    pub(crate) fn list(&self) -> DriverResult<Value> {
        let (_, rows) = self.roster().ok_or_else(unavailable)?;
        Ok(json!({"characters": rows.into_iter().map(|(slot, name)| {
            json!({"slot":slot,"name":name})
        }).collect::<Vec<_>>()}))
    }

    pub(crate) fn select(&self, name: &str) -> DriverResult<i32> {
        let (module, rows) = self.roster().ok_or_else(unavailable)?;
        let mut matches = rows.iter().filter(|(_, entry)| entry == name);
        let Some((slot, _)) = matches.next().filter(|_| matches.next().is_none()) else {
            return Err(DriverError::new(
                "stale_context",
                "Character is absent or ambiguous in the current roster",
            ));
        };
        if read(module + SELECTION_PENDING) != Some([0]) {
            return Err(DriverError::new(
                "stale_context",
                "Character selection is already pending",
            ));
        }
        // Ordinary roster activation uses these mode arguments and marks the request pending.
        let select: unsafe extern "system" fn(usize, i32, u8, u8, i32) =
            unsafe { std::mem::transmute(self.0 + SELECT) };
        unsafe { select(module, *slot, 0, 0, -1) };
        if read(module + SELECTION_PENDING) != Some([1]) {
            return Err(DriverError::new(
                "stale_context",
                "The game did not dispatch character selection",
            ));
        }
        Ok(*slot)
    }
}

fn unavailable() -> DriverError {
    DriverError::new("not_loaded", "S9A5 character roster is unavailable")
}
