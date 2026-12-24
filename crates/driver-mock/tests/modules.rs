use driver_api::{ActionEvidence, ActionPhase, ApiVersion, DriverResult, EventDemand};
use driver_dnf_core::DriverV1;
use driver_mock::MockDriver;
use serde_json::{json, Value};

const API: ApiVersion = ApiVersion { major: 1, minor: 2 };

fn query(driver: &mut impl DriverV1, id: &str, args: Value) -> DriverResult<Value> {
    driver.extension_for_api(
        "dnf.query",
        json!({"id":id,"contractVersion":"1.0","args":args}),
        API,
    )
}

fn inventory(driver: &mut impl DriverV1) -> DriverResult<Value> {
    query(driver, "ui.panel_state", json!({"panel":"inventory"}))
}

fn request(id: &str, args: Value) -> Value {
    json!({"kind":format!("dnf.{id}"),"contractVersion":"1.0","args":args})
}

fn select(driver: &mut impl DriverV1, name: &str) {
    driver
        .act(request("fixture.select_character", json!({"name":name})))
        .unwrap();
    driver.poll();
}

fn open(name: &str) -> Value {
    json!({"kind":"dnf.ui.set_panel_open","contractVersion":"1.0",
        "args":{"panel":"inventory","character":name,"expectedOpen":false,"open":true}})
}

#[test]
fn both_layouts_share_one_inventory_and_event_source_per_instance() {
    for mock in [MockDriver::default(), MockDriver::alternate()] {
        let mut driver = mock.with_modules();
        let alt = driver.info().driver == "mock-alt";
        let contracts = driver
            .extension_for_api("dnf.contracts", json!({"module":"ui"}), API)
            .unwrap();
        let entries = contracts["contracts"].as_array().unwrap();
        for id in [
            "ui.panel_state",
            "ui.set_panel_open",
            "ui.panel_opened",
            "ui.panel_closed",
        ] {
            assert_eq!(
                entries
                    .iter()
                    .filter(|e| e["id"] == id && e["implementation"] == "implemented")
                    .count(),
                1,
                "{id}"
            );
        }
        let action = driver
            .instance_action_capabilities()
            .iter()
            .find(|a| a.kind == "dnf.ui.set_panel_open")
            .unwrap();
        assert_eq!(action.evidence, ActionEvidence::Observed);
        assert_eq!(action.transport, "mock");
        assert!(inventory(&mut driver).is_err());
        select(&mut driver, "First");
        let before = inventory(&mut driver).unwrap();
        assert_eq!(before["value"], json!({"open":false,"windowRef":null}));
        assert_eq!(before["scope"], json!({"scene":"town","character":"First"}));
        assert_eq!(before["complete"], true);
        assert!(driver.poll().is_empty());

        let opening = open("First");
        driver.validate_action(&opening, API).unwrap();
        assert_eq!(driver.act(opening).unwrap().status, ActionPhase::Observed);
        let after = inventory(&mut driver).unwrap();
        let node = after["value"]["windowRef"].as_str().unwrap();
        assert_eq!(after["value"]["open"], true);
        assert_eq!(node.starts_with("storage/"), alt);
        let layout =
            query(&mut driver, "fixture.identity", json!({})).unwrap()["value"]["layout"].clone();
        let snapshot = query(&mut driver, "ui.xui_snapshot", json!({"layout":layout})).unwrap();
        assert_eq!(snapshot["value"]["nodes"][0]["node"]["id"], node);
        assert_eq!(
            driver.ui_read(node).unwrap().node.text.as_deref(),
            Some(if alt { "Storage" } else { "背包" })
        );
        assert_eq!(driver.tree(None).unwrap()[0].id, node);
        let events = driver.poll();
        let mut opened = events.iter().filter(|e| e.kind == "ui.panel_opened");
        assert_eq!(opened.next().unwrap().data["nodeId"], node);
        assert!(opened.next().is_none());

        driver
            .act(request(
                "ui.set_panel_open",
                json!({"panel":"inventory","open":false,"expectedOpen":true,"character":"First"}),
            ))
            .unwrap();
        assert_eq!(inventory(&mut driver).unwrap(), before);
        let events = driver.poll();
        let mut closed = events.iter().filter(|e| e.kind == "ui.panel_closed");
        assert_eq!(closed.next().unwrap().data["nodeId"], node);
        assert!(closed.next().is_none());
        assert!(driver.tree(Some(node)).is_err());
    }
}

#[test]
fn stale_or_blocked_panel_actions_do_not_modify_the_fixture() {
    let mut driver = MockDriver::default().with_modules();
    select(&mut driver, "Current");
    let mut stale = open("Current");
    stale["args"]["expectedOpen"] = json!(true);
    for request in [stale, open("Previous")] {
        assert!(driver.act(request).is_err());
        assert_eq!(inventory(&mut driver).unwrap()["value"]["open"], false);
        assert!(driver.poll().is_empty());
    }
    assert!(driver.extension("mock.open_modal", json!({})).is_err());
    assert!(!driver
        .extension_is_write(
            "dnf.query",
            &json!({"id":"fixture.identity","contractVersion":"1.0","args":{}}),
            API
        )
        .unwrap());
    assert!(query(&mut driver, "fixture.open_modal", json!({})).is_err());
    driver
        .act(request("fixture.open_modal", json!({})))
        .unwrap();
    assert!(driver.act(open("Current")).is_err());
    assert_eq!(inventory(&mut driver).unwrap()["value"]["open"], false);
}

#[test]
fn roster_reports_only_known_names_after_character_return() {
    let mut driver = MockDriver::alternate().with_modules();
    let initial = query(&mut driver, "character.roster", json!({})).unwrap();
    assert_eq!(initial["complete"], false);
    assert_eq!(initial["value"], json!({"page":0,"entries":[]}));
    select(&mut driver, "First");
    assert!(query(&mut driver, "character.roster", json!({})).is_err());
    driver
        .act(request("fixture.return_to_characters", json!({})))
        .unwrap();
    let page = query(&mut driver, "character.roster", json!({})).unwrap();
    assert_eq!(page["complete"], false);
    assert_eq!(page["value"]["page"], 0);
    assert_eq!(page["value"]["entries"][0]["name"], "First");
    assert_eq!(page["scope"]["scene"], "character_select");
    assert!(driver.act(open("First")).is_err());
    let target = |name: &str| {
        request(
            "character.select",
            json!({"page":0,"index":0,"key":0,"name":name}),
        )
    };
    assert!(driver.act(target("Missing")).is_err());
    let mut stale = target("First");
    stale["args"]["key"] = json!(1);
    assert!(driver.act(stale).is_err());
    driver.act(target("First")).unwrap();
    let back = |name: &str| {
        request(
            "character.return_to_selection",
            json!({"expectedCharacter":name}),
        )
    };
    assert!(driver.act(back("Missing")).is_err());
    assert_eq!(driver.state().unwrap()["character"], "First");
    assert_eq!(
        driver.act(back("First")).unwrap().status,
        ActionPhase::Dispatched
    );
    assert_eq!(driver.state().unwrap()["scene"], "character_select");
    select(&mut driver, "Second");
    assert!(driver.act(open("First")).is_err());
    assert_eq!(inventory(&mut driver).unwrap()["value"]["open"], false);
}

#[test]
fn only_implemented_contracts_have_a_route() {
    let mut driver = MockDriver::default().with_modules();
    let descriptor = driver
        .extension_for_api("dnf.contracts", json!({"module":"ui"}), API)
        .unwrap();
    let entries = descriptor["contracts"].as_array().unwrap();
    for (id, status) in [
        ("ui.window_roots", "not_implemented"),
        ("ui.menu_entries", "unsupported"),
    ] {
        let spec = entries.iter().find(|e| e["id"] == id).unwrap();
        assert_eq!(spec["implementation"], status);
        assert!(spec.get("binding").is_none());
        assert!(spec["evidence"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(query(&mut driver, id, json!({})).is_err());
    }
    assert!(!entries.iter().any(|e| e["id"] == "ui.popup_reported"));
}

#[test]
fn both_layouts_export_exact_driver_contracts() {
    for (mock, key) in [
        (MockDriver::default(), "DRIVER_TEST_MANIFEST"),
        (MockDriver::alternate(), "DRIVER_TEST_ALT_MANIFEST"),
    ] {
        let mut d = mock.with_modules();
        let mut catalog = d
            .extension_for_api("dnf.contracts", json!({}), API)
            .unwrap();
        assert!(d.diagnostics().is_empty(), "{:?}", d.diagnostics());
        let rows = catalog["contracts"].as_array().unwrap();
        for row in rows {
            assert_ne!(row["assembly"], "failed", "{row}");
            if row["implementation"] == "implemented" {
                assert_eq!(row["assembly"], "bound", "{row}");
                assert_eq!(row["agentApi"], json!(["1.2"]));
            } else {
                assert!(row.get("binding").is_none(), "{row}");
            }
        }
        for (kind, expected) in [("query", 8), ("action", 51), ("event", 7)] {
            assert_eq!(
                rows.iter()
                    .filter(|r| r["type"] == kind && r["assembly"] == "bound")
                    .count(),
                expected,
                "{kind}"
            );
        }
        let local: Value = serde_json::from_str(include_str!("../contracts/fixture.json")).unwrap();
        for fixture in local["contracts"].as_array().unwrap() {
            let matches = rows
                .iter()
                .filter(|row| row["id"] == fixture["id"] && row["assembly"] == "bound")
                .collect::<Vec<_>>();
            assert_eq!(matches.len(), 1, "{}", fixture["id"]);
            assert_eq!(matches[0]["params"], fixture["params"]);
        }
        let info = d.info();
        assert_eq!(
            info.extensions
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            ["dnf.contracts", "dnf.query"]
        );
        for flag in [
            "act.dnf.ui.click.guard_inventory_generation",
            "act.dnf.input.move.diagonal",
            "act.dnf.input.move.run_observed",
        ] {
            assert!(info.capabilities.iter().any(|c| c == flag), "{flag}");
            assert!(d.capability_supported(flag, API));
            assert!(!d.capability_supported(flag, ApiVersion::V1));
        }
        let mut discovery = json!(info);
        let actions = d.instance_action_capabilities();
        assert_eq!(actions.len(), 51);
        for cap in actions {
            assert!(cap.kind.starts_with("dnf."));
            assert!(info.capabilities.contains(&format!("act.{}", cap.kind)));
            assert_eq!(cap.transport, "mock");
            assert!(d.capability_supported(&format!("act.{}", cap.kind), API));
        }
        let events = d.instance_event_kinds();
        assert_eq!(events.len(), 48);
        assert_eq!(
            events
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            48
        );
        for kind in events {
            assert!(!d.event_scenes(kind).is_empty(), "{kind}");
        }
        for kind in [
            "inventory.slot_changed",
            "equipment.changed",
            "avatar.slot_changed",
            "skill.binding_changed",
            "actor.movement_stopped",
            "ui.modal_opened",
            "ui.modal_closed",
        ] {
            assert_eq!(d.event_scenes(kind), &["town", "dungeon"], "{kind}");
        }
        assert_eq!(d.event_scenes("equipment.repair_confirmed"), &["town"]);
        assert_eq!(d.event_scenes("inventory.pickup_confirmed"), &["dungeon"]);
        assert_eq!(d.panels().len(), 4);
        assert_eq!(d.ui_read_capabilities().len(), 12);
        assert_eq!(d.close_action(), Some(("dnf.ui.close_client", "1.0")));
        if let Some(file) = std::env::var_os(key) {
            discovery["actionCapabilities"] = json!(actions);
            discovery["panels"] = json!(d.panels());
            discovery["uiReadCapabilities"] = json!(d.ui_read_capabilities());
            // Include driver-owned kinds only. The Agent API adds subscription support
            // during negotiation and the CLI derives namedEvents from that handshake.
            let caps = discovery["capabilities"].as_array_mut().unwrap();
            if API.minor > 0 {
                caps.push(json!("events.subscribe"));
            }
            let named = caps.iter().any(|cap| cap == "events.subscribe");
            discovery["namedEvents"] = json!(named);
            let mut kinds: Vec<_> = events
                .iter()
                .copied()
                .filter(|kind| d.capability_supported(kind, API))
                .collect();
            kinds.sort_unstable();
            discovery["eventKinds"] = json!(kinds);
            let capabilities:Vec<_>=kinds.into_iter().map(|kind|{
                let mut entry=json!({"kind":kind,"category":d.event_category(kind),"scenes":d.event_scenes(kind)});
                if d.event_is_sample(kind) {
                    entry["delivery"]=json!("sample");
                    if d.source_interval_supported(kind) {
                        // Keep in sync with automation_runtime::MAX_SOURCE_INTERVAL_MS.
                        entry["sourceIntervalMs"]=json!({"minimum":1,"maximum":60_000});
                    }
                }
                entry
            }).collect();
            discovery["eventCapabilities"] = json!(capabilities);
            let (kind, version) = d.close_action().unwrap();
            discovery["closeAction"] = json!({"kind":kind,"contractVersion":version});
            catalog["discovery"] = discovery;
            std::fs::write(file, serde_json::to_vec_pretty(&catalog).unwrap()).unwrap();
        }
    }
}

#[test]
fn former_writes_and_unregistered_queries_never_reach_the_instance() {
    let mut bare = MockDriver::default();
    let mut driver = MockDriver::default().with_modules();
    let before = driver.state().unwrap();
    for name in [
        "move",
        "stop_move",
        "cast",
        "cast_skill",
        "close",
        "select_character",
        "return_to_character_selection",
        "click",
        "key",
        "press_key",
        "press_binding",
        "use_item_shortcut",
        "retry_dungeon",
        "return_to_dungeon_selection",
        "select_dungeon",
        "enter_selected_dungeon",
        "return_to_town",
        "set_panel_open",
        "set_text",
        "select_entry",
        "select_entry_text",
        "set_entry_selected",
        "set_checked",
        "set_value",
    ] {
        let old = json!({"kind":name,"name":"Foreign","direction":"right","durationMs":100});
        assert!(bare.validate_action(&old, API).is_err());
        assert!(bare.act(old.clone()).is_err());
        assert!(driver.validate_action(&old, API).is_err());
        assert!(driver.act(old).is_err());
        assert!(driver.act(request(name, json!({}))).is_err());
    }
    for name in [
        "mock.identity",
        "mock.return_to_characters",
        "mock.equip",
        "mock.equip_avatar",
        "mock.duplicate_weapon_template",
        "mock.consumable_operation",
        "mock.repair_weapon",
        "mock.set_sort_lock",
        "mock.set_stack_count",
        "mock.redistribute_stack",
        "mock.relocate_bag_equipment",
        "mock.pet_inventory",
        "mock.consume_pet_food",
        "mock.set_skill_slot",
        "mock.set_skill_binding",
        "mock.set_skill_level",
        "mock.learned_skills",
        "mock.set_skill_points",
        "mock.manual_cast",
        "mock.open_settings",
        "mock.open_combo",
        "mock.open_list",
        "mock.open_edit",
        "mock.open_modal",
        "mock.navigation",
        "mock.clear_dungeon",
        "mock.update_room_enemy",
        "mock.set_vital",
        "legacy.dungeon_map",
        "legacy.dungeon_room_enemies",
        "mock_alt.storage_state",
        "xui.snapshot/1",
    ] {
        assert!(bare.extension(name, json!({})).is_err());
        assert!(driver.extension(name, json!({})).is_err());
        assert!(query(&mut driver, name, json!({})).is_err());
    }
    let select = request("fixture.select_character", json!({"name":"A"}));
    for api in [
        ApiVersion::V1,
        ApiVersion { major: 1, minor: 1 },
        ApiVersion { major: 1, minor: 3 },
        ApiVersion { major: 2, minor: 2 },
    ] {
        assert_eq!(
            driver.validate_action(&select, api).unwrap_err().code,
            "INCOMPATIBLE_API"
        );
        assert!(driver
            .extension_for_api("dnf.contracts", json!({}), api)
            .is_err());
    }
    for action in [
        json!({"kind":"dnf.fixture.select_character","name":"A"}),
        json!({"kind":"dnf.fixture.select_character","contractVersion":"1.1","args":{"name":"A"}}),
        request(
            "fixture.select_character",
            json!({"name":"A","unexpected":true}),
        ),
        request("fixture.identity", json!({})),
        request(
            "ui.close_client",
            json!({"pid":std::process::id(),"confirm":false}),
        ),
        request(
            "ui.close_client",
            json!({"pid":std::process::id()+1,"confirm":true}),
        ),
    ] {
        assert!(driver.validate_action(&action, API).is_err());
        assert!(driver.act(action).is_err());
    }
    let close = request(
        "ui.close_client",
        json!({"pid":std::process::id(),"confirm":true}),
    );
    driver.validate_action(&close, API).unwrap();
    assert_eq!(driver.state().unwrap(), before);
}

#[test]
fn explicit_position_demand_filters_owner_and_releases_last_schedule() {
    struct Demand(Vec<Value>);
    const KIND: &str = "town.position_sampled";
    impl EventDemand for Demand {
        fn targets(&self, kind: &str) -> Vec<&Value> {
            assert_eq!(kind, KIND);
            self.0.iter().collect()
        }
        fn source_interval_ms(&self, kind: &str, _: &Value) -> Option<u64> {
            assert_eq!(kind, KIND);
            Some(60000)
        }
    }
    let mut d = MockDriver::default().with_modules();
    select(&mut d, "First");
    assert!(d.event_is_sample(KIND));
    assert!(d.source_interval_supported(KIND));
    assert!(!d.event_filter_allowed(KIND, None));
    assert!(!d.event_filter_allowed(KIND, Some(&json!({}))));
    let first = json!({"character":"First"});
    assert!(d.event_filter_allowed(KIND, Some(&first)));
    assert!(d.poll().is_empty());
    assert!(d
        .poll_with_demand(&Demand(vec![json!({"character":"Second"})]))
        .is_empty());
    let both = Demand(vec![first.clone(), first, json!({"character":"Second"})]);
    let events = d.poll_with_demand(&both);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, KIND);
    assert_eq!(events[0].data["character"], "First");
    assert_eq!(events[0].data["position"], d.state().unwrap()["position"]);
    assert!(d.poll_with_demand(&both).is_empty());
    assert!(d.poll().is_empty());
    assert!(d.poll().is_empty());
    assert_eq!(d.poll_with_demand(&both).len(), 1);
    d.act(request("fixture.navigation", json!({"scene":"dungeon"})))
        .unwrap();
    d.poll();
    assert!(d.poll_with_demand(&both).is_empty());
}
