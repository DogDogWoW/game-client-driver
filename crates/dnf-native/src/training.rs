//! Shared evidence for the existing training controls and observations.
use serde_json::Value;

pub fn changed(detail: &Value) -> bool {
    detail["changed"] == true || detail["status"] == "submitted"
}

pub fn known(value: &Value, fields: &[&str]) -> bool {
    fields.iter().all(|key| !value[*key].is_null())
}

pub fn shortcut_icons(v: &Value) -> bool {
    known(
        v,
        &[
            "shortcutIcons",
            "currentMp",
            "form",
            "energy",
            "capacity",
            "movement",
        ],
    )
}

pub fn buff(v: &Value) -> bool {
    known(v, &["effect115", "rows", "icon"])
}

pub fn tp(v: &Value) -> bool {
    known(v, &["tpColumns", "guard111", "basic174"])
}

#[test]
fn control_submission_and_zero_or_unknown_samples_stay_distinct() {
    use serde_json::json;
    assert!(changed(&json!({"status":"submitted","changed":false})));
    assert!(changed(&json!({"changed":true})));
    assert!(!changed(&json!({"status":"ready"})));
    assert!(buff(&json!({"effect115":false,"rows":[],"icon":0})));
    assert!(!buff(&json!({"effect115":false,"rows":[],"icon":null})));
    assert!(!tp(&json!({"tpColumns":[],"guard111":false})));
    assert!(tp(&json!({"tpColumns":[],"guard111":false,"basic174":0})));
}
