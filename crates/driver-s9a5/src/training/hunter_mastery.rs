use super::{pointer, read, word};
use serde_json::{json, Value};

// Same int-keyed bucket endpoints as the native cost getter. Only a complete
// miss means 1.0. Never turn a short read or malformed chain into a normal cost.
fn mp_rate(head: usize, buckets: usize, mask: usize, id: u32) -> Option<f32> {
    let hash = id.to_le_bytes().iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    });
    let bucket = buckets.checked_add((hash as usize & mask).checked_mul(16)?)?;
    let first = usize::from_le_bytes(read(bucket)?);
    let mut node = usize::from_le_bytes(read(bucket.checked_add(8)?)?);
    if node == head {
        return (first == head).then_some(1.0);
    }
    if first == 0 || first == head {
        return None;
    }
    for _ in 0..64 {
        if node == 0 || node == head || node % 8 != 0 {
            return None;
        }
        let row: [u8; 24] = read(node)?;
        if u32::from_le_bytes(row[16..20].try_into().ok()?) == id {
            let rate = f32::from_le_bytes(row[20..24].try_into().ok()?);
            return (rate.is_finite() && rate >= 0.0).then_some(rate);
        }
        if node == first {
            return Some(1.0);
        }
        node = usize::from_le_bytes(row[8..16].try_into().ok()?);
    }
    None
}

fn mp_rates(base: usize, actor: usize) -> Option<Value> {
    if read(base + 0x5186d33)? != *b"\x4d\x8b\x82\xe0\xf9\x00\x00"
        || read(base + 0x5186d53)? != *b"\x49\x8b\x8a\x10\xfa\x00\x00"
        || read(base + 0x5186d61)? != *b"\x4d\x8b\x8a\xf8\xf9\x00\x00"
        || read(base + 0x5186d9a)? != *b"\xf3\x0f\x10\x40\x14\xc3"
    {
        return None;
    }
    let table = actor.checked_add(0xf9e0)?;
    let head = usize::from_le_bytes(read(table)?);
    let buckets = usize::from_le_bytes(read(table + 0x18)?);
    let mask = usize::from_le_bytes(read(table + 0x30)?);
    if head == 0 || buckets == 0 || mask > 0xffff || !(mask + 1).is_power_of_two() {
        return None;
    }
    let mut rates = serde_json::Map::new();
    for id in [6, 7, 85, 95, 101, 104] {
        rates.insert(id.to_string(), json!(mp_rate(head, buckets, mask, id)));
    }
    (usize::from_le_bytes(read(table)?) == head
        && usize::from_le_bytes(read(table + 0x18)?) == buckets
        && usize::from_le_bytes(read(table + 0x30)?) == mask)
        .then_some(Value::Object(rates))
}

#[cfg(test)]
#[test]
fn hunter_mastery_mp_lookup_distinguishes_miss_collision_and_invalid_data() {
    let sentinel = [0usize; 3];
    let head = sentinel.as_ptr() as usize;
    let mut a = [0usize, head, (0.8f32.to_bits() as usize) << 32 | 85];
    let mut b = [
        head,
        a.as_ptr() as usize,
        (0.6f32.to_bits() as usize) << 32 | 6,
    ];
    let bucket = [a.as_ptr() as usize, b.as_ptr() as usize];
    let sample = |id| mp_rate(head, bucket.as_ptr() as usize, 0, id);
    assert_eq!(sample(6), Some(0.6));
    assert_eq!(sample(85), Some(0.8));
    assert_eq!(sample(95), Some(1.0));
    a[2] = (f32::NAN.to_bits() as usize) << 32 | 85;
    std::hint::black_box(&a);
    assert_eq!(sample(85), None);
    b[1] = b.as_ptr() as usize;
    std::hint::black_box(&b);
    assert_eq!(sample(95), None);
    let empty = [head; 2];
    assert_eq!(mp_rate(head, empty.as_ptr() as usize, 0, 95), Some(1.0));
}

pub(super) fn sample(base: usize, actor: (usize, usize)) -> Value {
    json!({"mpCostMultipliers":mp_rates(base, actor.0), "effect":effect(base, actor),
        "actionSubtype":action_subtype(base, actor)})
}

// CrossShooter's 381640 MP modifier checks this same slot before changing costs.
fn action_subtype(base: usize, actor: (usize, usize)) -> Option<i32> {
    if pointer(pointer(actor.0)?.checked_add(0x1e78)?)? != base + 0x518a070
        || read(base + 0x518a0c0)? != *b"\x45\x33\xc0\x41\xb1\x01\x48\x8b\xce\x41\x8d\x50\x0c"
        || read(base + 0x518a0dd)? != *b"\xff\x92\xf0\x03\x00\x00\x8b\x40\x04"
        || crate::world::player_actor(base)? != actor
    {
        return None;
    }
    // Training::diagnostic samples on the owning window thread.
    let subtype: unsafe extern "system" fn(usize) -> i32 =
        unsafe { std::mem::transmute(base + 0x518a070) };
    Some(unsafe { subtype(actor.0) })
}

// a27f20 keeps 12 and 84 in separate actor fields, even after removal.
fn effect(base: usize, actor: (usize, usize)) -> Option<Value> {
    if read(base + 0xa27f61)? != *b"\xbe\xd0\x4f\x01\x00"
        || read(base + 0x54e9430)? != *b"\x89\x91\xc8\x05\x00\x00\x44\x89\x81\xcc\x05\x00\x00\xc3"
        || read(base + 0x54eb497)? != *b"\xf3\x0f\x11\x86\x98\x05\x00\x00"
        || read(base + 0x54eb4c1)? != *b"\xf3\x0f\x11\x86\xa0\x05\x00\x00"
        || read(base + 0x54eb506)? != *b"\xf3\x0f\x11\x86\x84\x05\x00\x00"
    {
        return None;
    }
    let field = actor.0.checked_add(0x14fd0)?;
    let status = usize::from_le_bytes(read(field)?);
    if status == 0 {
        return Some(json!({"active":false}));
    }
    if pointer(pointer(status)?.checked_add(0x198)?)? != base + 0x53b4e40
        || word(status.checked_add(0x5c8)?)? != 16
        || word(status.checked_add(0x5cc)?)? != 84
    {
        return None;
    }
    match read(status.checked_add(0x15c)?)? {
        [0] => return Some(json!({"active":false})),
        [1] => (),
        _ => return None,
    }
    if pointer(status + 0x28)? != actor.1 || pointer(status + 0x30)? != actor.0.checked_add(0x30)? {
        return None;
    }
    let values = rates(status, 0x584, word(status.checked_add(0x5d0)?)?)?;
    (pointer(field)? == status).then_some(values)
}

// Stored mastery coefficients, before weapon eligibility and panel aggregation.
fn rates(status: usize, start: usize, rank: u32) -> Option<Value> {
    let field = |n: usize| Some(f32::from_le_bytes(read(status.checked_add(start + n)?)?));
    let speed = field(0)?;
    let physical = field(0x14)?;
    let multiplier = field(0x1c)?;
    if rank == 0
        || rank > 99
        || !speed.is_finite()
        || !physical.is_finite()
        || !multiplier.is_finite()
        || (multiplier - (1.0 + physical)).abs() > 0.0001
    {
        return None;
    }
    Some(json!({"active":true,"rank":rank,"attackSpeedBonus":speed,
        "physicalAttackBonus":physical,"physicalAttackMultiplier":multiplier}))
}

#[test]
fn hunter_mastery_ignores_uninitialized_effect_fields() {
    let mut values = [0.0f32; 8];
    let status = values.as_ptr() as usize;
    assert!(rates(status, 0, 1).is_none());
    values[0] = 0.06;
    values[5] = 0.07;
    values[7] = 1.07;
    std::hint::black_box(&values);
    let data = rates(status, 0, 1).unwrap();
    assert_eq!(data["attackSpeedBonus"].as_f64().unwrap() as f32, 0.06);
    assert_eq!(data["physicalAttackBonus"].as_f64().unwrap() as f32, 0.07);
    assert!(rates(status, 0, 0).is_none());
}
