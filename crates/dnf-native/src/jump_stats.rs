//! The client uses signed integer products and division before
//! the final single-precision operations. Skills can supply a different power.
use serde_json::{json, Value};

pub fn training_jump(raw: &[u8; 24], scale: f32) -> Option<Value> {
    let pair = |i, multiplier| {
        let base = i32::from_le_bytes(raw[i..i + 4].try_into().ok()?);
        let factor = f32::from_le_bytes(raw[i + 4..i + 8].try_into().ok()?);
        let total: f32 = (base as f32 * factor) * multiplier;
        if !total.is_finite() || total >= 2147483648. || total < -2147483648. {
            return None;
        }
        Some((base, factor, total as i32))
    };
    let power = pair(0, scale)?;
    let speed = pair(8, 1.)?;
    let weight = pair(16, 1.)?;
    let stat_vz = weight
        .2
        .checked_mul(100)
        .and_then(|n| n.checked_div(speed.2))
        .and_then(|n| n.checked_sub(10_000))
        .and_then(|n| {
            let value = power.2.checked_mul(4000)? as f32 / (2100.0 + 0.0121 * n as f32);
            value.is_finite().then_some(value)
        });
    Some(json!({"power": power, "speed": speed, "weight": weight,
                "powerScale":scale, "statVz":stat_vz}))
}

#[test]
fn training_jump_keeps_raw_stats_and_truncates_before_dividing() {
    let mut bytes = [0u8; 24];
    for (i, (v, m)) in [(321i32, 1.5f32), (201, 0.5), (10001, 1.)]
        .into_iter()
        .enumerate()
    {
        bytes[i * 8..i * 8 + 4].copy_from_slice(&v.to_le_bytes());
        bytes[i * 8 + 4..i * 8 + 8].copy_from_slice(&m.to_le_bytes());
    }
    let sample = training_jump(&bytes, 0.75).unwrap();
    assert_eq!(sample["power"], json!([321, 1.5, 361]));
    assert_eq!(sample["speed"], json!([201, 0.5, 100]));
    assert_eq!(sample["statVz"], json!(1444000f32 / 2100.0121f32));
    bytes[8..12].fill(0);
    assert!(training_jump(&bytes, 1.).unwrap()["statVz"].is_null());
    assert!(training_jump(&bytes, f32::NAN).is_none());
}
