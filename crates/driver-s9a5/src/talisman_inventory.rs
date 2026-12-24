use crate::{inventory, native};
use driver_api::{DriverError, DriverResult};
use serde_json::{json, Value};

pub(crate) const BAG: usize = 0xC5B_7DC0;
pub(crate) const BAG_SIZE: u32 = 329;
pub(crate) const PARTS: [(usize, &str); 3] =
    [(34, "talisman_1"), (35, "talisman_2"), (36, "talisman_3")];
pub(crate) const RUNE_PARTS: [(usize, &str); 9] = [
    (320, "rune_1"),
    (321, "rune_2"),
    (322, "rune_3"),
    (323, "rune_4"),
    (324, "rune_5"),
    (325, "rune_6"),
    (326, "rune_7"),
    (327, "rune_8"),
    (328, "rune_9"),
];

const RUNE_START: usize = 80;
const SOCKET_START: usize = 320;
const RUNE_CONTEXT: usize = 0x26D_EFD0;
const CHECK_MOUNT: usize = 0x26E_21B0;
const CHECK_REMOVE: usize = 0x26E_2F10;
const PREPARE_ACTOR: usize = 0x513_CE40;
const MOUNT: usize = 0x26E_3BB0;
const REMOVE: usize = 0x26E_3E80;

pub(crate) fn supported() -> bool {
    inventory::binding().is_some_and(|base| {
        native::read(base + 0x4F0_0212)
            == Some(*b"\x83\xf9\x2e\x75\x08\x48\x8b\x05\xa2\x7b\x6b\x07\xc3")
            && native::read(base + 0x26E_3600) == Some(*b"\x8d\x41\xde\x83\xf8\x02\x0f\x96\xc0\xc3")
    })
}

pub(crate) fn rune_supported(base: usize) -> bool {
    supported()
        && native::read(base + RUNE_CONTEXT)
            == Some(*b"\x40\x53\x48\x83\xec\x30\x48\xc7\x44\x24\x20\xfe\xff\xff\xff")
        && native::read(base + CHECK_MOUNT)
            == Some(*b"\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18")
        && native::read(base + CHECK_REMOVE)
            == Some(*b"\x40\x53\x48\x83\xec\x20\x48\x8b\x0d\x3b\x60\xeb\x09")
        && native::read(base + PREPARE_ACTOR)
            == Some(*b"\x40\x53\x48\x83\xec\x20\x48\x8b\x05\x1b\xbb\xd9\x07")
        && native::read(base + MOUNT + 0x25) == Some(*b"\x41\xbe\x74\x06\x00\x00")
        && native::read(base + REMOVE + 0x14) == Some(*b"\xbe\x75\x06\x00\x00")
}

// Called by the game-thread dispatcher after comparing the requested role and item IDs.
pub(crate) fn change_rune(
    base: usize,
    actor: usize,
    model: &inventory::Bag,
    bag_slot: usize,
    socket: usize,
    mounting: bool,
) -> DriverResult<()> {
    if !rune_supported(base) || inventory::word(model.model + 0x54) != Some(46) {
        return Err(inventory::unavailable());
    }
    if !(SOCKET_START..BAG_SIZE as usize).contains(&socket)
        || (mounting && !(RUNE_START..SOCKET_START).contains(&bag_slot))
        || (!mounting && bag_slot != 0)
    {
        return Err(DriverError::new(
            "invalid_params",
            "Expected a rune bag slot for mounting or zero for automatic return",
        ));
    }
    let mounted = model.object(socket).ok_or_else(inventory::unavailable)?;
    let rune = if mounting {
        model
            .object(bag_slot)
            .filter(|_| mounted.is_none())
            .flatten()
    } else {
        mounted
    }
    .ok_or_else(|| DriverError::new("slot_changed", "Re-read the rune bag and socket"))?;
    let (template, _) = inventory::item(base, rune).ok_or_else(inventory::unavailable)?;
    let context_of: unsafe extern "system" fn() -> usize =
        unsafe { std::mem::transmute(base + RUNE_CONTEXT) };
    let context = unsafe { context_of() };
    if context == 0 {
        return Err(inventory::unavailable());
    }
    let mut reason = -1i32;
    let allowed = if mounting {
        let eligible: unsafe extern "system" fn(usize, usize, usize, i32, *mut i32) -> u8 =
            unsafe { std::mem::transmute(base + CHECK_MOUNT) };
        unsafe { eligible(context, actor, rune, socket as i32, &mut reason) }
    } else {
        let eligible: unsafe extern "system" fn(usize, usize, usize, *mut i32) -> u8 =
            unsafe { std::mem::transmute(base + CHECK_REMOVE) };
        unsafe { eligible(context, actor, rune, &mut reason) }
    };
    if allowed == 0 {
        return Err(DriverError::new(
            "not_dispatched",
            "The client did not accept the rune operation",
        ));
    }
    let prepare: unsafe extern "system" fn(usize) =
        unsafe { std::mem::transmute(base + PREPARE_ACTOR) };
    unsafe { prepare(actor) };
    if mounting {
        let mount: unsafe extern "system" fn(usize, i32, i32, u32) =
            unsafe { std::mem::transmute(base + MOUNT) };
        unsafe { mount(context, socket as i32, bag_slot as i32, template) };
    } else {
        let remove: unsafe extern "system" fn(usize, i32) =
            unsafe { std::mem::transmute(base + REMOVE) };
        unsafe { remove(context, socket as i32) };
    }
    Ok(())
}

pub(crate) fn read(base: usize, actor: usize) -> Option<Value> {
    let model = inventory::Bag::open(base, BAG, BAG_SIZE)?;
    if inventory::word(model.model + 0x54)? != 46 {
        return None;
    }

    let mut talismans = Vec::new();
    let mut runes = Vec::new();
    let mut sockets = Vec::new();
    for slot in 0..BAG_SIZE as usize {
        let object = model.object(slot)?;
        let item = object.and_then(|object| inventory::item(base, object));
        if slot >= SOCKET_START {
            let part = RUNE_PARTS[slot - SOCKET_START].1;
            sockets.push(json!({"slot":slot,"part":part,"occupied":object.is_some(),"itemId":item.map(|(id, _)| id)}));
        } else if object.is_some() {
            let (id, count) = item.unzip();
            if slot >= RUNE_START {
                runes.push(json!({"slot":slot,"itemId":id,"count":count}));
            } else {
                talismans.push(json!({"slot":slot,"itemId":id}));
            }
        }
    }
    let mut worn = Vec::new();
    for (slot, part) in PARTS {
        let object = inventory::worn_object(actor, slot)?;
        let id = object
            .and_then(|object| inventory::item(base, object))
            .map(|(id, _)| id);
        worn.push(json!({"slot":slot,"part":part,"occupied":object.is_some(),"itemId":id}));
    }
    Some(json!({"talismans":talismans,"runes":runes,"sockets":sockets,"worn":worn}))
}
