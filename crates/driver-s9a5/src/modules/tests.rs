use super::*;

fn instance(available: bool) -> ModuleDriver<S9a5Driver> {
    let mut d = S9a5Driver::new(Default::default(), None);
    d.native_override = Some(available);
    let driver = assemble(d);
    assert!(
        driver.diagnostics().is_empty(),
        "{:?}",
        driver.diagnostics()
    );
    driver
}

#[test]
fn s9a5_registration_is_instance_local() {
    let mut disabled = instance(false);
    let mut enabled = instance(true);
    let catalog = enabled.extension("dnf.contracts", json!({})).unwrap();
    let unsupported = disabled.extension("dnf.contracts", json!({})).unwrap();
    assert_ne!(catalog, unsupported);
    assert_eq!(enabled.close_action(), Some((CLOSE.kind, "1.0")));
}

const API: ApiVersion = ApiVersion { major: 1, minor: 2 };

fn baseline() -> Value {
    serde_json::from_str(include_str!("../../tests/coverage.json")).unwrap()
}

fn request(id: &str, args: Value) -> Value {
    json!({"kind":format!("dnf.{id}"),"contractVersion":"1.0","args":args})
}

#[test]
fn s9a5_independent_coverage_matches_bound_contracts_in_both_directions() {
    use std::collections::BTreeSet;
    let baseline = baseline();
    let mut driver = instance(true);
    let catalog = driver.extension("dnf.contracts", json!({})).unwrap();
    let mut expected = BTreeSet::new();
    for mappings in ["actions", "extensions"].map(|k| baseline[k].as_object().unwrap()) {
        for entry in mappings.values().chain([&baseline["additional"]]) {
            for token in entry.as_str().unwrap().split_whitespace() {
                if matches!(token, "retired" | "action.status" | "stop_action")
                    || token.starts_with("dungeon.test_")
                {
                    continue;
                }
                let (kind, id) = token
                    .strip_prefix('?')
                    .map_or(("action", token), |name| ("query", name));
                let (id, version) = id.split_once('@').unwrap_or((id, "1.0"));
                expected.insert((kind, id, version));
            }
        }
    }
    let mut actual = BTreeSet::new();
    for row in catalog["contracts"].as_array().unwrap() {
        let id = row["id"].as_str().unwrap();
        assert!(!id.starts_with("dungeon.test_"));
        assert_ne!(row["assembly"], "failed", "{id}: {:?}", row["diagnostic"]);
        if row["assembly"] != "bound" {
            continue;
        }
        let kind = row["type"].as_str().unwrap();
        let version = row["contractVersion"].as_str().unwrap();
        assert!(actual.insert((kind, id, version)), "duplicate {id}");
        if id == "input.key_bindings" {
            assert_eq!(
                row["options"]["limits"]["logicalIds"]["maxItems"],
                keyboard::KEY_COUNT
            );
        }
        if kind == "action" {
            assert_eq!(row["binding"]["kind"], format!("dnf.{id}"));
            assert!(driver
                .instance_action_capabilities()
                .iter()
                .any(|a| a.kind == row["binding"]["kind"]));
        } else {
            assert_eq!(row["binding"]["name"], "dnf.query");
        }
    }
    assert!(
        expected == actual,
        "mismatch: {:?}",
        expected.symmetric_difference(&actual).collect::<Vec<_>>()
    );
    assert_eq!(
        actual.iter().filter(|(ty, _, _)| *ty == "query").count(),
        33
    );
    assert_eq!(driver.instance_action_capabilities().len(), 42);
    let info = driver.info();
    assert_eq!(info.api, DRIVER_API_VERSION);
    assert_eq!(
        info.extensions
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["dnf.contracts", "dnf.query"]
    );
    assert!(info
        .capabilities
        .iter()
        .filter(|n| n.starts_with("act."))
        .all(|n| n.starts_with("act.dnf.")));
    assert!(!driver.capability_supported("dnf.query", ApiVersion { major: 1, minor: 1 }));
    export_profile("DRIVER_TEST_MANIFEST", &driver, catalog);
}

// Only test artifacts carry discovery alongside the unmodified contract rows.
// This allows the CLI to exercise its real compatibility checks offline.
pub(super) fn export_profile(key: &str, driver: &ModuleDriver<S9a5Driver>, mut catalog: Value) {
    if let Some(file) = std::env::var_os(key) {
        let mut discovery = json!(driver.info());
        let actions = driver
            .instance_action_capabilities()
            .iter()
            .filter(|a| driver.capability_supported(&format!("act.{}", a.kind), API))
            .collect::<Vec<_>>();
        discovery["actionCapabilities"] = json!(actions);
        catalog["discovery"] = discovery;
        std::fs::write(file, serde_json::to_vec_pretty(&catalog).unwrap()).unwrap();
    }
}

#[test]
fn s9a5_all_former_routes_fail_even_when_called_directly() {
    let mut driver = instance(true);
    let mut client = S9a5Driver::new(Default::default(), None);
    let baseline = baseline();
    let extensions = baseline["extensions"].as_object().unwrap();
    let actions = baseline["actions"].as_object().unwrap();
    assert_eq!(extensions.len(), 42);
    assert_eq!(actions.len(), 11);
    for kind in actions.keys() {
        let old = json!({"kind":kind});
        assert!(client.validate_action(&old, API).is_err());
        assert!(client.act(old.clone()).is_err());
        assert!(driver.validate_action(&old, API).is_err());
        assert!(driver.defer_action(&old).is_none());
        assert!(driver.act(old).is_err());
    }
    for name in extensions.keys() {
        let legacy = format!("s9a5.{name}");
        let args = if name == "town_travel" {
            json!({"destination":"west_coast_gate"})
        } else {
            json!({})
        };
        assert!(client.extension(&legacy, args.clone()).is_err());
        assert!(driver
            .extension_for_api(&legacy, args.clone(), API)
            .is_err());
        assert!(driver
            .extension(
                "dnf.query",
                json!({"id":legacy,"contractVersion":"1.0","args":args})
            )
            .is_err());
        assert!(driver.act(request(name, json!({}))).is_err());
    }
    assert!(driver
        .extension("dnf.contracts", json!({"action":"close"}))
        .is_err());
    assert!(driver
        .extension_for_api(
            "dnf.contracts",
            json!({}),
            ApiVersion { major: 1, minor: 1 }
        )
        .is_err());
    assert!(client.input.is_none() && !client.room.running() && !client.closing);
}

#[test]
fn s9a5_scopes_do_not_admit_old_selectors_or_implicit_confirmations() {
    let mut driver = instance(true);
    let oversized = json!({"id":"input.key_bindings","contractVersion":"1.0",
        "args":{"logicalIds":vec![0;keyboard::KEY_COUNT+1]}});
    assert_eq!(
        driver.extension("dnf.query", oversized).unwrap_err().code,
        "missing_option"
    );
    let valid = |id: &str, args: Value| driver.validate_action(&request(id, args), API).is_ok();
    for name in ["ESC", "space", "q", "2", "RIGHT"] {
        assert!(valid("input.tap_key", json!({"key":name})));
    }
    for name in ["", "F1", "CTRL+O"] {
        assert!(!valid("input.tap_key", json!({"key":name})));
    }
    for (key, ms, accept) in [
        (0, 1, true),
        (133, 2000, true),
        (134, 80, false),
        (3, 2001, false),
        (0, 0, false),
    ] {
        assert_eq!(
            valid(
                "input.press_key",
                json!({"engineKeyIndex":key,"durationMs":ms})
            ),
            accept
        );
    }
    for dir in ["up", "down", "left", "right"] {
        assert!(valid(
            "input.move",
            json!({"direction":dir,"durationMs":2000})
        ));
        assert!(valid(
            "town.walk_direction",
            json!({"direction":dir,"durationMs":1})
        ));
    }
    assert!(!valid(
        "input.move",
        json!({"direction":"up_left","durationMs":1})
    ));
    assert!(!valid(
        "input.move",
        json!({"direction":"right","durationMs":200,"gait":"run"})
    ));
    for (pair, gait, lead, accepted) in [
        (["I02", "I15"], "walk", 0, true),
        (["I02", "K10"], "run", 1, true),
        (["I04", "K11"], "run", 0, false),
        (["I01", "I15"], "run", 3, false),
        (["I10", "I10"], "walk", 0, false),
        (["Z20", "I11"], "walk", 0, false),
    ] {
        assert_eq!(
            valid(
                "input.press_binding_chord",
                json!({"bindingIds":pair,"durationMs":80,"leadFrames":lead,"gait":gait})
            ),
            accepted
        );
    }
    assert!(valid(
        "ui.close_client",
        json!({"pid":std::process::id(),"confirm":true})
    ));
    assert!(!valid(
        "ui.close_client",
        json!({"pid":std::process::id(),"confirm":false})
    ));
    assert!(!valid(
        "ui.close_client",
        json!({"pid":std::process::id()+1,"confirm":true})
    ));
    for selector in [
        "action", "step", "op", "button", "kill", "direct", "cancel", "unknown",
    ] {
        let mut call = request("input.tap_key", json!({"key":"ESC"}));
        call["args"][selector] = json!(true);
        assert!(driver.validate_action(&call, API).is_err());
        assert!(driver.defer_action(&call).unwrap().is_err());
        assert!(driver.act(call).is_err());
        let mut args = json!({});
        args[selector] = json!("write");
        assert!(driver
            .extension(
                "dnf.query",
                json!({"id":"input.key_bindings","contractVersion":"1.0","args":args})
            )
            .is_err());
    }
}

#[test]
fn s9a5_control_scope_tracks_reentry_modals_and_actor_but_ignores_movement() {
    let driver = instance(false);
    let sample = json!({"scene":"dungeon","modal":"unknown","character":"QA",
        "position":{"x":7,"y":9},"details":{"actor_ref":"one","map_index":2,
        "dungeon_entry":{"dungeonId":17},"dungeon_room_cell":{"x":2,"y":3},
        "dungeon_run_id":9,"dungeon_room_visit_id":11,"control_epoch":15,
        "dungeon_room_ready":true,"logged_popups":[],"cinematic":false}});
    let scope = driver.control_scope(&sample);
    let mut moved = sample.clone();
    moved["position"]["x"] = json!(9);
    assert_eq!(driver.control_scope(&moved), scope);
    for field in sample["details"].as_object().unwrap().keys() {
        let mut changed = sample.clone();
        changed["details"][field] = Value::Null;
        assert_ne!(driver.control_scope(&changed), scope, "{field}");
    }
    assert!(driver.guard_queued_actions());
}

#[test]
fn s9a5_same_frame_uses_three_distinct_panels_and_bounded_slot_sets() {
    let mut queries = baseline()["panels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n.as_str().unwrap().to_owned(), vec!["1".into()]))
        .collect::<Vec<_>>();
    assert_eq!(panel_queries(&queries).unwrap().len(), 3);
    queries.push(queries[0].clone());
    assert!(panel_queries(&queries).is_err());
    assert!(panel_queries(&queries[1..]).is_ok());
    queries.pop();
    queries[1].1 = vec!["1".into(); 33];
    assert!(panel_queries(&queries).is_err());
    assert!(panel_queries(&[]).is_err());
    assert!(panel_queries(&[("unknown".into(), vec![])]).is_err());
}

#[test]
fn s9a5_state_samples_world_only_for_known_scenes_and_preserves_unknown_origins() {
    for (scene, entered, training, count) in [
        (None, false, false, 0),
        (Some("character_select"), false, false, 0),
        (Some("dungeon_select"), false, false, 0),
        (Some("town"), false, false, 1),
        (Some("dungeon_loading"), false, false, 0),
        (Some("dungeon_loading"), false, true, 1),
        (Some("dungeon_loading"), true, false, 1),
        (Some("dungeon_loading"), true, true, 1),
    ] {
        let mut calls = 0;
        let _ = world_scene(scene, entered, training).map(|_| calls += 1);
        assert_eq!(calls, count);
    }
    let mut driver = instance(false);
    let (state, origins) = driver.state_with_sample_times(None).unwrap();
    assert_eq!(state["scene"], "unknown");
    assert!(origins
        .keys()
        .all(|key| state.pointer(key).is_some_and(|value| !value.is_null())));
    for missing in [
        "/position",
        "/position/x",
        "/position/y",
        "/scene",
        "/details/character_roster_ready",
    ] {
        assert!(!origins.contains_key(missing));
    }
    assert!(origins.contains_key("/details/client_window/quietStartupState"));
}
