use super::*;
use dnf_native::{Direction, MovementGait};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Movement {
    direction: Direction,
    duration_ms: u32,
    #[serde(default)]
    gait: MovementGait,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Chord {
    binding_ids: [String; 2],
    duration_ms: u32,
    #[serde(default)]
    lead_frames: u16,
    #[serde(default)]
    gait: MovementGait,
}

fn chord_allowed(args: &Value) -> bool {
    let Ok(c) = serde_json::from_value::<Chord>(args.clone()) else {
        return false;
    };
    dnf_input::valid_chord(
        &c.binding_ids[0],
        &c.binding_ids[1],
        c.gait == MovementGait::Run,
        c.lead_frames.into(),
        action_binding::valid,
    )
}

fn binding(d: &S9a5Driver) -> DriverResult<roster::Binding> {
    d.roster
        .ok_or_else(|| DriverError::new("not_loaded", "The current scene is unavailable"))
}

fn held(
    r: &mut Registry<S9a5Driver>,
    kind: &'static str,
    scenes: &'static [&'static str],
    transport: &'static str,
    begin: fn(&mut S9a5Driver, &Value) -> DriverResult<()>,
) {
    r.deferred_action(
        kind.strip_prefix("dnf.").unwrap(),
        "1.0",
        ActionCapability {
            kind,
            evidence: ActionEvidence::DispatchOnly,
            transport,
            scenes,
        },
        DeferredAction {
            begin,
            poll: S9a5Driver::poll_input,
            stop: Some(S9a5Driver::stop_input),
            holds_input: true,
        },
    );
}

fn available_movement(d: &mut S9a5Driver) -> DriverResult<roster::Binding> {
    d.client_log.refresh();
    if d.client_log.room_input_blocked() {
        return Err(DriverError::new(
            "input_blocked",
            "A modal control or movie blocks movement",
        ));
    }
    binding(d)
}

pub(super) fn register(r: &mut Registry<S9a5Driver>, d: &S9a5Driver) {
    let keyboard = native_available(d, keyboard::supported);
    let bindings = keyboard && native_available(d, action_binding::supported);
    if keyboard {
        r.query("input.key_bindings", &[], |_, p| {
            let value = keyboard::key_bindings(parse(p["logicalIds"].clone())?)?;
            let complete = value["status"] == "ready";
            Ok(sample(value, json!({"source":"native_keyboard"}), complete))
        });
        r.limits(
            Kind::Query,
            "input.key_bindings",
            "1.0",
            json!({"logicalIds":{"maxItems":keyboard::KEY_COUNT}}),
        );
        held(r, "dnf.input.tap_key", &[], "native_key_frame", |d, p| {
            let key: String = parse(p["key"].clone())?;
            d.start_input(move |stop| keyboard::tap(&key, stop))
        });
        r.check_action_args("input.tap_key", "1.0", |p| {
            p["key"]
                .as_str()
                .is_some_and(|key| window::virtual_key(key).is_ok())
        });
        held(r, "dnf.input.press_key", &[], "native_key_frame", |d, p| {
            let index = parse(p["engineKeyIndex"].clone())?;
            let duration = parse(p["durationMs"].clone())?;
            d.start_input(move |stop| keyboard::press_key(index, duration, stop))
        });
    } else {
        r.disabled(
            Kind::Query,
            "input.key_bindings",
            "1.0",
            "keyboard_unavailable",
        );
        for id in ["input.tap_key", "input.press_key"] {
            r.disabled(Kind::Action, id, "1.0", "keyboard_unavailable");
        }
    }
    if bindings {
        r.query("input.action_binding", &[], |_, p| {
            let value = keyboard::binding_details(parse(p["bindingId"].clone())?)?;
            Ok(sample(value, json!({"bindingId":p["bindingId"]}), true))
        });
        r.query("input.movement_bindings", &[], |_, _| {
            Ok(sample(
                keyboard::movement_bindings()?,
                json!({"source":"native_action_binding"}),
                true,
            ))
        });
        held(
            r,
            "dnf.input.press_binding",
            &[],
            "native_key_frame",
            |d, p| {
                let id = parse(p["bindingId"].clone())?;
                let duration = parse(p["durationMs"].clone())?;
                let ordinary = training::ordinary_visit(&mut d.client_log).is_some();
                d.start_input(move |stop| {
                    keyboard::press_observed_binding(id, duration, ordinary, stop)
                })
            },
        );
        r.check_action_args("input.press_binding", "1.0", |p| {
            p["bindingId"].as_str().is_some_and(action_binding::valid)
        });
    } else {
        for id in ["input.action_binding", "input.movement_bindings"] {
            r.disabled(Kind::Query, id, "1.0", "bindings_unavailable");
        }
        r.disabled(
            Kind::Action,
            "input.press_binding",
            "1.0",
            "bindings_unavailable",
        );
    }
    if bindings && native_available(d, || d.roster.is_some() && world::supported()) {
        held(
            r,
            "dnf.input.press_binding_chord",
            DUNGEON,
            "native_key_frame",
            |d, p| {
                let c: Chord = parse(p.clone())?;
                let scene = available_movement(d)?;
                d.start_input(move |stop| {
                    keyboard::press_binding_chord(
                        c.binding_ids,
                        c.duration_ms,
                        c.lead_frames,
                        c.gait == MovementGait::Run,
                        scene,
                        stop,
                    )
                })
            },
        );
        r.check_action_args("input.press_binding_chord", "1.0", chord_allowed);
        let run = native_available(d, keyboard::supports_run_chord);
        r.options(
            Kind::Action,
            "input.press_binding_chord",
            "1.0",
            json!({"leadFrames":true,"runGesture":run}),
        );
        if !run {
            r.limits(
                Kind::Action,
                "input.press_binding_chord",
                "1.0",
                json!({"gait":{"enum":["walk"]}}),
            );
        }
    } else {
        r.disabled(
            Kind::Action,
            "input.press_binding_chord",
            "1.0",
            "chord_unavailable",
        );
    }
    if native_available(d, || d.roster.is_some() && town_move::supported()) {
        held(
            r,
            "dnf.input.move",
            if bindings { PLAY } else { TOWN },
            "native_movement",
            |d, p| {
                let m: Movement = parse(p.clone())?;
                let scene = available_movement(d)?;
                d.start_input(move |stop| {
                    town_move::walk(scene, m.direction, m.duration_ms, m.gait, stop)
                })
            },
        );
        r.options(Kind::Action, "input.move", "1.0", json!({"native":true}));
        r.limits(
            Kind::Action,
            "input.move",
            "1.0",
            json!({"direction":{"enum":["left","right","up","down"]},"gait":{"enum":["walk"]}}),
        );
    } else {
        r.disabled(Kind::Action, "input.move", "1.0", "movement_unavailable");
    }
    if native_available(d, || d.roster.is_some() && town_walk::supported()) {
        held(
            r,
            "dnf.town.walk_direction",
            TOWN,
            "native_town_direction",
            |d, p| {
                let m: Movement = parse(p.clone())?;
                let scene = available_movement(d)?;
                d.start_input(move |stop| town_walk::walk(scene, m.direction, m.duration_ms, stop))
            },
        );
    } else {
        r.disabled(
            Kind::Action,
            "town.walk_direction",
            "1.0",
            "town_input_unavailable",
        );
    }
}
