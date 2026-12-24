//! Exercise the public documents through the same validator used by the CLI.
//! Host-specific limits and native prerequisites are checked by each build.
use serde_json::{json, Value};
use std::path::Path;

fn accepts_version(id: &str, version: &str, args: &Value) -> bool {
    let module = id.split_once('.').unwrap().0;
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../contracts/{module}.json"));
    let catalog: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let row = catalog["contracts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id && r["contractVersion"] == version)
        .unwrap();
    driver_contract::validate(row, args).is_ok()
}

fn accepts(id: &str, args: &Value) -> bool {
    accepts_version(id, "1.0", args)
}

#[test]
fn input_defaults_and_both_equipment_endpoints_remain_explicit() {
    assert!(accepts(
        "input.move",
        &json!({"direction":"up_right","durationMs":100})
    ));
    assert!(accepts(
        "input.press_binding_chord",
        &json!({"bindingIds":["I01","I02"],"durationMs":50})
    ));
    let mut panel = json!({"panel":"inventory","open":true});
    assert!(!accepts("ui.set_panel_open", &panel));
    panel["character"] = json!("sample");
    panel["expectedOpen"] = json!(false);
    assert!(accepts("ui.set_panel_open", &panel));
    let mut change = json!({"characterId":7, "container":"main", "bagSlot":9,
        "bagItemId":12345,"wornSlot":"top","wornItemId":null});
    assert!(accepts_version(
        "equipment.change_worn_item",
        "1.1",
        &change
    ));
    change["bagItemId"] = Value::Null;
    change["wornItemId"] = json!(12345);
    assert!(accepts_version(
        "equipment.change_worn_item",
        "1.1",
        &change
    ));
    for field in ["bagItemId", "wornItemId"] {
        let mut missing = change.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(!accepts_version(
            "equipment.change_worn_item",
            "1.1",
            &missing
        ));
    }
}

#[test]
fn training_inputs_keep_separate_reads_and_guarded_writes() {
    let visit = |mut params: Value| {
        params["character"] = json!("sample");
        params["visitId"] = json!(7);
        params
    };
    assert!(accepts("training.critical", &json!({})));
    assert!(!accepts("training.critical", &json!({"checked":true})));
    assert!(accepts(
        "training.set_critical",
        &visit(json!({"checked":false}))
    ));
    for input in [json!({"checked":1}), json!({"checked":true,"extra":0})] {
        assert!(!accepts("training.set_critical", &visit(input)));
    }
    for input in [json!({"percent":100,"index":0}), json!({"percent":0})] {
        assert!(accepts("training.select_health", &visit(input)));
    }
    for input in [
        json!({"percent":-1}),
        json!({"index":0}),
        json!({"percent":10,"index":null}),
        json!({"percent":10,"index":101}),
    ] {
        assert!(!accepts("training.select_health", &visit(input)));
    }
    assert!(accepts("training.monster", &json!({})));
    assert!(accepts(
        "training.select_monster",
        &visit(json!({"monsterId":56633}))
    ));
    for input in [json!({"active":true}), json!({"monsterId":56633,"index":7})] {
        assert!(!accepts("training.select_monster", &visit(input)));
    }
    assert!(accepts("training.skill_objects", &json!({"skillId":135})));
    for input in [
        json!({}),
        json!({"skillId":"135"}),
        json!({"skillId":135,"template":109117409}),
    ] {
        assert!(!accepts("training.skill_objects", &input));
    }
}
