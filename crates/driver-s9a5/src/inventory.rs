use crate::{
    native::{image, pointer, read},
    roster::Binding,
    window_thread, world,
};
use driver_dnf::{
    DriverError, DriverResult, Occupancy, PanelCapability, PanelKind, PanelSlot, PanelSnapshot,
    PanelStatus,
};
use serde_json::{json, Value};

pub(crate) const WAREHOUSE_EXTENSION: &str = "s9a5.warehouse";
pub(crate) const WEAR_EXTENSION: &str = "s9a5.wear_equipment";
pub(crate) const WEARABLES_EXTENSION: &str = "s9a5.wearable_inventory";
const MAIN_BAG: usize = 0xC5B_7D78;
const PERSONAL: usize = 0xC5B_7D80;
const ACCOUNT: usize = 0xC5B_7D88;
const PERSONAL_TIER: usize = 0xCF3_0C54;
const PERSONAL_TIERS: usize = 0xC08_9BA0;
const ACCOUNT_CAPACITY: usize = 0xCF3_0C3C;
const ACCOUNT_GOLD: usize = 0xCF3_0C44;
const WORN_ITEMS: usize = 0x4550;
const ACTOR_JOB: usize = 0x61C8;
const DEFAULT_ITEMS: usize = 0xfb38;
const MOVE_EQUIPMENT: usize = 0x4F9_DDF0;
const OFFHAND_SLOT: usize = 24;
const KNIGHT_JOB: u32 = 12;
const PARTS: [&str; 14] = [
    "weapon",
    "title",
    "top",
    "shoulder",
    "pants",
    "shoes",
    "waist",
    "amulet",
    "wrist",
    "ring",
    "support",
    "magic_stone",
    "secondary_weapon",
    "earring",
];

const JADE_BAG: usize = 0xC5B_7DC8;
#[derive(Clone, Copy)]
pub(crate) enum WearContainer {
    Main,
    Avatar,
    Pet,
    Talisman,
    Jade,
}

impl WearContainer {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "main" => Some(Self::Main),
            "avatar" => Some(Self::Avatar),
            "pet" => Some(Self::Pet),
            "talisman" => Some(Self::Talisman),
            "jade" => Some(Self::Jade),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Avatar => "avatar",
            Self::Pet => "pet",
            Self::Talisman => "talisman",
            Self::Jade => "jade",
        }
    }

    fn bag(self) -> (usize, u32, u32) {
        match self {
            Self::Main => (MAIN_BAG, 375, 0),
            Self::Avatar => (
                crate::avatar_inventory::BAG,
                crate::avatar_inventory::BAG_SIZE,
                1,
            ),
            Self::Pet => (crate::pet_inventory::BAG, crate::pet_inventory::CAPACITY, 7),
            Self::Talisman => (
                crate::talisman_inventory::BAG,
                crate::talisman_inventory::BAG_SIZE,
                46,
            ),
            Self::Jade => (JADE_BAG, 209, 47),
        }
    }

    fn parts(self) -> &'static [(usize, &'static str)] {
        match self {
            Self::Main | Self::Avatar => &[],
            Self::Pet => &crate::pet_inventory::PARTS,
            Self::Talisman => &crate::talisman_inventory::PARTS,
            Self::Jade => &[
                (200, "jade"),
                (201, "red_1"),
                (202, "red_2"),
                (203, "red_3"),
                (204, "blue_1"),
                (205, "blue_2"),
                (206, "blue_3"),
                (207, "green_1"),
                (208, "green_2"),
            ],
        }
    }

    fn part(self, label: &str) -> Option<usize> {
        match self {
            Self::Main => PARTS
                .iter()
                .position(|part| *part == label)
                .map(|index| index + 12),
            Self::Avatar => crate::avatar_inventory::PARTS
                .iter()
                .position(|part| *part == label),
            Self::Talisman => self
                .parts()
                .iter()
                .chain(crate::talisman_inventory::RUNE_PARTS.iter())
                .find(|(_, part)| *part == label)
                .map(|(slot, _)| *slot),
            _ => self
                .parts()
                .iter()
                .find(|(_, part)| *part == label)
                .map(|(slot, _)| *slot),
        }
    }

    fn can_wear_from(self, bag: usize, worn: usize) -> bool {
        match self {
            Self::Main => (9..=64).contains(&bag),
            Self::Avatar => bag < 120,
            Self::Pet => {
                if worn == 26 {
                    bag < 160
                } else {
                    (160..216).contains(&bag)
                }
            }
            Self::Talisman => {
                if worn >= 320 {
                    bag == 0 || (80..320).contains(&bag)
                } else {
                    bag < 80
                }
            }
            Self::Jade => {
                if worn == 200 {
                    bag < 100
                } else {
                    (100..200).contains(&bag)
                }
            }
        }
    }

    fn model(self, base: usize) -> Option<Bag> {
        let (global, size, list) = self.bag();
        let bag = Bag::open(base, global, size)?;
        (word(bag.model + 0x54)? == list).then_some(bag)
    }

    fn matches_build(self, base: usize) -> bool {
        match self {
            Self::Main => true,
            Self::Avatar => crate::avatar_inventory::supported(),
            Self::Pet => crate::pet_inventory::supported(),
            Self::Talisman => crate::talisman_inventory::supported(),
            Self::Jade => {
                read(base + 0x4F0_023E) == Some(*b"\x48\x8b\x05\x83\x7b\x6b\x07\xc3")
                    && read(base + 0x50D_1410) == Some(*b"\x4c\x8b\x81\x00\x5c\x00\x00\x49\x8b\xc8")
            }
        }
    }
}

pub(crate) fn binding() -> Option<usize> {
    let base = image()?;
    (read(base + 0x4F0_02A4)? == *b"\x48\x8b\x05\xcd\x7a\x6b\x07\xc3"
        && read(base + 0x4F9_8019)? == *b"\x48\x8b\x81\xa8\x00\x00\x00"
        && read(base + 0x4F9_8037)? == *b"\x48\x8b\x10\x48\x85\xd2"
        && read(base + 0x517_EF22)? == *b"\xb8\x50\x45\x00\x00"
        && read(base + 0x517_F014)? == *b"\x48\x8b\x94\xc6\x40\xfb\x00\x00"
        && read(base + 0x520_FF80)? == *b"\x48\x8b\x81\x10\x0b\x00\x00\xc3"
        && read(base + 0x25F_E710)? == *b"\x8b\x81\x08\x06\x00\x00\xc3"
        && read(base + 0x5E6_E4F0)? == *b"\x89\x0d\x46\x27\x0c\x07\xc3")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    world::supported() && binding().is_some()
}

pub(crate) fn wear_supported() -> bool {
    supported()
        && image().is_some_and(|base| {
            read(base + MOVE_EQUIPMENT)
                == Some(*b"\x40\x55\x53\x56\x57\x41\x54\x41\x55\x41\x56\x41\x57")
                && read(base + 0x4E1_05FB) == Some(*b"\xe8\xf0\xd7\x18\x00")
        })
}

pub(crate) fn panels() -> Vec<PanelCapability> {
    [
        (
            PanelKind::Inventory,
            &["occupancy", "itemId", "count", "container", "category"][..],
        ),
        (
            PanelKind::Equipment,
            &["occupancy", "itemId", "part", "equipped"][..],
        ),
    ]
    .into_iter()
    .map(|(panel, fields)| PanelCapability {
        panel,
        fields: fields.iter().map(|field| (*field).into()).collect(),
        scenes: vec!["town".into()],
    })
    .chain(crate::avatar_inventory::supported().then(|| {
        PanelCapability {
            panel: PanelKind::Avatar,
            fields: ["occupancy", "itemId", "part", "container", "equipped"]
                .map(str::to_owned)
                .into(),
            scenes: vec!["town".into()],
        }
    }))
    .collect()
}

pub(crate) fn word(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

pub(crate) fn item_at(reference: usize) -> Option<Option<usize>> {
    let owner = usize::from_le_bytes(read(reference)?);
    if owner == 0 || word(owner + 8)? == 0 {
        return Some(None);
    }
    pointer(reference + 8).map(Some)
}

fn equipment_objects(actor: usize, slot: usize) -> Option<(Option<usize>, Option<usize>)> {
    let row = slot * 24 + 8;
    let active = item_at(actor + WORN_ITEMS + row)?;
    let default = item_at(actor + DEFAULT_ITEMS + row)?;
    Some((active, default))
}

pub(crate) fn worn_object(actor: usize, slot: usize) -> Option<Option<usize>> {
    let (active, default) = equipment_objects(actor, slot)?;
    Some(active.filter(|object| Some(*object) != default))
}

pub(crate) fn weapon_status(base: usize, actor: usize) -> Option<Value> {
    let (active, default) = equipment_objects(actor, 12)?;
    let template = |object| match object {
        Some(object) => item(base, object).map(|(id, _)| Some(id)),
        None => Some(None),
    };
    let active_id = template(active)?;
    let using_default = active.is_some() && active == default;
    Some(json!({
        "activeItemId": active_id,
        "defaultItemId": if using_default { active_id } else { template(default)? },
        "wornItemId": active_id.filter(|_| !using_default),
        "usingDefault": using_default,
    }))
}

#[test]
fn training_weapon_distinguishes_default_object_from_worn_copy() {
    let mut actor = vec![0usize; (DEFAULT_ITEMS + 13 * 24) / 8];
    let mut table = [0usize; 32];
    table[0xd0 / 8] = 0x25F_E710;
    table[0xf8 / 8] = 0x45D_26D0;
    let mut item = [0usize; 0x610 / 8];
    item[0] = table.as_ptr() as usize;
    item[0x38 / 8] = 123;
    let copy = item;
    let owner = [0usize, 1];
    let active = (WORN_ITEMS + 12 * 24) / 8;
    let default = (DEFAULT_ITEMS + 12 * 24) / 8;
    for row in [active, default] {
        actor[row + 1] = owner.as_ptr() as usize;
        actor[row + 2] = item.as_ptr() as usize;
    }
    let read_weapon = |actor: &[usize]| weapon_status(0, actor.as_ptr() as usize).unwrap();
    assert_eq!(read_weapon(&actor), json!({
        "activeItemId":123,"defaultItemId":123,"wornItemId":null,"usingDefault":true
    }));
    assert_eq!(worn_object(actor.as_ptr() as usize, 12), Some(None));
    actor[active + 2] = copy.as_ptr() as usize;
    assert_eq!(read_weapon(&actor)["wornItemId"], 123);
    assert_eq!(worn_object(actor.as_ptr() as usize, 12), Some(Some(copy.as_ptr() as usize)));
    actor[active + 1] = 0;
    assert_eq!(read_weapon(&actor), json!({
        "activeItemId":null,"defaultItemId":123,"wornItemId":null,"usingDefault":false
    }));
}

pub(crate) fn item(base: usize, object: usize) -> Option<(u32, u32)> {
    let table = pointer(object)?;
    if pointer(table + 0xd0)? != base + 0x25F_E710 || pointer(table + 0xf8)? != base + 0x45D_26D0 {
        return None;
    }
    let template = word(object + 0x38)?;
    let count = word(object + 0x608)?;
    (template > 2 && template != u32::MAX).then_some((template, count))
}

pub(crate) struct Bag {
    pub(crate) model: usize,
    entries: usize,
}

impl Bag {
    pub(crate) fn open(base: usize, global: usize, size: u32) -> Option<Self> {
        let model = pointer(base + global)?;
        (word(model + 0x5c)? == size).then_some(())?;
        Some(Self {
            model,
            entries: pointer(model + 0xa8)?,
        })
    }

    pub(crate) fn object(&self, slot: usize) -> Option<Option<usize>> {
        let entry = pointer(self.entries + slot * 8)?.checked_sub(0x50)?;
        if word(entry)? as usize != slot {
            return None;
        }
        item_at(entry + 0x10)
    }
}

fn category(slot: usize) -> Option<&'static str> {
    Some(match slot {
        3..=8 => "item_shortcut",
        9..=64 => "equipment",
        65..=120 => "consumable",
        121..=176 => "material",
        177..=232 => "quest",
        233..=288 => "profession_material",
        289..=360 => "emblem",
        363..=374 => "shared_material",
        _ => return None,
    })
}

fn snapshot(
    base: usize,
    actor: usize,
    character: &str,
    panel: PanelKind,
    requested: &[String],
) -> Option<PanelSnapshot> {
    let matches = |slot: &str| requested.is_empty() || requested.iter().any(|name| name == slot);
    let mut slots = Vec::new();
    match panel {
        PanelKind::Inventory => {
            let bag = Bag::open(base, MAIN_BAG, 375)?;
            for index in 3..375 {
                let Some(category) = category(index) else {
                    continue;
                };
                let slot = index.to_string();
                if matches(&slot) {
                    let mut row = PanelSlot {
                        slot,
                        container: Some("main".into()),
                        category: Some(category.into()),
                        ..PanelSlot::default()
                    };
                    match bag.object(index) {
                        Some(Some(object)) => {
                            row.occupancy = Occupancy::Occupied;
                            if let Some((template, count)) = item(base, object) {
                                row.item_id = Some(template);
                                row.count = Some(count);
                            }
                        }
                        Some(None) => row.occupancy = Occupancy::Empty,
                        None => {}
                    }
                    slots.push(row);
                }
            }
        }
        PanelKind::Equipment => {
            let ordinary = PARTS
                .into_iter()
                .enumerate()
                .map(|(slot, name)| (slot + 12, name));
            let extra = [WearContainer::Pet, WearContainer::Talisman]
                .into_iter()
                .filter(|group| group.matches_build(base))
                .flat_map(|group| group.parts().iter().copied());
            for (slot, part) in ordinary.chain(extra).filter(|(_, part)| matches(part)) {
                let mut row = PanelSlot {
                    slot: part.into(),
                    part: Some(part.into()),
                    ..PanelSlot::default()
                };
                match worn_object(actor, slot) {
                    Some(Some(object)) => {
                        row.occupancy = Occupancy::Occupied;
                        row.equipped = Some(true);
                        row.item_id = item(base, object).map(|(template, _)| template);
                    }
                    Some(None) => {
                        row.occupancy = Occupancy::Empty;
                        row.equipped = Some(false);
                    }
                    None => {}
                }
                slots.push(row);
            }
        }
        PanelKind::Avatar => {
            return crate::avatar_inventory::snapshot(base, actor, character, requested)
        }
        _ => return None,
    }
    Some(PanelSnapshot {
        panel,
        character: Some(character.into()),
        status: PanelStatus::Loaded,
        source: Some("client_inventory_model".into()),
        slots,
        containers: Default::default(),
    })
}

pub(crate) fn town_actor(scene: Binding, base: usize) -> Option<(usize, usize)> {
    (scene.scene()? == "town").then_some(())?;
    world::player_actor(base)
}

pub(crate) fn character_name(actor: usize) -> Option<String> {
    let text = pointer(actor + 0xb10)?;
    let bytes = word(text.checked_sub(4)?)? as usize;
    if !(4..=128).contains(&bytes) || bytes % 2 != 0 {
        return None;
    }
    let chars = (0..bytes / 2)
        .map(|index| read(text + index * 2).map(u16::from_le_bytes))
        .collect::<Option<Vec<_>>>()?;
    let (last, name) = chars.split_last()?;
    (*last == 0 && !name.contains(&0))
        .then(|| String::from_utf16(name).ok())
        .flatten()
}

pub(crate) struct WearItem {
    pub(crate) character: u32,
    pub(crate) container: WearContainer,
    pub(crate) bag_slot: usize,
    pub(crate) bag_id: Option<u32>,
    pub(crate) part: String,
    pub(crate) worn_id: Option<u32>,
}

pub(crate) fn wear(scene: Binding, args: Value) -> DriverResult<Value> {
    let invalid = || {
        DriverError::new(
            "invalid_params",
            "Expected character and both equipment endpoints",
        )
    };
    let fields = args
        .as_object()
        .filter(|fields| fields.len() == 5)
        .ok_or_else(invalid)?;
    let template = |key| {
        let field: &Value = fields.get(key)?;
        if field.is_null() {
            Some(None)
        } else {
            field
                .as_u64()
                .and_then(|id| u32::try_from(id).ok())
                .filter(|id| (3..u32::MAX).contains(id))
                .map(Some)
        }
    };
    let character = args["characterId"]
        .as_u64()
        .and_then(|id| u32::try_from(id).ok())
        .filter(|id| *id != 0)
        .ok_or_else(invalid)?;
    let bag_slot = args["bagSlot"]
        .as_u64()
        .filter(|slot| (9..=64).contains(slot))
        .ok_or_else(invalid)? as usize;
    let bag_id = template("bagItemId").ok_or_else(invalid)?;
    let worn_id = template("wornItemId").ok_or_else(invalid)?;
    let part = args["wornSlot"].as_str().ok_or_else(invalid)?.to_owned();
    wear_item(
        scene,
        WearItem {
            character,
            container: WearContainer::Main,
            bag_slot,
            bag_id,
            part,
            worn_id,
        },
    )
}

pub(crate) fn wear_item(scene: Binding, requested: WearItem) -> DriverResult<Value> {
    let WearItem {
        character,
        container,
        bag_slot,
        bag_id,
        part,
        worn_id,
    } = requested;
    let invalid = || {
        DriverError::new(
            "invalid_params",
            "Expected different endpoints in the selected inventory",
        )
    };
    let worn_slot = container.part(&part).ok_or_else(invalid)?;
    let rune = matches!(container, WearContainer::Talisman) && worn_slot >= 320;
    if character == 0
        || bag_id == worn_id
        || !container.can_wear_from(bag_slot, worn_slot)
        || bag_id
            .into_iter()
            .chain(worn_id)
            .any(|id| !(3..u32::MAX).contains(&id))
        || rune
            && if bag_slot == 0 {
                bag_id.is_some()
            } else {
                bag_id.is_none() || worn_id.is_some()
            }
    {
        return Err(invalid());
    }
    window_thread::call(move || {
        let base = binding()
            .filter(|&base| wear_supported() && container.matches_build(base))
            .ok_or_else(unavailable)?;
        let (actor, _) = town_actor(scene, base).ok_or_else(unavailable)?;
        let bag = container.model(base).ok_or_else(unavailable)?;
        let identify = |object| match object {
            Some(object) => item(base, object)
                .filter(|(_, count)| !matches!(container, WearContainer::Main) || *count == 1)
                .map(|(template, _)| Some(template)),
            None => Some(None),
        };
        let worn = if rune {
            bag.object(worn_slot)
        } else if matches!(container, WearContainer::Jade) {
            jade_worn(actor, worn_slot).filter(|object| bag.object(worn_slot) == Some(*object))
        } else {
            worn_object(actor, worn_slot)
        };
        let auto_return = rune && bag_slot == 0;
        if word(actor + 0x1fc) != Some(character)
            || (!auto_return && bag.object(bag_slot).and_then(identify) != Some(bag_id))
            || worn.and_then(identify) != Some(worn_id)
        {
            return Err(DriverError::new(
                "slot_changed",
                "Re-read the character and both endpoints",
            ));
        }
        if matches!(container, WearContainer::Main) && worn_slot == OFFHAND_SLOT
            && word(actor + ACTOR_JOB).ok_or_else(unavailable)? == KNIGHT_JOB
        {
            return Err(DriverError::new(
                "unsupported",
                "Knight shields are managed by the shield window",
            ));
        }
        let accepted = if rune {
            crate::talisman_inventory::change_rune(
                base,
                actor,
                &bag,
                bag_slot,
                worn_slot,
                !auto_return,
            )?;
            true
        } else if matches!(container, WearContainer::Jade) {
            move_jade(base, &bag, bag_slot, worn_slot)?
        } else {
            let move_equipment: unsafe extern "system" fn(usize, i32, i32, i32, i32, u8) -> u8 =
                unsafe { std::mem::transmute(base + MOVE_EQUIPMENT) };
            // Use the native inventory operation, including the game-side eligibility checks.
            unsafe { move_equipment(bag.model, bag_slot as i32, worn_slot as i32, 1, 6, 0) != 0 }
        };
        if !accepted {
            return Err(DriverError::new(
                "not_dispatched",
                "The client did not accept the equipment operation",
            ));
        }
        Ok(
            json!({"status":"dispatched","characterId":character,"container":container.name(),
            "bagSlot":(!auto_return).then_some(bag_slot),"wornSlot":part,"transport":"native_inventory"}),
        )
    })
}

pub(crate) fn sample(
    scene: Binding,
    queries: Vec<(PanelKind, Vec<String>)>,
) -> DriverResult<Vec<PanelSnapshot>> {
    window_thread::call(move || {
        let base = binding().ok_or_else(unavailable)?;
        let actor = town_actor(scene, base);
        let name = actor.and_then(|(actor, _)| character_name(actor));
        let snapshots: Vec<_> = queries
            .iter()
            .map(|(panel, slots)| {
                let ((actor, _), name) = actor.zip(name.as_deref())?;
                snapshot(base, actor, name, *panel, slots)
            })
            .collect();
        let same_actor = town_actor(scene, base) == actor;
        Ok(queries
            .into_iter()
            .zip(snapshots)
            .map(|((panel, _), snapshot)| {
                snapshot
                    .filter(|_| same_actor)
                    .unwrap_or_else(|| PanelSnapshot {
                        panel,
                        character: None,
                        status: PanelStatus::NotLoaded,
                        source: None,
                        slots: vec![],
                        containers: Default::default(),
                    })
            })
            .collect())
    })
}

fn jade_worn(actor: usize, slot: usize) -> Option<Option<usize>> {
    let head = pointer(actor + 0x5c00)?;
    let mut node = pointer(head + 8)?;
    for _ in 0..32 {
        if node == head {
            return Some(None);
        }
        if read(node + 0x19)? != [0] {
            return None;
        }
        match slot.cmp(&(word(node + 0x20)? as usize)) {
            std::cmp::Ordering::Less => node = pointer(node)?,
            std::cmp::Ordering::Greater => node = pointer(node + 0x10)?,
            std::cmp::Ordering::Equal => return item_at(node + 0x30),
        }
    }
    None
}

fn move_jade(base: usize, bag: &Bag, from: usize, to: usize) -> DriverResult<bool> {
    let controller = pointer(base + 0xC56_3748)
        .filter(|&pointer| pointer == base + 0xC56_3780)
        .ok_or_else(unavailable)?;
    if pointer(controller) != Some(base + 0x872_D3B8)
        || read(base + 0x23F_4318) != Some(*b"\x48\x8b\x0d\x29\xf4\x16\x0a\xe8\x2c\xa8\xff\xff")
        || read(base + 0x23E_EB50)
            != Some(*b"\x44\x89\x44\x24\x18\x48\x89\x4c\x24\x08\x53\x57\x41\x56\x41\x57")
    {
        return Err(unavailable());
    }
    let move_item: unsafe extern "system" fn(usize, usize, i32, i32) -> u8 =
        unsafe { std::mem::transmute(base + 0x23E_EB50) };
    // The native handler reverses the endpoints for the empty-bag-slot unequip path.
    Ok(unsafe { move_item(controller, bag.model, from as i32, to as i32) } != 0)
}

fn slot_value(base: usize, slot: usize, part: &str, object: Option<Option<usize>>) -> Value {
    let (occupancy, attributes) = match object {
        Some(Some(object)) => ("occupied", item(base, object)),
        Some(None) => ("empty", None),
        None => ("unknown", None),
    };
    let (template, count) = attributes.unzip();
    json!({"slot":slot,"part":part,"occupancy":occupancy,"itemId":template,"count":count})
}

pub(crate) fn wearables(scene: Binding, args: Value) -> DriverResult<Value> {
    let group = args
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| WearContainer::parse(fields.get("container")?.as_str()?))
        .filter(|group| !matches!(group, WearContainer::Main | WearContainer::Avatar))
        .ok_or_else(|| DriverError::new("invalid_params", "Expected pet, talisman, or jade"))?;
    window_thread::call(move || {
        let base = binding()
            .filter(|&base| group.matches_build(base))
            .ok_or_else(unavailable)?;
        let actor = town_actor(scene, base).ok_or_else(unavailable)?;
        let character = word(actor.0 + 0x1fc)
            .filter(|id| *id > 0)
            .ok_or_else(unavailable)?;
        let records = match group {
            WearContainer::Pet => {
                crate::pet_inventory::read(base, actor.0).ok_or_else(unavailable)?
            }
            WearContainer::Talisman => {
                crate::talisman_inventory::read(base, actor.0).ok_or_else(unavailable)?
            }
            WearContainer::Jade => {
                let bag = group.model(base).ok_or_else(unavailable)?;
                let slots: Vec<_> = (0..200)
                    .map(|slot| {
                        slot_value(
                            base,
                            slot,
                            if slot < 100 { "jade" } else { "jade_glory" },
                            bag.object(slot),
                        )
                    })
                    .collect();
                let worn: Vec<_> = group
                    .parts()
                    .iter()
                    .map(|&(slot, part)| slot_value(base, slot, part, jade_worn(actor.0, slot)))
                    .collect();
                json!({"slots":slots,"worn":worn})
            }
            _ => unreachable!(),
        };
        if town_actor(scene, base) != Some(actor) {
            return Err(unavailable());
        }
        Ok(json!({"characterId":character,"container":group.name(),"inventory":records}))
    })
}

fn warehouse(base: usize, account: bool) -> Option<Value> {
    let (bag, capacity, max) = if account {
        (ACCOUNT, word(base + ACCOUNT_CAPACITY)?, 240)
    } else {
        let tier = word(base + PERSONAL_TIER)?.checked_sub(1)?;
        if tier >= 17 {
            return None;
        }
        (
            PERSONAL,
            word(base + PERSONAL_TIERS + tier as usize * 16)?,
            264,
        )
    };
    if capacity > max {
        return None;
    }
    let bag = Bag::open(base, bag, max)?;
    let mut items = Vec::new();
    for slot in 0..capacity as usize {
        if let Some(object) = bag.object(slot)? {
            let (template, count) = item(base, object).unzip();
            items.push(json!({"slot":slot,"itemId":template,"count":count}));
        }
    }
    let mut result = json!({"capacity":capacity,"items":items});
    if account {
        result["gold"] = json!(word(base + ACCOUNT_GOLD)?);
    }
    Some(result)
}

pub(crate) fn warehouses(scene: Binding) -> DriverResult<Value> {
    window_thread::call(move || {
        let base = binding().ok_or_else(unavailable)?;
        let actor = town_actor(scene, base).ok_or_else(unavailable)?;
        let character = word(actor.0 + 0x1fc)
            .filter(|id| *id > 0)
            .ok_or_else(unavailable)?;
        let personal = warehouse(base, false).ok_or_else(unavailable)?;
        let account = warehouse(base, true).ok_or_else(unavailable)?;
        if town_actor(scene, base) != Some(actor) {
            return Err(unavailable());
        }
        Ok(json!({"characterId":character,"personal":personal,"account":account}))
    })
}

pub(crate) fn unavailable() -> DriverError {
    DriverError::new("not_loaded", "S9A5 inventory model is unavailable")
}
