use crate::{
    native::{image, pointer, read},
    roster::Binding,
    window_thread, world,
};
use driver_dnf::{ApiVersion, DriverError, DriverResult, Extension};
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

pub(crate) const LIST: &str = "s9a5.town_npcs";
pub(crate) const OPEN: &str = "s9a5.open_npc_menu";
pub(crate) const MENU: &str = "s9a5.npc_menu";
pub(crate) const SELECT: &str = "s9a5.select_npc_menu_action";

enum Request {
    List,
    Open(u32),
    Read(u32),
    Select(u32, u32),
}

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

pub(crate) fn extensions() -> [Extension; 4] {
    let make = |name: &str, params, required| Extension {
        name: name.into(),
        version: ApiVersion::V1,
        params,
        result: json!({"type":"object","required":required}),
    };
    let npc = json!({"type":"object","additionalProperties":false,"required":["npcId"],
        "properties":{"npcId":{"type":"integer","minimum":1}}});
    let mut selection = npc.clone();
    selection["required"] = json!(["npcId", "action"]);
    selection["properties"]["action"] = json!({"type":"integer","minimum":0});
    [
        make(
            LIST,
            json!({"type":"object","additionalProperties":false}),
            json!(["npcs"]),
        ),
        make(OPEN, npc.clone(), json!(["npcId", "status"])),
        make(MENU, npc, json!(["npcId", "category", "actions"])),
        make(SELECT, selection, json!(["npcId", "action", "status"])),
    ]
}

pub(crate) fn invoke(name: &str, binding: Binding, params: Value) -> DriverResult<Value> {
    let args = params.as_object().ok_or_else(invalid_params)?;
    let number = |key: &str| {
        args.get(key)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    let npc = || {
        number("npcId")
            .filter(|&id| id != 0)
            .ok_or_else(invalid_params)
    };
    let request = match (name, args.len()) {
        (LIST, 0) => Request::List,
        (OPEN, 1) => Request::Open(npc()?),
        (MENU, 1) => Request::Read(npc()?),
        (SELECT, 2) => Request::Select(npc()?, number("action").ok_or_else(invalid_params)?),
        _ => return Err(invalid_params()),
    };

    window_thread::call(move || {
        let base = layout()
            .filter(|_| binding.scene() == Some("town"))
            .ok_or_else(unavailable)?;
        let npcs = town_npcs(base).ok_or_else(unavailable)?;
        if matches!(request, Request::List) {
            let values: Vec<_> = npcs
                .iter()
                .map(|npc| {
                    json!({"npcId":npc.id,
                "position":world::object_position(base, npc.object)})
                })
                .collect();
            return Ok(json!({"npcs":values}));
        }
        let id = match request {
            Request::Open(id) | Request::Read(id) | Request::Select(id, _) => id,
            Request::List => unreachable!(),
        };
        let mut matches = npcs.iter().filter(|npc| npc.id == id);
        let npc = matches
            .next()
            .filter(|_| matches.next().is_none())
            .ok_or_else(|| {
                DriverError::new(
                    "npc_unavailable",
                    "The NPC is not unique in the current S9A5 town",
                )
            })?;
        let menu = pointer(base + POPUP_MANAGER)
            .and_then(|manager| pointer(manager + 0xb0))
            .filter(|&object| pointer(object) == Some(base + MENU_TABLE))
            .ok_or_else(unavailable)?;
        if matches!(request, Request::Open(_)) {
            let open: unsafe extern "system" fn(usize, usize, u8) =
                unsafe { std::mem::transmute(base + OPEN_MENU) };
            unsafe { open(menu, npc.object, 0) };
            return Ok(json!({"npcId":id,"status":"dispatched"}));
        }
        if pointer(menu + 0x30) != Some(npc.owner)
            || pointer(menu + 0x38) != Some(npc.object + 0x30)
        {
            return Err(menu_unavailable());
        }
        let (category, actions) = menu_actions(menu).ok_or_else(menu_unavailable)?;
        if let Request::Select(_, action) = request {
            if !actions.contains(&action) {
                return Err(DriverError::new(
                    "action_unavailable",
                    "The action is not in the current NPC menu",
                ));
            }
            let select: unsafe extern "system" fn(usize, u32) =
                unsafe { std::mem::transmute(base + SELECT_ACTION) };
            unsafe { select(menu, action) };
            Ok(json!({"npcId":id,"action":action,"status":"dispatched"}))
        } else {
            Ok(json!({"npcId":id,"category":category,"actions":actions}))
        }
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

fn invalid_params() -> DriverError {
    DriverError::new("invalid_params", "Invalid S9A5 NPC menu parameters")
}

fn unavailable() -> DriverError {
    DriverError::new("not_loaded", "The S9A5 town NPCs are unavailable")
}

fn menu_unavailable() -> DriverError {
    DriverError::new("not_loaded", "Open the requested S9A5 NPC menu first")
}
