use super::*;
use dnf_native::training::{self as evidence, known};
use dnf_native::training_hp;
use dnf_native::training_objects::{self, templates};
use training::Control;

pub(super) fn register(r: &mut Registry<S9a5Driver>, d: &S9a5Driver) {
    if !native_available(d, || d.roster.is_some() && d.client_log.available()) {
        return;
    }
    if native_available(d, world::supported) {
        r.query("combat.vigilante_state", DUNGEON, |d, _| {
            let value = training::ordinary_vigilante(&mut d.client_log, d.roster)?;
            let scope = json!({"dungeonId":value["dungeonId"],"mapIndex":value["mapIndex"],"visitId":value["visit"]});
            let complete = known(&value, &["combatActionState", "weapon", "cooldown111Ms"]);
            Ok(sample(value, scope, complete))
        });
    }
    if !native_available(d, training::supported) {
        return;
    }
    r.query("training.panel", &[], |d, _| {
        let value = training::diagnostic(&mut d.client_log, d.roster)?;
        let scope = json!({"character":value["character"],"visitId":value["visit"]});
        let complete = value["active"] == true
            && known(
                &value,
                &[
                    "totalDamage",
                    "hitCount",
                    "trainingDamage",
                    "actorCareer",
                    "skillCooldowns",
                ],
            )
            && ["summon", "clear", "resetSkillCooldown", "returnToTown"]
                .iter()
                .all(|field| value[*field]["enabled"].is_boolean());
        Ok(sample(value, scope, complete))
    });
    r.query("training.monster", DUNGEON, |d, _| {
        read_control(d, |base, current| {
            training::monster::apply(base, None, current)
        })
    });
    r.query("training.health", DUNGEON, |d, _| {
        read_control(d, |base, current| training::hp::apply(base, None, current))
    });
    r.query("training.critical", DUNGEON, |d, _| {
        read_control(d, |base, current| {
            training::critical::apply(base, None, current)
        })
    });
    r.action_with_evidence(
        "dnf.training.select_monster",
        DUNGEON,
        ActionEvidence::Observed,
        |d, p| {
            let id = parse::<u32>(p["monsterId"].clone())?;
            if id == 0 {
                return Err(invalid());
            }
            write_control(d, &p, move |base, current| {
                training::monster::apply(base, Some(id), current)
            })
        },
    );
    r.action_with_evidence(
        "dnf.training.set_critical",
        DUNGEON,
        ActionEvidence::Observed,
        |d, p| {
            let checked = p["checked"].as_bool().ok_or_else(invalid)?;
            write_control(d, &p, move |base, current| {
                training::critical::apply(base, Some(checked), current)
            })
        },
    );
    r.action_with_evidence(
        "dnf.training.select_health",
        DUNGEON,
        ActionEvidence::Observed,
        |d, p| {
            let selection = training_hp::Selection::from_args(&p, invalid)?;
            write_control(d, &p, move |base, current| {
                training::hp::apply(base, Some(selection), current)
            })
        },
    );
    r.action(Control::Summon.action(), DUNGEON, |d, p| {
        activate(d, p, Control::Summon)
    });
    r.action(Control::Clear.action(), DUNGEON, |d, p| {
        activate(d, p, Control::Clear)
    });
    r.action(Control::Reset.action(), DUNGEON, |d, p| {
        activate(d, p, Control::Reset)
    });
    r.action(Control::Return.action(), DUNGEON, |d, p| {
        activate(d, p, Control::Return)
    });

    r.query("training.skill_objects", DUNGEON, |d, p| {
        let templates = templates(parse(p["skillId"].clone())?)?;
        let (value, scope) = training::observe(
            &mut d.client_log,
            d.roster,
            false,
            move |base, roster, actor| training::skill_objects(base, roster, actor, templates),
        )?;
        let complete = value["objects"].is_array();
        Ok(sample(value, scope, complete))
    });
    r.limits(
        Kind::Query,
        "training.skill_objects",
        "1.0",
        json!({"skillId":{"enum":training_objects::TRACE_SKILLS}}),
    );
    r.query("training.cutting_shadow", DUNGEON, |d, _| {
        observe(d, false, training::cutting_shadow, |v| {
            known(v, &["sequence", "candidates", "hits"])
        })
    });
    r.query("training.shortcut_icons", DUNGEON, |d, _| {
        observe(d, false, training::shortcut_icons, evidence::shortcut_icons)
    });
    r.query("training.buff", DUNGEON, |d, _| {
        observe(d, true, training::buff, evidence::buff)
    });
    r.query("training.tp", DUNGEON, |d, _| {
        observe(
            d,
            true,
            |base, _, actor| skill_bar::training_tp(base, actor),
            |v| evidence::tp(v) && !v["awakening271"].is_null(),
        )
    });
}

fn observe(
    d: &mut S9a5Driver,
    idle: bool,
    native: fn(usize, roster::Binding, (usize, usize)) -> Option<Value>,
    complete: fn(&Value) -> bool,
) -> DriverResult<Value> {
    let (value, scope) = training::observe(&mut d.client_log, d.roster, idle, native)?;
    let complete = complete(&value);
    Ok(sample(value, scope, complete))
}

fn activate(d: &mut S9a5Driver, p: Value, control: Control) -> DriverResult<ActionOutcome> {
    let node = p["node"].as_str().ok_or_else(invalid)?;
    d.training
        .activate(&mut d.client_log, d.roster, control, node)
}

fn read_control(
    d: &mut S9a5Driver,
    native: impl FnOnce(usize, &dyn Fn() -> Option<usize>) -> DriverResult<Value> + Send + 'static,
) -> DriverResult<Value> {
    let mut value = training::control(&mut d.client_log, d.roster, None, native)?;
    let scope = json!({"character":value["character"],"visitId":value["visitId"],
                       "dungeonId":training::DUNGEON,"mapIndex":training::MAP});
    if let Some(fields) = value.as_object_mut() {
        fields.remove("dispatched");
        fields.remove("character");
        fields.remove("visitId");
    }
    Ok(sample(value, scope, true))
}

fn write_control(
    d: &mut S9a5Driver,
    p: &Value,
    native: impl FnOnce(usize, &dyn Fn() -> Option<usize>) -> DriverResult<Value> + Send + 'static,
) -> DriverResult<ActionOutcome> {
    let target = training::Target {
        character: p["character"].as_str().ok_or_else(invalid)?.to_owned(),
        visit: p["visitId"].as_u64().ok_or_else(invalid)?,
    };
    let mut detail = match training::control(&mut d.client_log, d.roster, Some(target), native) {
        Ok(detail) => detail,
        Err(error) if error.code.eq_ignore_ascii_case("outcome_unknown") => {
            let mut receipt = p.clone();
            receipt["partial"] = json!(true);
            receipt["pending"] = json!(true);
            receipt["code"] = json!("OUTCOME_UNKNOWN");
            receipt["reason"] = json!(error.message);
            return Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: receipt,
            });
        }
        Err(error) => return Err(error),
    };
    detail["unchanged"] = json!(detail["dispatched"] == false);
    Ok(observed(detail))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn training_object_families_and_missing_evidence_stay_distinct() {
        assert_eq!(templates(113).unwrap(), training_objects::ARROWS_113);
        for id in [124, 135] {
            assert_eq!(
                templates(id).unwrap(),
                training_objects::for_skill(id).unwrap()
            );
        }
        assert!(templates(115).is_err());
        assert!(!known(
            &json!({"sequence":0,"hits":null}),
            &["sequence", "hits"]
        ));
        assert!(known(
            &json!({"sequence":0,"hits":[]}),
            &["sequence", "hits"]
        ));
    }
}
