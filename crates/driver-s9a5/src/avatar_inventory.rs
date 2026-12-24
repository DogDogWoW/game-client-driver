use crate::{
    inventory::{self, item, word, worn_object, Bag},
    native::read,
};
use dnf_native::{Occupancy, PanelKind, PanelSlot, PanelSnapshot, PanelStatus};

pub(crate) const BAG: usize = 0xC5B_7DA8;
pub(crate) const BAG_SIZE: u32 = 120;
pub(crate) const PARTS: [&str; 12] = [
    "hat",
    "hair",
    "face",
    "top",
    "pants",
    "shoes",
    "chest",
    "waist",
    "skin",
    "aurora",
    "weapon",
    "aura_skin",
];

fn matches_build(base: usize) -> bool {
    read(base + 0x4F0_01B6) == Some(*b"\x48\x8b\x05\xeb\x7b\x6b\x07\xc3")
}

pub(crate) fn supported() -> bool {
    inventory::binding().is_some_and(matches_build)
}

pub(crate) fn snapshot(
    base: usize,
    actor: usize,
    character: &str,
    requested: &[String],
) -> Option<PanelSnapshot> {
    if !matches_build(base) {
        return None;
    }
    let bag = Bag::open(base, BAG, BAG_SIZE)?;
    if word(bag.model + 0x54) != Some(1) {
        return None;
    }
    let mut slots = Vec::new();
    let matches = |slot: &str| requested.is_empty() || requested.iter().any(|key| key == slot);
    for (index, part) in PARTS.into_iter().enumerate() {
        let slot = format!("worn:{part}");
        if matches(&slot) {
            slots.push(row(base, slot, Some(part), worn_object(actor, index)));
        }
    }
    for index in 0..BAG_SIZE as usize {
        let slot = format!("bag:{index}");
        if matches(&slot) {
            slots.push(row(base, slot, None, bag.object(index)));
        }
    }
    Some(PanelSnapshot {
        panel: PanelKind::Avatar,
        character: Some(character.into()),
        status: PanelStatus::Loaded,
        source: Some("client_inventory_model".into()),
        slots,
        containers: [
            ("worn".into(), PanelStatus::Loaded),
            ("bag".into(), PanelStatus::Loaded),
        ]
        .into(),
    })
}

fn row(
    base: usize,
    slot: String,
    part: Option<&'static str>,
    object: Option<Option<usize>>,
) -> PanelSlot {
    let mut row = PanelSlot {
        slot,
        part: part.map(str::to_owned),
        container: Some(if part.is_some() { "worn" } else { "bag" }.into()),
        ..PanelSlot::default()
    };
    match object {
        Some(Some(object)) => {
            row.occupancy = Occupancy::Occupied;
            row.equipped = Some(part.is_some());
            row.item_id = item(base, object).map(|(template, _)| template);
        }
        Some(None) => {
            row.occupancy = Occupancy::Empty;
            row.equipped = Some(false);
        }
        None => {}
    }
    row
}
