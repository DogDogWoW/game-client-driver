//! Hunter readback on the training panel's owning thread, S9A5 only.
use crate::{
    native::{pointer, read},
    room_enemies::{self, EnemyStatus},
    roster::Binding,
    world,
};
use serde_json::{json, Value};

#[path = "hunter_charge.rs"]
pub(super) mod charge;
#[path = "hunter_falke.rs"]
mod falke;
#[path = "hunter_mastery.rs"]
mod mastery;
#[path = "hunter_movement.rs"]
pub(super) mod movement;

const START_HUNT: u32 = 0x84c;
const PREY: u32 = 0x848;

fn word(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

// Shared S9A5 skill tree. Recheck the instance after reading its fields.
pub(super) fn with_skill(
    base: usize,
    actor: (usize, usize),
    key: (i32, i32),
    vtable: usize,
    sample: impl FnOnce(usize) -> Option<Value>,
) -> Option<Value> {
    if read(base + 0x51865d4)? != *b"\x4c\x8b\x81\x50\x10\x01\x00" {
        return None;
    }
    let head = pointer(actor.0.checked_add(0x11050)?)?;
    let mut node = pointer(head.checked_add(8)?)?;
    for _ in 0..32 {
        if node == head || node % 8 != 0 || read(node.checked_add(0x19)?)? != [0] {
            return None;
        }
        match (
            word(node.checked_add(0x20)?)? as i32,
            word(node.checked_add(0x24)?)? as i32,
        )
            .cmp(&key)
        {
            std::cmp::Ordering::Less => node = pointer(node.checked_add(0x10)?)?,
            std::cmp::Ordering::Greater => node = pointer(node)?,
            std::cmp::Ordering::Equal => {
                let control = pointer(node.checked_add(0x30)?)?;
                if word(control.checked_add(8)?)? == 0 {
                    return None;
                }
                let skill = pointer(node.checked_add(0x38)?)?;
                if pointer(skill)? != base + vtable
                    || word(skill.checked_add(0x58)?)? != key.1 as u32
                    || pointer(skill.checked_add(0x68)?)? != actor.1
                    || pointer(skill.checked_add(0x70)?)? != actor.0.checked_add(0x30)?
                {
                    return None;
                }
                let result = sample(skill)?;
                return (word(control + 8)? != 0
                    && pointer(node + 0x30)? == control
                    && pointer(node + 0x38)? == skill
                    && pointer(actor.0 + 0x11050)? == head)
                    .then_some(result);
            }
        }
    }
    None
}

pub(super) fn career(base: usize, actor: (usize, usize)) -> Option<(u32, u32)> {
    let table = pointer(actor.0)?;
    if pointer(table + 0x11d8)? != base + 0x518_1a30
        || pointer(table + 0x11e8)? != base + 0x517_fda0
        || read(base + 0x518_1a30)? != *b"\x8b\x81\xc8\x61\x00\x00\xc3"
        || read(base + 0x517_fda0)? != *b"\x8b\x81\xd4\x61\x00\x00\xc3"
    {
        return None;
    }
    let identity = (word(actor.0 + 0x61c8)?, word(actor.0 + 0x61d4)?);
    (world::player_actor(base)? == actor).then_some(identity)
}

pub(super) fn sample(base: usize, actor: (usize, usize), roster: Binding) -> Option<Value> {
    let table = pointer(actor.0)?;
    effect_layout(base)?;
    let active = start_hunt(base, actor);
    let marks = targets(base, actor, roster);
    let movement = movement::sample(base, actor, table, false);
    let awakening = awakening(base, actor.0);
    let mastery = mastery::sample(base, actor);
    let charge = charge::sample(base, actor);
    let order = falke::sample(base, actor);
    (world::player_actor(base)? == actor).then(|| {
        json!({"startHuntActive":active, "preyMarks":marks, "movement":movement,
            "awakening":awakening, "mastery84":mastery, "charge100":charge,"falkeOrder":order})
    })
}

fn effect_layout(base: usize) -> Option<()> {
    if read(base + 0x50c_c860)? != *b"\x48\x8b\x81\x38\x40\x00\x00\xc3"
        || read(base + 0x53b_ac46)? != *b"\x44\x39\x50\x04\x7d\x14\x48\x8b\x88\x88\x00\x00\x00"
        || read(base + 0x53b_d940)? != *b"\x48\x8b\x4b\x20\x48\x85\xc9"
        || pointer(base + 0x915_d860 + 0x198)? != base + 0x53b_4e40
        || read(base + 0x53b_4e40)? != *b"\x0f\xb6\x81\x5c\x01\x00\x00\xc3"
    {
        return None;
    }
    Some(())
}

pub(super) fn buff115(base: usize, actor: (usize, usize)) -> Value {
    use crate::native::read_into;
    let hud = || crate::skill_bar::hud(base).map(|(_, hud)| hud);
    let effect = effect_layout(base).and_then(|_| status(base, actor, actor.0, 0x85a));
    let rows = if read(base + 0x4b52573)
        == Some(*b"\x48\x8d\xb9\x28\x27\x00\x00\x41\xbe\x2d\x00\x00\x00")
        && read(base + 0x4b52598) == Some(*b"\x48\x81\xc3\xa8\x00\x00\x00")
        && read(base + 0x4b36130) == Some(*b"\x89\x47\x20")
        && read(base + 0x4b36158) == Some(*b"\x89\x47\x60")
        && read(base + 0x4b36163) == Some(*b"\x89\x47\x64")
        && read(base + 0x4b3616b) == Some(*b"\x89\x47\x68")
        && read(base + 0x4b14914) == Some(*b"\x41\x83\x7f\x34\x02")
        && read(base + 0x4b14925) == Some(*b"\x4d\x8b\x47\x10\x49\x8b\x77\x08")
        && read(base + 0x4b14976) == Some(*b"\x48\x05\x20\x01\x00\x00")
        && read(base + 0x4af95b1) == Some(*b"\x41\x81\x79\x24\x9f\x86\x01\x00")
        && read(base + 0x4af9645) == Some(*b"\x48\x8b\x46\x10")
    {
        hud().and_then(|root| {
            let rows =
                dnf_native::training_buff::rows(read_into, root + 0x2718, 45, effect.flatten())?;
            (hud()? == root).then_some(rows)
        })
    } else {
        None
    };
    let icon = if read(base + 0x4af95bf)
        == Some(*b"\x45\x8b\x41\x64\x41\x8b\x51\x60\x33\xc9\xe8\x22\x31\x85\x00")
        && read(base + 0x534c762) == Some(*b"\xe9\x39\x4e\x01\x00")
        && read(base + 0x5361792)
            == Some(*b"\x49\x8d\x8c\x24\x00\x45\x61\x0c\x48\x8d\x0c\xc1\xe8\x2d\xa4\xb0\xff")
        && read(base + 0x5360c6e) == Some(*b"\x48\x8d\x8b\xa8\x00\x00\x00")
        && read(base + 0x5357732)
            == Some(*b"\x4d\x8d\xbc\x24\xf5\x00\x00\x00\x49\xc1\xe7\x04\x4c\x03\xff")
        && read(base + 0x535774f) == Some(*b"\x4c\x8d\x87\x98\x0f\x00\x00")
        && read(base + 0x535777a) == Some(*b"\x4e\x63\x84\xa7\xe0\x0f\x00\x00")
    {
        dnf_native::training_buff::icon(read_into, base + 0xc614500, 0xff8)
    } else {
        None
    };
    json!({"effect115":effect115(base, actor),"rows":rows,"icon":icon})
}

// Report the attached filter and the actor shader independently, without exporting pointers.
pub(super) fn claw135(base: usize, actor: (usize, usize)) -> Option<Value> {
    effect_layout(base)?;
    if read(base + 0x396def)? != *b"\xc7\x80\xb8\x03\x00\x00\x11\x00\x00\x00"
        || read(base + 0x504df50)? != *b"\x48\x8d\x8f\x20\x07\x00\x00"
        || read(base + 0x63dcc7b)? != *b"\x8b\x16\x41\x89\x56\x78"
    {
        return None;
    }
    let filter = match status(base, actor, actor.0, 0x86e)? {
        Some(fx) => json!({"mode":word(fx + 0x3b8)?, "durationMs":word(fx + 0x3bc)?}),
        None => Value::Null,
    };
    let shader = usize::from_le_bytes(read(actor.0.checked_add(0x720)?)?);
    let gray = shader != 0
        && pointer(shader)? == base + 0x9b670c8
        && word(shader.checked_add(0x78)?)? == 26
        && read(actor.0.checked_add(0x730)?)? == [1u8];
    let rate = if gray {
        let start = pointer(shader.checked_add(0x120)?)?;
        if start.checked_add(4)? != pointer(shader.checked_add(0x128)?)? {
            return None;
        }
        Some(f32::from_le_bytes(read(start)?))
    } else {
        None
    };
    Some(json!({"filter":filter, "grayColourize":gray, "rate":rate}))
}

// Native icon registration metadata, independent of pixels on screen.
pub(super) fn effect115(base: usize, actor: (usize, usize)) -> Option<Value> {
    effect_layout(base)?;
    if read(base + 0x53b907e)?
        != *b"\x89\x91\xdc\x01\x00\x00\x44\x89\x81\xe0\x01\x00\x00\x44\x89\x89\xe4\x01\x00\x00"
        || read(base + 0x53b9096)? != *b"\x89\x81\xe8\x01\x00\x00\xc6\x81\x10\x04\x00\x00\x01"
    {
        return None;
    }
    let Some(effect) = status(base, actor, actor.0, 0x85a)? else {
        return Some(json!({"active":false,"source":null,"iconFlag":null}));
    };
    let data = read::<16>(effect.checked_add(0x1dc)?)?;
    let [flag @ 0..=1] = read(effect.checked_add(0x410)?)? else {
        return None;
    };
    let source: Vec<_> = data
        .chunks_exact(4)
        .map(|v| i32::from_le_bytes(v.try_into().unwrap()))
        .collect();
    Some(json!({"active":true,"source":source,"iconFlag":flag}))
}

// 514B000 creates type 1DE via 407F290 and 307B4F0, then sets the duration.
pub(super) fn protection(base: usize, actor: (usize, usize)) -> Option<Option<u32>> {
    effect_layout(base)?;
    let table = base + 0x8a5_ba60;
    if read(base + 0x514_b083)? != *b"\xba\xde\x01\x00\x00"
        || read(base + 0x514_b0f9)? != *b"\xc7\x44\x24\x28\xc4\x03\x00\x00"
        || pointer(table + 0x168)? != base + 0x1a3_8a00
        || pointer(table + 0x198)? != base + 0x53b_4e40
        || read(base + 0x1a3_8a00)? != *b"\x89\x91\xb0\x00\x00\x00\xc3"
    {
        return None;
    }
    let Some(effect) = status(base, actor, actor.0, 0x3c4)? else {
        return Some(None);
    };
    Some(Some(word(effect.checked_add(0xb0)?)?))
}

// N376 restores two settings. The actor stores its own copy, consulted on cast.
pub(super) fn awakening(base: usize, actor: usize) -> Option<Value> {
    if read(base + 0x518_857a)?
        != *b"\x48\x63\x81\x70\xf9\x00\x00\x33\xdb\x4c\x8b\xf1\x8b\xb4\x81\x80\x2d\x01\x00"
        || read(base + 0x4b6_8cd2)? != *b"\x48\x8d\x05\x77\x61\xa3\x07"
        || read(base + 0x4b6_bf11)? != *b"\x49\x8d\x8e\x44\x07\x00\x00"
    {
        return None;
    }
    let page = word(actor + 0xf970)?;
    let options = base + 0xc59_ee50 + 0x744;
    let saved = [
        i16::from_le_bytes(read(options + 208)?),
        i16::from_le_bytes(read(options + 212)?),
    ];
    let stored = [word(actor + 0x12d80)? as i32, word(actor + 0x12d84)? as i32];
    (page < 2).then(|| json!({"page":page,"settings":saved,"actor":stored}))
}

fn start_hunt(base: usize, actor: (usize, usize)) -> Option<bool> {
    let Some(effect) = status(base, actor, actor.0, START_HUNT)? else {
        return Some(false);
    };
    if word(effect + 0x1dc)? != 2
        || word(effect + 0x1e0)? != 16
        || word(effect + 0x1e4)? != 86
        || word(effect + 0x1e8)? == 0
    {
        return None;
    }
    Some(true)
}

fn targets(base: usize, actor: (usize, usize), roster: Binding) -> Option<Vec<Value>> {
    if read(base + 0x3f_a2cb)? != *b"\x48\x8b\x90\x50\x02\x00\x00\x48\x8b\x42\x08"
        || read(base + 0x3f_a307)? != *b"\x48\x8d\x41\x28\x48\x3b\xca"
        || read(base + 0x3f_a320)? != *b"\x8b\x30\x48\x8b\x4c\x24\x40"
    {
        return None;
    }
    let room = room_enemies::training_sample(base, roster, true).ok()?;
    if room.player_object != actor.0
        || !room.single_player
        || room.enemies.len() + room.scripted_enemies.len() > 128
    {
        return None;
    }
    let mut result = Vec::new();
    for enemy in room.enemies.iter().chain(&room.scripted_enemies) {
        match enemy.status {
            EnemyStatus::Alive => {
                let count = stacks(base, actor, enemy.object);
                result.push(json!({"uid":enemy.uid,"stacks":count}));
            }
            EnemyStatus::Dead => (),
            EnemyStatus::Unknown => return None,
        }
    }
    Some(result)
}

// Read the native status index used by 0x53bd8d0. A complete negative result
// is distinct from an expired owner, an ambiguous match or an unreadable tree.
fn status(base: usize, actor: (usize, usize), target: usize, key: u32) -> Option<Option<usize>> {
    if pointer(pointer(target)?.checked_add(0x1370)?)? != base + 0x50c_c860 {
        return None;
    }
    let manager = pointer(target.checked_add(0x4038)?)?;
    let head = pointer(manager.checked_add(0x20)?)?;
    let root = usize::from_le_bytes(read(head.checked_add(0x78)?)?) & !1;
    let mut pending = vec![root];
    let mut found = None;
    let mut remaining = 64usize;
    while let Some(link) = pending.pop() {
        if link == 0 {
            continue;
        }
        remaining = remaining.checked_sub(1)?;
        let row = link.checked_sub(0x78)?;
        if row == head || row % 8 != 0 {
            return None;
        }
        let current = word(row + 4)?;
        if current >= key {
            pending.push(usize::from_le_bytes(read(link.checked_add(8)?)?));
        }
        if current <= key {
            pending.push(usize::from_le_bytes(read(link.checked_add(16)?)?));
        }
        if current != key {
            continue;
        }
        let effect = pointer(row + 0x20)?;
        let table = pointer(effect)?;
        let verified = match key {
            0x85a => pointer(table.checked_add(0x198)?)? == base + 0x53b4e40,
            0x86e => table == base + 0x892e848,
            0x3c4 => table == base + 0x8a5_ba60,
            _ => table == base + 0x915_d860,
        };
        if !verified
            || word(effect + 0x178)? != key
            || pointer(effect + 0x30)? != target + 0x30
            || pointer(effect + 0x28)? != pointer(pointer(target + 0x38)?.checked_add(8)?)?
            || pointer(effect + 0xa0)? != actor.1
            || pointer(effect + 0xa8)? != actor.0 + 0x30
        {
            return None;
        }
        match read(effect + 0x15c)? {
            [0] => (),
            [1] if found.is_none() => found = Some(effect),
            _ => return None,
        }
    }
    (pointer(target + 0x4038)? == manager
        && pointer(manager + 0x20)? == head
        && usize::from_le_bytes(read(head + 0x78)?) & !1 == root)
        .then_some(found)
}

fn stacks(base: usize, actor: (usize, usize), target: usize) -> Option<u32> {
    let Some(effect) = status(base, actor, target, PREY)? else {
        return Some(0);
    };
    // 0x3fa8f4 binds 79's secondary interface. Follow it back to the skill and
    // verify its owner before looking up this exact appendage in the stack map.
    let skill = pointer(effect + 0x558)?.checked_sub(0x18)?;
    if pointer(skill)? != base + 0x809_1f00
        || word(skill + 0x58)? != 79
        || pointer(skill + 0x68)? != actor.1
        || pointer(skill + 0x70)? != actor.0 + 0x30
    {
        return None;
    }
    mark_count(pointer(skill + 0x250)?, effect)
}

fn mark_count(head: usize, effect: usize) -> Option<u32> {
    if read::<1>(head.checked_add(0x19)?)? != [1] {
        return None;
    }
    let mut node = pointer(head + 8)?;
    for _ in 0..32 {
        if node == head || read::<1>(node.checked_add(0x19)?)? != [0] {
            return None;
        }
        match pointer(node + 0x20)?.cmp(&effect) {
            std::cmp::Ordering::Equal => return word(node + 0x28).filter(|&n| n <= 15),
            std::cmp::Ordering::Less => node = pointer(node + 0x10)?,
            std::cmp::Ordering::Greater => node = pointer(node)?,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunter_preys_follow_each_native_effect_and_reject_bad_counts() {
        let mut head = [0usize; 4];
        let mut node = [0usize; 6];
        let mut left = [0usize; 6];
        let header = head.as_ptr() as usize;
        head[1] = node.as_ptr() as usize;
        head[3] = 0x101;
        node[0] = left.as_ptr() as usize;
        node[2] = header;
        node[4] = 100;
        node[5] = 15;
        left[0] = header;
        left[2] = header;
        left[4] = 80;
        left[5] = 3;
        std::hint::black_box((&head, &node, &left));
        assert_eq!(mark_count(header, 100), Some(15));
        assert_eq!(mark_count(header, 80), Some(3));
        assert_eq!(mark_count(header, 90), None);
        left[5] = 0;
        assert_eq!(mark_count(header, 80), Some(0));
        left[5] = 16;
        assert_eq!(mark_count(header, 80), None);
        left[0] = left.as_ptr() as usize;
        std::hint::black_box(&left);
        assert_eq!(mark_count(header, 70), None);
    }

    #[test]
    fn hunter_status_requires_the_expected_owner_and_recovers_after_removal() {
        let mut target = vec![0usize; 0x4040 / 8];
        let mut table = vec![0usize; 0x1378 / 8];
        let mut head = [0usize; 18];
        let mut row = [0usize; 18];
        let mut effect = [0usize; 64];
        let manager = [0usize, 0, 0, 0, head.as_ptr() as usize];
        let control = [0usize, 0x1234];
        let actor = (target.as_ptr() as usize, control[1]);
        target[0] = table.as_ptr() as usize;
        table[0x1370 / 8] = 0x50c_c860;
        target[0x38 / 8] = control.as_ptr() as usize;
        target[0x4038 / 8] = manager.as_ptr() as usize;
        head[0x78 / 8] = (row.as_ptr() as usize + 0x78) | 1;
        row[0] = (START_HUNT as usize) << 32;
        row[4] = effect.as_ptr() as usize;
        effect[0] = 0x915_d860;
        for offset in [0x28, 0xa0] {
            effect[offset / 8] = actor.1;
            effect[offset / 8 + 1] = actor.0 + 0x30;
        }
        effect[0x158 / 8] = 1 << 32;
        effect[0x178 / 8] = START_HUNT as usize;
        effect[0x1d8 / 8] = 2 << 32;
        effect[0x1e0 / 8] = 16 | (86 << 32);
        effect[0x1e8 / 8] = 10;
        std::hint::black_box((&target, &table, &control, &manager, &head, &row, &effect));
        assert_eq!(start_hunt(0, actor), Some(true));
        assert_eq!(stacks(0, actor, actor.0), Some(0));
        effect[0x158 / 8] = 0;
        assert_eq!(start_hunt(0, actor), Some(false));
        effect[0x158 / 8] = 1 << 32;
        effect[0xa8 / 8] += 8;
        assert_eq!(start_hunt(0, actor), None);
        head[0x78 / 8] = 0;
        std::hint::black_box((&head, &effect));
        assert_eq!(start_hunt(0, actor), Some(false));
    }
}
