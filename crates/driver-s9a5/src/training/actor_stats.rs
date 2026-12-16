//! Character attributes in the current training actor. Read only under the
//! caller's owner-thread, local-character and career checks.
use super::read;
use serde_json::{Value, json};
use std::sync::OnceLock;

// N2 subtype 1 first widens two DWORDs and four WORDs. The setter then
// stores the four native conversions separately in stat layer zero.
fn layout(base: usize) -> bool {
    static MATCHED: OnceLock<Option<usize>> = OnceLock::new();
    *MATCHED.get_or_init(|| {
        (read(base + 0x51cb933) == Some(*b"\x48\x81\xc1\x98\xfa\x00\x00\x0f\x29\x74\x24\x20\x48\x8b\xf2\xe8\x59\xb1\xc4\x01")
         && read(base + 0x6e16aa0) == Some(*b"\x8b\x02\x89\x01\x8b\x42\x04\x89\x41\x04\x0f\xb7\x42\x08\x89\x41\x08\x0f\xb7\x42\x0a\x89\x41\x0c\x0f\xb7\x42\x0c\x89\x41\x10\x0f\xb7\x42\x0e\x89\x41\x14")
         && read(base + 0x51cb99f) == Some(*b"\x0f\xb7\x46\x08")
         && read(base + 0x51cb9b3) == Some(*b"\xf3\x0f\x2c\xc0\x89\x87\x98\x26\x00\x00")
         && read(base + 0x51cb9cc) == Some(*b"\xf3\x0f\x2c\xc0\x89\x87\xa0\x26\x00\x00")
         && read(base + 0x51cb9e5) == Some(*b"\xf3\x0f\x2c\xc0\x89\x87\xa8\x26\x00\x00")
         && read(base + 0x51cb9fe) == Some(*b"\xf3\x0f\x2c\xc0\x89\x87\xb0\x26\x00\x00")
         && read(base + 0x50cc230) == Some(*b"\x48\x63\xc2\x48\x69\xd0\xe8\x05\x00\x00\x48\x8d\x81\x48\x26\x00\x00\x48\x03\xc2\xc3")
         && read(base + 0x5177918) == Some(*b"\x83\xfb\x03\x75\x12\x48\x8d\x87\xa8\x19\x01\x00")
         && read(base + 0x6676b90) == Some(*b"\x66\x0f\x6e\x41\x50\x0f\x5b\xc0\xf3\x0f\x59\x41\x54")
         && read(base + 0x6676c30) == Some(*b"\x66\x0f\x6e\x41\x58\x0f\x5b\xc0\xf3\x0f\x59\x41\x5c")
         && read(base + 0x6676950) == Some(*b"\x66\x0f\x6e\x41\x60\x0f\x5b\xc0\xf3\x0f\x59\x41\x64")
         && read(base + 0x66769f0) == Some(*b"\x66\x0f\x6e\x41\x68\x0f\x5b\xc0\xf3\x0f\x59\x41\x6c")).then_some(base)
    }) == Some(base)
}

fn decode(wire: &[u8; 24], layer: &[u8; 32], active: &[u8; 32], alternate: bool) -> Option<Value> {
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

// Same active stat layer as baseStats. The native effect switch updates 4/5/48/49
// as integer + factor, 15/16/50 as additive floats and 67/68 as physical/magical multipliers.
// Keep the source fields distinct from final post-defense damage.
fn passive_stats(base: usize, active: usize) -> Option<Value> {
    static MATCHED: OnceLock<Option<usize>> = OnceLock::new();
    if *MATCHED.get_or_init(|| {
        (read(base + 0x54b967b) == Some(*b"\x41\x01\x87\xc4\x01\x00\x00")
            && read(base + 0x54b9a15) == Some(*b"\x41\x01\x87\xcc\x01\x00\x00")
            && read(base + 0x54b9759) == Some(*b"\x41\x01\x87\xd4\x01\x00\x00")
            && read(base + 0x54b99d8) == Some(*b"\x41\x01\x87\xdc\x01\x00\x00")
            && read(base + 0x54ba9b0) == Some(*b"\xf3\x41\x0f\x58\x87\x1c\x02\x00\x00")
            && read(base + 0x54b98c0) == Some(*b"\xf3\x41\x0f\x58\x87\x2c\x02\x00\x00")
            && read(base + 0x54ba9ff) == Some(*b"\xf3\x41\x0f\x58\x87\x20\x02\x00\x00")
            && read(base + 0x54baf1b) == Some(*b"\xf3\x41\x0f\x59\x87\x60\x03\x00\x00")
            && read(base + 0x54baed5) == Some(*b"\xf3\x41\x0f\x59\x87\x5c\x03\x00\x00")).then_some(base)
    }) != Some(base) {
        return None;
    }
    let bytes = read::<0x1a0>(active.checked_add(0x1c4)?)?;
    passive_fields(&bytes)
}

fn passive_fields(raw: &[u8; 0x1a0]) -> Option<Value> {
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

// The hit callbacks add and remove this pair within a single settlement.
// Hold-time values can expose a leak, not the actual reduction of a given hit.
pub(super) fn incoming(base: usize, actor: usize) -> Option<[f32; 2]> {
    if !layout(base) || read(base + 0x41fcba)? != *b"\xf3\x0f\x58\x80\x14\x02\x00\x00"
        || read(base + 0x41fd02)? != *b"\xf3\x0f\x58\x80\x18\x02\x00\x00"
    {
        return None;
    }
    let table = usize::from_le_bytes(read(actor)?);
    if usize::from_le_bytes(read(table.checked_add(0x11c0)?)?) != base + 0x5177900 {
        return None;
    }
    let mode = || read(base + 0xc571430).map(|b| i32::from_le_bytes(b) > 0);
    let alternate = mode()?;
    let offset = if alternate { 0x119a8 } else { 0x3800 };
    let bytes = read::<8>(actor.checked_add(offset + 0x214)?)?;
    let pair = [f32::from_le_bytes(bytes[..4].try_into().ok()?), f32::from_le_bytes(bytes[4..].try_into().ok()?)];
    (mode()? == alternate && pair.iter().all(|x| x.is_finite())).then_some(pair)
}

pub(super) fn sample(base: usize, actor: usize) -> Option<(Value, Option<Value>)> {
    if !layout(base) {
        return None;
    }
    let ptr = |address| read(address).map(usize::from_le_bytes);
    let table = ptr(actor)?;
    if ptr(table.checked_add(0x1d68)?)? != base + 0x51cb920
        || ptr(table.checked_add(0x11c0)?)? != base + 0x5177900
    {
        return None;
    }
    // Same active layer (3) and alternate-mode selection as the movement readback.
    let mode = || read(base + 0xc571430).map(|b| i32::from_le_bytes(b) > 0);
    let alternate = mode()?;
    let raw = read(actor.checked_add(0xfa98)?)?;
    let layer = read(actor.checked_add(0x2698)?)?;
    let offset = if alternate { 0x119a8 } else { 0x3800 };
    let active = read(actor.checked_add(offset + 0x50)?)?;
    let passive = passive_stats(base, actor.checked_add(offset)?);
    if mode()? != alternate || ptr(actor)? != table {
        return None;
    }
    Some((decode(&raw, &layer, &active, alternate)?, passive))
}

#[test]
fn vigilante_distinguishes_received_base_and_active_attributes() {
    let raw: [u8; 24] = [58900u32, 39000, 4987, 4987, 6783, 6783]
        .map(u32::to_le_bytes)
        .concat()
        .try_into()
        .unwrap();
    let mut layer = [0u8; 32];
    for (i, n) in [498i32, 498, 678, 678].iter().enumerate() {
        layer[8 * i..8 * i + 4].copy_from_slice(&n.to_le_bytes());
        layer[8 * i + 4..8 * i + 8].copy_from_slice(&1f32.to_le_bytes());
    }
    let mut panel = layer;
    panel[16..20].copy_from_slice(&745i32.to_le_bytes());
    let snapshot = decode(&raw, &layer, &panel, false).unwrap();
    assert_eq!(snapshot["raw"][4], 6783);
    assert_eq!(snapshot["base"][2], 678);
    assert_eq!(snapshot["panel"][2], 745);
    assert!(decode(&[0; 24], &layer, &panel, false).is_none());
    panel[20..24].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(decode(&raw, &layer, &panel, false).is_none());
}

// S9A5 virtual BC0 uses effective row 3 with the non-preview branch of
// 6676780. Preserve the original f32 product, then f64 add/multiply order.
fn health(current: i64, row: &[u8; 0x38]) -> Option<driver_dnf::Vital> {
    let factor = |i: usize| f32::from_le_bytes(row[i..i + 4].try_into().unwrap());
    let wide = |i: usize| i64::from_le_bytes(row[i..i + 8].try_into().unwrap());
    let scale = factor(12) * factor(8) * factor(16) * factor(20);
    let limit = factor(0x18);
    let mut max = (wide(0) as f64 * f64::from(scale) + wide(0x28) as f64)
        * (1.0 + f64::from(factor(0x34)));
    if !limit.is_finite() || !max.is_finite() {
        return None;
    }
    if max > 1.0 && limit > 0.0 {
        max = (max * f64::from(limit)).max(1.0);
    }
    if max < 1.0 || max >= i64::MAX as f64 || !(0..=max as i64).contains(&current) {
        return None;
    }
    Some(driver_dnf::Vital { current: current as u64, max: max as u64 })
}

pub(super) fn hp(base: usize, actor: (usize, usize)) -> Option<driver_dnf::Vital> {
    use crate::{native::pointer, world};
    static MATCHED: OnceLock<Option<usize>> = OnceLock::new();
    let matched = MATCHED.get_or_init(|| {
        (read(base + 0x50cfe80) == Some(*b"\x48\x83\xec\x28\x48\x8b\x01\xba\x03\x00\x00\x00\xff\x90\xc0\x11\x00\x00\x48\x8b\xc8\x33\xd2\x48\x83\xc4\x28\xe9\xe0\x68\x5a\x01")
         && read(base + 0x5177900) == Some(*b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x8b\xda\x48\x8b\xf9\xe8\x2c\xee\xa6\xfd\x84\xc0\x74\x17\x83\xfb\x03\x75\x12\x48\x8d\x87\xa8\x19\x01\x00\x48\x8b\x5c\x24\x30\x48\x83\xc4\x20\x5f\xc3\x8b\xd3\x48\x8b\xcf\x48\x8b\x5c\x24\x30\x48\x83\xc4\x20\x5f\xe9\xed\x48\xf5\xff")
         && read(base + 0x2be6740) == Some(*b"\x83\x3d\xe9\xac\x98\x09\x00\x0f\x9f\xc0\xc3")
         && read(base + 0x50cc230) == Some(*b"\x48\x63\xc2\x48\x69\xd0\xe8\x05\x00\x00\x48\x8d\x81\x48\x26\x00\x00\x48\x03\xc2\xc3")
         && read(base + 0x6676780) == Some(*b"\xf3\x0f\x10\x41\x0c\x0f\x57\xd2\xf3\x0f\x59\x41\x08\xf2\x0f\x10\x1d\xa3\x07\xd4\x03\xf2\x48\x0f\x2a\x11\xf3\x0f\x59\x41\x10\xf3\x0f\x59\x41\x14\x0f\x5a\xc0\xf2\x0f\x59\xd0\x84\xd2\x75\x1d\xf3\x0f\x10\x41\x34\x0f\x57\xc9\xf2\x48\x0f\x2a\x49\x28\x0f\x5a\xc0\xf2\x0f\x58\xd1\xf2\x0f\x58\xc3\xf2\x0f\x59\xd0\x66\x0f\x2f\xd3\x76\x1e\xf3\x0f\x10\x49\x18\x0f\x57\xc0\x0f\x2f\xc8\x76\x11\x0f\x5a\xc1\xf2\x0f\x59\xc2\xf2\x0f\x5f\xc3\xf2\x48\x0f\x2c\xc0\xc3\xf2\x48\x0f\x2c\xc2\xc3")
         && read(base + 0xa3b6f38) == Some(*b"\x00\x00\x00\x00\x00\x00\xf0\x3f")).then_some(base)
    });
    let table = pointer(actor.0)?;
    if *matched != Some(base)
        || pointer(table.checked_add(0xbc0)?)? != base + 0x50cfe80
        || pointer(table.checked_add(0x11c0)?)? != base + 0x5177900
    {
        return None;
    }
    let mode = || read(base + 0xc571430).map(|b| i32::from_le_bytes(b) > 0);
    let alternate = mode()?;
    let row = read(actor.0.checked_add(if alternate { 0x119a8 } else { 0x3800 })?)?;
    let current = crate::room_enemies::player_hp(base, actor.0)?;
    if mode()? != alternate || world::player_actor(base)? != actor {
        return None;
    }
    health(current, &row)
}

#[test]
fn vigilante_hp_uses_effective_max_and_preserves_zero() {
    let mut row = [0; 0x38];
    row[..8].copy_from_slice(&5_000_000_000i64.to_le_bytes());
    for i in [8, 12, 16, 20] {
        row[i..i + 4].copy_from_slice(&1f32.to_le_bytes());
    }
    assert_eq!(json!(health(0, &row)), json!({"current":0,"max":5_000_000_000u64}));
    row[0x28..0x30].copy_from_slice(&3i64.to_le_bytes());
    row[0x34..].copy_from_slice(&0.5f32.to_le_bytes());
    row[0x18..0x1c].copy_from_slice(&0.5f32.to_le_bytes());
    assert_eq!(health(1, &row).unwrap().max, 3_750_000_002);
    assert!(health(3_750_000_003, &row).is_none());
    assert!(health(-1, &row).is_none());
    row[8..12].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(health(0, &row).is_none());
}

#[test]
fn passive_fields_distinguish_defense_components_and_relative_bonuses() {
    let mut raw = [0u8; 0x1a0];
    raw[8..12].copy_from_slice(&2432i32.to_le_bytes());
    raw[12..16].copy_from_slice(&1.0f32.to_le_bytes());
    raw[24..28].copy_from_slice(&507i32.to_le_bytes());
    raw[28..32].copy_from_slice(&1.25f32.to_le_bytes());
    raw[0x68..0x6c].copy_from_slice(&(-4.5f32).to_le_bytes());
    raw[0x5c..0x60].copy_from_slice(&11.0f32.to_le_bytes());
    raw[0x19c..].copy_from_slice(&1.25f32.to_le_bytes());
    raw[0x198..0x19c].copy_from_slice(&1.5f32.to_le_bytes());
    let values = passive_fields(&raw).unwrap();
    assert_eq!(values["5"], json!([2432, 1.0]));
    assert_eq!(values["49"], json!([507, 1.25]));
    assert_eq!(values["50"], -4.5);
    assert_eq!(values["67"], 1.5);
    assert_eq!(values["16"], 11.0);
    assert_eq!(values["68"], 1.25);
    raw[0x58..0x5c].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(passive_fields(&raw).is_none());
}
