//! S9A5 training-only readback. Changeling (107) owns the actual form and gauge.
#[path = "actor_stats.rs"]
mod actor_stats;
#[path = "appearance.rs"]
mod appearance;

use super::{hunter, pointer, read};
use serde_json::{json, Value};

pub(crate) fn held_hp(base: usize, actor: (usize, usize)) -> Option<dnf_native::Vital> {
    actor_stats::hp(base, actor)
}

pub(crate) fn air_before(base: usize, actor: (usize, usize)) -> Option<([f32; 2], Option<bool>)> {
    if crate::world::held_action_state(base, actor)? != 6 {
        return None;
    }
    let air = hunter::movement::air_before(base, actor)?;
    let spent = jump_spent(base, actor).and_then(|value| value.as_bool());
    Some((air, spent))
}

// Called only for a held 139 pose after the local 16/4 movement check.
pub(crate) fn held_guard(base: usize, actor: (usize, usize)) -> Option<dnf_native::HeldGuard> {
    let status = hunter::protection(base, actor);
    let reduction = actor_stats::incoming(base, actor.0);
    (crate::world::player_actor(base)? == actor).then_some(dnf_native::HeldGuard {
        active: status.map(|value| value.is_some()),
        duration_ms: status.flatten(),
        reduction,
    })
}

fn changeling(base: usize, actor: (usize, usize)) -> Option<Value> {
    // Getter, max/current initialization and bounded signed gauge update.
    if read(base + 0x4346b3)? != *b"\x8b\x80\xd0\x05\x00\x00"
        || read(base + 0x4362b8)? != *b"\x89\x83\xb8\x03\x00\x00"
        || read(base + 0x4362cf)? != *b"\x89\x83\xbc\x03\x00\x00"
        || read(base + 0x43b346)? != *b"\x8b\x8b\xbc\x03\x00\x00\x03\xcf"
    {
        return None;
    }
    hunter::with_skill(base, actor, (135, 107), 0x80a4160, |skill| {
        let cap = i32::from_le_bytes(read(skill.checked_add(0x3b8)?)?);
        let energy = i32::from_le_bytes(read(skill.checked_add(0x3bc)?)?);
        let form = i32::from_le_bytes(read(skill.checked_add(0x5d0)?)?);
        let mut result = values(cap, energy, form);
        result["gaugeHud"] = gauge_hud(base, skill).unwrap_or(Value::Null);
        Some(result)
    })
}

// 107 builds one root and three gauges. Its draw callback updates only the
// visible controls. Their displayed targets may lag actual energy during a tween.
fn gauge_hud(base: usize, skill: usize) -> Option<Value> {
    if read(base + 0x4368a6)? != *b"\x4a\x8b\x8c\xfe\x58\x03\x00\x00"
        || read(base + 0x432b21)? != *b"\x48\x8d\x99\x58\x03\x00\x00\xbf\x03\x00\x00\x00"
        || read(base + 0x432b38)? != *b"\xe8\x63\x2c\x7d\x02\x84\xc0\x74\x0f"
        || read(base + 0x432b4b)? != *b"\xe8\x20\x98\xfa\x05"
        || read(base + 0x2c057a0)? != *b"\x0f\xb6\x81\xc0\x00\x00\x00\xc3"
        || read(base + 0x63dc388)? != *b"\x8b\x81\xf0\x05\x00\x00"
        || read(base + 0x63dc402)? != *b"\x89\xbb\x08\x06\x00\x00"
    {
        return None;
    }
    if read(base + 0x436656)? != *b"\x48\x8d\x8e\x48\x03\x00\x00"
        || read(base + 0x436931)? != *b"\x48\x89\x8e\x88\x03\x00\x00"
        || read(base + 0x4334e7)? != *b"\x48\x8b\x8f\x98\x03\x00\x00"
        || read(base + 0x6336ef7)? != *b"\x48\x89\x8b\xc4\x00\x00\x00"
    {
        return None;
    }
    let root = hud_control(base, skill.checked_add(0x2e8)?, 0)?;
    let background = hud_control(base, skill.checked_add(0x348)?, 1);
    let number = hud_control(base, skill.checked_add(0x388)?, 5);
    let full = hud_control(base, skill.checked_add(0x398)?, 6);
    let controls: [Option<Value>; 3] =
        std::array::from_fn(|i| hud_control(base, skill.checked_add(0x358 + i * 16)?, i + 2));
    Some(
        json!({"root":root,"controls":controls,"background":background,"number":number,"full":full}),
    )
}

fn hud_rect(control: usize) -> Option<Value> {
    let bytes = read::<16>(control.checked_add(0xc4)?)?;
    let [x, y, width, height] =
        std::array::from_fn(|i| i32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()));
    Some(json!({"x":x,"y":y,"width":width,"height":height}))
}

// 4335EE..433638 applies 11 minus the current font size to Y.
fn number_size(base: usize, control: usize) -> Option<i32> {
    if read(base + 0x6340ae0)? != *b"\x48\x8b\x91\xd0\x05\x00\x00\x48\x8b\x05\xf2\x52\x25\x07"
        || read(base + 0x433616)? != *b"\xff\x92\x00\x01\x00\x00\xbb\x0b\x00\x00\x00\x2b\xd8"
        || read(base + 0x24c850)? != *b"\x8b\x41\x4c\xc3"
    {
        return None;
    }
    let custom = usize::from_le_bytes(read(control.checked_add(0x5d0)?)?);
    let font = if custom == 0 {
        pointer(base + 0xd595de0)?
    } else {
        custom
    };
    if pointer(pointer(font)?.checked_add(0x100)?)? != base + 0x24c850 {
        return None;
    }
    Some(i32::from_le_bytes(read(font.checked_add(0x4c)?)?))
}

fn hud_control(base: usize, slot: usize, id: usize) -> Option<Value> {
    let reference = read::<16>(slot)?;
    let object = usize::from_le_bytes(reference[..8].try_into().ok()?);
    let owner = usize::from_le_bytes(reference[8..].try_into().ok()?);
    if object == 0 && owner == 0 {
        return Some(json!({"bound":false}));
    }
    if object < 0x10000 || owner < 0x10000 || read::<4>(owner.checked_add(8)?)? == [0; 4] {
        return None;
    }
    let [flag @ 0..=1] = read(object.checked_add(0xc0)?)? else {
        return None;
    };
    let mut row = json!({"bound":true,"visible":flag == 1,"rect":hud_rect(object)});
    if id == 5
        && pointer(object)? == base + 0x9b46368
        && read(base + 0x6340943)? == *b"\x48\x8d\x93\x40\x06\x00\x00"
    {
        row["text"] = json!(super::hud_text(object.checked_add(0x640)?));
        row["fontSize"] = json!(number_size(base, object));
    }
    if (2..=4).contains(&id) {
        row["capacity"] = json!(i32::from_le_bytes(read(object.checked_add(0x5f0)?)?));
        row["current"] = json!(i32::from_le_bytes(read(object.checked_add(0x608)?)?));
    }
    (read(slot)? == reference && read::<4>(owner.checked_add(8)?)? != [0; 4]).then_some(row)
}

#[test]
fn vigilante_gauge_hud_separates_visible_control_and_expired_reference() {
    let mut control = [0u32; 0x60c / 4];
    let mut owner = [0usize, 1];
    let slot = [control.as_ptr() as usize, owner.as_ptr() as usize];
    let sample = || hud_control(0, slot.as_ptr() as usize, 3);
    control[0xc0 / 4] = 1;
    control[0xc4 / 4..0xd4 / 4].copy_from_slice(&[77, 510, 127, 6]);
    control[0x5f0 / 4] = 1000;
    control[0x608 / 4] = 740;
    std::hint::black_box((&control, &owner));
    assert_eq!(
        sample(),
        Some(
            json!({"bound":true,"visible":true,"capacity":1000,"current":740,
        "rect":{"x":77,"y":510,"width":127,"height":6}})
        )
    );
    control[0xc0 / 4] = 0;
    std::hint::black_box(&control);
    assert_eq!(sample().unwrap()["visible"], false);
    owner[1] = 0;
    std::hint::black_box(&owner);
    assert!(sample().is_none());
}

fn values(cap: i32, energy: i32, form: i32) -> Value {
    let valid = cap > 0 && (0..=cap).contains(&energy);
    json!({"energy":valid.then_some(energy),"capacity":valid.then_some(cap),
        "form":matches!(form, 0 | 1).then_some(form)})
}

// SelfAgreement tests the latch before input, sets it after requesting state 6,
// and clears it on ground recovery. Generic jump counters have a separate lifetime.
fn jump_spent(base: usize, actor: (usize, usize)) -> Option<Value> {
    if read(base + 0x3d7107)? != *b"\x80\xb9\xd0\x02\x00\x00\x00"
        || read(base + 0x3d72b4)? != *b"\x88\x83\xd0\x02\x00\x00"
        || read(base + 0x3d7567)? != *b"\x41\xc6\x87\xd0\x02\x00\x00\x01"
    {
        return None;
    }
    hunter::with_skill(base, actor, (158, 130), 0x8083080, |skill| {
        let [used @ 0..=1] = read(skill.checked_add(0x2d0)?)? else {
            return None;
        };
        Some(Value::Bool(used != 0))
    })
}

// 4AF5AB9 inverts 5365800's cached answer for 5351880. Reading the
// cached byte leaves both the native refresh counter and cast state alone.
pub(super) fn shortcut_icons(base: usize, actor: (usize, usize)) -> Option<Value> {
    if read(base + 0x4af5ab9)? != *b"\xe8\x42\xfd\x86\x00"
        || read(base + 0x4af5acc)? != *b"\x40\x0f\x94\xc5"
        || read(base + 0x5365997)?
            != *b"\xe8\xb4\xf6\xff\xff\x88\x86\xb9\x1b\x00\x00\xff\x86\xbc\x1b\x00\x00"
        || read(base + 0x5365a22)? != *b"\x0f\xb6\x86\xb9\x1b\x00\x00"
        || read(base + 0x536508e)? != *b"\x83\xb9\x00\x1b\x00\x00\x00\x0f\x95\xc3"
        || read(base + 0x5365173)? != *b"\x45\x0f\xb6\x8e\x38\x1d\x00\x00"
        || read(base + 0x536ae30)? != *b"\x88\x91\x39\x1d\x00\x00\xc3"
    {
        return None;
    }
    let first = crate::skill_bar::training_skills(base, actor)?;
    let cooldowns = super::cooldown::sample(base, actor);
    let mut rows = Vec::new();
    for (slot, entry) in first.1.into_iter().enumerate() {
        let Some((id, skill)) = entry else { continue };
        let ms = cooldowns.as_ref().and_then(|data| {
            let row = data["slots"].as_array()?.get(rows.len())?;
            (row["skillId"] == id && row["slot"] == slot)
                .then(|| row["cooldownMs"].as_u64())
                .flatten()
        });
        rows.push(dnf_native::training_icons::row(
            slot,
            id,
            read(skill.checked_add(0x1bb9)?),
            read(skill.checked_add(0x1b00)?).map(i32::from_le_bytes),
            read(skill.checked_add(0x1d38)?),
            ms,
        ));
    }
    let table = pointer(actor.0)?;
    let current_mp = || {
        if pointer(table.checked_add(0xbc8)?)? != base + 0x50d09d0
            || pointer(table.checked_add(0x1210)?)? != base + 0x50cc210
            || read(base + 0x50d09d7)? != *b"\xff\x90\x10\x12\x00\x00\x8b\x40\x08"
            || read(base + 0x50cc210)? != *b"\x48\x8d\x81\xe8\x3d\x00\x00\xc3"
        {
            return None;
        }
        u32::try_from(i32::from_le_bytes(read(actor.0.checked_add(0x3df0)?)?)).ok()
    };
    let mut result = changeling(base, actor).unwrap_or_else(|| values(0, 0, -1));
    result["movement"] = hunter::movement::sample(base, actor, table, true).unwrap_or(Value::Null);
    result["currentMp"] = json!(current_mp());
    result["page"] = json!(first.0);
    result["shortcutIcons"] = Value::Array(rows);
    (crate::skill_bar::training_skills(base, actor)? == first).then_some(result)
}

pub(super) fn sample(base: usize, actor: (usize, usize)) -> Option<Value> {
    let mut view = changeling(base, actor).unwrap_or_else(|| values(0, 0, -1));
    view["jumpSpent"] = jump_spent(base, actor).unwrap_or(Value::Null);
    view["charge132"] = json!(hunter::charge::peace_piercer(base, actor));
    view["effect115"] = hunter::effect115(base, actor).unwrap_or(Value::Null);
    view["claw135"] = hunter::claw135(base, actor).unwrap_or(Value::Null);
    view["appearance"] = appearance::sample(base, actor).unwrap_or(Value::Null);
    let (stats, passive) = actor_stats::sample(base, actor.0).unwrap_or_default();
    view["baseStats"] = stats;
    view["passiveStats"] = json!(passive);
    view["hp"] = json!(actor_stats::hp(base, actor));
    let tp_ids = (210..=213).chain(242..=258);
    // One active-page validation covers both projections. These are learned ranks.
    let passives = [115, 123, 126, 130, 134, 271, 276, 281, 511];
    let icons = [3, 107, 109, 111, 112, 114, 118, 122, 125, 129, 132, 135];
    let fields = crate::skill_bar::training_fields(base, actor, tp_ids.chain(passives), &icons);
    view["expandedColor"] = json!(fields.as_ref().map(|(_, colors)| colors));
    let mut ranks = fields.map(|(levels, _)| levels);
    view["expanded"] = json!(icons
        .into_iter()
        .map(|id| { (id, ranks.as_mut().and_then(|all| all.remove(&id)).flatten()) })
        .collect::<std::collections::BTreeMap<_, _>>());
    view["passiveRanks"] = json!(ranks.as_mut().map(|all| {
        passives
            .into_iter()
            .map(|id| (id, all.remove(&id).flatten()))
            .collect::<std::collections::BTreeMap<_, _>>()
    }));
    view["tpRanks"] = json!(ranks);
    view["awakening"] = hunter::awakening(base, actor.0).unwrap_or(Value::Null);
    view["movement"] =
        hunter::movement::sample(base, actor, pointer(actor.0)?, true).unwrap_or(Value::Null);
    (hunter::career(base, actor)? == (16, 4)).then_some(view)
}

#[test]
fn vigilante_rejects_unknown_form_and_uninitialized_gauge() {
    let unknown = values(0, 0, 2);
    assert!(unknown["form"].is_null() && unknown["energy"].is_null());
    assert!(values(1000, -1, 0)["energy"].is_null());
    assert_eq!(values(1000, 0, 0)["energy"], 0);
    assert_eq!(values(1000, 1000, 1)["form"], 1);
}
