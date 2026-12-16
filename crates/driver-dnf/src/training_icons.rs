//! Last native HUD decision, sampled only by an explicit request. Cooldown and
//! the cost selector remain independent of this cached permission bit.
use super::{ApiVersion, Extension};
use serde_json::{Value, json};

pub fn descriptor(name: &str) -> Extension {
    Extension {
        name: name.into(),
        version: ApiVersion::V1,
        params: json!({"type":"object","additionalProperties":false}),
        result: json!({"type":"object","required":["page","shortcutIcons","currentMp","form","energy","capacity","movement"]}),
    }
}

pub fn row(
    slot: usize,
    skill_id: u32,
    cache: Option<[u8; 7]>,
    level_gate: Option<i32>,
    variant: Option<[u8; 2]>,
    cooldown_ms: Option<u64>,
) -> Value {
    let bit = |value| match value {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    };
    let counter = cache
        .map(|data| i32::from_le_bytes(data[3..].try_into().unwrap()))
        .filter(|n| (0..=30).contains(n));
    json!({"slot":slot,"skillId":skill_id,"cooldownMs":cooldown_ms,
        "allowed":cache.and_then(|data| bit(data[0])).filter(|_| counter.is_some()),
        "refreshCounter":counter, "levelGate":level_gate,
        "costVariant":variant.and_then(|data| bit(data[0])),"expanded":variant.and_then(|data| bit(data[1]))})
}

#[test]
fn shortcut_icons_preserve_denials_and_unknown_readings() {
    let sample = |flag, count| {
        row(
            0,
            132,
            Some([flag, 0, 0, count, 0, 0, 0]),
            Some(1),
            Some([0, 1]),
            Some(0),
        )
    };
    assert_eq!(sample(0, 0)["allowed"], false);
    let last = sample(1, 30);
    assert_eq!(last["allowed"], true);
    assert_eq!(last["refreshCounter"], 30);
    assert_eq!(last["expanded"], true);
    assert_eq!(last["costVariant"], false);
    assert!(sample(2, 0)["allowed"].is_null());
    assert!(sample(1, 31)["allowed"].is_null());
    let missing = row(1, 109, None, None, None, Some(50));
    assert!(missing["allowed"].is_null());
    assert_eq!(missing["cooldownMs"], 50);
}
