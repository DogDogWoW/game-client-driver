use crate::native::{image, pointer, read};
use crate::{roster::Binding, window_thread, world};
use driver_api::{DriverError, DriverResult};
use serde_json::{json, Value};

#[path = "skill_bar_drag.rs"]
pub(crate) mod drag;

const SLOT_COUNT: usize = 14;
const PAGE_SKILLS: usize = 512;
const ROW_BYTES: usize = 24;
const GET_SHORTCUTS: usize = 0x518_6C90;
const SKILL_TABLE: usize = 0x934_1838;
const UI_MANAGER: usize = 0xC5B_7D70;
const UI_MANAGER_TABLE: usize = 0x9A5_CED0;
const HUD_TABLE: usize = 0x922_8BE8;
const SLOT_TABLE: usize = 0x9B4_59D8;

fn binding() -> Option<usize> {
    let base = image()?;
    (read(base + GET_SHORTCUTS + 0xd)? == *b"\x48\x8b\x81\x38\x07\x01\x00\x48\x85\xc0\x75\x35"
        && read(base + 0x537_272D)? == *b"\x4c\x8b\x89\x90\x00\x00\x00\x48\x8b\x89\x98\x00\x00\x00"
        && read(base + 0x518_6300)? == *b"\x48\x63\x81\x70\xf9\x00\x00\x83\xf8\x02"
        && read(base + 0x26F_7050)? == *b"\x48\x8d\x81\xa8\x00\x00\x00\xc3")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    binding().is_some()
}

pub(crate) fn hud(base: usize) -> Option<(usize, usize)> {
    let manager = pointer(base + UI_MANAGER)?;
    let hud = pointer(manager + 0x88)?;
    (pointer(manager)? == base + UI_MANAGER_TABLE
        && pointer(hud)? == base + HUD_TABLE
        && pointer(hud + 0x68)? == manager
        && read(hud + 0x1181)? == [1])
    .then_some((manager, hud))
}

pub(crate) fn layout_supported() -> bool {
    layout_binding().is_some()
}

fn layout_binding() -> Option<usize> {
    let base = binding()?;
    (read(base + 0x4EF_CDC2)? == *b"\x48\x8b\x0d\xa7\xaf\x6b\x07\xe8\x92\x7a\xc2\x00")
        .then_some(base)
}

fn word(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rectangle {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

fn slot_rect(base: usize, hud: usize, slot: usize) -> Option<Rectangle> {
    let (offset, id) = if slot < 7 {
        (0x100 + slot * 0x10, 0x144 + slot as u32)
    } else {
        (0x1e0 + (slot - 7) * 0x10, 0x13c + (slot - 7) as u32)
    };
    let control = pointer(hud + offset)?;
    let owner = pointer(hud + offset + 8)?;
    if pointer(control)? != base + SLOT_TABLE
        || word(owner + 8)? == 0
        || word(control + 0x258)? != id
        || read(control + 0xc1)? != [1]
        || read(control + 0x1d0)? != [0; 8]
        || read(control + 0x200)? != [0; 8]
        || [0xd4, 0xd8, 0xe4, 0xe8]
            .into_iter()
            .any(|offset| word(control + offset) != Some(1.0f32.to_bits()))
    {
        return None;
    }
    let signed = |offset| read(control + offset).map(i32::from_le_bytes);
    let rect = Rectangle {
        x: signed(0xdc)?,
        y: signed(0xe0)?,
        width: signed(0xcc)?,
        height: signed(0xd0)?,
    };
    (rect.width > 0 && rect.height > 0).then_some(rect)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Sample {
    actor: (usize, usize),
    page: u32,
    shortcuts: usize,
    skills: [Option<u32>; SLOT_COUNT],
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shortcuts {
    sample: Sample,
    links: [usize; SLOT_COUNT],
    levels: [Option<u32>; SLOT_COUNT],
}

impl Shortcuts {
    fn value(&self) -> Value {
        json!({"page":self.sample.page, "slots":self.sample.skills, "levels":self.levels})
    }

    fn complete(&self) -> bool {
        self.sample
            .skills
            .iter()
            .zip(self.levels)
            .all(|(skill, level)| skill.is_none() || level.is_some())
    }
}

// The stored level belongs to the current learned page. Do not call the
// actor's missing-skill getter, which can allocate a new skill on a read.
fn level_layout(base: usize) -> bool {
    read(base + 0x535_9c63) == Some(*b"\x8b\x84\xb7\xf0\x1a\x00\x00")
}

fn learned_layout(base: usize) -> bool {
    level_layout(base)
        && read(base + 0x518_6328)
            == Some(*b"\x48\x8d\x04\x76\x48\x8d\x0c\xc1\x48\x81\xc1\x70\x99\x00\x00")
}

pub(crate) fn levels_supported() -> bool {
    binding().is_some_and(learned_layout)
}

fn level(skill: usize) -> Option<u32> {
    if skill == 0 {
        return None;
    }
    word(skill.checked_add(0x1af0)?).filter(|&level| u8::try_from(level).is_ok())
}

fn capture(base: usize) -> Option<Shortcuts> {
    let actor = world::player_actor(base)?;
    let (sample, links) = capture_for(base, actor)?;
    Some(Shortcuts {
        sample,
        links,
        levels: if level_layout(base) {
            links.map(level)
        } else {
            [None; SLOT_COUNT]
        },
    })
}

pub(crate) fn learned_level(base: usize, actor: (usize, usize), id: u32) -> Option<u32> {
    let page = training_page(base, actor)?;
    let row = training_skill(base, actor, page, id)?;
    let current = level(row.0)?;
    (training_page(base, actor)? == page && training_skill(base, actor, page, id)? == row)
        .then_some(current)
}

pub(crate) fn learned(scene: Binding, id: u32) -> DriverResult<(Value, Value)> {
    window_thread::call(move || {
        let base = binding().ok_or_else(unavailable)?;
        let actor = crate::inventory::town_actor(scene, base).ok_or_else(unavailable)?;
        let character = crate::inventory::character_name(actor.0).ok_or_else(unavailable)?;
        let level = learned_level(base, actor, id).ok_or_else(unavailable)?;
        if crate::inventory::town_actor(scene, base) != Some(actor) {
            return Err(unavailable());
        }
        Ok((
            json!({"skillId":id,"level":level}),
            json!({"character":character,"levelSource":"learned"}),
        ))
    })
}

// Training uses the job-specific player vtable. Keep the same shortcut and
// learned-page ownership checks as the regular skill bar.
pub(crate) fn training_skills(
    base: usize,
    actor: (usize, usize),
) -> Option<(u32, [Option<(u32, usize)>; SLOT_COUNT])> {
    if binding()? != base || world::player_actor(base)? != actor {
        return None;
    }
    let (sample, pointers) = capture_for(base, actor)?;
    Some((
        sample.page,
        std::array::from_fn(|i| sample.skills[i].map(|id| (id, pointers[i]))),
    ))
}

fn training_page(base: usize, actor: (usize, usize)) -> Option<u32> {
    if binding()? != base || world::player_actor(base)? != actor || !learned_layout(base) {
        return None;
    }
    let page = word(actor.0 + 0xf970)?;
    if page >= 2 {
        return None;
    }
    Some(page)
}

fn training_skill(
    base: usize,
    actor: (usize, usize),
    page: u32,
    id: u32,
) -> Option<(usize, usize, usize, [u8; 16])> {
    if id as usize >= PAGE_SKILLS {
        return None;
    }
    let row = actor.0 + 0x9970 + (page as usize * PAGE_SKILLS + id as usize) * ROW_BYTES;
    let link = read::<16>(row + 8)?;
    let control = usize::from_le_bytes(link[..8].try_into().ok()?);
    let skill = usize::from_le_bytes(link[8..].try_into().ok()?).checked_sub(0x10)?;
    if control == 0
        || word(control.checked_add(8)?)? == 0
        || pointer(skill)? != base + SKILL_TABLE
        || pointer(skill.checked_add(0x98)?)? != actor.1
        || pointer(skill.checked_add(0xa0)?)? != actor.0 + 0x30
        || word(skill.checked_add(0xa8)?)? != id
    {
        return None;
    }
    Some((skill, control, row, link))
}

fn basic_174(base: usize, actor: (usize, usize), page: u32) -> Option<Value> {
    let current = training_skill(base, actor, page, 174)?;
    let vt = pointer(actor.0)?;
    if pointer(vt + 0x1ec0)? != base + 0x5186b70
        || pointer(vt + 0x1f80)? != base + 0x51862c0
        || read(base + 0x5179be0)? != *b"\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x57\x48\x83\xec\x30"
        || read(base + 0x5179bef)? != *b"\x48\x8b\x01\x8b\xfa\xba\xae\x00\x00\x00\x48\x8b\xd9\xff\x90\xc0\x1e\x00\x00\x8b\xf0\x83\xff\x08"
        || read(base + 0x5179c33)? != *b"\x33\xd2\x48\x89\x5c\x24\x20\xe8\xd1\x92\x1d\x00\x83\xc0\x64"
        || read(base + 0x5179c52)? != *b"\x83\xff\x07\x75\x4a"
        || read(base + 0x5179c73)? != *b"\x8d\x57\xfa"
        || read(base + 0x5179c89)? != *b"\xe8\x82\x92\x1d\x00\x83\xc0\x64"
        || read(base + 0x5179ca1)? != *b"\x83\xff\x0f\x75\x4a"
        || read(base + 0x5179cc2)? != *b"\x8d\x57\xf3"
        || read(base + 0x5179cd8)? != *b"\xe8\x33\x92\x1d\x00\x83\xc0\x64"
        || read(base + 0x5186b7f)? != *b"\x48\x63\xf2\x48\x8b\xf9\x48\x81\xfe\x00\x02\x00\x00"
    { return None; }
    // The actor getter requests skill 174 on the current page. Requiring an
    // existing owned row avoids the native missing-skill allocation path.
    type Getter = unsafe extern "system" fn(usize, i32) -> i32;
    let level: Getter = unsafe { std::mem::transmute(base + 0x5186b70) };
    let attack: Getter = unsafe { std::mem::transmute(base + 0x5179be0) };
    let row =
        dnf_native::training_tp::basic_174(unsafe { level(actor.0, 174) }, |action| unsafe {
            attack(actor.0, action)
        })?;
    (training_skill(base, actor, page, 174)? == current).then_some(row)
}

pub(crate) fn training_tp(base: usize, actor: (usize, usize)) -> Option<Value> {
    let page = training_page(base, actor)?;
    if read(base + 0x5359b00)? != *b"\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x57\x48\x83\xec\x20\x48\x63\xf2\x48\x8b\xf9\x83\xfe\x01"
        || read(base + 0x5352f10)? != *b"\x48\x8b\xc4\x48\x89\x58\x08\x48\x89\x68\x10\x48\x89\x70\x18\x48\x89\x78\x20\x41\x56"
        || read(base + 0x5352f3b)? != *b"\x45\x85\xc9\x79\x0c\xba\x01\x00\x00\x00\xe8\xb6\x6b\x00\x00"
        || read(base + 0x5352fcd)? != *b"\xe8\xbe\x6c\x00\x00"
        || read(base + 0x493aa4c)? != *b"\xe8\xbf\xd9\xa1\x00"
        || read(base + 0x5358410)? != *b"\x48\x8b\xc4\x57\x41\x54\x41\x55\x41\x56\x41\x57\x48\x81\xec\xa0\x00\x00\x00"
    {
        return None;
    }
    // Owner thread only. The attack getter uses index 1 for the effective
    // level when passed -1. No attack object, cast or hit is created here.
    let level: unsafe extern "system" fn(usize, i32) -> i32 =
        unsafe { std::mem::transmute(base + 0x5359b00) };
    let bonus: unsafe extern "system" fn(usize, i32, f32, i32, usize, i32) -> i32 =
        unsafe { std::mem::transmute(base + 0x5352f10) };
    let parameter: unsafe extern "system" fn(usize, i32, usize) -> i32 =
        unsafe { std::mem::transmute(base + 0x5358410) };
    let mut sample = dnf_native::training_tp::sample(
        page as usize,
        |id| training_skill(base, actor, page, id).map(|row| row.0),
        |s| unsafe { level(s, 1) },
        |s, column| unsafe { bonus(s, column, 1.0, -1, 0, -1) },
        |s, column| unsafe { parameter(s, column, actor.0) },
    )?;
    sample["basic174"] = basic_174(base, actor, page).unwrap_or(Value::Null);
    (training_page(base, actor)? == page).then_some(sample)
}

// The current-page lookup at 5186300 and the index-zero learned level
// from 5359B00. No draft levels, effective level bonuses or shortcut requirement.
pub(crate) fn training_fields(
    base: usize,
    actor: (usize, usize),
    ids: impl Iterator<Item = u32>,
    icons: &[u32],
) -> Option<(
    std::collections::BTreeMap<u32, Option<u8>>,
    std::collections::BTreeMap<u32, Option<String>>,
)> {
    let page = training_page(base, actor)?;
    // 43B920 updates the expanded icon byte through 536AE30.
    let icon_layout = read(base + 0x536ae30) == Some(*b"\x88\x91\x39\x1d\x00\x00\xc3")
        && read(base + 0x43b969) == Some(*b"\xe8\xc2\xf4\xf2\x04");
    let color_layout = read(base + 0x53571af) == Some(*b"\x4c\x8d\x87\x18\x1a\x00\x00")
        && read(base + 0x5360cd4) == Some(*b"\x4c\x8d\x42\x08\x48\x83\x7a\x20\x08");
    let mut colors: std::collections::BTreeMap<_, _> = icons.iter().map(|&id| (id, None)).collect();
    let mut field = |id: u32, expanded: bool| {
        let (skill, control, row, link) = training_skill(base, actor, page, id)?;
        let value = if expanded {
            if !icon_layout {
                return None;
            }
            let [value @ 0..=1] = read(skill.checked_add(0x1d39)?)? else {
                return None;
            };
            value
        } else {
            u8::try_from(word(skill.checked_add(0x1af0)?)?).ok()?
        };
        let color = (expanded && color_layout)
            .then(|| crate::training::hud_text(skill.checked_add(0x1ac8)?))
            .flatten();
        if read::<16>(row + 8)? != link || word(control + 8)? == 0 {
            return None;
        }
        if expanded {
            colors.insert(id, color);
        }
        Some(value)
    };
    let mut ranks: std::collections::BTreeMap<_, _> =
        ids.map(|id| (id, field(id, false))).collect();
    ranks.extend(icons.iter().map(|&id| (id, field(id, true))));
    (world::player_actor(base)? == actor && word(actor.0 + 0xf970)? == page)
        .then_some((ranks, colors))
}

fn capture_for(base: usize, actor: (usize, usize)) -> Option<(Sample, [usize; SLOT_COUNT])> {
    if pointer(pointer(actor.0)? + 0x2250)? != base + GET_SHORTCUTS {
        return None;
    }
    let page = word(actor.0 + 0xf970)?;
    if page >= 2 {
        return None;
    }
    let shortcuts = pointer(actor.0 + 0x10738)?;
    let first = pointer(shortcuts + 0x90)?;
    let len = pointer(shortcuts + 0x98)?.checked_sub(first)?;
    if len != PAGE_SKILLS * ROW_BYTES {
        return None;
    }
    let rows = read::<{ SLOT_COUNT * ROW_BYTES }>(first)?;
    let mut skills = [None; SLOT_COUNT];
    let mut pointers = [0; SLOT_COUNT];
    for (slot, row) in rows.chunks_exact(ROW_BYTES).enumerate() {
        let owner = usize::from_le_bytes(row[8..16].try_into().ok()?);
        let handle = usize::from_le_bytes(row[16..24].try_into().ok()?);
        if owner == 0 && handle == 0 {
            continue;
        }
        if owner == 0 || word(owner.checked_add(8)?)? == 0 {
            // An expired skill reference is not proof of an empty target.
            return None;
        }
        let skill = handle.checked_sub(0x10)?;
        if pointer(skill)? != base + SKILL_TABLE
            || pointer(skill + 0x98)? != actor.1
            || pointer(skill + 0xa0)? != actor.0 + 0x30
        {
            return None;
        }
        let id = word(skill + 0xa8)?;
        if id as usize >= PAGE_SKILLS {
            return None;
        }
        let learned = actor.0 + 0x9970 + (page as usize * PAGE_SKILLS + id as usize) * ROW_BYTES;
        if read::<16>(learned + 8)? != row[8..] {
            return None;
        }
        skills[slot] = Some(id);
        pointers[slot] = skill;
    }
    Some((
        Sample {
            actor,
            page,
            shortcuts,
            skills,
        },
        pointers,
    ))
}

fn unavailable() -> DriverError {
    DriverError::new(
        "not_loaded",
        "The active skill bar and its owner cannot be verified",
    )
}

pub(crate) fn query(scene: Binding, dungeon_entered: bool) -> DriverResult<(Value, Value, bool)> {
    window_thread::call(move || {
        let at = scene.scene().ok_or_else(unavailable)?;
        if at != "town" && !(at == "dungeon_loading" && dungeon_entered) {
            return Err(unavailable());
        }
        let base = binding().ok_or_else(unavailable)?;
        let first = capture(base).ok_or_else(unavailable)?;
        let name = crate::inventory::character_name(first.sample.actor.0);
        if capture(base) != Some(first) || scene.scene() != Some(at) {
            return Err(unavailable());
        }
        Ok((first.value(), json!({"character":name}), first.complete()))
    })
}

#[derive(Default)]
pub(crate) struct Window {
    sequence: u64,
    current: Option<Layout>,
}

#[derive(PartialEq, Eq)]
struct Layout {
    epoch: u64,
    manager: usize,
    hud: usize,
    character: Option<String>,
    shortcuts: Shortcuts,
    rects: [Rectangle; SLOT_COUNT],
}

impl Window {
    pub(crate) fn layout(
        &mut self,
        scene: Binding,
        epoch: u64,
    ) -> DriverResult<(Value, Value, bool)> {
        let previous = self.current.take();
        let (layout, idle) = window_thread::call(move || {
            let base = layout_binding().ok_or_else(unavailable)?;
            if scene.scene() != Some("town") {
                return Err(unavailable());
            }
            let (manager, active_hud) = hud(base).ok_or_else(unavailable)?;
            let shortcuts = capture(base).ok_or_else(unavailable)?;
            let character = crate::inventory::character_name(shortcuts.sample.actor.0);
            let rects = (0..SLOT_COUNT)
                .map(|i| slot_rect(base, active_hud, i))
                .collect::<Option<Vec<_>>>()
                .and_then(|v| v.try_into().ok())
                .ok_or_else(unavailable)?;
            if capture(base) != Some(shortcuts)
                || hud(base) != Some((manager, active_hud))
                || scene.scene() != Some("town")
            {
                return Err(unavailable());
            }
            Ok((
                Layout {
                    epoch,
                    manager,
                    hud: active_hud,
                    character,
                    shortcuts,
                    rects,
                },
                drag::available(base, manager),
            ))
        })?;
        let controls: Vec<_> = layout
            .rects
            .iter()
            .enumerate()
            .map(|(slot, rect)| {
                json!({"slot":slot,"skillId":layout.shortcuts.sample.skills[slot],"rect":{
                "x":rect.x,"y":rect.y,"width":rect.width,"height":rect.height}})
            })
            .collect();
        if previous.as_ref() != Some(&layout) {
            self.sequence = self.sequence.checked_add(1).ok_or_else(unavailable)?;
        }
        let ready = idle && layout.character.is_some();
        let reference = ready.then(|| format!("s9a5:shortcuts:{}", self.sequence));
        let value = json!({"shortcuts":layout.shortcuts.value(),"shortcutUi":{
            "status": if ready {"ready"} else if idle {"unavailable"} else {"busy"}, "windowRef":reference,"released":idle,
            "pointerIdle":idle,"hudActive":true,"controls":controls}});
        let scope = json!({"character":layout.character});
        let complete = layout.shortcuts.complete() && layout.character.is_some();
        if ready {
            self.current = Some(layout);
        }
        Ok((value, scope, complete))
    }
}
