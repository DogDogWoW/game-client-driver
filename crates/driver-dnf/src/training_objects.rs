//! Restrict skill traces to the training room's known object families.
use super::{ApiVersion, DriverError, DriverResult, Extension};
use serde_json::{Value, json};

pub const ARROWS_113: &[u32] = &[109117409, 109117410];

pub fn descriptor(name: &str) -> Extension {
    Extension {
        name: name.into(),
        version: ApiVersion::V1,
        params: json!({"type":"object","additionalProperties":false,"required":["skill"],
                       "properties":{"skill":{"type":"integer","enum":[124,135]}}}),
        result: json!({"type":"object","required":["objects"]}),
    }
}

pub fn templates(params: &Value) -> DriverResult<&'static [u32]> {
    match params
        .as_object()
        .filter(|p| p.len() == 1)
        .and_then(|p| p.get("skill")?.as_u64())
    {
        Some(124) => Ok(&[109117644, 109117703, 109117696]),
        Some(135) => Ok(&[109118439, 109118440]),
        _ => Err(DriverError::new(
            "invalid_params",
            "Expected skill 124 or 135",
        )),
    }
}

#[test]
fn training_object_families_are_separate() {
    assert_eq!(
        templates(&json!({"skill":124})).ok(),
        Some(&[109117644, 109117703, 109117696][..])
    );
    assert_eq!(
        templates(&json!({"skill":135})).ok(),
        Some(&[109118439, 109118440][..])
    );
    for value in [
        json!({}),
        json!({"skill":"135"}),
        json!({"skill":113}),
        json!({"skill":135,"template":109117409}),
    ] {
        assert!(templates(&value).is_err());
    }
}
