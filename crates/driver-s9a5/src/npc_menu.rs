use crate::{
    native::{image, pointer, read},
    roster::{reference, Binding},
    window_thread, world,
};
use driver_api::{DriverError, DriverResult};
use serde_json::{json, Value};
use std::cmp::Ordering;

const TOWN_SCENE: usize = 0xC5B_7AA0;
const POPUP_MANAGER: usize = 0xC5B_7D70;
const TOWN_TABLE: usize = 0x9AF_2410;
const WORLD_TABLE: usize = 0x933_DD30;
const REGISTRY_TABLE: usize = 0x933_2020;
const NPC_TABLE: usize = 0x92F_E1B0;
const MENU_TABLE: usize = 0x9AC_15A8;
const OPEN_MENU: usize = 0x5ED_2FC0;
const SELECT_ACTION: usize = 0x5EB_F710;

#[derive(Clone, Copy)]
struct Npc {
    id: u32,
    object: usize,
    owner: usize,
}

fn layout() -> Option<usize> {
    let base = image()?;
    (read(base + OPEN_MENU)?
        == *b"\x40\x55\x56\x57\x41\x54\x41\x55\x41\x56\x41\x57\x48\x8d\xac\x24\xf0\xf3\xff\xff"
        && read(base + SELECT_ACTION)?
            == *b"\x40\x55\x56\x57\x41\x54\x41\x55\x41\x56\x41\x57\x48\x8d\xac\x24\x60\x9d\xff\xff"
        && read(base + 0x25F_A130)? == *b"\x48\x8b\x81\xe0\x00\x00\x00\xc3"
        && read(base + 0x5B1_3020)? == *b"\x48\x8b\x81\xb0\x00\x00\x00\xc3"
        && read(base + 0x502_361D)? == *b"\x8b\x8f\x58\x0a\x00\x00"
        && pointer(base + NPC_TABLE + 0x988)? == base + 0x502_35C0
        && pointer(base + NPC_TABLE + 0x80)? == base + 0x504_7E10
        && read(base + 0x504_7E10)? == *b"\x8b\x81\xf4\x01\x00\x00\x23\xc2\x3b\xc2\x0f\x94\xc0\xc3"
        && read(base + 0x5EB_9D1D)? == *b"\x4c\x8b\x87\x88\x03\x00\x00\x8b\x97\x98\x03\x00\x00")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    world::supported() && layout().is_some()
}

fn town(binding: Binding) -> DriverResult<(usize, (usize, usize), Vec<Npc>)> {
    let base = layout()
        .filter(|_| binding.scene() == Some("town"))
        .ok_or_else(unavailable)?;
    let owner = world::player_actor(base).ok_or_else(unavailable)?;
    let npcs = town_npcs(base).ok_or_else(unavailable)?;
    if world::player_actor(base) != Some(owner) || binding.scene() != Some("town") {
        return Err(unavailable());
    }
    Ok((base, owner, npcs))
}

fn npc_ref(epoch: u64, owner: (usize, usize), npc: Npc) -> String {
    reference("npc", epoch, (owner, npc.id, npc.owner, npc.object))
}

pub(crate) fn list(binding: Binding, epoch: u64) -> DriverResult<Value> {
    window_thread::call(move || {
        let (base, owner, npcs) = town(binding)?;
        let values: Vec<_> = npcs
            .into_iter()
            .map(|npc| {
                json!({"npcId":npc.id,
           "npcRef":npc_ref(epoch,owner,npc), "position":world::object_position(base,npc.object)})
            })
            .collect();
        Ok(json!({"npcs":values}))
    })
}

fn unique(npcs: &[Npc], id: u32) -> DriverResult<Npc> {
    dnf_views::unique(npcs.iter().copied().filter(|npc| npc.id == id)).map_err(|_| {
        DriverError::new(
            "npc_unavailable",
            "The NPC is not unique in the current town",
        )
    })
}

pub(crate) fn open(binding: Binding, epoch: u64, id: u32, expected: String) -> DriverResult<Value> {
    window_thread::call(move || {
        let (base, owner, npcs) = town(binding)?;
        let npc = unique(&npcs, id)?;
        if npc_ref(epoch, owner, npc) != expected {
            return Err(DriverError::new(
                "stale_context",
                "The NPC or current town changed",
            ));
        }
        let menu = menu_object(base)?;
        let open: unsafe extern "system" fn(usize, usize, u8) =
            unsafe { std::mem::transmute(base + OPEN_MENU) };
        unsafe { open(menu, npc.object, 0) };
        Ok(json!({"npcId":id,"npcRef":expected,"dispatched":true,"menuAction":null}))
    })
}

fn menu_object(base: usize) -> DriverResult<usize> {
    pointer(base + POPUP_MANAGER)
        .and_then(|manager| pointer(manager + 0xb0))
        .filter(|&object| pointer(object) == Some(base + MENU_TABLE))
        .ok_or_else(unavailable)
}

struct Menu {
    base: usize,
    address: usize,
    category: Option<i32>,
    actions: Vec<u32>,
    reference: String,
}

fn current_menu(binding: Binding, epoch: u64, id: u32) -> DriverResult<Menu> {
    let (base, owner, npcs) = town(binding)?;
    let npc = unique(&npcs, id)?;
    let menu = menu_object(base)?;
    if pointer(menu + 0x30) != Some(npc.owner) || pointer(menu + 0x38) != Some(npc.object + 0x30) {
        return Err(menu_unavailable());
    }
    let (category, actions) = menu_actions(menu).ok_or_else(menu_unavailable)?;
    let reference = reference(
        "menu",
        epoch,
        (
            owner, npc.id, npc.owner, npc.object, menu, category, &actions,
        ),
    );
    Ok(Menu {
        base,
        address: menu,
        category,
        actions,
        reference,
    })
}

pub(crate) fn menu(binding: Binding, epoch: u64, id: u32) -> DriverResult<Value> {
    window_thread::call(move || {
        let menu = current_menu(binding, epoch, id)?;
        Ok(
            json!({"npcId":id,"menuRef":menu.reference,"category":menu.category,"actions":menu.actions}),
        )
    })
}

fn validate_selection(menu: &Menu, expected: &str, option: u32) -> DriverResult<()> {
    if menu.reference != expected {
        return Err(DriverError::new(
            "stale_context",
            "The NPC menu has changed",
        ));
    }
    if !menu.actions.contains(&option) {
        return Err(DriverError::new(
            "action_unavailable",
            "The selected option is not in the current NPC menu",
        ));
    }
    Ok(())
}

pub(crate) fn select(
    binding: Binding,
    epoch: u64,
    id: u32,
    expected: String,
    option: u32,
) -> DriverResult<Value> {
    window_thread::call(move || {
        let menu = current_menu(binding, epoch, id)?;
        validate_selection(&menu, &expected, option)?;
        let select: unsafe extern "system" fn(usize, u32) =
            unsafe { std::mem::transmute(menu.base + SELECT_ACTION) };
        unsafe { select(menu.address, option) };
        Ok(json!({"npcId":id,"menuRef":expected,"optionId":option,"dispatched":true}))
    })
}

fn town_npcs(base: usize) -> Option<Vec<Npc>> {
    let scene = pointer(base + TOWN_SCENE)?;
    let world = pointer(scene + 0xe0)?;
    let registry = pointer(world + 0x1e0)?;
    if pointer(scene)? != base + TOWN_TABLE
        || pointer(world)? != base + WORLD_TABLE
        || pointer(registry)? != base + REGISTRY_TABLE
    {
        return None;
    }
    let rows = span(registry + 0x28, 0x18, 2048)?;
    let mut npcs = Vec::new();
    for row in rows {
        let Some(owner) =
            pointer(row + 8).filter(|&owner| word(owner + 8).is_some_and(|refs| refs != 0))
        else {
            continue;
        };
        let object = pointer(row + 0x10)?.checked_sub(0x30)?;
        if pointer(object)? == base + NPC_TABLE && word(object + 0x1f4)? & 0x22 == 0x22 {
            let id = word(object + 0xa58)?;
            if id != 0
                && !npcs
                    .iter()
                    .any(|npc: &Npc| npc.object == object && npc.owner == owner)
            {
                npcs.push(Npc { id, object, owner });
            }
        }
    }
    Some(npcs)
}

fn menu_actions(menu: usize) -> Option<(Option<i32>, Vec<u32>)> {
    if read::<1>(menu + 0x39c)? == [0] {
        let selected = i32::from_le_bytes(read(menu + 0x1d8)?);
        if selected < 0 {
            return None;
        }
        let actions = span(menu + 0x1c0, 4, 128)?
            .map(word)
            .collect::<Option<Vec<_>>>()?;
        return Some((None, actions));
    }
    let category = i32::from_le_bytes(read(menu + 0x398)?);
    let head = pointer(menu + 0x388)?;
    let mut node = pointer(head + 8)?;
    for _ in 0..32 {
        if node == head || read::<1>(node + 0x19)? != [0] {
            return None;
        }
        match category.cmp(&i32::from_le_bytes(read(node + 0x20)?)) {
            Ordering::Less => node = pointer(node)?,
            Ordering::Greater => node = pointer(node + 0x10)?,
            Ordering::Equal => {
                let actions = span(node + 0x30, 4, 128)?
                    .map(word)
                    .collect::<Option<Vec<_>>>()?;
                return Some((Some(category), actions));
            }
        }
    }
    None
}

fn span(address: usize, record_size: usize, limit: usize) -> Option<impl Iterator<Item = usize>> {
    let start = usize::from_le_bytes(read(address)?);
    let end = usize::from_le_bytes(read(address + 8)?);
    let size = end.checked_sub(start)?;
    (start % 4 == 0
        && (start != 0 || size == 0)
        && size % record_size == 0
        && size / record_size <= limit)
        .then(|| (start..end).step_by(record_size))
}

fn word(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

fn unavailable() -> DriverError {
    DriverError::new("not_loaded", "The S9A5 town NPCs are unavailable")
}

fn menu_unavailable() -> DriverError {
    DriverError::new("not_loaded", "Open the requested S9A5 NPC menu first")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s9a5_npc_matches_unique_current_target_and_menu_option() {
        let npc = Npc {
            id: 9,
            object: 1,
            owner: 3,
        };
        assert!(unique(&[npc], 9).is_ok());
        assert!(unique(&[npc, npc], 9).is_err());
        assert!(unique(&[npc], 8).is_err());
        let menu = Menu {
            base: 0,
            address: 0,
            reference: "current".into(),
            category: None,
            actions: vec![0, 40],
        };
        assert!(validate_selection(&menu, "current", 0).is_ok());
        assert!(validate_selection(&menu, "current", 40).is_ok());
        assert!(validate_selection(&menu, "current", 3).is_err());
        assert!(validate_selection(&menu, "changed", 40).is_err());
        assert_ne!(npc_ref(0, (10, 2), npc), npc_ref(0, (10, 3), npc));
    }
}
