use super::{
    driver::{NativeUi, S5a3Driver, CLOSE},
    inventory::{Inventory, InventoryRead, PanelRequest},
    modules::assemble,
    readback::{self, Actor, Frame, Notice, Scene},
};
use driver_api::*;
use driver_dnf_core::ModuleDriver;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

const API: ApiVersion = ApiVersion { major: 1, minor: 2 };
const OPEN: Inventory = Inventory::Open {
    window: 17,
    root: 21,
};
const NOTICE: Notice = Notice {
    window: 22,
    button: 23,
    lines: 24,
};

fn actor() -> Actor {
    Actor {
        object: 7,
        name: "测试".into(),
    }
}
fn read(state: Inventory) -> InventoryRead {
    InventoryRead {
        actor: actor(),
        state,
    }
}
fn town() -> Frame {
    Frame {
        scene: Scene::Town,
        actor: Some(actor()),
        modal: Some(false),
        ..Frame::default()
    }
}
fn host(bound: bool) -> (Frame, Value) {
    (
        if bound { town() } else { Frame::default() },
        json!({"client_window":{"ready":true}}),
    )
}
fn close() -> DriverResult<ActionOutcome> {
    Ok(ActionOutcome {
        status: ActionPhase::Dispatched,
        detail: json!({"dispatched":true,"pid":std::process::id()}),
    })
}
fn native() -> NativeUi {
    NativeUi {
        inventory: |_| Ok(Some(read(Inventory::Closed))),
        set_inventory: |_, _| panic!("unexpected inventory change"),
        roster: || Ok((19, vec!["甲".into(), "乙".into()])),
        select_character: |name, slot| {
            let rows = (native().roster)()?.1;
            let row = readback::unique_row(&rows, &name, slot).ok_or_else(readback::stale)?;
            readback::enter_character(row, row, || panic!(), || true, || true)
        },
        confirm_notice: |_, _| panic!("unexpected confirmation"),
    }
}
fn instance(ui: Option<NativeUi>) -> ModuleDriver<S5a3Driver> {
    let d = assemble(S5a3Driver::new(close, host, || Ok(()), ui));
    assert!(d.diagnostics().is_empty(), "{:?}", d.diagnostics());
    d
}
fn query(d: &mut impl DriverV1, id: &str, args: Value) -> DriverResult<Value> {
    let version = if id == "character.roster" {
        "1.1"
    } else {
        "1.0"
    };
    d.extension(
        "dnf.query",
        json!({"id":id,"contractVersion":version,"args":args}),
    )
}
fn act(id: &str, args: Value) -> Value {
    let version = if id == "character.select" {
        "1.2"
    } else {
        "1.0"
    };
    json!({"kind":format!("dnf.{id}"),"contractVersion":version,"args":args})
}
fn close_action() -> Value {
    act(
        "ui.close_client",
        json!({"pid":std::process::id(),"confirm":true}),
    )
}
fn panel(open: bool, expected: bool) -> Value {
    act(
        "ui.set_panel_open",
        json!({"panel":"inventory","open":open,"expectedOpen":expected,"character":"测试"}),
    )
}

#[test]
fn s5a3_bound_contracts_match_both_profiles() {
    for enabled in [true, false] {
        let mut d = instance(enabled.then(native));
        let mut catalog = d.extension("dnf.contracts", json!({})).unwrap();
        let mut expected = BTreeSet::from([
            ("action", "ui.close_client", "1.0"),
            ("query", "inventory.window_state", "1.0"),
        ]);
        if enabled {
            expected.extend([
                ("action", "ui.set_panel_open", "1.0"),
                ("action", "character.select", "1.2"),
                ("action", "ui.click", "1.0"),
                ("query", "ui.panel_state", "1.0"),
                ("query", "character.roster", "1.1"),
                ("query", "character.current", "1.0"),
            ]);
        }
        let mut actual = BTreeSet::new();
        for row in catalog["contracts"].as_array().unwrap() {
            assert_ne!(
                row["assembly"], "failed",
                "{}: {}",
                row["id"], row["diagnostic"]
            );
            if row["assembly"] != "bound" {
                continue;
            }
            let id = row["id"].as_str().unwrap();
            let kind = row["type"].as_str().unwrap();
            assert!(actual.insert((kind, id, row["contractVersion"].as_str().unwrap())));
            if kind == "action" {
                assert_eq!(row["binding"]["kind"], format!("dnf.{id}"));
                assert!(d
                    .instance_action_capabilities()
                    .iter()
                    .any(|cap| cap.kind == row["binding"]["kind"]));
            } else {
                assert_eq!(row["binding"]["name"], "dnf.query");
            }
            if id == "ui.set_panel_open" {
                assert_eq!(row["options"]["deferred"], true);
                assert_eq!(
                    row["options"]["limits"]["panel"]["enum"],
                    json!(["inventory"])
                );
            }
        }
        assert_eq!(actual, expected);
        assert_eq!(d.close_action(), Some((CLOSE, "1.0")));
        let info = d.info();
        assert!(info.build.ends_with("-x86"));
        for cap in [
            "ui.tree",
            "ui.find",
            "ui.read",
            "state.character_roster_ready",
        ] {
            assert_eq!(info.capabilities.iter().any(|c| c == cap), enabled);
        }
        assert_eq!(d.ui_read_capabilities().len(), usize::from(enabled));
        for field in [
            "ready",
            "responding",
            "quietStartupState",
            "quietStartupActive",
        ] {
            assert!(info
                .capabilities
                .contains(&format!("state.client_window.{field}")));
        }
        assert_eq!(d.identity().unwrap().game_version, "S5A3");
        assert_eq!(
            d.instance_action_capabilities().len(),
            if enabled { 4 } else { 1 }
        );
        assert_eq!(
            d.info()
                .extensions
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            ["dnf.contracts", "dnf.query"]
        );
        assert!(d.instance_event_kinds().is_empty() && d.panels().is_empty());
        assert!(!d.capability_supported("dnf.query", DRIVER_API_VERSION));
        if enabled {
            if let Some(file) = std::env::var_os("DRIVER_TEST_MANIFEST") {
                let mut discovery = json!(d.info());
                discovery["actionCapabilities"] = json!(d.instance_action_capabilities());
                discovery["uiReadCapabilities"] = json!(d.ui_read_capabilities());
                let (kind, version) = d.close_action().unwrap();
                discovery["closeAction"] = json!({"kind":kind,"contractVersion":version});
                catalog["discovery"] = discovery;
                std::fs::write(file, serde_json::to_vec_pretty(&catalog).unwrap()).unwrap();
            }
        }
    }
}

#[test]
fn s5a3_unversioned_and_former_routes_cannot_dispatch() {
    let mut d = instance(Some(native()));
    for kind in ["close", "select_character", "click", "set_panel_open"] {
        let old = json!({"kind":kind});
        assert!(d.validate_action(&old, API).is_err());
        assert!(d.act(old).is_err());
    }
    for name in ["s5a3.inventory_state", "s5a3.character_roster"] {
        assert!(d.extension(name, json!({})).is_err());
    }
    for invalid in [
        json!({"kind":CLOSE,"args":close_action()["args"]}),
        act(
            "ui.close_client",
            json!({"pid":std::process::id(),"confirm":false}),
        ),
        act(
            "ui.close_client",
            json!({"pid":std::process::id()+1,"confirm":true}),
        ),
        act(
            "ui.set_panel_open",
            json!({"panel":"inventory","open":true}),
        ),
        act(
            "ui.set_panel_open",
            json!({"panel":"menu","open":true,"expectedOpen":false,"character":"测试"}),
        ),
        act("ui.click", json!({"node":"other"})),
        act(
            "ui.click",
            json!({"node":"s5a3:confirm_key_notice:1","guardInventoryGeneration":true}),
        ),
        act("character.select", json!({"name":"甲","slot":400})),
        act("character.select", json!({"name":"甲".repeat(32)})),
    ] {
        assert!(d.validate_action(&invalid, API).is_err(), "{invalid}");
        assert!(d.act(invalid).is_err());
    }
    assert!(d
        .validate_action(&close_action(), DRIVER_API_VERSION)
        .is_err());
    assert!(query(&mut d, "ui.panel_state", json!({"panel":"menu"})).is_err());
    assert!(query(&mut d, "character.roster", json!({"page":1})).is_err());
}

#[test]
fn missing_native_binding_yields_unknown_and_refuses_dispatch() {
    let mut d = instance(None);
    assert_eq!(d.state().unwrap()["scene"], "unknown");
    assert!(d.tree(None).is_err());
    assert_eq!(
        query(&mut d, "inventory.window_state", json!({})).unwrap(),
        json!({"value":{"open":null,"windowRef":null},"scope":{},"complete":false})
    );
    assert!(query(&mut d, "character.roster", json!({})).is_err());
    assert!(d.defer_action(&panel(true, false)).unwrap().is_err());
    assert!(d
        .act(act("character.select", json!({"name":"甲"})))
        .is_err());
    assert_eq!(
        d.act(close_action()).unwrap().status,
        ActionPhase::Dispatched
    );
    assert_eq!(d.act(close_action()).unwrap_err().code, "CLIENT_CLOSING");
}

#[test]
fn window_readiness_distinguishes_absent_and_unverified() {
    static READY: AtomicU8 = AtomicU8::new(0);
    let mut d = assemble(S5a3Driver::new(
        close,
        |bound| {
            assert!(!bound);
            let ready = match READY.load(Ordering::Relaxed) {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            };
            (Frame::default(), json!({"client_window":{"ready":ready}}))
        },
        || Ok(()),
        None,
    ));
    for (index, expected) in [json!(false), json!(true), Value::Null]
        .into_iter()
        .enumerate()
    {
        READY.store(index as u8, Ordering::Relaxed);
        let s = d.state().unwrap();
        assert_eq!(s["details"]["client_window"]["ready"], expected);
        assert_eq!(s["modal"], "unknown");
    }
}

#[test]
fn inventory_read_keeps_unknown_distinct_from_a_closed_window() {
    static SAMPLE: AtomicU8 = AtomicU8::new(0);
    let mut ui = native();
    ui.inventory = |_| {
        let mut current = read(OPEN);
        match SAMPLE.load(Ordering::Relaxed) {
            0 => current.state = Inventory::Closed,
            1 => {}
            2 => return Ok(None),
            3 => current.actor.object += 1,
            4 => current.actor.name = "乙".into(),
            5 => {
                current.state = Inventory::Open {
                    window: 17,
                    root: 22,
                }
            }
            _ => return Err(readback::stale()),
        }
        Ok(Some(current))
    };
    let mut d = instance(Some(ui));
    let state =
        |d: &mut ModuleDriver<S5a3Driver>| query(d, "inventory.window_state", json!({})).unwrap();
    let baseline =
        |d: &mut ModuleDriver<S5a3Driver>| query(d, "ui.panel_state", json!({"panel":"inventory"}));
    assert_eq!(
        state(&mut d)["value"],
        json!({"open":false,"windowRef":null})
    );
    SAMPLE.store(1, Ordering::Relaxed);
    let mut current = state(&mut d);
    assert_eq!(current["value"]["open"], true);
    assert_eq!(baseline(&mut d).unwrap(), current);
    let id = current["value"]["windowRef"].as_str().unwrap();
    assert_eq!(d.tree(None).unwrap()[0].id, id);
    assert_eq!(d.ui_read(id).unwrap().node.role, "window");
    assert!(d.tree(Some(id)).unwrap().is_empty());
    assert!(instance(Some(ui)).ui_read(id).is_err());
    for mode in [2, 0, 3, 4, 5, 6] {
        SAMPLE.store(mode, Ordering::Relaxed);
        let old = current["value"]["windowRef"].as_str().unwrap();
        assert!(matches!(d.ui_read(old),Err(e) if e.code=="stale_node"));
        if mode == 2 || mode == 6 {
            assert_eq!(state(&mut d)["complete"], false);
            assert_eq!(baseline(&mut d).unwrap_err().code, "not_loaded");
        }
        SAMPLE.store(1, Ordering::Relaxed);
        let next = state(&mut d);
        assert_ne!(next["value"]["windowRef"], old);
        current = next;
    }
}

#[test]
fn s5a3_state_decodes_one_scene_and_skips_unneeded_reads() {
    static SNAPSHOTS: AtomicUsize = AtomicUsize::new(0);
    static SCENES: AtomicUsize = AtomicUsize::new(0);
    let mut ui = native();
    ui.inventory = |_| panic!("state must not fetch windows");
    ui.roster = || panic!("state must not enumerate the roster");
    let mut d = assemble(S5a3Driver::new(
        close,
        |bound| {
            assert!(bound);
            SNAPSHOTS.fetch_add(1, Ordering::Relaxed);
            let frame = Frame::read(
                || {
                    SCENES.fetch_add(1, Ordering::Relaxed);
                    Scene::CharacterSelect(39)
                },
                || panic!("no actor on selection"),
                |manager| {
                    assert_eq!(manager, 39);
                    Some(true)
                },
                || Some(false),
                || panic!("no town notice"),
            );
            (frame, json!({}))
        },
        || Ok(()),
        Some(ui),
    ));
    let s = d.state().unwrap();
    assert_eq!(s["scene"], "character_select");
    assert_eq!(s["details"]["character_roster_ready"], true);
    assert_eq!(SNAPSHOTS.load(Ordering::Relaxed), 1);
    assert_eq!(SCENES.load(Ordering::Relaxed), 1);
    assert_eq!(
        query(&mut d, "character.current", json!({})).unwrap()["value"],
        json!({"scene":"character_select","name":null})
    );
    let unknown = Frame::read(
        || Scene::Unknown,
        || panic!(),
        |_| panic!(),
        || None,
        || panic!(),
    );
    assert!(!unknown.interactive(Some(true), Some(true)));
    let mut select = Frame {
        scene: Scene::CharacterSelect(39),
        roster_ready: Some(true),
        ..Frame::default()
    };
    for no in [Some(false), None] {
        assert!(!select.interactive(no, Some(true)));
        assert!(!town().interactive(Some(true), no));
    }
    assert!(select.interactive(Some(true), Some(true)));
    select.roster_ready = Some(false);
    assert!(!select.interactive(Some(true), Some(true)));
    let mut frame = Frame::read(
        || Scene::Town,
        || Some(actor()),
        |_| panic!(),
        || Some(false),
        || panic!(),
    );
    assert!(frame.interactive(Some(true), Some(true)));
    frame.actor = None;
    assert!(!frame.interactive(Some(true), Some(true)));
}

#[test]
fn s5a3_bounded_reads_reject_corruption_and_truncation() {
    use readback::{
        matches_notice, rows, terminated, visible, KEY_NOTICE_TEXT, NAME_LIMIT, ROSTER_STRIDE,
    };
    let begin = 64;
    assert_eq!(rows(0, 0, |_| panic!()).unwrap().len(), 0);
    assert_eq!(
        rows(begin, begin + 400 * ROSTER_STRIDE, |at| Some(
            at.to_string()
        ))
        .unwrap()
        .len(),
        400
    );
    for end in [begin - 1, begin + 1, begin + 401 * ROSTER_STRIDE] {
        assert!(rows(begin, end, |_| panic!()).is_none());
    }
    assert!(rows(0, ROSTER_STRIDE, |_| panic!()).is_none());
    assert!(rows(begin, begin + 2 * ROSTER_STRIDE, |at| (at == begin)
        .then(|| "first".to_owned()))
    .is_none());
    for limit in [NAME_LIMIT, 100] {
        assert_eq!(
            terminated(limit, |i| Some(if i + 1 == limit { 0 } else { 65 }))
                .unwrap()
                .len(),
            limit - 1
        );
        assert!(terminated(limit, |_| Some(65)).is_none());
        assert!(terminated(limit, |_| None).is_none());
        assert!(terminated(limit, |_| Some(0)).is_none());
        assert!(terminated(limit, |i| Some(if i == 0 { 0xd800 } else { 0 })).is_none());
    }
    assert_eq!(visible(32, |_| Some(1), |n| Some(n - 1)), Some(true));
    assert_eq!(visible(33, |_| Some(1), |n| Some(n - 1)), None);
    assert_eq!(visible(1, |_| Some(0), |_| panic!()), Some(false));
    assert_eq!(visible(1, |_| Some(2), |_| panic!()), None);
    assert_eq!(visible(1, |_| Some(1), |_| None), None);
    assert_eq!(visible(1, |_| Some(1), |n| Some(n)), None);
    for bytes in [0, 3, 44] {
        assert!(!matches_notice(bytes, |_| panic!()));
    }
    assert!(matches_notice(4, |_| Some(KEY_NOTICE_TEXT.into())));
    assert!(matches_notice(40, |i| Some(
        if i == 9 { KEY_NOTICE_TEXT } else { " " }.into()
    )));
    assert!(!matches_notice(8, |i| (i == 0).then(|| KEY_NOTICE_TEXT.to_owned())));
    assert!(!matches_notice(4, |_| Some(format!("{KEY_NOTICE_TEXT}x"))));
    assert!(!matches_notice(4, |_| Some(
        KEY_NOTICE_TEXT.chars().skip(1).collect()
    )));
}

#[test]
fn s5a3_roster_requires_uniqueness_and_selection_keeps_partial_evidence() {
    let mut d = instance(Some(native()));
    assert_eq!(
        query(&mut d, "character.roster", json!({})).unwrap()["value"],
        json!({"characters":[{"name":"甲","slot":0},{"name":"乙","slot":1}]})
    );
    let target = |args| act("character.select", args);
    assert_eq!(
        d.act(target(json!({"name":"乙","slot":1}))).unwrap().detail["slot"],
        1
    );
    assert_eq!(
        d.act(target(json!({"name":"乙"}))).unwrap().status,
        ActionPhase::Dispatched
    );
    assert!(d.act(target(json!({"name":"乙","slot":0}))).is_err());
    assert!(d.act(target(json!({"name":"丙"}))).is_err());
    let duplicate = vec!["乙".to_owned(), "乙".to_owned()];
    assert_eq!(readback::unique_row(&duplicate, "乙", Some(1)), None);
    let rejected = readback::enter_character(2, 2, || panic!(), || false, || panic!()).unwrap_err();
    assert_eq!(rejected.code, "stale_context");
    let mut focused = false;
    let partial =
        readback::enter_character(2, 1, || focused = true, || false, || panic!()).unwrap();
    assert!(focused);
    assert_eq!(partial.detail["entryDispatched"], false);
    assert_eq!(partial.detail["partial"], true);
    let unknown = readback::enter_character(2, 2, || panic!(), || true, || false).unwrap();
    assert_eq!(unknown.detail["entryDispatched"], true);
    assert_eq!(unknown.detail["code"], "OUTCOME_UNKNOWN");
    assert_eq!(unknown.status, ActionPhase::Dispatched);
    let mut ui = native();
    ui.roster = || Err(DriverError::new("not_loaded", "incomplete row"));
    assert_eq!(
        query(&mut instance(Some(ui)), "character.roster", json!({}))
            .unwrap_err()
            .code,
        "not_loaded"
    );
}

#[test]
fn s5a3_notice_rechecks_current_button_actor_and_presentation_once() {
    static MODE: AtomicU8 = AtomicU8::new(0);
    static CLICKS: AtomicUsize = AtomicUsize::new(0);
    fn frame(_: bool) -> (Frame, Value) {
        let mode = MODE.load(Ordering::Relaxed);
        let mut frame = town();
        frame.modal = Some(mode != 0);
        frame.notice = match mode {
            0 => None,
            2 => Some(Notice {
                button: 99,
                ..NOTICE
            }),
            _ => Some(NOTICE),
        };
        if mode == 3 {
            frame.actor.as_mut().unwrap().object += 1;
        }
        (frame, json!({}))
    }
    let mut ui = native();
    ui.confirm_notice = |actor, notice| {
        let current = frame(true).0;
        if current.actor != Some(actor) || current.notice != Some(notice) {
            return Err(readback::stale());
        }
        CLICKS.fetch_add(1, Ordering::Relaxed);
        Ok(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: json!({"dispatched":true}),
        })
    };
    let make = || assemble(S5a3Driver::new(close, frame, || Ok(()), Some(ui)));
    let mut d = make();
    let node = |d: &mut ModuleDriver<S5a3Driver>| {
        d.state().unwrap()["details"]["key_notice_confirmation"].clone()
    };
    let click = |id: &Value| act("ui.click", json!({"node":id}));
    assert_eq!(node(&mut d), Value::Null);
    MODE.store(1, Ordering::Relaxed);
    let id = node(&mut d);
    assert_eq!(id, node(&mut d));
    let mut other = make();
    assert_ne!(node(&mut other), id);
    assert!(other.act(click(&id)).is_err());
    MODE.store(2, Ordering::Relaxed);
    assert_eq!(d.act(click(&id)).unwrap_err().code, "stale_context");
    let second = node(&mut d);
    assert_ne!(second, id);
    MODE.store(3, Ordering::Relaxed);
    assert!(d.act(click(&second)).is_err());
    let third = node(&mut d);
    MODE.store(0, Ordering::Relaxed);
    assert_eq!(node(&mut d), Value::Null);
    MODE.store(3, Ordering::Relaxed);
    let reopened = node(&mut d);
    assert_ne!(third, reopened);
    assert!(d.act(click(&third)).is_err());
    assert_eq!(
        d.act(click(&reopened)).unwrap().status,
        ActionPhase::Dispatched
    );
    assert_eq!(node(&mut d), Value::Null);
    assert!(d.act(click(&reopened)).is_err());
    assert_eq!(CLICKS.load(Ordering::Relaxed), 1);
}

#[test]
fn s5a3_inventory_commits_only_with_exact_baseline_and_clear_modal() {
    let mut request = PanelRequest {
        name: actor().name,
        object: Some(actor().object),
        expected: false,
        open: true,
    };
    for modal in [Some(true), None] {
        assert!(request
            .commit(read(Inventory::Closed), modal, |_| panic!())
            .is_err());
    }
    // Even if the desired target is already displayed, a false expectedOpen is stale.
    assert!(request
        .commit(read(OPEN), Some(false), |_| panic!())
        .is_err());
    let mut other = read(Inventory::Closed);
    other.actor.object += 1;
    assert!(request.commit(other, Some(false), |_| panic!()).is_err());
    let mut other = read(Inventory::Closed);
    other.actor.name = "other".into();
    assert!(request.commit(other, Some(false), |_| panic!()).is_err());
    request.expected = true;
    assert_eq!(
        request
            .commit(read(OPEN), Some(false), |_| panic!())
            .unwrap(),
        actor()
    );
    request.open = false;
    assert!(request.commit(read(OPEN), Some(false), |_| None).is_err());
}

fn wake_on_completion(driver: &mut impl DriverV1) -> mpsc::Receiver<()> {
    let (notify, wake) = mpsc::sync_channel(1);
    driver.set_action_waker(Arc::new(move || {
        let _ = notify.try_send(());
    }));
    wake
}

#[test]
fn s5a3_deferred_inventory_dispatches_once_and_keeps_queries_available() {
    static CHANGES: AtomicUsize = AtomicUsize::new(0);
    static COMMITTED: AtomicBool = AtomicBool::new(false);
    static READS: AtomicUsize = AtomicUsize::new(0);
    let mut ui = native();
    ui.inventory = |_| {
        READS.fetch_add(1, Ordering::Relaxed);
        Ok(Some(read(if COMMITTED.load(Ordering::Acquire) {
            Inventory::Closed
        } else {
            OPEN
        })))
    };
    ui.set_inventory = |request, _| {
        request.commit(read(OPEN), Some(false), |open| {
            assert!(!open);
            CHANGES.fetch_add(1, Ordering::Relaxed);
            Some(())
        })
    };
    let mut d = instance(Some(ui));
    let wake = wake_on_completion(&mut d);
    d.state().unwrap();
    let noop = panel(true, true);
    d.defer_action(&noop).unwrap().unwrap();
    wake.recv_timeout(Duration::from_secs(2)).unwrap();
    let unchanged = d.poll_action().unwrap().unwrap();
    assert_eq!(unchanged.status, ActionPhase::Observed);
    assert_eq!(unchanged.detail["dispatched"], false);
    assert_eq!(READS.load(Ordering::Relaxed), 0);

    let old_root = d.tree(None).unwrap().remove(0).id;
    let change = panel(false, true);
    d.defer_action(&change).unwrap().unwrap();
    assert!(d.poll_action().is_none());
    assert!(d.ui_read(&old_root).is_err());
    assert_eq!(d.act(close_action()).unwrap_err().code, "ACTION_BUSY");
    assert_eq!(
        d.defer_action(&change).unwrap().unwrap_err().code,
        "ACTION_BUSY"
    );
    assert_eq!(
        query(&mut d, "ui.panel_state", json!({"panel":"inventory"})).unwrap()["value"]["open"],
        true
    );
    COMMITTED.store(true, Ordering::Release);
    wake.recv_timeout(Duration::from_secs(2)).unwrap();
    let closed = d.poll_action().unwrap().unwrap();
    assert_eq!(closed.status, ActionPhase::Observed);
    assert_eq!(closed.detail["open"], false);
    assert_eq!(closed.detail["dispatched"], true);
    assert!(d.poll_action().is_none());
    assert_eq!(CHANGES.load(Ordering::Relaxed), 1);
    assert!(READS.load(Ordering::Relaxed) >= 2);
}

#[test]
fn s5a3_unconfirmed_inventory_obeys_one_deadline_and_requires_readback() {
    static CHANGES: AtomicUsize = AtomicUsize::new(0);
    static CONFIRMED: AtomicBool = AtomicBool::new(false);
    static READS: AtomicUsize = AtomicUsize::new(0);
    static DEADLINE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let mut ui = native();
    ui.set_inventory = |request, deadline| {
        DEADLINE.set(deadline).unwrap();
        request.commit(read(Inventory::Closed), Some(false), |open| {
            assert!(open);
            CHANGES.fetch_add(1, Ordering::Relaxed);
            Some(())
        })
    };
    ui.inventory = |deadline| {
        if CONFIRMED.load(Ordering::Acquire) {
            return Ok(Some(read(OPEN)));
        }
        assert_eq!(DEADLINE.get(), Some(&deadline));
        READS.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    };
    let mut d = instance(Some(ui));
    let wake = wake_on_completion(&mut d);
    let change = panel(true, false);
    d.defer_action(&change).unwrap().unwrap();
    wake.recv_timeout(Duration::from_secs(2)).unwrap();
    let unconfirmed = d.poll_action().unwrap().unwrap();
    assert_eq!(unconfirmed.status, ActionPhase::Dispatched);
    assert_eq!(unconfirmed.detail["code"], "OUTCOME_UNKNOWN");
    assert_eq!(
        d.defer_action(&change).unwrap().unwrap_err().code,
        "OUTCOME_UNKNOWN"
    );
    assert_eq!(CHANGES.load(Ordering::Relaxed), 1);
    assert!((1..=24).contains(&READS.load(Ordering::Relaxed)));
    CONFIRMED.store(true, Ordering::Release);
    assert_eq!(
        query(&mut d, "inventory.window_state", json!({})).unwrap()["value"]["open"],
        true
    );
    d.action_ready().unwrap();
    assert_eq!(CHANGES.load(Ordering::Relaxed), 1);
}

#[test]
fn s5a3_unreleased_hook_and_queued_scope_block_conflicting_writes() {
    let mut d = assemble(S5a3Driver::new(
        || panic!(),
        host,
        || Err(DriverError::new("WINDOW_RELEASE_UNCONFIRMED", "unverified")),
        Some(native()),
    ));
    assert!(d.guard_queued_actions());
    let baseline = d.state().unwrap();
    for field in [
        "control_epoch",
        "key_notice_confirmation",
        "character_roster_ready",
    ] {
        let mut changed = baseline.clone();
        changed["details"][field] = json!("changed");
        assert_ne!(d.control_scope(&baseline), d.control_scope(&changed));
    }
    assert_eq!(
        d.act(close_action()).unwrap_err().code,
        "WINDOW_RELEASE_UNCONFIRMED"
    );
    assert_eq!(
        d.defer_action(&panel(true, false))
            .unwrap()
            .unwrap_err()
            .code,
        "WINDOW_RELEASE_UNCONFIRMED"
    );
    assert_eq!(
        query(&mut d, "character.current", json!({})).unwrap()["value"]["name"],
        "测试"
    );
}

#[test]
fn s5a3_uncertain_entry_cannot_be_resent_before_independent_town_evidence() {
    static SENT: AtomicUsize = AtomicUsize::new(0);
    static TOWN: AtomicBool = AtomicBool::new(false);
    let mut ui = native();
    ui.select_character = |_, _| {
        SENT.fetch_add(1, Ordering::Relaxed);
        readback::enter_character(0, 0, || panic!(), || true, || false)
    };
    let mut d = assemble(S5a3Driver::new(
        close,
        |_| {
            let frame = if TOWN.load(Ordering::Relaxed) {
                town()
            } else {
                Frame {
                    scene: Scene::CharacterSelect(19),
                    roster_ready: Some(true),
                    ..Frame::default()
                }
            };
            (frame, json!({}))
        },
        || Ok(()),
        Some(ui),
    ));
    let select = act("character.select", json!({"name":"测试"}));
    let outcome = d.act(select.clone()).unwrap();
    assert_eq!(outcome.detail["requestedCharacter"], "测试");
    assert_eq!(outcome.detail["pending"], true);
    assert_eq!(
        d.state().unwrap()["details"]["character_entry_unconfirmed"],
        true
    );
    assert_eq!(d.act(select).unwrap_err().code, "OUTCOME_UNKNOWN");
    assert_eq!(SENT.load(Ordering::Relaxed), 1);
    TOWN.store(true, Ordering::Relaxed);
    assert_eq!(
        query(&mut d, "character.current", json!({})).unwrap()["value"],
        json!({"scene":"town","name":"测试"})
    );
    assert_eq!(
        d.state().unwrap()["details"]["character_entry_unconfirmed"],
        false
    );
}

#[test]
fn s5a3_consumed_notice_survives_lost_samples_for_both_dispatch_outcomes() {
    static MODE: AtomicU8 = AtomicU8::new(0);
    static UNKNOWN: AtomicBool = AtomicBool::new(false);
    static SENT: AtomicUsize = AtomicUsize::new(0);
    fn snapshot(_: bool) -> (Frame, Value) {
        let mut frame = Frame {
            modal: Some(true),
            notice: Some(NOTICE),
            ..town()
        };
        match MODE.load(Ordering::Relaxed) {
            1 => frame = Frame::default(),
            2 => {
                frame.modal = None;
                frame.notice = None;
            }
            3 => frame.notice = None, // blocking UI, button temporarily unreadable
            4 => frame = town(),
            5 => {
                frame.notice = Some(Notice {
                    lines: 91,
                    ..NOTICE
                })
            }
            6 => frame.actor.as_mut().unwrap().object += 1,
            7 => {
                frame = Frame {
                    scene: Scene::CharacterSelect(31),
                    roster_ready: Some(true),
                    ..Frame::default()
                }
            }
            _ => {}
        }
        (frame, json!({}))
    }
    let mut ui = native();
    ui.confirm_notice = |_, _| {
        SENT.fetch_add(1, Ordering::Relaxed);
        if UNKNOWN.load(Ordering::Relaxed) {
            Err(DriverError::new(
                "OUTCOME_UNKNOWN",
                "missing callback receipt",
            ))
        } else {
            Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: json!({"dispatched":true}),
            })
        }
    };
    let node = |d: &mut ModuleDriver<S5a3Driver>, mode| {
        MODE.store(mode, Ordering::Relaxed);
        d.state().unwrap()["details"]["key_notice_confirmation"].clone()
    };
    for unknown in [false, true] {
        UNKNOWN.store(unknown, Ordering::Relaxed);
        for proof in [4, 5, 6, 7] {
            let mut d = assemble(S5a3Driver::new(close, snapshot, || Ok(()), Some(ui)));
            SENT.store(0, Ordering::Relaxed);
            let old = node(&mut d, 0);
            assert!(old.is_string());
            let click = act("ui.click", json!({"node":old}));
            assert_eq!(d.act(click.clone()).is_err(), unknown);
            for lost in [1, 2, 3] {
                assert_eq!(node(&mut d, lost), Value::Null);
                assert_eq!(node(&mut d, 0), Value::Null);
                assert!(d.act(click.clone()).is_err());
            }
            assert_eq!(SENT.load(Ordering::Relaxed), 1);
            let mut fresh = node(&mut d, proof);
            if proof == 4 || proof == 7 {
                assert_eq!(fresh, Value::Null);
                fresh = node(&mut d, 0);
            }
            assert!(fresh.is_string());
            assert_ne!(fresh, old);
            assert!(d.act(click).is_err());
            assert_eq!(SENT.load(Ordering::Relaxed), 1);
        }
    }
}

#[test]
fn s5a3_pending_panel_unlocks_on_verified_scope_exit_only_after_window_release() {
    static MODE: AtomicU8 = AtomicU8::new(0);
    static READY: AtomicBool = AtomicBool::new(true);
    fn snapshot(_: bool) -> (Frame, Value) {
        let mode = MODE.load(Ordering::Relaxed);
        let frame = match mode {
            0 => Frame::default(),
            2..=4 => Frame {
                scene: Scene::CharacterSelect(17),
                roster_ready: match mode {
                    2 => None,
                    3 => Some(false),
                    _ => Some(true),
                },
                ..Frame::default()
            },
            5 => Frame {
                actor: Some(Actor {
                    object: 42,
                    ..actor()
                }),
                ..town()
            },
            6 => Frame {
                actor: Some(Actor {
                    name: "乙".into(),
                    ..actor()
                }),
                ..town()
            },
            _ => town(),
        };
        (frame, json!({}))
    }
    let mut ui = native();
    ui.set_inventory =
        |request, _| request.commit(read(Inventory::Closed), Some(false), |_| Some(()));
    ui.inventory = |_| {
        // Losing the original actor while polling must not silently confirm the effect.
        let mut changed = read(Inventory::Closed);
        changed.actor.object += 1;
        Ok(Some(changed))
    };
    for proof in [4, 5, 6] {
        let mut d = assemble(S5a3Driver::new(
            close,
            snapshot,
            || {
                if READY.load(Ordering::Relaxed) {
                    Ok(())
                } else {
                    Err(DriverError::new(
                        "WINDOW_RELEASE_UNCONFIRMED",
                        "worker still active",
                    ))
                }
            },
            Some(ui),
        ));
        let wake = wake_on_completion(&mut d);
        d.defer_action(&panel(true, false)).unwrap().unwrap();
        wake.recv_timeout(Duration::from_secs(2)).unwrap();
        let receipt = d.poll_action().unwrap().unwrap();
        assert_eq!(receipt.detail["code"], "OUTCOME_UNKNOWN");
        for lost in [0, 1, 2, 3] {
            MODE.store(lost, Ordering::Relaxed);
            d.state().unwrap();
            assert_eq!(d.action_ready().unwrap_err().code, "OUTCOME_UNKNOWN");
        }
        READY.store(false, Ordering::Relaxed);
        MODE.store(proof, Ordering::Relaxed);
        d.state().unwrap();
        READY.store(true, Ordering::Relaxed);
        assert_eq!(d.action_ready().unwrap_err().code, "OUTCOME_UNKNOWN");
        d.state().unwrap();
        d.action_ready().unwrap();
        assert_eq!(
            d.act(close_action()).unwrap().status,
            ActionPhase::Dispatched
        );
        assert_eq!(receipt.status, ActionPhase::Dispatched);
        assert_eq!(receipt.detail["pending"], true);
    }
}
