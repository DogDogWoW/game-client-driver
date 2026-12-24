use super::*;
use room_automation::{Command, Targets};
use serde::Deserialize;

const CATALOG: &str = include_str!("../../../../contracts/dungeon.json");
const SELECT: &[&str] = &["dungeon_select"];

fn binding(d: &S9a5Driver) -> DriverResult<roster::Binding> {
    d.roster
        .ok_or_else(|| DriverError::new("not_loaded", "Dungeon controls are not available"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Choice {
    dungeon_id: u32,
    difficulty_index: u8,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    dungeon_id: u32,
    difficulty_index: u8,
    accept_unverified_cost: bool,
}

pub(super) fn register(r: &mut Registry<S9a5Driver>, d: &S9a5Driver) {
    install(r, d, room_test::enabled());
}

fn install(r: &mut Registry<S9a5Driver>, d: &S9a5Driver, authorized: bool) {
    // One decision for both declarations and routes. Each native write
    // independently verifies that the original authorization still holds.
    let validation = cfg!(debug_assertions) && authorized;
    r.catalog_if(CATALOG, |_, id, _| {
        validation || !id.starts_with("dungeon.test_")
    });
    if native_available(d, || d.roster.is_some() && dungeon_select::supported()) {
        r.query("dungeon.catalogue", SELECT, |d, _| {
            let value = dungeon_select::catalogue(binding(d)?)?;
            let scope = json!({"scene":"dungeon_select","regionId":value["regionId"]});
            Ok(sample(value, scope, true))
        });
    } else {
        r.disabled(
            Kind::Query,
            "dungeon.catalogue",
            "1.0",
            "native_catalogue_unavailable",
        );
    }
    if native_available(d, || {
        d.roster.is_some() && dungeon_select::controls_supported()
    }) {
        r.action_version(
            "dungeon.select_by_id",
            "1.1",
            ActionCapability {
                kind: "dnf.dungeon.select_by_id",
                scenes: SELECT,
                transport: "native_ui",
                evidence: ActionEvidence::Observed,
            },
            |d, args| {
                let choice: Choice = parse(args)?;
                dungeon_select::apply(
                    binding(d)?,
                    choice.dungeon_id,
                    choice.difficulty_index,
                    dungeon_select::Selection::Choose,
                )
            },
        );
        r.action_version(
            "dungeon.enter_selected",
            "1.1",
            ActionCapability {
                kind: "dnf.dungeon.enter_selected",
                scenes: SELECT,
                transport: "native_ui",
                evidence: ActionEvidence::DispatchOnly,
            },
            |d, args| {
                let entry: Entry = parse(args)?;
                if !entry.accept_unverified_cost {
                    return Err(invalid());
                }
                dungeon_select::apply(
                    binding(d)?,
                    entry.dungeon_id,
                    entry.difficulty_index,
                    dungeon_select::Selection::Enter,
                )
            },
        );
    } else {
        for id in ["dungeon.select_by_id", "dungeon.enter_selected"] {
            r.disabled(Kind::Action, id, "1.1", "native_selector_unavailable");
        }
    }
    if native_available(d, || {
        d.roster.is_some() && d.client_log.available() && ground_items::supported()
    }) {
        r.query("loot.room_items", DUNGEON, |d, args| {
            let scene = binding(d)?;
            let value = ground_items::query(&mut d.client_log, scene, parse(args)?)?;
            let complete = value["coverage"] == "complete";
            let scope = json!({"character":value["character"],"runId":value["runId"],
                "mapIndex":value["mapIndex"],"visitId":value["visitId"]});
            Ok(sample(value, scope, complete))
        });
    } else {
        r.disabled(
            Kind::Query,
            "loot.room_items",
            "1.0",
            "native_ground_unavailable",
        );
    }
    if native_available(d, || {
        d.roster.is_some() && d.client_log.available() && dungeon_result::supported()
    }) {
        r.query("settlement.stage", DUNGEON, |d, args| {
            let scene = binding(d)?;
            let value = dungeon_result::query(&mut d.client_log, scene, parse(args)?)?;
            let scope = value["room"].clone();
            Ok(sample(value, scope, true))
        });
    } else {
        r.disabled(
            Kind::Query,
            "settlement.stage",
            "1.0",
            "native_result_unavailable",
        );
    }
    let rooms = native_available(d, || {
        d.roster.is_some() && d.client_log.available() && room_enemies::supported()
    });
    if rooms {
        r.query_version("dungeon.room", "2.0", DUNGEON, |d, _| {
            let scene = binding(d)?;
            let value = room_automation::query(&mut d.client_log, scene)?;
            let scope = value["room"].clone();
            let complete = value["exits"].is_array()
                && value["scriptedComplete"] != false
                && value["enemies"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().all(|e| e["status"] != "unknown"));
            Ok(sample(value, scope, complete))
        });
    } else {
        r.disabled(
            Kind::Query,
            "dungeon.room",
            "2.0",
            "native_room_unavailable",
        );
    }
    if rooms && native_available(d, room_automation::can_walk) {
        room_action(r, "dnf.dungeon.move_room", true, |d, args| {
            start(d, args, Command::Walk(direction(args)?))
        });
    } else {
        r.disabled(
            Kind::Action,
            "dungeon.move_room",
            "1.0",
            "native_movement_unavailable",
        );
    }
    if rooms && validation {
        register_validation(
            r,
            native_available(d, || {
                room_gates::supported() && direct_room_move::supported()
            }),
        );
    }
}

fn direction(args: &Value) -> DriverResult<Option<dnf_native::Direction>> {
    args.get("direction").cloned().map(parse).transpose()
}

fn register_validation(r: &mut Registry<S9a5Driver>, quick_move: bool) {
    if quick_move {
        room_action(r, "dnf.dungeon.test_move_room", false, |d, args| {
            start(d, args, Command::QuickMove(direction(args)?))
        });
    } else {
        r.disabled(
            Kind::Action,
            "dungeon.test_move_room",
            "1.0",
            "native_room_request_unavailable",
        );
    }
    room_action(r, "dnf.dungeon.test_damage_monsters", false, |d, args| {
        start(
            d,
            args,
            Command::Damage {
                amount: args["damage"].as_i64().ok_or_else(invalid)?,
                targets: parse(args.clone())?,
                scripted: args["includeScripted"] == true,
            },
        )
    });
    room_action(r, "dnf.dungeon.test_kill_monsters", false, |d, args| {
        start(d, args, Command::Kill(parse(args.clone())?))
    });
    for id in ["dungeon.test_kill_monsters", "dungeon.test_damage_monsters"] {
        r.check_action_args(id, "1.0", |args| {
            parse::<Targets>(args.clone())
                .is_ok_and(|scope| scope.validate(args["includeScripted"] == true))
        });
    }
    room_action(r, "dnf.dungeon.test_clear_room", false, |d, args| {
        start(d, args, Command::Clear)
    });
}

fn room_action(
    r: &mut Registry<S9a5Driver>,
    kind: &'static str,
    holds_input: bool,
    begin: fn(&mut S9a5Driver, &Value) -> DriverResult<()>,
) {
    r.deferred_action(
        kind.strip_prefix("dnf.").unwrap(),
        "1.0",
        ActionCapability {
            kind,
            scenes: DUNGEON,
            transport: "game_thread",
            evidence: ActionEvidence::Observed,
        },
        DeferredAction {
            begin,
            holds_input,
            stop: Some(|d| {
                if !d.room.running() {
                    return false;
                }
                d.room.cancel();
                true
            }),
            poll: |d| {
                let outcome = d.room.poll()?;
                if outcome.detail["released"] != true {
                    d.release_unconfirmed = true;
                }
                Some(Ok(outcome))
            },
        },
    );
}

fn start(d: &mut S9a5Driver, args: &Value, command: Command) -> DriverResult<()> {
    d.action_ready()?;
    let scene = binding(d)?;
    d.room.start(
        &mut d.client_log,
        scene,
        parse(args.clone())?,
        command,
        d.wake.clone(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const API: ApiVersion = ApiVersion { major: 1, minor: 2 };

    fn assembly(validation: bool) -> ModuleDriver<S9a5Driver> {
        let mut d = S9a5Driver::new(Default::default(), None);
        d.native_override = Some(true);
        let mut r = Registry::new();
        r.catalog(include_str!("../../../../contracts/loot.json"));
        r.catalog(include_str!("../../../../contracts/settlement.json"));
        install(&mut r, &d, validation);
        ModuleDriver::new(d, r)
    }

    fn action(kind: &str, version: &str, args: Value) -> Value {
        json!({"kind":format!("dnf.dungeon.{kind}"),"contractVersion":version,"args":args})
    }

    #[test]
    fn room_contracts_isolate_validation_and_reject_old_dispatch_fields() {
        let mut ordinary = assembly(false);
        let mut validation = assembly(true);
        let args = json!({"expectedRunId":2,"expectedMapIndex":830,"expectedVisitId":4});
        let normal = action("move_room", "1.0", args.clone());
        assert!(ordinary.validate_action(&normal, API).is_ok());
        assert!(ordinary.action_holds_input(&normal));
        for key in [
            "direct",
            "operationId",
            "cancel",
            "step",
            "action",
            "visitId",
            "kill",
        ] {
            let mut request = normal.clone();
            request["args"][key] = json!(true);
            assert!(ordinary.validate_action(&request, API).is_err(), "{key}");
        }
        let normal_info = ordinary
            .extension("dnf.contracts", json!({"module":"dungeon"}))
            .unwrap();
        assert!(!normal_info["contracts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"].as_str().unwrap().starts_with("dungeon.test_")));
        let info = validation.extension("dnf.contracts", json!({})).unwrap();
        assert_eq!(info["diagnostics"], json!([]));
        let rows = info["contracts"].as_array().unwrap();
        for (id, version) in [
            ("dungeon.catalogue", "1.0"),
            ("dungeon.room", "2.0"),
            ("settlement.stage", "1.0"),
            ("loot.room_items", "1.0"),
        ] {
            assert!(
                rows.iter().any(|row| row["id"] == id
                    && row["contractVersion"] == version
                    && row["assembly"] == "bound"),
                "{id}"
            );
        }
        for kind in [
            "test_damage_monsters",
            "test_kill_monsters",
            "test_clear_room",
            "test_move_room",
        ] {
            let mut request = action(kind, "1.0", args.clone());
            if matches!(kind, "test_damage_monsters" | "test_kill_monsters") {
                request["args"]["monsterUids"] = json!([4]);
            }
            if kind == "test_damage_monsters" {
                request["args"]["damage"] = json!(20);
            }
            assert!(ordinary.validate_action(&request, API).is_err(), "{kind}");
            assert!(ordinary.defer_action(&request).unwrap().is_err(), "{kind}");
            if !cfg!(debug_assertions) {
                assert!(!rows
                    .iter()
                    .any(|row| row["id"] == format!("dungeon.{kind}")));
                assert!(validation.validate_action(&request, API).is_err(), "{kind}");
                assert!(
                    validation.defer_action(&request).unwrap().is_err(),
                    "{kind}"
                );
                assert!(validation.act(request).is_err(), "{kind}");
                continue;
            }
            assert!(validation.validate_action(&request, API).is_ok(), "{kind}");
            assert!(!validation.action_holds_input(&request));
            let row = rows
                .iter()
                .find(|row| row["id"] == format!("dungeon.{kind}"))
                .unwrap();
            assert_eq!(row["options"]["cancellable"], true);
            assert_eq!(row["options"]["deferred"], true);
            assert_eq!(row["options"]["holdsInput"], false);
        }
        #[cfg(debug_assertions)]
        crate::modules::tests::export_profile("DRIVER_TEST_ROOM_MANIFEST", &validation, info);
    }

    #[test]
    fn choice_contract_preserves_difficulty_five_and_requires_cost_consent() {
        let d = assembly(false);
        let mut args = json!({"dungeonId":717,"difficultyIndex":5});
        assert!(d
            .validate_action(&action("select_by_id", "1.1", args.clone()), API)
            .is_ok());
        assert!(d
            .validate_action(&action("enter_selected", "1.1", args.clone()), API)
            .is_err());
        args["acceptUnverifiedCost"] = json!(false);
        assert!(d
            .validate_action(&action("enter_selected", "1.1", args.clone()), API)
            .is_err());
        args["acceptUnverifiedCost"] = json!(true);
        assert!(d
            .validate_action(&action("enter_selected", "1.1", args.clone()), API)
            .is_ok());
        args["difficultyIndex"] = json!(6);
        assert!(d
            .validate_action(&action("enter_selected", "1.1", args), API)
            .is_err());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn validation_scope_is_explicit_and_scripted_targets_cannot_be_killed() {
        let driver = assembly(true);
        let mut args = json!({"expectedRunId":7,"expectedMapIndex":81,"expectedVisitId":12});
        for key in ["test_kill_monsters", "test_damage_monsters"] {
            if key == "test_damage_monsters" {
                args["damage"] = json!(1);
            }
            let check = |p| driver.validate_action(&action(key, "1.0", p), API).is_ok();
            assert!(!check(args.clone()));
            let mut p = args.clone();
            p["allOrdinary"] = json!(true);
            assert!(check(p.clone()));
            p["monsterUids"] = json!([12]);
            assert!(!check(p.clone()));
            p.as_object_mut().unwrap().remove("allOrdinary");
            p["monsterUids"] = json!([12, 12]);
            assert!(!check(p.clone()));
            p["monsterUids"] = json!([12, 15]);
            p["includeScripted"] = json!(true);
            assert_eq!(check(p), key == "test_damage_monsters");
        }
    }
}
