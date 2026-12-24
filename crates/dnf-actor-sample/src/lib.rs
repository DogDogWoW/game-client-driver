//! Decode snapshots already read and validated by the owning client.
use serde_json::{json, Value};

pub mod appearance;
mod motion;
pub use motion::MotionLayout;

pub fn incoming(bytes: [u8; 8]) -> Option<[f32; 2]> {
    let pair = [
        f32::from_le_bytes(bytes[..4].try_into().ok()?),
        f32::from_le_bytes(bytes[4..].try_into().ok()?),
    ];
    pair.iter().all(|x| x.is_finite()).then_some(pair)
}

pub fn mp_multipliers(mut read: impl FnMut(u32) -> Option<f32>) -> Value {
    let mut rates = serde_json::Map::new();
    for id in [6, 7, 85, 95, 101, 104] {
        rates.insert(id.to_string(), json!(read(id)));
    }
    Value::Object(rates)
}

// Stored mastery coefficients, before equipment eligibility or panel aggregation.
pub fn mastery(rank: u32, speed: f32, physical: f32, multiplier: f32) -> Option<Value> {
    if !(1..=99).contains(&rank)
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
fn rates_keep_each_missing_value_distinct_from_zero() {
    let mut ids = Vec::new();
    let values = mp_multipliers(|id| {
        ids.push(id);
        (id == 85).then_some(0.0)
    });
    assert_eq!(ids, [6, 7, 85, 95, 101, 104]);
    assert_eq!(values["85"], 0.0);
    assert_eq!(values.get("101"), Some(&Value::Null));
    assert_eq!(incoming([0; 8]), Some([0.0, 0.0]));
    let mut bytes = [0; 8];
    bytes[4..].copy_from_slice(&f32::INFINITY.to_le_bytes());
    assert!(incoming(bytes).is_none());
    assert!(mastery(99, 0.0, 0.3, 1.3).is_some());
    assert!(mastery(100, 0.0, 0.3, 1.3).is_none());
    assert!(mastery(1, 0.0, 0.3, 1.4).is_none());
}

pub fn decode(
    wire: &[u8; 24],
    layer: &[u8; 32],
    active: &[u8; 32],
    alternate: bool,
) -> Option<Value> {
    let word = |bytes: &[u8], i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    let raw: [u32; 6] = std::array::from_fn(|i| word(wire, i * 4));
    if raw[0] == 0 || raw[1] == 0 || raw[2..].iter().any(|&n| n > u16::MAX.into()) {
        return None;
    }
    let base: [i32; 4] = std::array::from_fn(|i| word(layer, i * 8) as i32);
    let panel: [i32; 4] = std::array::from_fn(|i| word(active, i * 8) as i32);
    let factors: [f32; 4] = std::array::from_fn(|i| f32::from_bits(word(active, i * 8 + 4)));
    factors.iter().all(|v| v.is_finite()).then(|| {
        json!({
            "raw":raw, "base":base, "panel":panel, "panelFactors":factors, "alternate":alternate
        })
    })
}

pub fn passive_fields(raw: &[u8; 0x1a0]) -> Option<Value> {
    let int = |offset: usize| i32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap());
    let float = |offset| {
        let value = f32::from_bits(int(offset) as u32);
        value.is_finite().then_some(value)
    };
    let pair = |i| Some(json!([int(i), float(i + 4)?]));
    Some(json!({
        "4":pair(0)?, "5":pair(8)?, "48":pair(16)?, "49":pair(24)?,
        "15":float(0x58)?, "16":float(0x5c)?, "50":float(0x68)?,
        "67":float(0x198)?, "68":float(0x19c)?,
    }))
}

pub fn axes(raw: &[u8], offset: usize) -> Option<[f32; 3]> {
    let raw = raw.get(offset..)?;
    let value = |i: usize| -> Option<f32> {
        let f = f32::from_le_bytes(raw.get(i..i + 4)?.try_into().ok()?);
        f.is_finite().then_some(f)
    };
    Some([value(0)?, value(4)?, value(8)?])
}

// The native stat totals precede the skill's animation weighting.
pub fn speed_parts(data: &[u8; 44], alternate: bool) -> Option<Value> {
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

#[test]
fn incomplete_or_non_finite_axes_do_not_become_positions() {
    let mut data = [0; 13];
    assert_eq!(axes(&data, 1), Some([0.0; 3]));
    assert_eq!(axes(&data, 2), None);
    assert_eq!(axes(&data, usize::MAX), None);
    data[9..].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(axes(&data, 1), None);
}
