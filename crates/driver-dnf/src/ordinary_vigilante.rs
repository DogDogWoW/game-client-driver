//! Read-only 111 and 115 observations for the one ordinary room used to compare hits.
use super::{ApiVersion, Extension};
use serde_json::json;

pub const DUNGEON: u32 = 100_003_221;
pub const MAP: u32 = 100_007_921;

pub fn matches(dungeon: u32, map: u32) -> bool {
    (dungeon, map) == (DUNGEON, MAP)
}

pub fn descriptor(name: &str) -> Extension {
    Extension {
        name: name.into(),
        version: ApiVersion::V1,
        params: json!({"type":"object","additionalProperties":false}),
        result: json!({"type":"object","required":["dungeonId","mapIndex","visit","actorCareer",
            "weapon","vigilante","cooldown111Ms","combatActionState"]}),
    }
}

#[test]
fn ordinary_vigilante_only_matches_the_designated_room() {
    assert!(matches(100003221, 100007921));
    assert!(!matches(100003221, 100007920));
    assert!(!matches(5000, 36250));
    assert!(!matches(5000, 100007921));
    assert!(!matches(100003221, 36250));
}
