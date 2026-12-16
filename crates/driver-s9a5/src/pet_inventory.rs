use crate::{inventory, native::read as read_native};
use serde_json::{json, Value};
use std::ops::Range;

pub(crate) const BAG: usize = 0xC5B_7DB0;
pub(crate) const CAPACITY: u32 = 272;
pub(crate) const PET_SLOTS: Range<usize> = 0..160;
pub(crate) const ARTIFACT_SLOTS: Range<usize> = 160..216;
pub(crate) const PARTS: [(usize, &str); 4] = [
    (26, "pet"),
    (27, "pet_artifact_red"),
    (28, "pet_artifact_blue"),
    (29, "pet_artifact_green"),
];

pub(crate) fn supported() -> bool {
    inventory::binding().is_some_and(|base| {
        read_native(base + 0x4F0_01F8)
            == Some(*b"\x83\xf9\x07\x75\x08\x48\x8b\x05\xac\x7b\x6b\x07\xc3")
            && read_native(base + 0x4F9_E8EA) == Some(*b"\x83\x7e\x54\x07\x75\x36")
    })
}

pub(crate) fn bag(base: usize) -> Option<inventory::Bag> {
    let bag = inventory::Bag::open(base, BAG, CAPACITY)?;
    (inventory::word(bag.model + 0x54)? == 7).then_some(bag)
}

pub(crate) fn read(base: usize, actor: usize) -> Option<Value> {
    if !supported() {
        return None;
    }
    let bag = bag(base)?;
    let slots: Vec<_> = PET_SLOTS
        .chain(ARTIFACT_SLOTS)
        .map(|slot| {
            let pet = PET_SLOTS.contains(&slot);
            slot_value(
                base,
                slot,
                if pet { "pet" } else { "pet_artifact" },
                bag.object(slot),
                !pet,
            )
        })
        .collect();
    let worn: Vec<_> = PARTS
        .into_iter()
        .map(|(slot, part)| {
            slot_value(base, slot, part, inventory::worn_object(actor, slot), false)
        })
        .collect();
    Some(json!({"slots":slots,"worn":worn}))
}

fn slot_value(
    base: usize,
    slot: usize,
    category: &str,
    object: Option<Option<usize>>,
    read_count: bool,
) -> Value {
    let occupancy = match object {
        Some(Some(_)) => "occupied",
        Some(None) => "empty",
        None => "unknown",
    };
    let (item_id, count) = object
        .flatten()
        .and_then(|object| inventory::item(base, object))
        .unzip();
    // Pet bodies are registered by a per-instance key rather than a stack quantity.
    let count = count.filter(|_| read_count);
    json!({"slot":slot,"category":category,"occupancy":occupancy,"itemId":item_id,"count":count})
}
