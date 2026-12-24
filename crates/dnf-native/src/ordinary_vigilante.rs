//! Read-only 111 and 115 observations for the one ordinary room used to compare hits.

pub const DUNGEON: u32 = 100_003_221;
pub const MAP: u32 = 100_007_921;

pub fn matches(dungeon: u32, map: u32) -> bool {
    (dungeon, map) == (DUNGEON, MAP)
}

#[test]
fn ordinary_vigilante_only_matches_the_designated_room() {
    assert!(matches(100003221, 100007921));
    assert!(!matches(100003221, 100007920));
    assert!(!matches(5000, 36250));
    assert!(!matches(5000, 100007921));
    assert!(!matches(100003221, 36250));
}
