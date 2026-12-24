//! Shared skill checks and opt-in registration. Live state stays with the caller.
pub mod register;

/// Signed change for one rank, including unlearning the last rank.
pub fn level_delta(from: u64, to: u64) -> Option<i32> {
    if from > 255 || to > 255 || from.abs_diff(to) != 1 {
        return None;
    }
    Some(to as i32 - from as i32)
}

fn valid_skill(id: u64, level: u64, count: usize) -> bool {
    id < count as u64 && (1..=255).contains(&level)
}

pub fn valid_move(
    source: u64,
    target: u64,
    skill: u64,
    level: u64,
    slots: usize,
    skills: usize,
) -> bool {
    source != target
        && source < slots as u64
        && target < slots as u64
        && valid_skill(skill, level, skills)
}

pub fn valid_target(source_skill: u32, id: Option<u64>, level: Option<u64>, skills: usize) -> bool {
    match (id, level) {
        (None, None) => true,
        (Some(id), Some(level)) => id != u64::from(source_skill) && valid_skill(id, level, skills),
        _ => false,
    }
}

#[test]
fn level_delta_checks_both_bounds() {
    assert_eq!(level_delta(254, 255), Some(1));
    assert_eq!(level_delta(1, 0), Some(-1));
    for (from, to) in [(1, 1), (2, 4), (255, 256), (256, 255), (u64::MAX, 0)] {
        assert_eq!(level_delta(from, to), None);
    }
}

#[test]
fn shortcut_checks_both_endpoints_before_narrowing() {
    assert!(valid_move(0, 1, 0, 255, 2, 3));
    assert!(!valid_move(1, 1, 0, 1, 2, 3));
    assert!(!valid_move(0, u64::MAX, 0, 1, 2, 3));
    assert!(valid_target(0, None, None, 3));
    assert!(valid_target(0, Some(2), Some(1), 3));
    for (skill, level) in [
        (Some(1), None),
        (None, Some(1)),
        (Some(0), Some(1)),
        (Some(3), Some(1)),
        (Some(1), Some(0)),
        (Some(1), Some(256)),
    ] {
        assert!(!valid_target(0, skill, level, 3));
    }
}
