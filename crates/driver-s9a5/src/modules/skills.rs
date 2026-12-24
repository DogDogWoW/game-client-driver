use super::*;
use serde::Deserialize;
use skill_panel::Direction;

fn context(d: &mut S9a5Driver) -> DriverResult<(roster::Binding, u64)> {
    d.client_log.refresh();
    let scene = d
        .roster
        .filter(|_| d.client_log.character_select_entered() == Some(true))
        .ok_or_else(|| DriverError::new("not_loaded", "The active skill owner is unavailable"))?;
    Ok((scene, d.client_log.control_epoch()))
}

fn verify_read(d: &mut S9a5Driver, epoch: u64) -> DriverResult<()> {
    d.client_log.refresh();
    if d.client_log.control_epoch() != epoch {
        return Err(DriverError::new(
            "stale_node",
            "The skill window changed during the read",
        ));
    }
    Ok(())
}

pub(super) fn register(r: &mut Registry<S9a5Driver>, d: &S9a5Driver) {
    if !native_available(d, || d.roster.is_some() && d.client_log.available()) {
        return;
    }
    if native_available(d, skill_bar::supported) {
        r.query("skill.shortcuts", PLAY, |d, _| {
            let (scene, epoch) = context(d)?;
            let visit = d.client_log.room_visit();
            let (value, scope, complete) =
                skill_bar::query(scene, d.client_log.dungeon_entry().is_some())?;
            verify_read(d, epoch)?;
            if d.client_log.room_visit() != visit {
                return Err(learning_dialog::stale());
            }
            Ok(sample(value, scope, complete))
        });
    }
    if native_available(d, skill_bar::levels_supported) {
        dnf_skill::register::learned(r, |d, p| {
            let (scene, epoch) = context(d)?;
            let (value, scope) = skill_bar::learned(scene, parse(p["skillId"].clone())?)?;
            verify_read(d, epoch)?;
            Ok(sample(value, scope, true))
        });
    }
    if native_available(d, skill_bar::layout_supported) {
        r.query("skill.shortcut_state", TOWN, |d, _| {
            let (scene, epoch) = context(d)?;
            let (value, scope, complete) = d.shortcut_window.layout(scene, epoch)?;
            verify_read(d, epoch)?;
            Ok(sample(value, scope, complete))
        });
    }
    if native_available(d, || {
        skill_bar::drag::supported() && skill_bar::levels_supported()
    }) {
        dnf_skill::register::shortcut_move(
            r,
            "1.1",
            DeferredAction {
                begin: begin_drag,
                poll: S9a5Driver::poll_input,
                stop: Some(S9a5Driver::stop_input),
                holds_input: true,
            },
            |p| parse::<skill_bar::drag::Request>(p.clone()).is_ok_and(|request| request.valid()),
        );
    }
    if !native_available(d, skill_panel::supported) {
        return;
    }
    r.query("skill.grid", TOWN, |d, _| {
        let (scene, epoch) = context(d)?;
        let (value, scope, complete) = d.skill_window.read_grid(scene, epoch)?;
        verify_read(d, epoch)?;
        Ok(sample(value, scope, complete))
    });
    r.action("dnf.skill.scroll_grid", TOWN, |d, p| {
        let position = parse::<i32>(p["position"].clone())?;
        let (scene, key) = grid(d, &p)?;
        skill_panel::scroll(scene, key, position).map(dispatched)
    });
    if native_available(d, || {
        skill_panel::select_supported() && skill_panel::draft_supported()
    }) {
        dnf_skill::register::draft(
            r,
            "1.1",
            |d, p| {
                let (scene, key) = grid(d, &p)?;
                skill_panel::select(
                    scene,
                    key,
                    parse(p["skillId"].clone())?,
                    parse(p["level"].clone())?,
                )
                .map(dispatched)
            },
            |d, p| draft(d, p, Direction::Increase),
            |d, p| draft(d, p, Direction::Decrease),
        );
    }
    if native_available(d, || {
        skill_panel::learn_supported() && skill_bar::levels_supported()
    }) {
        r.query("skill.learning", TOWN, learning);
        dnf_skill::register::rank_change(r, learn, confirm);
        for id in ["skill.learn", "skill.confirm_learn"] {
            r.check_action_args(id, "1.1", |p| lesson(p.clone()).is_ok());
        }
    }
}

fn begin_drag(d: &mut S9a5Driver, p: &Value) -> DriverResult<()> {
    let request: skill_bar::drag::Request = parse(p.clone())?;
    let (scene, epoch) = context(d)?;
    let command = request.bind(&mut d.shortcut_window, epoch)?;
    d.start_input(move |stop| skill_bar::drag::drag(scene, command, stop))
}

fn grid(d: &mut S9a5Driver, p: &Value) -> DriverResult<(roster::Binding, skill_panel::Grid)> {
    let (scene, epoch) = context(d)?;
    let key = d
        .skill_window
        .consume(p["windowRef"].as_str().ok_or_else(invalid)?, epoch)?;
    Ok((scene, key))
}

fn draft(d: &mut S9a5Driver, p: Value, direction: Direction) -> DriverResult<ActionOutcome> {
    let (scene, key) = grid(d, &p)?;
    skill_panel::draft(
        scene,
        key,
        parse(p["skillId"].clone())?,
        parse(p["level"].clone())?,
        direction,
    )
    .map(dispatched)
}

fn learning(d: &mut S9a5Driver, _: Value) -> DriverResult<Value> {
    let (scene, epoch) = context(d)?;
    if let Some(pending) = d.pending_learning.as_ref() {
        if pending.learning.epoch == epoch {
            match pending
                .learning
                .read(scene, pending.node.clone(), pending.listed)
            {
                Ok((value, scope)) => {
                    verify_read(d, epoch)?;
                    return Ok(sample(value, scope, false));
                }
                Err(error) if error.code == "stale_node" => {}
                Err(error) => return Err(error),
            }
        }
        d.pending_learning = None;
    }
    let (value, scope) = d.skill_window.read_learning(scene, epoch)?;
    verify_read(d, epoch)?;
    // Neither learning cost nor the optional quest page has independent evidence.
    Ok(sample(value, scope, false))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Lesson {
    character: String,
    window_ref: String,
    skill_id: u32,
    expected_level: u32,
    target_level: u32,
    allow_unknown_cost: bool,
}

fn lesson(p: Value) -> DriverResult<Lesson> {
    let request: Lesson = parse(p)?;
    if !request.allow_unknown_cost
        || request.character.is_empty()
        || request.window_ref.is_empty()
        || request.skill_id >= 512
        || dnf_skill::level_delta(request.expected_level.into(), request.target_level.into())
            .is_none()
    {
        return Err(invalid());
    }
    Ok(request)
}

fn learn(d: &mut S9a5Driver, p: Value) -> DriverResult<ActionOutcome> {
    let request = lesson(p)?;
    let (scene, epoch) = context(d)?;
    if d.pending_learning.is_some() {
        return Err(DriverError::new(
            "confirmation_pending",
            "Read or confirm the original learning request first",
        ));
    }
    let next = d
        .learning_sequence
        .checked_add(1)
        .ok_or_else(learning_dialog::stale)?;
    let key = d.skill_window.consume(&request.window_ref, epoch)?;
    let (detail, learning) = skill_panel::request_learn(
        scene,
        key,
        request.character,
        request.skill_id,
        request.expected_level,
        request.target_level,
    )?;
    if let Some(mut learning) = learning {
        d.client_log.refresh();
        let current = d.client_log.control_epoch();
        if current != epoch && epoch.checked_add(1) != Some(current) {
            return Err(unknown(
                "The learning dialog changed before it could be bound",
            ));
        }
        learning.epoch = current;
        d.learning_sequence = next;
        d.pending_learning = Some(PendingLearning {
            learning,
            node: format!("s9a5:skill_learning:{next}:confirm"),
            listed: false,
        });
    }
    Ok(dispatched(detail))
}

fn confirm(d: &mut S9a5Driver, p: Value) -> DriverResult<ActionOutcome> {
    let request = lesson(p)?;
    let (scene, epoch) = context(d)?;
    let pending = d
        .pending_learning
        .as_ref()
        .filter(|pending| {
            pending.listed && pending.learning.epoch == epoch && pending.node == request.window_ref
        })
        .ok_or_else(learning_dialog::stale)?;
    let result = pending.learning.confirm(
        scene,
        request.character,
        request.skill_id,
        request.expected_level,
        request.target_level,
    );
    if result.is_ok()
        || result
            .as_ref()
            .is_err_and(|e| e.code.eq_ignore_ascii_case("outcome_unknown"))
    {
        d.pending_learning = None;
    }
    result.map(dispatched)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_learning_requires_explicit_cost_authority_and_one_step() {
        let p = json!({"windowRef":"r","character":"QA","skillId":22,"expectedLevel":2,"targetLevel":1,"allowUnknownCost":true});
        assert!(lesson(p.clone()).is_ok());
        for (key, value) in [
            ("targetLevel", json!(0)),
            ("expectedLevel", json!(1)),
            ("skillId", json!(512)),
            ("allowUnknownCost", json!(false)),
            ("direction", json!("decrease")),
        ] {
            let mut bad = p.clone();
            bad[key] = value;
            assert!(lesson(bad).is_err());
        }
    }

    #[test]
    fn s9a5_skill_training_routes_validate_versions_and_read_only_scopes() {
        let mut d = S9a5Driver::new(Default::default(), None);
        d.native_override = Some(true);
        let mut driver = assemble(d);
        let catalog = driver.extension("dnf.contracts", json!({})).unwrap();
        assert_eq!(catalog["diagnostics"], json!([]));
        let rows = catalog["contracts"].as_array().unwrap();
        let check = |id: &str, version: &str, kind: &str| {
            let row = rows
                .iter()
                .find(|row| row["id"] == id && row["contractVersion"] == version)
                .unwrap();
            assert_eq!(row["type"], kind, "{row}");
            assert_eq!(row["implementation"], "implemented", "{row}");
            assert_ne!(row["assembly"], "failed", "{row}");
            if kind == "query" {
                assert_eq!(row["binding"]["name"], "dnf.query", "{row}");
            } else {
                assert_eq!(row["binding"]["method"], "act", "{row}");
            }
        };
        for id in [
            "skill.grid",
            "skill.shortcuts",
            "skill.shortcut_state",
            "skill.learned",
            "skill.learning",
            "combat.vigilante_state",
            "training.panel",
            "training.monster",
            "training.critical",
            "training.health",
            "training.skill_objects",
            "training.cutting_shadow",
            "training.shortcut_icons",
            "training.buff",
            "training.tp",
        ] {
            check(id, "1.0", "query");
        }
        for id in [
            "skill.scroll_grid",
            "skill.select",
            "skill.increase_draft",
            "training.summon",
            "training.clear",
            "training.reset_skill_cooldown",
            "training.return_to_town",
            "training.select_monster",
            "training.select_health",
            "training.set_critical",
        ] {
            check(id, "1.0", "action");
        }
        for id in [
            "skill.learn",
            "skill.confirm_learn",
            "skill.move_shortcut",
            "skill.decrease_draft",
        ] {
            check(id, "1.1", "action");
        }
        let mut query = |id: &str, args| {
            driver.extension(
                "dnf.query",
                json!({"id":id,"contractVersion":"1.0","args":args}),
            )
        };
        for (id, args) in [
            ("skill.grid", json!({"position":1})),
            ("skill.learning", json!({"step":"confirm"})),
            ("training.monster", json!({"monsterId":400})),
            ("training.critical", json!({"checked":true})),
            ("training.health", json!({"index":1,"percent":10})),
        ] {
            assert_eq!(query(id, args).unwrap_err().code, "INVALID_PARAMS");
        }
        assert_eq!(
            query("training.skill_objects", json!({"skillId":115}))
                .unwrap_err()
                .code,
            "missing_option"
        );
        let panel = query("training.panel", json!({})).unwrap();
        assert_eq!(panel["value"]["active"], false);
        assert!(panel["value"]["reason"].is_string());
        assert_eq!(panel["complete"], false);
        let api = ApiVersion { major: 1, minor: 2 };
        let mut action = json!({"kind":"dnf.skill.move_shortcut","contractVersion":"1.1","args":{
            "character":"QA","windowRef":"r","sourceSlot":0,"targetSlot":1,"skillId":7,"level":1,"page":0}});
        driver.validate_action(&action, api).unwrap();
        action["args"]["targetSkillId"] = json!(8);
        assert!(driver.validate_action(&action, api).is_err());
        action["args"]["targetLevel"] = json!(2);
        driver.validate_action(&action, api).unwrap();
        action["contractVersion"] = json!("1.0");
        assert!(driver.validate_action(&action, api).is_err());
    }
}
