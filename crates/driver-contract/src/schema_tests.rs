use super::*;
use serde_json::json;

fn input(field: Value) -> Value {
    json!({"params":{"type":"object","additionalProperties":false,"required":["target"],
        "properties":{"target":field}}})
}

#[test]
fn nested_arguments_are_closed_and_checked_before_dispatch() {
    let spec = input(json!({
        "type":"object","required":["name","items"],"additionalProperties":false,
        "properties":{
            "name":{"type":"string","minLength":1,"maxLength":2},
            "items":{"type":"array","minItems":1,"maxItems":2,
                "items":{"type":"object","required":["slot","state"],"additionalProperties":false,
                    "properties":{"slot":{"type":"integer","minimum":0,"maximum":40},
                        "state":{"type":["string","null"],"enum":["new","old",null]}}}}
        }
    }));
    let valid = json!({"target":{"name":"甲乙","items":[{"slot":40,"state":null},{"slot":0,"state":"new"}]}});
    assert_eq!(validate(&spec, &valid), Ok(()));
    for (key, value) in [
        ("name", json!("甲乙丙")),
        ("items", json!([])),
        ("items", json!([{"slot":1,"state":"other"}])),
        ("items", json!([{"slot":1,"state":"old","extra":true}])),
        ("items", json!([{"slot":-1,"state":null}])),
        (
            "items",
            json!([{"slot":0,"state":null},{"slot":1,"state":"old"},{"slot":2,"state":"new"}]),
        ),
        ("items", json!([{"slot":0}])),
    ] {
        let mut bad = valid.clone();
        bad["target"][key] = value;
        assert_eq!(
            validate(&spec, &bad),
            Err(Invalid::Argument("target".into()))
        );
    }
    assert_eq!(
        validate(&spec, &json!({})),
        Err(Invalid::Missing("target".into()))
    );
    let mut bad = valid;
    bad["extra"] = Value::Null;
    assert_eq!(
        validate(&spec, &bad),
        Err(Invalid::Argument("extra".into()))
    );
}

#[test]
fn malformed_or_unrecognized_rules_cannot_be_advertised() {
    for field in [
        json!({"type":"array"}),
        json!({"type":"array","items":{"type":"integer","multipleOf":3}}),
        json!({"type":"object","properties":{}}),
        json!({"type":"object","additionalProperties":false,"properties":{},"required":["x"]}),
        json!({"type":"string","minLength":3,"maxLength":1}),
        json!({"type":["integer","boolean"]}),
        json!({"type":"integer","minimum":1.2}),
        json!({"type":"boolean","maximum":1}),
        json!({"type":"integer","enum":[1,"one"]}),
        json!({"type":"integer","const":false}),
        json!({"type":"number","minimum":1,"maximum":0.5}),
        json!({"type":"string","pattern":"x"}),
    ] {
        assert_eq!(validate(&input(field), &json!({})), Err(Invalid::Schema));
    }
    let mut root = input(json!({"type":"boolean"}));
    root["params"]["const"] = json!({"target":true});
    assert!(validate(&root, &json!({"target":false})).is_err());
    assert!(validate(&root, &json!({"target":true})).is_ok());
    root["options"]["limits"] = json!({"target":{"misspelled":true}});
    assert!(!supported(&root));
    let mut deep = json!({"type":"string"});
    for _ in 0..=MAX_DEPTH {
        deep = json!({"type":"array","items":deep});
    }
    assert!(!supported(&input(deep)));
}

#[test]
fn object_counts_and_nullable_field_limits_do_not_erase_guards() {
    let mut spec = input(json!({"type":["string","null"],"minLength":1}));
    spec["params"]["properties"]["cost"] = json!({"type":"number","minimum":0});
    spec["params"]["maxProperties"] = json!(1);
    assert_eq!(validate(&spec, &json!({"target":null})), Ok(()));
    assert!(validate(&spec, &json!({"target":null,"cost":1})).is_err());
    spec["options"]["limits"] = json!({"target":{"type":"string"}});
    assert_eq!(
        validate(&spec, &json!({"target":null})),
        Err(Invalid::Limit("target".into()))
    );
    spec["options"]["limits"] = json!({"cost":{"type":"null"}});
    assert!(!supported(&spec));
    assert!(!valid_result(
        &json!({"result":{"properties":{"entry":{"required":["key"]}}}}),
        &json!({"entry":null})
    ));
}

#[test]
fn numeric_limits_preserve_unsigned_and_fractional_bounds() {
    let n = 9_007_199_254_740_993_u64;
    let mut spec = input(json!({"type":"integer","minimum":-1,"maximum":u64::MAX}));
    spec["options"]["limits"] = json!({"target":{"minimum":n,"maximum":u64::MAX-1}});
    assert_eq!(validate(&spec, &json!({"target":n})), Ok(()));
    for bad in [n - 1, u64::MAX] {
        assert_eq!(
            validate(&spec, &json!({"target":bad})),
            Err(Invalid::Limit("target".into()))
        );
    }
    assert!(validate(&spec, &json!({"target":1.5})).is_err());
    let field = json!({"type":["null","number"],"minimum":-1.25,"maximum":2});
    for n in [json!(-1.25), json!(-1), json!(2), Value::Null] {
        assert!(valid_field(&field, &n));
    }
    for n in [json!(-2), json!(-1.26), json!(2.01)] {
        assert!(!valid_field(&field, &n));
    }
    let choice = json!({"type":"number","enum":[n,1]});
    assert!(valid_field(&choice, &json!(1.0)));
    assert!(!valid_field(&choice, &json!(9007199254740992.0)));
}

#[test]
fn incomplete_samples_still_enforce_nested_types_and_allow_additive_fields() {
    let spec = json!({"result":{"type":"object","properties":{
        "value":{"required":["slots"],"properties":{
            "slots":{"type":"array","items":{"type":"object","required":["slot","id"],"properties":{
                "slot":{"type":"integer"},"id":{"type":["string","null"]}}}}
        }}
    }}});
    let mut sample = json!({"value":{"slots":[{"slot":1,"id":null,"newField":true}]},"scope":{},"complete":false});
    assert!(valid_sample(&spec, &sample));
    sample["value"]["slots"][0]["id"] = json!(23);
    assert!(!valid_sample(&spec, &sample));
    sample["value"]["slots"] = json!([]);
    assert!(valid_sample(&spec, &sample));
    sample["value"] = json!({});
    assert!(!valid_sample(&spec, &sample));
    assert!(valid_sample(&json!({}), &sample));
    sample["complete"] = json!(1);
    assert!(!valid_sample(&json!({}), &sample));
}

#[test]
fn compatible_params_ignores_documentation_not_new_inputs() {
    let first = input(json!({"type":"array","items":{"type":"string","enum":["x","y"]}}));
    let mut second = first["params"].clone();
    second["description"] = json!("documentation");
    second["properties"]["target"]["items"]["description"] = json!("new wording");
    second["properties"]["target"]["items"]["enum"] = json!(["y", "x"]);
    assert!(compatible_params(&first["params"], &second));
    second["properties"]["description"] = json!({"type":"string"});
    assert!(!compatible_params(&first["params"], &second));
    let open = json!({"type":"object"});
    assert!(compatible_params(&open, &open));
    assert!(!compatible_params(
        &open,
        &json!({"type":"object","properties":{"name":{"type":"string"}}})
    ));
}

#[test]
fn compatible_result_allows_only_ignorable_open_nested_output_changes() {
    let old = json!({"type":"object","required":["rows","id"],"properties":{
        "id":{"type":"integer","minimum":1},
        "rows":{"type":"array","maxItems":5,"items":{"type":"object","properties":{
            "description":{"type":["string","null"],"enum":["a","b",null]},
            "enabled":{"type":"boolean","const":true}
        }}}
    }});
    let mut new = old.clone();
    new["required"] = json!(["id", "rows"]);
    new["description"] = json!("more precise documentation");
    new["properties"]["extra"] = json!({"type":"number"});
    let row = &mut new["properties"]["rows"]["items"];
    row["additionalProperties"] = json!(true);
    row["properties"]["description"] =
        json!({"type":["null","string"],"enum":[null,"b","a"],"description":"label"});
    row["properties"]["optional"] = json!({"type":"array","items":{"type":"integer"}});
    assert!(compatible_result(&old, &new));
    assert!(!compatible_result(&new, &old));
    for (path, field) in [
        ("/required", json!(["rows"])),
        ("/required", json!(["rows", "id", "extra"])),
        ("/properties/id/minimum", json!(0)),
        ("/properties/id/type", json!("number")),
        ("/properties/rows/maxItems", json!(6)),
        ("/properties/rows/items/additionalProperties", json!(false)),
        (
            "/properties/rows/items/properties/description/enum",
            json!(["a", "b", "c", null]),
        ),
        (
            "/properties/rows/items/properties/enabled/const",
            json!(false),
        ),
        (
            "/properties/rows/items/properties/optional",
            json!({"type":"array","items":{"invalid":true}}),
        ),
    ] {
        let mut changed = new.clone();
        *changed.pointer_mut(path).unwrap() = field;
        assert!(!compatible_result(&old, &changed), "{path}");
    }
    let mut changed = new;
    changed["properties"]["rows"]["items"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("description");
    assert!(!compatible_result(&old, &changed));
}

#[test]
fn compatible_result_preserves_closed_objects_and_typed_required_fields() {
    let closed = json!({"type":"object","additionalProperties":false,"properties":{}});
    let mut extra = closed.clone();
    extra["properties"]["optional"] = json!({"type":"integer"});
    assert!(!compatible_result(&closed, &extra));
    assert!(!compatible_result(&closed, &json!({"type":"object"})));
    assert!(compatible_result(&closed, &closed));
    let sparse = json!({"type":"object","required":["id"]});
    let mut typed = sparse.clone();
    typed["properties"]["id"] = json!({"type":"string"});
    assert!(!compatible_result(&sparse, &typed));
    assert!(!compatible_result(&Value::Null, &Value::Null));
    let literal = json!({"type":"object","const":{"description":"A"}});
    let mut edited = literal.clone();
    edited["const"]["description"] = json!("B");
    assert!(!compatible_result(&literal, &edited));
}

#[test]
fn typed_event_results_require_all_stated_fields() {
    let spec = json!({"result":{"type":"object","required":["label"],"properties":{
        "label":{"type":"string","const":"open"},"version":{"type":"integer","minimum":0}
    }}});
    assert!(valid_result(&spec, &json!({"label":"open","future":true})));
    assert!(!valid_result(&spec, &json!({"label":"close"})));
    assert!(!valid_result(&spec, &json!({"label":"open","version":-1})));
    assert!(!valid_result(&spec, &json!({})));
    assert!(!supported_result(
        &json!({"result":{"type":"object","properties":{"bad":{"pattern":"x"}}}})
    ));
    assert!(!supported_result(&json!({})));
    assert!(!valid_result(
        &json!({"result":{"type":"object","additionalProperties":false}}),
        &json!({"x":0})
    ));
}
