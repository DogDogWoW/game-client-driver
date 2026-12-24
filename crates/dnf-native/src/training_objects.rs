//! Restrict skill traces to the training room's known object families.
use super::{DriverError, DriverResult};

pub const ARROWS_113: &[u32] = &[109117409, 109117410];
pub const TRACE_SKILLS: &[u32] = &[113, 124, 135];

pub fn templates(skill: u32) -> DriverResult<&'static [u32]> {
    match skill {
        113 => Ok(ARROWS_113),
        other => for_skill(other),
    }
}

pub fn for_skill(id: u32) -> DriverResult<&'static [u32]> {
    match id {
        124 => Ok(&[109117644, 109117703, 109117696]),
        135 => Ok(&[109118439, 109118440]),
        _ => Err(DriverError::new(
            "invalid_params",
            "Expected skill 124 or 135",
        )),
    }
}

#[test]
fn training_object_families_are_separate() {
    assert!(TRACE_SKILLS.iter().all(|&id| templates(id).is_ok()));
    assert!(templates(115).is_err());
    assert_eq!(for_skill(124).unwrap(), &[109117644, 109117703, 109117696]);
    assert_eq!(for_skill(135).unwrap(), &[109118439, 109118440]);
    assert!(for_skill(113).is_err());
    assert!(ARROWS_113
        .iter()
        .all(|id| !for_skill(124).unwrap().contains(id) && !for_skill(135).unwrap().contains(id)));
}
