//! Town appearance snapshots. The caller verifies the owner and animation before publication.
use serde_json::{json, Value};

pub fn animation_name(bytes: &[u8]) -> Option<String> {
    let raw = bytes.strip_suffix(&[0, 0])?;
    if raw.len() % 2 != 0 || !(5..=512).contains(&(raw.len() / 2)) {
        return None;
    }
    let units: Vec<_> = raw
        .chunks_exact(2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .collect();
    let path = String::from_utf16(&units).ok()?;
    (!path.chars().any(char::is_control) && path.to_ascii_lowercase().ends_with(".ani"))
        .then_some(path)
}

pub fn frame_count(start: usize, end: usize) -> Option<u32> {
    let span = end.checked_sub(start)?;
    (start > 0 && span > 0 && span % 228 == 0).then_some(())?;
    (span / 228).try_into().ok()
}

pub fn current_frame(frame: i32, count: Option<u32>) -> Option<u32> {
    u32::try_from(frame)
        .ok()
        .filter(|&f| count.is_none_or(|n| f < n))
}

pub fn town(
    career: &[u8; 20],
    worn: &[u8; 72],
    animation: Option<String>,
    frame: Option<u32>,
    count: Option<u32>,
) -> Option<Value> {
    let word = |i: usize| u32::from_le_bytes(career[i..i + 4].try_into().unwrap());
    let (job, grow, awakening, effect) = (word(0), word(4), word(8), word(16));
    let parts: Vec<_> = worn
        .chunks_exact(8)
        .map(|s| i32::from_le_bytes(s[..4].try_into().unwrap()))
        .collect();
    // The visual effect stage can be zero even on a fully awakened character.
    (awakening <= 3 && parts.iter().all(|&id| id >= -1)).then(|| {
        json!({
            "job":job, "grow":grow, "awakening":awakening, "parts":parts,
            "growEffectStage":(effect <= 3).then_some(effect),
            "animation":animation, "frame":frame, "frameCount":count
        })
    })
}

#[test]
fn town_keeps_unknown_effect_and_validates_all_nine_parts() {
    let mut career = [0; 20];
    let mut parts = [0; 72];
    career[8] = 3;
    career[16] = 4;
    parts[64..68].copy_from_slice(&(-1i32).to_le_bytes());
    let sample = town(&career, &parts, None, None, None).unwrap();
    assert_eq!(sample["parts"][8], -1);
    assert_eq!(sample["awakening"], 3);
    assert!(sample["growEffectStage"].is_null());
    parts[64..68].copy_from_slice(&(-2i32).to_le_bytes());
    assert!(town(&career, &parts, None, None, None).is_none());
    career[8] = 4;
    assert!(town(&career, &[0; 72], None, None, None).is_none());
}

#[test]
fn animation_bounds_keep_an_unknown_count_distinct_from_a_known_end() {
    let mut data: Vec<_> = "A.ANI\0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(animation_name(&data).as_deref(), Some("A.ANI"));
    data.pop();
    assert!(animation_name(&data).is_none());
    assert_eq!(frame_count(1, 457), Some(2));
    for (begin, end) in [(0, 228), (2, 1), (2, 2), (1, 228)] {
        assert_eq!(frame_count(begin, end), None);
    }
    assert_eq!(current_frame(2, Some(2)), None);
    assert_eq!(current_frame(2, None), Some(2));
    assert_eq!(current_frame(-1, None), None);
}
