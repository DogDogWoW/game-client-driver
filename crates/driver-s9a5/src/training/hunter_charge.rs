//! S9A5 native charge effects on the training thread. Skills 100 and 132 have different owners.
use super::{pointer, read, word};
use serde_json::{Value, json};

pub(super) fn sample(base: usize, actor: (usize, usize)) -> Option<Value> {
    if read(base + 0x37d02f)? != *b"\x88\x86\x91\x03\x00\x00"
        || read(base + 0x37d0e8)? != *b"\x48\x8b\x8e\xa0\x02\x00\x00"
        || read(base + 0x92c6b0)? != *b"\x89\x91\x6c\x05\x00\x00\xc3"
    {
        return None;
    }
    super::with_skill(base, actor, (128, 100), 0x8067968, charges)
}

// 3CABC0 installs effect 223h under key 86Ah. 3CC746..76 consumes that same instance.
pub(in super::super) fn peace_piercer(base: usize, actor: (usize, usize)) -> Option<Value> {
    if read(base + 0x3cace2)? != *b"\x49\x8d\x8e\x20\x03\x00\x00\xe8\x72\xbf\xfa\xff"
        || read(base + 0x3cad6a)? != *b"\xc7\x44\x24\x28\x6a\x08\x00\x00"
        || read(base + 0x3cc746)? != *b"\x48\x8b\x8e\x28\x03\x00\x00"
        || read(base + 0x1a54ed2)? != *b"\x8b\x83\x54\x05\x00\x00\x39\x83\x50\x05\x00\x00"
        || read(base + 0x1a54f08)? != *b"\x3b\x8b\x58\x05\x00\x00\x7e\x1d"
        || pointer(base + 0x84c1fd8 + 8)? != base + 0x1a54eb0
        || pointer(base + 0x84c1fd8 + 0x198)? != base + 0x53b4e40
    {
        return None;
    }
    super::with_skill(base, actor, (160, 132), 0x8080550, |skill| {
        cocoon_charge(base, skill, actor)
    })
}

fn cocoon_charge(base: usize, skill: usize, actor: (usize, usize)) -> Option<Value> {
    let control = pointer(skill.checked_add(0x330)?)?;
    if word(control.checked_add(8)?)? == 0 {
        return None;
    }
    let effect = pointer(skill + 0x328)?;
    if pointer(effect)? != base + 0x84c1fd8
        || pointer(effect.checked_add(0x28)?)? != actor.1
        || pointer(effect.checked_add(0x30)?)? != actor.0.checked_add(0x30)?
        || word(effect.checked_add(0x178)?)? != 0x86a
        || read(effect + 0x15c)? != [1]
    {
        return None;
    }
    let bytes = read(effect.checked_add(0x550)?)?;
    if word(control + 8)? == 0
        || pointer(skill + 0x330)? != control
        || pointer(skill + 0x328)? != effect
        || read(effect + 0x15c)? != [1]
    {
        return None;
    }
    fields(bytes, 132)
}

fn charges(skill: usize) -> Option<Value> {
    if read(skill.checked_add(0x391)?)? != [1] {
        return None;
    }
    let control = pointer(skill + 0x2a8)?;
    if word(control.checked_add(8)?)? == 0 {
        return None;
    }
    let effect = pointer(skill + 0x2a0)?;
    if read(effect.checked_add(0x15c)?)? != [1] {
        return None;
    }
    let bytes: [u8; 32] = read(effect.checked_add(0x550)?)?;
    if word(control + 8)? == 0
        || pointer(skill + 0x2a8)? != control
        || pointer(skill + 0x2a0)? != effect
        || read(effect + 0x15c)? != [1]
        || read(skill + 0x391)? != [1]
    {
        return None;
    }
    fields(bytes, 100)
}

fn fields(bytes: [u8; 32], id: u32) -> Option<Value> {
    let [
        current,
        capacity,
        interval,
        clock,
        start,
        speed,
        carry,
        source,
    ] = std::array::from_fn(|i| u32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap()));
    let rate = f32::from_bits(speed);
    // 1A54AD7 initializes the optional cooldown link to -1. Only Hunter sets it explicitly.
    if (source != id && !(id == 132 && source == u32::MAX))
        || current > capacity
        || capacity == 0
        || capacity > i32::MAX as u32
        || interval == 0
        || interval > i32::MAX as u32
        || !rate.is_finite()
        || rate <= 0.
    {
        return None;
    }
    let mut result = json!({"skillId":id,"current":current,"capacity":capacity,"intervalMs":interval,
        "startMs":start,"recoveryRate":rate});
    // 1A54EF4..1A54F0E. No clock is updated at full capacity. Keep Hunter's stable snapshot.
    if id == 132 && current < capacity {
        result["elapsedMs"] = json!(clock.wrapping_add(carry).wrapping_sub(start) as i32);
    }
    Some(result)
}

#[test]
fn hunter_charge_requires_talisman_live_effect_and_matching_skill() {
    let mut skill = [0usize; 116];
    let mut effect = [0u32; 352];
    let mut control = [0usize, 1];
    skill[0x2a0 / 8] = effect.as_ptr() as usize;
    skill[0x2a8 / 8] = control.as_ptr() as usize;
    effect[0x15c / 4] = 1;
    effect[0x550 / 4..0x570 / 4].copy_from_slice(&[
        1,
        2,
        21262,
        100000,
        90000,
        1.15f32.to_bits(),
        0,
        100,
    ]);
    let sample = |obj: &[usize]| charges(obj.as_ptr() as usize);
    assert!(sample(&skill).is_none());
    skill[0x390 / 8] = 0x100;
    let report = sample(&skill).unwrap();
    assert_eq!(report["intervalMs"], 21262);
    assert_eq!(report["current"], 1);
    assert_eq!(report["capacity"], 2);
    effect[0x55c / 4] += 100;
    std::hint::black_box(&effect);
    assert_eq!(sample(&skill).unwrap(), report);
    assert_eq!(report["startMs"], 90000);
    assert_eq!(report["recoveryRate"].as_f64().unwrap() as f32, 1.15);
    effect[0x56c / 4] = 101;
    std::hint::black_box(&effect);
    assert!(sample(&skill).is_none());
    effect[0x56c / 4] = 100;
    effect[0x15c / 4] = 0;
    std::hint::black_box(&effect);
    assert!(sample(&skill).is_none());
    effect[0x15c / 4] = 1;
    control[1] = 0;
    std::hint::black_box((&effect, &control));
    assert!(sample(&skill).is_none());
}

#[test]
fn vigilante_charge_belongs_to_the_bound_skill_and_actor() {
    let mut skill = [0usize; 0x338 / 8];
    let mut effect = [0u32; 0x570 / 4];
    let control = [0usize, 1];
    skill[0x328 / 8] = effect.as_ptr() as usize;
    skill[0x330 / 8] = control.as_ptr() as usize;
    effect[0] = 0x84c1fd8;
    effect[0x28 / 4] = 0x20000;
    effect[0x30 / 4] = 0x10030;
    effect[0x15c / 4] = 1;
    effect[0x178 / 4] = 0x86a;
    effect[0x550 / 4..].copy_from_slice(&[3, 3, 17000, 0, 0, 1f32.to_bits(), 0, u32::MAX]);
    let sample = || cocoon_charge(0, skill.as_ptr() as usize, (0x10000, 0x20000));
    std::hint::black_box((&effect, &control));
    let full = sample().unwrap();
    assert_eq!(full["current"], 3);
    assert!(full.get("elapsedMs").is_none());
    effect[0x550 / 4] = 0;
    effect[0x55c / 4] = 750;
    effect[0x560 / 4] = 100;
    effect[0x568 / 4] = 20;
    std::hint::black_box(&effect);
    let empty = sample().unwrap();
    assert_eq!(empty["current"], 0);
    assert_eq!(empty["elapsedMs"], 670);
    effect[0x56c / 4] = 100;
    std::hint::black_box(&effect);
    assert!(sample().is_none());
    effect[0x56c / 4] = u32::MAX;
    effect[0x30 / 4] = 0x30030;
    std::hint::black_box(&effect);
    assert!(sample().is_none());
}
