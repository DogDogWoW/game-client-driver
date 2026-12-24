use super::*;
use driver_dnf_core::ModuleDriver;

type Instance = ModuleDriver<MockDriver>;

fn request(id: &str, args: Value) -> Value {
    json!({"kind":format!("dnf.{id}"),"contractVersion":"1.0","args":args})
}

fn write(d: &mut Instance, id: &str, args: Value) -> ActionOutcome {
    d.act(request(id, args))
        .unwrap_or_else(|e| panic!("{id}: {e}"))
}

fn query(d: &mut Instance, id: &str, args: Value) -> Value {
    d.extension(
        "dnf.query",
        json!({"id":id,"contractVersion":"1.0","args":args}),
    )
    .unwrap_or_else(|e| panic!("{id}: {e}"))
}

fn select(d: &mut Instance, name: &str) {
    write(d, "fixture.select_character", json!({"name":name}));
}

#[test]
fn state_keeps_the_full_snapshot_and_one_sample_time() {
    for d in [MockDriver::default(), MockDriver::alternate()] {
        let original = d.snapshot(Instant::now());
        assert_eq!(state_value(original.clone()), json!(original));
        let mut instance = d.with_modules();
        select(&mut instance, "Fixture");
        write(
            &mut instance,
            "fixture.navigation",
            json!({"scene":"dungeon"}),
        );
        let (state, times) = instance.state_with_sample_times(None).unwrap();
        assert_eq!(state, instance.state().unwrap());
        assert_eq!(state["scene"], "dungeon");
        for key in [
            "control_epoch",
            "inventory_generation",
            "dungeon_room_visit_id",
        ] {
            assert!(state["details"][key].is_u64(), "{key}");
        }
        assert!(!times.is_empty());
        assert!(times.values().all(|t| Some(t) == times.values().next()));
    }
}

#[test]
fn return_to_town_requires_the_cleared_run_and_preserves_its_events() {
    let mut driver = MockDriver::default().with_modules();
    select(&mut driver, "Fixture");
    let command = |id| request("settlement.return_for_run", json!({"expectedRunId":id}));
    let request = command(1);
    assert_eq!(driver.act(request.clone()).unwrap_err().code, "wrong_scene");
    write(
        &mut driver,
        "fixture.navigation",
        json!({"scene":"dungeon"}),
    );
    assert_eq!(
        driver.act(request.clone()).unwrap_err().code,
        "dungeon_not_cleared"
    );
    write(&mut driver, "fixture.clear_dungeon", json!({}));
    let enemies = query(
        &mut driver,
        "combat.room_enemies",
        json!({"expectedRunId":1,"expectedMapIndex":900,"expectedVisitId":1}),
    )["value"]
        .clone();
    assert_eq!(enemies["aliveCount"], 0);
    assert_eq!(enemies["enemies"][0]["status"], "dead");
    assert_eq!(enemies["enemies"][0]["settlement"], "unknown");
    assert_eq!(driver.act(command(2)).unwrap_err().code, "run_mismatch");
    let modal = write(&mut driver, "fixture.open_modal", json!({})).detail["nodeId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(driver.act(request.clone()).unwrap_err().code, "modal_open");
    write(
        &mut driver,
        "ui.click",
        json!({"node":format!("{modal}/confirm")}),
    );
    driver.poll();
    let outcome = driver.act(request).unwrap();
    assert_eq!(outcome.status, ActionPhase::Dispatched);
    assert_eq!(outcome.detail["runId"], 1);
    let events = driver.poll();
    assert_eq!(events.len(), 2);
    for (event, (kind, scene)) in events.iter().zip([
        ("scene.dungeon_exited", "town_loading"),
        ("scene.dungeon_returned", "town"),
    ]) {
        assert_eq!(event.kind, kind);
        assert_eq!(
            event.data,
            json!({"runId":1,"character":"Fixture","scene":scene,
            "dungeonId":200,"mapIndex":900,"clearMapIndex":900})
        );
    }
    assert_eq!(driver.state().unwrap()["scene"], "town");
}

#[test]
fn item_shortcut_rejects_a_changed_target_and_can_consume_the_last_item() {
    let mut driver = MockDriver::default().with_modules();
    select(&mut driver, "Fixture");
    driver.poll();
    let use_slot = |slot: &str, expected| {
        request(
            "inventory.use_shortcut",
            json!({"slot":slot,"expectedItemId":expected}),
        )
    };
    assert_eq!(
        driver.act(use_slot("4", 9)).unwrap_err().code,
        "item_mismatch"
    );
    assert_eq!(
        driver.act(use_slot("9", 100003)).unwrap_err().code,
        "INVALID_PARAMS"
    );
    assert!(driver.poll().is_empty());
    for _ in 0..2 {
        assert_eq!(
            driver.act(use_slot("4", 100003)).unwrap().status,
            ActionPhase::Dispatched
        );
    }
    let events = driver.poll();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "inventory.use_confirmed")
            .count(),
        2
    );
    assert_eq!(events.last().unwrap().data["after"]["occupancy"], "empty");
    assert_eq!(
        driver.act(use_slot("4", 100003)).unwrap_err().code,
        "slot_empty"
    );
}

#[test]
fn panel_reads_do_not_open_inventory_and_swap_events_track_both_slots() {
    let mut driver = MockDriver::default().with_modules();
    assert_eq!(
        driver.panel_read("equipment").unwrap().status,
        PanelStatus::NotLoaded
    );
    select(&mut driver, "Fixture");
    assert_eq!(
        driver.panel_read("equipment").unwrap().slots[0]["locked"],
        true
    );
    assert!(driver.tree(None).unwrap().is_empty());
    assert!(driver
        .poll()
        .iter()
        .all(|event| event.kind != "equipment.equipped"));

    write(
        &mut driver,
        "fixture.equip",
        json!({"inventorySlot":"1","equipmentSlot":"weapon"}),
    );
    let events = driver.poll();
    assert_eq!(
        events
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        [
            "equipment.changed",
            "equipment.unequipped",
            "equipment.equipped",
            "inventory.slot_changed",
            "inventory.move_confirmed",
        ]
    );
    assert_eq!(events[0].data["before"]["itemId"], 100001);
    assert_eq!(events[0].data["after"]["itemId"], 100004);
    assert_eq!(events[0].data["changeId"], events[3].data["changeId"]);
    assert_eq!(
        events[4].data,
        json!({"character":"Fixture","scene":"town","runId":null,
            "first":{"panel":"inventory","container":"main","slot":"1"},
            "second":{"panel":"equipment","container":"equipment","slot":"weapon"},
            "reportedCount":1,"evidence":"mock_item_move_ack"})
    );
    assert_eq!(
        driver.panel_read("equipment").unwrap().slots[0]["locked"],
        false
    );
    select(&mut driver, "Other");
    let equipment = driver.panel_read("equipment").unwrap();
    assert_eq!(equipment.character.as_deref(), Some("Other"));
    assert_eq!(equipment.slots[0]["itemId"], 100001);
}

#[test]
fn cooldown_emits_one_end_and_never_crosses_characters() {
    let mut driver = MockDriver::default();
    driver.load_character("Fixture".into()).unwrap();
    let outcome = driver.cast(0).unwrap();
    driver.action_completed("cast-1", &outcome);
    assert_eq!(driver.cast(0).unwrap().status, ActionPhase::Rejected);
    let events = driver.poll();
    for kind in ["skill.cast", "skill.cooldown_started"] {
        let matching: Vec<_> = events.iter().filter(|event| event.kind == kind).collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].data["actionId"], "cast-1");
    }
    driver.cooldowns[0].as_mut().unwrap().started = Instant::now() - COOLDOWN;
    assert_eq!(
        driver.panel_read("skillbar").unwrap().slots[0]["ready"],
        true
    );
    let events = driver.poll();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "skill.cooldown_ended");
    assert_eq!(events[0].data["skillId"], 258);
    assert_eq!(events[0].data["actionId"], "cast-1");
    assert!(driver.poll().is_empty());
    driver.cast(0).unwrap();
    driver.poll();
    driver.load_character("Other".into()).unwrap();
    assert!(driver
        .poll()
        .iter()
        .all(|e| e.kind != "skill.cooldown_ended"));
    assert!(driver.cooldowns.iter().all(Option::is_none));
}

#[test]
fn combat_observations_keep_their_dungeon_run() {
    let mut driver = MockDriver::default().with_modules();
    select(&mut driver, "Fixture");
    let enter = |d: &mut Instance| {
        write(d, "fixture.navigation", json!({"scene":"dungeon"}));
        d.state().unwrap()["details"]["dungeon_run_id"].clone()
    };
    let run_id = enter(&mut driver);
    write(&mut driver, "combat.cast_slot", json!({"slot":0}));
    write(
        &mut driver,
        "fixture.set_vital",
        json!({"resource":"hp","current":10}),
    );
    let events = driver.poll();
    let observed: Vec<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event.kind.as_str(),
                "scene.dungeon_entered"
                    | "skill.cast"
                    | "skill.cooldown_started"
                    | "actor.vital_changed"
            )
        })
        .collect();
    assert_eq!(observed.len(), 4);
    assert!(observed.iter().all(|event| event.data["runId"] == run_id));

    let second_run = enter(&mut driver);
    assert_ne!(run_id, second_run);
    assert!(driver
        .panel_read("skillbar")
        .unwrap()
        .slots
        .iter()
        .all(|s| s["ready"] != false));
    write(
        &mut driver,
        "fixture.set_vital",
        json!({"resource":"hp","current":10}),
    );
    let events = driver.poll();
    assert_eq!(
        events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        [
            "scene.dungeon_exited",
            "scene.dungeon_entered",
            DUNGEON_MAP_CHANGED,
            "scene.room_ready",
            enemies::CHANGED,
            DUNGEON_LOCATION_CHANGED,
            "actor.vital_changed",
        ]
    );
    assert_eq!(events[0].data["runId"], run_id);
    assert!(events[1..].iter().all(|e| e.data["runId"] == second_run));
    let hp = events
        .iter()
        .find(|e| e.kind == "actor.vital_changed" && e.data["resource"] == "hp")
        .unwrap();
    assert_eq!(hp.data["before"]["current"], 1200);
    assert_eq!(hp.data["after"]["current"], 10);
}

fn inventory(d: &mut Instance, open: bool) {
    write(
        d,
        "ui.set_panel_open",
        json!({"panel":"inventory","character":"Fixture","open":open,"expectedOpen":!open}),
    );
}

#[test]
fn fresh_instance_rejects_previous_inventory_references() {
    for new in [MockDriver::default, MockDriver::alternate] {
        let open = || {
            let mut d = new().with_modules();
            select(&mut d, "Fixture");
            inventory(&mut d, true);
            let root = d.tree(None).unwrap().remove(0).id;
            let tab = d.tree(Some(&root)).unwrap().remove(0).id;
            (d, root, tab)
        };
        let (_, old_root, old_tab) = open();
        let (mut fresh, root, tab) = open();
        assert_ne!(old_root, root);
        assert_ne!(old_tab, tab);
        assert_eq!(fresh.tree(Some(&old_root)).unwrap_err().code, "stale_node");
        assert_eq!(
            fresh
                .act(request("ui.click", json!({"node":old_tab})))
                .unwrap_err()
                .code,
            "stale_node"
        );
        assert_eq!(
            write(&mut fresh, "ui.click", json!({"node":tab})).status,
            ActionPhase::Observed
        );
        select(&mut fresh, "Fixture");
        inventory(&mut fresh, true);
        assert!(fresh.ui_read(&tab).is_err());
    }
}

#[test]
fn guarded_xui_inventory_click_rejects_replaced_binding() {
    for mock in [MockDriver::default(), MockDriver::alternate()] {
        let args = json!({"layout":mock.inventory_layout()});
        let alternate = mock.alternate;
        let mut driver = mock.with_modules();
        select(&mut driver, "Fixture");
        let missing = query(&mut driver, "ui.xui_snapshot", args.clone());
        assert_eq!(missing["complete"], false);
        assert_eq!(missing["value"]["reason"], "inventory_unavailable");
        inventory(&mut driver, true);
        let capture = query(&mut driver, "ui.xui_snapshot", args.clone());
        let pos = if alternate { 2 } else { 4 };
        let pet = &capture["value"]["nodes"][pos];
        assert_eq!(
            pet["node"]["text"],
            if alternate { "Companions" } else { "宠物" }
        );
        assert_eq!(pet["node"]["selected"], false);
        assert_eq!(pet["guarded"], true);
        inventory(&mut driver, false);
        inventory(&mut driver, true);
        driver.poll();
        let guarded = |tab: &Value| {
            request(
                "ui.click",
                json!({"node":tab["node"]["id"],"guardInventoryGeneration":true}),
            )
        };
        assert_eq!(driver.act(guarded(pet)).unwrap_err().code, "stale_node");
        let root = driver.tree(None).unwrap().remove(0).id;
        assert_eq!(driver.tree(Some(&root)).unwrap()[0].selected, Some(true));
        assert!(driver
            .poll()
            .iter()
            .all(|event| event.kind != "ui.panel_tab_changed"));
        let after = query(&mut driver, "ui.xui_snapshot", args.clone());
        let replacement = &after["value"]["nodes"][pos];
        assert_ne!(pet["generation"], replacement["generation"]);
        assert_eq!(
            driver.act(guarded(replacement)).unwrap().status,
            ActionPhase::Observed
        );
        let read = driver
            .ui_read(replacement["node"]["id"].as_str().unwrap())
            .unwrap();
        assert_eq!(read.node.selected, Some(true));
        write(&mut driver, "fixture.open_modal", json!({}));
        assert!(driver.act(guarded(replacement)).is_err());
    }
}

#[test]
fn deferred_inputs_use_disjoint_ranges_exact_stop_targets_and_release_receipts() {
    let mut d = MockDriver::default().with_modules();
    select(&mut d, "Fixture");
    let motion = |id: &str, ms| request(id, json!({"durationMs":ms,"direction":"right"}));
    let api = ApiVersion { major: 1, minor: 2 };
    for invalid in [
        motion("input.move", 0),
        motion("input.move", 2001),
        motion("fixture.move", 2000),
        motion("fixture.move", 5001),
        request(
            "input.press_key",
            json!({"engineKeyIndex":2,"durationMs":1}),
        ),
        request(
            "input.press_key",
            json!({"engineKeyIndex":1,"durationMs":0}),
        ),
        request(
            "input.press_binding",
            json!({"bindingId":"I04","durationMs":2001}),
        ),
        request(
            "input.press_binding",
            json!({"bindingId":"I05","durationMs":1}),
        ),
        request("input.tap_key", json!({"key":"other"})),
    ] {
        assert!(d.validate_action(&invalid, api).is_err(), "{invalid}");
        assert!(d.defer_action(&invalid).unwrap().is_err());
        assert!(d.poll_action().is_none());
    }
    for valid in [motion("input.move", 1), motion("fixture.move", 2001)] {
        d.validate_action(&valid, api).unwrap();
    }
    let run = request(
        "input.move",
        json!({"durationMs":2000,"direction":"up_right","gait":"run"}),
    );
    assert!(d.defer_action(&run).unwrap().is_err());
    let key = request(
        "input.press_key",
        json!({"engineKeyIndex":1,"durationMs":2000}),
    );
    let binding = request(
        "input.press_binding",
        json!({"bindingId":"I04","durationMs":2000}),
    );
    for original in [
        motion("input.move", 2000),
        motion("fixture.move", 5000),
        key,
        binding,
    ] {
        assert!(d.action_holds_input(&original));
        assert!(d.act(original.clone()).is_err());
        d.defer_action(&original).unwrap().unwrap();
        assert!(d.poll_action().is_none());
        let mut other = original.clone();
        other["args"]["durationMs"] = json!(1999);
        assert!(!d.request_action_stop(&other));
        assert_eq!(
            d.act(request("fixture.return_to_characters", json!({})))
                .unwrap_err()
                .code,
            "ACTION_BUSY"
        );
        assert!(d.request_action_stop(&original));
        let receipt = d.poll_action().unwrap().unwrap();
        assert_eq!(receipt.detail["released"], true);
        assert_eq!(receipt.detail["stopRequested"], true);
        assert_eq!(receipt.detail["keyPublished"], true);
        if original["args"]["direction"].is_string() {
            assert_eq!(receipt.status, ActionPhase::Observed);
            assert_eq!(receipt.detail["actualGait"], "walk");
            assert!(receipt.detail["heldMs"].as_u64().unwrap() < 2000);
        } else {
            assert_eq!(receipt.status, ActionPhase::Dispatched);
            assert_eq!(receipt.detail["releaseInterrupted"], true);
        }
        assert!(!d.request_action_stop(&original));
        assert!(d.poll_action().is_none());
    }
    write(&mut d, "fixture.navigation", json!({"scene":"dungeon"}));
    let mut vertical = run.clone();
    vertical["args"]["direction"] = json!("up");
    assert!(d.defer_action(&vertical).unwrap().is_err());
    d.defer_action(&run).unwrap().unwrap();
    assert!(d.request_action_stop(&run));
    let receipt = d.poll_action().unwrap().unwrap();
    assert_eq!(receipt.detail["actualGait"], "run");
    assert_eq!(receipt.detail["released"], true);
}

#[test]
fn state_origins_panel_pages_and_relogin_are_coherent() {
    let mut d = MockDriver::alternate().with_modules();
    let (empty, origins) = d.state_with_sample_times(None).unwrap();
    assert!(empty["position"].is_null());
    assert!(origins.is_empty());
    assert!(d.guard_queued_actions());
    assert!(!d.capability_supported(
        "panels.read.equipmentInventory",
        ApiVersion { major: 1, minor: 1 }
    ));
    select(&mut d, "Fixture");
    let (state, origins) = d.state_with_sample_times(None).unwrap();
    let scope = d.control_scope(&state);
    assert_eq!(origins["/position/x"], origins["/position/y"]);
    assert_eq!(
        origins["/position"],
        origins["/details/actor_motion/moving"]
    );
    let find = |d: &mut Instance| {
        d.tree_with_control_roles(None)
            .unwrap()
            .into_iter()
            .find(|node| node.role == "skillbar")
            .unwrap()
            .id
    };
    let root = find(&mut d);
    let page = d.tree_page(&root, 2, 2).unwrap();
    let batch = d.ui_read_children_page(&root, 2, 2).unwrap().unwrap();
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0].node, page[0]);
    assert_eq!(batch[1].node, page[1]);
    assert_eq!(batch[0].fields["value"]["hasBinding"], false);
    assert_eq!(batch[1].fields["value"]["occupancy"], "empty");
    write(&mut d, "combat.cast_skill", json!({"skillId":258}));
    let queries = [
        ("skillbar".into(), vec!["0".into()]),
        ("inventory".into(), vec!["4".into()]),
        ("equipment".into(), vec!["weapon".into()]),
        ("avatar".into(), vec!["worn:hat".into(), "bag:0".into()]),
        ("skillbar".into(), vec!["0".into()]),
    ];
    let snapshots = d.panel_sample(&queries).unwrap();
    assert_eq!(snapshots.len(), queries.len());
    assert_eq!(snapshots[0], snapshots[4]);
    for (snapshot, (panel, slots)) in snapshots.iter().zip(&queries) {
        assert_eq!(snapshot.character.as_deref(), Some("Fixture"));
        assert_eq!(&snapshot.panel, panel);
        assert_eq!(snapshot.slots.len(), slots.len());
    }
    assert!(d.tree(None).unwrap().is_empty());
    select(&mut d, "Fixture");
    let after = d.state().unwrap();
    assert_ne!(scope, d.control_scope(&after));
    assert_ne!(root, find(&mut d));
    assert!(d.ui_read_children_page(&root, 0, 1).unwrap().is_err());
    assert!(d.ui_read(&page[0].id).is_err());
}

#[test]
fn controls_enforce_generation_text_ranges_and_page_selection() {
    let mut d = MockDriver::default().with_modules();
    select(&mut d, "Fixture");
    let open = |d: &mut Instance, id: &str| {
        write(d, id, json!({})).detail["nodeId"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let edit = open(&mut d, "fixture.open_edit");
    let set = request("ui.set_text", json!({"node":edit,"text":"搜索二"}));
    assert_eq!(
        d.action_log_target(&set),
        Some(("dnf.ui.set_text", json!(edit)))
    );
    d.act(set.clone()).unwrap();
    assert_eq!(d.ui_read(&edit).unwrap().fields["value"], "搜索二");
    for bad in ["x\0y".to_string(), "😀".repeat(2049)] {
        assert!(d
            .act(request("ui.set_text", json!({"node":edit,"text":bad})))
            .is_err());
    }
    assert_ne!(open(&mut d, "fixture.open_edit"), edit);
    assert!(d.act(set).is_err());
    let combo = open(&mut d, "fixture.open_combo");
    write(&mut d, "ui.select_entry", json!({"node":combo,"index":2}));
    assert_eq!(
        d.ui_read(&combo).unwrap().fields["value"]["selectedIndex"],
        2
    );
    write(
        &mut d,
        "ui.select_entry_text",
        json!({"node":combo,"text":"消耗品"}),
    );
    assert_eq!(
        d.ui_read(&combo).unwrap().fields["value"]["selectedIndex"],
        1
    );
    assert!(d
        .act(request(
            "ui.select_entry_text",
            json!({"node":combo,"text":"unknown"})
        ))
        .is_err());
    assert!(d
        .act(request("ui.select_entry", json!({"node":combo,"index":3})))
        .is_err());
    let list = open(&mut d, "fixture.open_list");
    for i in [0, 2] {
        write(
            &mut d,
            "ui.set_entry_selected",
            json!({"node":list,"index":i,"selected":true}),
        );
    }
    let page = d.ui_read_entries(&list, 1, 2).unwrap();
    assert_eq!(page.fields["value"]["selectedCount"], 2);
    assert_eq!(page.fields["value"]["items"][0]["selected"], false);
    assert_eq!(page.fields["value"]["items"][1]["selected"], true);
    write(&mut d, "fixture.open_settings", json!({}));
    let controls = d.tree_with_control_roles(None).unwrap();
    let find = |suffix: &str| {
        controls
            .iter()
            .find(|n| n.id.ends_with(suffix))
            .unwrap()
            .id
            .clone()
    };
    let check = find("/check");
    write(
        &mut d,
        "ui.set_checked",
        json!({"node":check,"checked":true}),
    );
    assert_eq!(d.ui_read(&check).unwrap().fields["checked"], true);
    for (suffix, max) in [("/slider", 100), ("/spin", 80_000)] {
        let node = find(suffix);
        write(&mut d, "ui.set_value", json!({"node":node,"value":max}));
        assert!(d
            .act(request("ui.set_value", json!({"node":node,"value":max+1})))
            .is_err());
        assert_eq!(d.ui_read(&node).unwrap().fields["value"], max);
    }
    let radio = find("/radio/1");
    write(&mut d, "ui.click", json!({"node":radio}));
    assert_eq!(d.ui_read(&radio).unwrap().fields["checked"], true);
    assert_eq!(
        d.ui_read(&find("/radio/0")).unwrap().fields["checked"],
        false
    );
    assert!(d
        .act(request(
            "ui.click",
            json!({"node":radio,"guardInventoryGeneration":true})
        ))
        .is_err());
    write(&mut d, "fixture.open_settings", json!({}));
    assert!(d
        .act(request(
            "ui.set_checked",
            json!({"node":check,"checked":false})
        ))
        .is_err());
}

#[test]
fn gate_retires_controls_and_dungeon_only_allows_the_live_modal() {
    let mut d = MockDriver::alternate().with_modules();
    select(&mut d, "Fixture");
    inventory(&mut d, true);
    write(&mut d, "fixture.open_settings", json!({}));
    let root = d.tree(None).unwrap().remove(0).id;
    let tab = d.tree(Some(&root)).unwrap().remove(0).id;
    let controls = d.tree_with_control_roles(None).unwrap();
    let radio = controls
        .iter()
        .find(|n| n.id.ends_with("/radio/1"))
        .unwrap()
        .id
        .clone();
    let skillbar = controls
        .iter()
        .find(|n| n.role == "skillbar")
        .unwrap()
        .id
        .clone();
    write(
        &mut d,
        "fixture.navigation",
        json!({"scene":"dungeon_select"}),
    );
    assert!(d.tree_with_control_roles(None).unwrap().is_empty());
    assert!(d.ui_read(&skillbar).is_err());
    let panels = d
        .panel_sample(&[
            ("avatar".into(), vec!["worn:hat".into()]),
            ("inventory".into(), vec!["4".into()]),
        ])
        .unwrap();
    assert!(panels
        .iter()
        .all(|panel| panel.status == PanelStatus::NotLoaded && panel.slots.is_empty()));
    assert!(panels[0]
        .containers
        .values()
        .all(|state| *state == PanelStatus::NotLoaded));
    assert_eq!(
        d.panel_read("skillbar").unwrap().status,
        PanelStatus::NotLoaded
    );
    assert_eq!(
        query(&mut d, "skill.learned_list", json!({}))["complete"],
        false
    );
    assert_eq!(
        query(&mut d, "inventory.pet_slots", json!({}))["value"]["status"],
        "not_loaded"
    );
    assert!(d.act(request("ui.click", json!({"node":tab}))).is_err());
    write(&mut d, "fixture.navigation", json!({"scene":"dungeon"}));
    assert_eq!(
        d.panel_read("skillbar").unwrap().status,
        PanelStatus::Loaded
    );
    assert!(d.ui_read(&skillbar).is_err());
    assert!(d.ui_read(&radio).is_err());
    for node in [&tab, &radio] {
        assert!(d.act(request("ui.click", json!({"node":node}))).is_err());
    }
    let modal = write(&mut d, "fixture.open_modal", json!({})).detail["nodeId"].clone();
    let button = format!("{}/confirm", modal.as_str().unwrap());
    assert!(d
        .act(request(
            "ui.click",
            json!({"node":button,"guardInventoryGeneration":true})
        ))
        .is_err());
    assert_eq!(d.state().unwrap()["modal"], modal);
    write(&mut d, "ui.click", json!({"node":button}));
    assert!(d.state().unwrap()["modal"].is_null());
    write(&mut d, "fixture.navigation", json!({"scene":"town"}));
    inventory(&mut d, true);
    assert!(d.ui_read(&root).is_err());
    assert!(d.act(request("ui.click", json!({"node":tab}))).is_err());
}

#[test]
fn dungeon_selection_requires_matching_choice_and_explicit_cost_consent() {
    let mut d = MockDriver::default().with_modules();
    select(&mut d, "Fixture");
    let choice = json!({"dungeonId":DUNGEON_ID,"difficultyIndex":DIFFICULTY_INDEX});
    let mut entry = choice.clone();
    entry["acceptUnverifiedCost"] = json!(true);
    let enter = request("dungeon.enter_selected", entry);
    assert!(d
        .act(request("dungeon.select_by_id", choice.clone()))
        .is_err());
    write(
        &mut d,
        "fixture.navigation",
        json!({"scene":"dungeon_select"}),
    );
    assert_eq!(d.act(enter.clone()).unwrap_err().code, "selection_mismatch");
    for unsupported in [
        json!({"dungeonId":DUNGEON_ID+1,"difficultyIndex":DIFFICULTY_INDEX}),
        json!({"dungeonId":DUNGEON_ID,"difficultyIndex":DIFFICULTY_INDEX+1}),
    ] {
        assert_eq!(
            d.act(request("dungeon.select_by_id", unsupported))
                .unwrap_err()
                .code,
            "missing_option"
        );
    }
    assert_eq!(
        write(&mut d, "dungeon.select_by_id", choice.clone()).status,
        ActionPhase::Observed
    );
    assert!(d.act(request("dungeon.enter_selected", choice)).is_err());
    let mut rejected = enter.clone();
    rejected["args"]["acceptUnverifiedCost"] = json!(false);
    assert!(d.act(rejected).is_err());
    assert_eq!(d.state().unwrap()["scene"], "dungeon_select");
    assert_eq!(
        d.act(enter.clone()).unwrap().status,
        ActionPhase::Dispatched
    );
    assert!(d.act(enter.clone()).is_err());
    let map = query(&mut d, "dungeon.map", json!({"expectedRunId":1}));
    assert_eq!(map["value"]["layout"]["rooms"].as_array().unwrap().len(), 2);
    assert_eq!(map["value"]["location"]["visitId"], 1);
    assert_eq!(
        map["value"]["location"]["position"],
        d.state().unwrap()["position"]
    );
    write(&mut d, "fixture.clear_dungeon", json!({}));
    let retry = request(
        "settlement.retry",
        json!({"expectedRunId":1,"acceptUnverifiedCost":true}),
    );
    assert!(d
        .act(request("settlement.retry", json!({"expectedRunId":1})))
        .is_err());
    assert_eq!(d.act(retry.clone()).unwrap().detail["released"], true);
    assert_eq!(d.act(retry).unwrap_err().code, "run_mismatch");
    let second = d.state().unwrap();
    assert_eq!(second["details"]["dungeon_run_id"], 2);
    assert!(second["details"]["dungeon_clear_map_index"].is_null());
    let reselect = request("settlement.reselect", json!({"expectedRunId":2}));
    assert_eq!(
        d.act(reselect.clone()).unwrap_err().code,
        "dungeon_not_cleared"
    );
    write(&mut d, "fixture.clear_dungeon", json!({}));
    assert_eq!(d.act(reselect).unwrap().detail["released"], true);
    assert_eq!(d.state().unwrap()["scene"], "dungeon_select");
    assert_eq!(d.act(enter).unwrap_err().code, "selection_mismatch");
}

#[test]
fn enemy_updates_require_the_current_instance_visit_and_death_before_settlement() {
    let target = json!({"expectedRunId":1,"expectedMapIndex":900,"expectedVisitId":1});
    let enter = || {
        let mut d = MockDriver::default().with_modules();
        select(&mut d, "Fixture");
        write(&mut d, "fixture.navigation", json!({"scene":"dungeon"}));
        let room = query(&mut d, "combat.room_enemies", target.clone());
        d.poll();
        (d, room["value"]["enemies"][0]["enemyId"].clone())
    };
    let (mut d, enemy) = enter();
    let (_, other) = enter();
    assert_ne!(enemy, other);
    let death = |id: &Value| {
        request(
            "fixture.update_room_enemy",
            json!({"enemyId":id,"status":"dead"}),
        )
    };
    assert_eq!(d.act(death(&other)).unwrap_err().code, "room_mismatch");
    let settle = request(
        "fixture.update_room_enemy",
        json!({"enemyId":enemy,"settlement":"confirmed"}),
    );
    assert!(d.act(settle.clone()).is_err());
    assert!(d
        .act(request(
            "fixture.update_room_enemy",
            json!({"enemyId":enemy,"status":"dead","settlement":"confirmed"})
        ))
        .is_err());
    assert!(d.poll().is_empty());
    let position = request(
        "fixture.update_room_enemy",
        json!({"enemyId":enemy,"position":{"x":45,"y":-2}}),
    );
    assert_eq!(d.act(position.clone()).unwrap().detail["changed"], true);
    assert_eq!(d.act(death(&enemy)).unwrap().detail["changed"], true);
    assert!(d.act(position).is_err());
    assert_eq!(d.act(settle.clone()).unwrap().detail["changed"], true);
    assert_eq!(d.act(settle).unwrap().detail["changed"], false);
    let room = query(&mut d, "combat.room_enemies", target.clone());
    assert_eq!(room["value"]["aliveCount"], 1);
    assert_eq!(room["value"]["enemies"][0]["settlement"], "confirmed");
    let changes = d.poll();
    assert_eq!(
        changes.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        [
            enemies::CHANGED,
            enemies::CHANGED,
            enemies::SETTLED,
            enemies::CHANGED
        ]
    );
    write(&mut d, "fixture.navigation", json!({"scene":"dungeon"}));
    assert_eq!(d.act(death(&enemy)).unwrap_err().code, "room_mismatch");
    for (id, args) in [
        ("dungeon.map", json!({"expectedRunId":1})),
        ("combat.room_enemies", target),
    ] {
        assert_eq!(
            d.extension(
                "dnf.query",
                json!({"id":id,"contractVersion":"1.0","args":args})
            )
            .unwrap_err()
            .code,
            "room_mismatch"
        );
    }
}

#[test]
fn equipment_avatar_and_balanced_stack_changes_keep_distinct_item_instances() {
    let mut d = MockDriver::default().with_modules();
    select(&mut d, "Fixture");
    write(&mut d, "fixture.duplicate_weapon_template", json!({}));
    let pair = |d: &mut Instance| {
        d.panel_sample(&[
            ("inventory".into(), vec!["1".into()]),
            ("equipment".into(), vec!["weapon".into()]),
        ])
        .unwrap()
    };
    let before = pair(&mut d);
    assert_eq!(before[0].slots[0]["itemId"], before[1].slots[0]["itemId"]);
    assert_ne!(
        before[0].slots[0]["instanceId"],
        before[1].slots[0]["instanceId"]
    );
    let swap = request(
        "fixture.equip",
        json!({"inventorySlot":"1","equipmentSlot":"weapon"}),
    );
    d.act(swap.clone()).unwrap();
    let after = pair(&mut d);
    for i in 0..2 {
        assert_eq!(
            after[i].slots[0]["instanceId"],
            before[1 - i].slots[0]["instanceId"]
        );
    }
    for (id, args) in [
        ("fixture.equip_avatar", json!({})),
        ("fixture.set_sort_lock", json!({"sortLocked":true})),
        ("fixture.repair_weapon", json!({})),
        ("fixture.set_stack_count", json!({"slot":"0","count":7})),
        (
            "fixture.redistribute_stack",
            json!({"from":"0","to":"3","count":2}),
        ),
        (
            "fixture.relocate_bag_equipment",
            json!({"from":"1","to":"2"}),
        ),
    ] {
        assert_eq!(write(&mut d, id, args).detail["changed"], true, "{id}");
    }
    let events = d.poll();
    for kind in [
        "avatar.equipped",
        "avatar.unequipped",
        "equipment.repair_confirmed",
        "inventory.stack_redistributed",
        "inventory.equipment_relocated",
    ] {
        assert_eq!(
            events.iter().filter(|e| e.kind == kind).count(),
            1,
            "{kind}"
        );
    }
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "avatar.slot_changed")
            .count(),
        2
    );
    let bag = d.panel_read("inventory").unwrap();
    assert_eq!(bag.slots[0]["count"], 5);
    assert_eq!(bag.slots[3]["count"], 2);
    assert_eq!(bag.slots[1]["occupancy"], "empty");
    assert_eq!(bag.slots[2]["sortLocked"], true);
    assert_eq!(d.act(swap).unwrap_err().code, "slot_empty");
    assert_eq!(
        d.act(request("fixture.duplicate_weapon_template", json!({})))
            .unwrap_err()
            .code,
        "slot_empty"
    );
    assert_eq!(d.panel_read("inventory").unwrap().slots, bag.slots);
    assert!(d
        .act(request(
            "fixture.redistribute_stack",
            json!({"from":"0","to":"3","count":6})
        ))
        .is_err());
    assert_eq!(d.panel_read("inventory").unwrap(), bag);
    assert!(d.poll().is_empty());
}

#[test]
fn pet_pages_unknowns_and_independent_consumable_operations() {
    let mut d = MockDriver::default().with_modules();
    let pets = |d: &mut Instance| {
        query(
            d,
            "inventory.pet_slots",
            json!({"slots":["pet:0","pet:160","pet:216"]}),
        )
    };
    assert_eq!(pets(&mut d)["value"]["status"], "not_loaded");
    select(&mut d, "Fixture");
    let known = pets(&mut d);
    assert_eq!(known["complete"], true);
    let slots = &known["value"]["slots"];
    assert_eq!(slots[0]["itemId"], 400991013);
    assert_eq!(slots[1]["occupancy"], "empty");
    assert_eq!(slots[2]["count"], 110);
    let page = query(
        &mut d,
        "inventory.pet_slots",
        json!({"offset":159,"limit":2}),
    );
    assert_eq!(page["complete"], false);
    assert_eq!(page["value"]["slots"][0]["occupancy"], "unknown");
    assert_eq!(page["value"]["slots"][1]["occupancy"], "empty");
    assert_eq!(page["value"]["nextOffset"], 161);
    write(&mut d, "fixture.consume_pet_food", json!({}));
    assert_eq!(pets(&mut d)["value"]["slots"][2]["count"], 109);
    assert!(d
        .act(request("fixture.pickup_consumable", json!({})))
        .is_err());
    assert!(d
        .act(request(
            "fixture.use_consumable",
            json!({"operation":"pickup"})
        ))
        .is_err());
    d.poll();
    write(&mut d, "fixture.use_consumable", json!({}));
    assert_eq!(d.panel_read("inventory").unwrap().slots[0]["count"], 2);
    let events = d.poll();
    assert_eq!(events[0].kind, "inventory.use_confirmed");
    assert_eq!(events[0].data["scene"], "town");
    write(&mut d, "fixture.navigation", json!({"scene":"dungeon"}));
    d.poll();
    write(&mut d, "fixture.pickup_consumable", json!({}));
    let events = d.poll();
    assert_eq!(events[0].kind, "inventory.pickup_confirmed");
    assert_eq!(events[0].data["runId"], 1);
    assert_eq!(d.panel_read("inventory").unwrap().slots[0]["count"], 3);
}

#[test]
fn skill_binding_manual_cooldown_points_and_vital_transitions_are_independent() {
    let mut d = MockDriver::default().with_modules();
    select(&mut d, "Fixture");
    let cast = request("combat.cast_skill", json!({"skillId":258}));
    write(
        &mut d,
        "fixture.set_skill_binding",
        json!({"slot":0,"binding":null}),
    );
    assert_eq!(d.act(cast.clone()).unwrap_err().code, "skill_unbound");
    write(
        &mut d,
        "fixture.set_skill_binding",
        json!({"slot":0,"binding":"Z"}),
    );
    write(
        &mut d,
        "fixture.set_skill_level",
        json!({"skillId":258,"learnedLevel":7}),
    );
    let list = query(&mut d, "skill.learned_list", json!({"skillId":258}));
    assert_eq!(list["value"]["skills"][0]["learnedLevel"], 7);
    assert!(list["value"]["skills"][0]["cooldownReady"].is_null());
    let outcome = d.act(cast.clone()).unwrap();
    assert_eq!(outcome.detail["slot"], 0);
    write(
        &mut d,
        "fixture.set_skill_slot",
        json!({"slot":0,"skillId":null}),
    );
    assert_eq!(d.act(cast).unwrap_err().code, "skill_not_equipped");
    assert_eq!(
        write(&mut d, "combat.cast_slot", json!({"slot":0})).detail["reason"],
        "empty_skill_slot"
    );
    write(&mut d, "fixture.set_skill_points", json!({"sp":6,"tp":2}));
    assert_eq!(
        d.state().unwrap()["details"]["skill_points"],
        json!({"page":0,"sp":6,"tp":2})
    );
    write(&mut d, "fixture.navigation", json!({"scene":"dungeon"}));
    let manual = request("fixture.manual_cast", json!({"skillId":511}));
    assert_eq!(d.act(manual.clone()).unwrap().detail["skillId"], 511);
    assert_eq!(d.act(manual).unwrap_err().code, "cooldown");
    let list = query(&mut d, "skill.learned_list", json!({"skillId":511}));
    assert_eq!(list["value"]["skills"][0]["cooldownReady"], false);
    assert_eq!(list["value"]["skills"][0]["commandKeys"], json!([9, 4]));
    d.poll();
    assert!(d
        .act(request(
            "fixture.set_vital",
            json!({"resource":"hp","current":1201})
        ))
        .is_err());
    for (resource, current) in [("hp", 0), ("mp", 0), ("hp", 5)] {
        write(
            &mut d,
            "fixture.set_vital",
            json!({"resource":resource,"current":current}),
        );
    }
    let events = d.poll();
    assert_eq!(
        events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        [
            "actor.hp_depleted",
            "actor.vital_changed",
            "actor.vital_changed",
            "actor.hp_restored",
            "actor.vital_changed"
        ]
    );
}
