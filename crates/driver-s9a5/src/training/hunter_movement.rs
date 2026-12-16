//! S9A5 training snapshots only. Keep the requested horizontal speed separate
//! from the velocity actually held by the actor's coordinate provider.
use super::{pointer, read, word};
use serde_json::{json, Value};
use std::sync::OnceLock;

const INLINE: usize = 0x9332880;
const EXTERNAL: usize = 0x93328b8;

fn layout(base: usize) -> bool {
    static VERIFIED: OnceLock<Option<usize>> = OnceLock::new();
    *VERIFIED.get_or_init(|| {
        (read(base + 0x4d92fc0) == Some(*b"\x8b\x81\x64\x49\x00\x00\xc3")
            && read(base + 0x5044990) == Some(*b"\x48\x8b\x81\x08\x02\x00\x00\xc3")
            && read(base + 0x5106296) == Some(*b"\x8b\x8c\xa9\xe8\x49\x00\x00")
            && read(base + 0x5106397) == Some(*b"\x89\xb4\xab\x28\x4a\x00\x00")
            && read(base + 0x51062c5) == Some(*b"\x8b\x83\x38\x4a\x00\x00\x3d")
            && read(base + 0x51062d2) == Some(*b"\x80\xbb\xb8\x57\x00\x00\x00")
            && read(base + 0x50d0340) == Some(*b"\x8b\x81\x4c\x4c\x00\x00\xc3")
            && read(base + 0x50d0350) == Some(*b"\x8b\x81\xd0\x4c\x00\x00\xc3")
            && read(base + 0x5186fb0) == Some(*b"\x8b\x81\xbc\x0b\x01\x00\xc3")
            && read(base + 0x52a07f0) == Some(*b"\x48\x63\xc2\xf3\x0f\x10\x44\x81\x08\xc3")
            && read(base + 0x52a0800) == Some(*b"\x48\x63\xc2\xf3\x0f\x10\x44\x81\x45\xc3")
            && read(base + 0x52a0830) == Some(*b"\x48\x63\xc2\xf3\x0f\x10\x44\x81\x20\xc3")
            && read(base + 0x52a0840) == Some(*b"\x48\x63\xc2\xf3\x0f\x10\x44\x81\x51\xc3")
            && read(base + 0x52a49b9) == Some(*b"\x89\x74\x91\x2c"))
        .then_some(base)
    }) == Some(base)
}

fn axes(raw: &[u8], offset: usize) -> Option<[f32; 3]> {
    let value = |i: usize| -> Option<f32> {
        let f = f32::from_le_bytes(raw.get(i..i + 4)?.try_into().ok()?);
        f.is_finite().then_some(f)
    };
    Some([value(offset)?, value(offset + 4)?, value(offset + 8)?])
}

fn motion_axes(base: usize, raw: &[u8]) -> Option<([f32; 3], [f32; 3])> {
    let table = usize::from_le_bytes(raw.get(..8)?.try_into().ok()?);
    let (pos, speed) = match table.checked_sub(base)? {
        INLINE => (8, 0x20),
        EXTERNAL => (0x45, 0x51),
        _ => return None,
    };
    Some((axes(raw, pos)?, axes(raw, speed)?))
}

fn decode(base: usize, raw: &[u8]) -> Option<Value> {
    let (position, velocity) = motion_axes(base, raw)?;
    let z = i32::from_le_bytes(raw.get(0x34..0x38)?.try_into().ok()?);
    Some(json!({"position":position, "velocity":velocity, "accelerationZ":z}))
}

// +4a38 drives horizontal movement. The adjacent value is the speed sent
// to the animation player. Check the selected animation independently.
fn animation_rate(base: usize, actor: usize, table: usize) -> Option<f32> {
    if pointer(table.checked_add(0x3a8)?)? != base + 0x5043cd0
        || read(base + 0x5043cd0)? != *b"\x48\x8b\x81\x08\x03\x00\x00"
        || read(base + 0x5043ce4)? != *b"\x48\x8d\x81\x48\x02\x00\x00\xc3"
        || read(base + 0x286d60)? != *b"\x48\x8d\x81\x80\x00\x00\x00\xc3"
        || read(base + 0x5fdc579)? != *b"\xf3\x0f\x10\x81\xac\x03\x00\x00\xc3"
    {
        return None;
    }
    let selected = actor.checked_add(0x308)?;
    let override_ani = usize::from_le_bytes(read(selected)?);
    let slot = if override_ani == 0 {
        actor.checked_add(0x248)?
    } else {
        override_ani.checked_add(0x80)?
    };
    let ani = pointer(slot)?;
    let rate = f32::from_le_bytes(read(ani.checked_add(0x3ac)?)?);
    (rate.is_finite()
        && rate > 0.
        && pointer(slot)? == ani
        && usize::from_le_bytes(read(selected)?) == override_ani)
        .then_some(rate)
}

// Stat 3 is also used by the native action-speed getter. Never call a game function here.
fn hunter_speed_parts(base: usize, object: usize, table: usize, vigilante: bool) -> Option<Value> {
    if pointer(table.checked_add(0x11c0)?)? != base + 0x5177900
        || read(base + 0x66762f0)? != *b"\x66\x0f\x6e\x81\x78\x01\x00\x00"
    {
        return None;
    }
    let alternate = i32::from_le_bytes(read(base + 0xc571430)?) > 0;
    let stats = object.checked_add(if alternate { 0x119a8 } else { 0x3800 })?;
    let data = read::<44>(stats.checked_add(0x16c)?)?;
    let mut sample = speed_parts(&data, alternate)?;
    if vigilante {
        sample["jump"] = jump_parts(base, stats).unwrap_or(Value::Null);
    }
    if (i32::from_le_bytes(read(base + 0xc571430)?) > 0) != alternate {
        return None;
    }
    Some(sample)
}

fn jump_parts(base: usize, stats: usize) -> Option<Value> {
    static MATCHED: OnceLock<Option<usize>> = OnceLock::new();
    if *MATCHED.get_or_init(|| {
        (read(base + 0x6676910) == Some(*b"\x66\x0f\x6e\x81\xac\x01\x00\x00\x0f\x5b\xc0\xf3\x0f\x59\x81\xb0\x01\x00\x00\xf3\x0f\x59\x05\xc5\xac\xa1\x05\xf3\x0f\x2c\xc0\xc3")
            && read(base + 0x6676930) == Some(*b"\x66\x0f\x6e\x81\xb4\x01\x00\x00\x0f\x5b\xc0\xf3\x0f\x59\x81\xb8\x01\x00\x00\xf3\x0f\x2c\xc0\xc3")
            && read(base + 0x6677080) == Some(*b"\x66\x0f\x6e\x81\xbc\x01\x00\x00\x0f\x5b\xc0\xf3\x0f\x59\x81\xc0\x01\x00\x00\xf3\x0f\x2c\xc0\xc3")
            && read(base + 0x51058f0) == Some(*b"\x69\xc1\xa0\x0f\x00\x00\x66\x0f\x6e\xc0\x6b\xc2\x64\x0f\x5b\xc0\x99\x41\xf7\xf8\x2d\x10\x27\x00\x00\x66\x0f\x6e\xc8\x0f\x5b\xc9\xf3\x0f\x59\x0d\x98\xfc\x20\x04\xf3\x0f\x58\x0d\x94\xfc\x20\x04\xf3\x0f\x5e\xc1\xc3")
            && read(base + 0x93155b0) == Some(*b"\x14\x3f\x46\x3c\x00\x40\x03\x45")).then_some(base)
    }) != Some(base) {
        return None;
    }
    let scale = f32::from_le_bytes(read(base + 0xc0915f0)?);
    driver_dnf::training_jump(&read(stats.checked_add(0x1ac)?)?, scale)
}

// The native stat totals precede the skill's animation weighting.
fn speed_parts(data: &[u8; 44], alternate: bool) -> Option<Value> {
    let int = |i: usize| Some(i32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?));
    let float = |i: usize| {
        let n = f32::from_bits(int(i)? as u32);
        n.is_finite().then_some(n)
    };
    let (movement, move_rate, move_extra) = (int(0)?, float(4)?, float(36)?);
    let (attack, attack_rate, attack_extra) = (int(12)?, float(16)?, float(40)?);
    let total = |base: i32, rate: f32, extra: f32| {
        let value = base as f32 * (rate + extra);
        (base > 0 && value.is_finite()).then_some((value as i32).max(1))
    };
    Some(json!({
        "alternate": alternate,
        "attack": [attack, attack_rate, attack_extra],
        "movement": [movement, move_rate, move_extra],
        "attackLimit": float(20),
        "movementLimit": float(8),
        "attackPermille": total(attack, attack_rate, attack_extra)?,
        "movePermille": total(movement, move_rate, move_extra)?,
    }))
}

pub(crate) fn projectile_position(base: usize, actor: (usize, usize)) -> Option<Value> {
    if !layout(base) { return None; }
    let (_, _, provider) = coordinates(actor)?;
    let raw = read::<0x51>(provider)?;
    let offset = match usize::from_le_bytes(raw[..8].try_into().ok()?).checked_sub(base)? {
        INLINE => 8, EXTERNAL => 0x45, _ => return None,
    };
    Some(json!(axes(&raw, offset)?))
}

fn coordinates(actor: (usize, usize)) -> Option<(usize, usize, usize)> {
    let object = actor.0;
    let transform = pointer(object.checked_add(0x208)?)?;
    // A bound transform can source position from another object. Do not
    // attribute its movement to this actor or follow a stale weak reference.
    if pointer(transform.checked_add(0xb0)?)? != actor.1
        || pointer(transform.checked_add(0xb8)?)? != object.checked_add(0x30)?
        || (read::<8>(transform.checked_add(0xc0)?)? != [0; 8]
            && read::<1>(transform.checked_add(0xc8)?)? != [0])
    {
        return None;
    }
    let external = usize::from_le_bytes(read(transform.checked_add(8)?)?);
    let provider = if external == 0 {
        transform.checked_add(0x18)?
    } else {
        external
    };
    Some((transform, external, provider))
}

pub(crate) fn air_before(base: usize, actor: (usize, usize)) -> Option<[f32; 2]> {
    if word(actor.0.checked_add(0x4964)?)? != 6 || !layout(base) || super::career(base, actor)? != (16, 4) { return None; }
    let source = coordinates(actor)?;
    let (position, velocity) = motion_axes(base, &read::<0x5d>(source.2)?)?;
    (coordinates(actor)? == source && word(actor.0.checked_add(0x4964)?)? == 6)
        .then_some([position[2], velocity[2]])
}

// State 8 has its own zero-based attack index, separate from the skill phase.
// Use the live slot; the role can have a copy of the original virtual table.
fn combo_step(base: usize, object: usize) -> Option<u32> {
    const GETTER: usize = 0x50ccd70;
    let table = pointer(object)?;
    if pointer(table.checked_add(0x1708)?)? != base + GETTER
        || read(base + GETTER)? != *b"\x8b\x81\x20\x4d\x00\x00\xc3"
    {
        return None;
    }
    let step = word(object.checked_add(0x4d20)?)?;
    (step <= 4 && word(object.checked_add(0x4964)?)? == 8).then_some(step)
}

pub(crate) fn held(base: usize, actor: (usize, usize), state: u32) -> Option<(Option<u32>, [f32; 3])> {
    if !layout(base) || super::career(base, actor)? != (16, 4) {
        return None;
    }
    let (_, _, provider) = coordinates(actor)?;
    let raw = read::<0x51>(provider)?;
    let offset = match usize::from_le_bytes(raw[..8].try_into().ok()?).checked_sub(base)? {
        INLINE => 8,
        EXTERNAL => 0x45,
        _ => return None,
    };
    let phase = match state {
        8 => combo_step(base, actor.0),
        135..=164 => Some(word(actor.0.checked_add(0x10bbc)?)?),
        _ => None,
    };
    (word(actor.0.checked_add(0x4964)?)? == state).then_some((phase, axes(&raw, offset)?))
}

pub(crate) fn sample(base: usize, actor: (usize, usize), table: usize, vigilante: bool) -> Option<Value> {
    let object = actor.0;
    let state = word(object.checked_add(0x4964)?)?;
    let phased = if vigilante {
        matches!(state, 135..=164)
    } else {
        // A reload dash keeps the original finisher's state and phase.
        matches!(state, 105 | 106 | 113 | 118 | 121 | 123 | 124 | 127 | 129 | 131)
    };
    if (!vigilante && !phased && !matches!(state, 6 | 7 | 15 | 125))
        || !layout(base)
        || pointer(table.checked_add(0x230)?)? != base + 0x4d92fc0
        || pointer(table.checked_add(0x1680)?)? != base + 0x5106260
    {
        return None;
    }
    let (transform, external, provider) = coordinates(actor)?;
    let mut motion = decode(base, &read::<0x5d>(provider)?)?;
    let horizontal = read::<0x54>(object.checked_add(0x49e8)?)?;
    let direction = u32::from_le_bytes(horizontal[0x40..0x44].try_into().ok()?);
    if direction > 4 {
        return None;
    }
    if vigilante
        && read(base + 0x5043f50) == Some(*b"\x48\x83\xec\x28\x8b\x81\x28\x04\x00\x00\x83\xf8\x01\x76\x10")
    {
        let facing = match u32::from_le_bytes(read(object.checked_add(0x428)?)?) {
            n @ 0..=1 => Some(n as u8),
            _ => read::<1>(provider.checked_add(0x44)?).map(|[v]| v).filter(|v| *v <= 1),
        };
        motion["facing"] = json!(facing);
    }
    // Native airborne action counters. The 130-specific flag is sampled separately.
    if vigilante
        && pointer(table.checked_add(0x1638)?) == Some(base + 0x50d0310)
        && pointer(table.checked_add(0x1658)?) == Some(base + 0x50d0300)
        && read(base + 0x50d0310) == Some(*b"\x8b\x81\x50\x4c\x00\x00\xc3")
        && read(base + 0x50d0300) == Some(*b"\x8b\x81\x54\x4c\x00\x00\xc3")
    {
        if let Some(bytes) = read::<8>(object.checked_add(0x4c50)?) {
            motion["jumpCount"] = json!(i32::from_le_bytes(bytes[..4].try_into().ok()?));
            motion["jumpLimit"] = json!(i32::from_le_bytes(bytes[4..].try_into().ok()?));
        }
    }
    motion["state"] = json!(state);
    motion["speedX"] = json!(i32::from_le_bytes(horizontal[..4].try_into().ok()?));
    motion["directionX"] = json!(direction);
    motion["ratePermille"] = json!(i32::from_le_bytes(horizontal[0x50..].try_into().ok()?));
    if vigilante || matches!(state, 124 | 125 | 131) {
        let rate = (read(base + 0x5105f1b) == Some(*b"\x89\x91\x3c\x4a\x00\x00")
            && read(base + 0x5105f45) == Some(*b"\xe8\xc6\x91\xee\x00"))
        .then(|| word(object.checked_add(0x4a3c)?))
        .flatten()
        .filter(|n| (1..=i32::MAX as u32).contains(n));
        motion["actionRatePermille"] = json!(rate);
        motion["animationRatePercent"] = json!(animation_rate(base, object, table));
    }
    if vigilante || matches!(state, 125 | 131) {
        motion["speedParts"] = hunter_speed_parts(base, object, table, vigilante).unwrap_or(Value::Null);
    }
    motion["ignoreRate"] = json!(read::<1>(object.checked_add(0x57b8)?)? != [0]);
    if phased {
        motion["phase"] = json!(word(object.checked_add(0x10bbc)?)?);
    } else if vigilante && state == 8 {
        let step = super::career(base, actor)
            .filter(|&id| id == (16, 4))
            .and_then(|_| combo_step(base, object));
        motion["comboStep"] = json!(step);
    } else if matches!(state, 6 | 7) {
        motion["jumpMode"] = json!(word(object.checked_add(0x4c4c)?)?);
        motion["jumpKind"] = json!(word(object.checked_add(0x4cd0)?)?);
    }
    (word(object.checked_add(0x4964)?)? == state
        && pointer(object.checked_add(0x208)?)? == transform
        && usize::from_le_bytes(read(transform.checked_add(8)?)?) == external)
        .then_some(motion)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vigilante_combo_step_requires_state_slot_signature_and_valid_index() {
        for (state, step, slot, signature, expected) in [
            (8, 0, true, true, Some(0)),
            (8, 4, true, true, Some(4)),
            (8, 5, true, true, None),
            (8, u32::MAX, true, true, None),
            (0, 2, true, true, None),
            (8, 2, false, true, None),
            (8, 2, true, false, None),
        ] {
            let code = if signature { b"\x8b\x81\x20\x4d\x00\x00\xc3" } else { &[0; 7] };
            let addr = code.as_ptr() as usize;
            let mut table = [0usize; 0x1708 / 8 + 1];
            if slot {
                table[0x1708 / 8] = addr;
            }
            let mut object = [0u8; 0x4d20 + 4];
            object[..8].copy_from_slice(&(table.as_ptr() as usize).to_le_bytes());
            object[0x4964] = state;
            object[0x4d20..].copy_from_slice(&step.to_le_bytes());
            std::hint::black_box((&table, &object));
            assert_eq!(combo_step(addr - 0x50ccd70, object.as_ptr() as usize), expected);
        }
    }

    #[test]
    fn hunter_movement_reports_independent_stat_inputs_and_rejects_invalid_rates() {
        let mut raw = [0u8; 44];
        raw[..4].copy_from_slice(&910i32.to_le_bytes());
        raw[4..8].copy_from_slice(&1.0f32.to_le_bytes());
        raw[8..12].copy_from_slice(&1.5f32.to_le_bytes());
        raw[12..16].copy_from_slice(&950i32.to_le_bytes());
        raw[16..20].copy_from_slice(&1.125f32.to_le_bytes());
        raw[20..24].copy_from_slice(&2.0f32.to_le_bytes());
        raw[36..40].copy_from_slice(&0.125f32.to_le_bytes());
        raw[40..].copy_from_slice(&0.25f32.to_le_bytes());
        let sample = speed_parts(&raw, false).unwrap();
        assert_eq!(sample["movementLimit"], 1.5);
        assert_eq!(sample["attackLimit"], 2.0);
        assert_eq!(sample["movePermille"], 1023);
        assert_eq!(sample["attackPermille"], 1306);
        raw[40..].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(speed_parts(&raw, true).is_none());
    }

    #[test]
    fn hunter_movement_distinguishes_velocity_from_position_and_rejects_bad_providers() {
        let mut raw = [0u8; 0x5d];
        assert!(decode(0, &raw).is_none());
        for (table, pos, speed) in [(INLINE, 8, 0x20), (EXTERNAL, 0x45, 0x51)] {
            raw.fill(0);
            raw[..8].copy_from_slice(&table.to_le_bytes());
            raw[pos..pos + 4].copy_from_slice(&124.5f32.to_le_bytes());
            raw[speed..speed + 4].copy_from_slice(&(-50f32).to_le_bytes());
            raw[speed + 8..speed + 12].copy_from_slice(&350f32.to_le_bytes());
            raw[0x34..0x38].copy_from_slice(&(-1900i32).to_le_bytes());
            let sample = decode(0, &raw).unwrap();
            assert_eq!(sample["position"], json!([124.5, 0., 0.]));
            assert_eq!(sample["velocity"], json!([-50., 0., 350.]));
            assert_eq!(sample["accelerationZ"], -1900);
            raw[speed..speed + 4].copy_from_slice(&f32::NAN.to_le_bytes());
            assert!(decode(0, &raw).is_none());
        }
        assert!(decode(0, &raw[..8]).is_none());
    }
}
