//! Isolated S9A5 fixture only. Advance to a known waypoint, never through a portal.
use crate::{native, roster::Binding, town_move, window_thread, world};
use driver_dnf::{ApiVersion, DriverError, DriverResult, Extension};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::IpAddr;

pub(crate) const NAME: &str = "s9a5.town_travel";

pub(crate) fn enabled() -> bool {
    cfg!(debug_assertions)
        && std::env::var_os("GAME_DRIVER_S9A5_ROOM_TEST").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        && std::env::args().nth(1).is_some_and(|arg| {
            let mut fields = arg.split('?');
            fields.next() == Some("99")
                && fields
                    .next()
                    .and_then(|s| s.parse::<IpAddr>().ok())
                    .is_some_and(|ip| ip.is_loopback())
        })
        && town_move::supported()
}

pub(crate) fn extension() -> Extension {
    Extension {
        name: NAME.into(),
        version: ApiVersion::V1,
        params: json!({"type":"object","additionalProperties":false,"required":["route","x","y"],
            "properties":{"route":{"const":"west_coast_gate"},"x":{"type":"number"},"y":{"type":"number"}}}),
        result: json!({"type":"object","required":["status","x","y"]}),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    route: String,
    x: f64,
    y: f64,
}

fn destination(request: &Request, x: f64, y: f64) -> Option<[f32; 2]> {
    (request.route == "west_coast_gate"
        && (0.0..=990.0).contains(&x)
        && (185.0..=250.0).contains(&y)
        && (request.x - x).abs() < 2.0
        && (request.y - y).abs() < 2.0)
        .then_some([1010.0, 214.0])
}

fn stale() -> DriverError {
    DriverError::new("stale_context", "Town actor or waypoint changed")
}

pub(crate) fn travel(binding: Binding, params: Value) -> DriverResult<Value> {
    let request: Request = serde_json::from_value(params).map_err(|_| {
        DriverError::new(
            "invalid_params",
            "Expected a town waypoint and sampled position",
        )
    })?;
    if !enabled() || binding.scene() != Some("town") {
        return Err(stale());
    }
    let base = native::image().ok_or_else(stale)?;
    let actor = world::town_actor(base).ok_or_else(stale)?;
    let pos = world::sample(binding, "town")
        .and_then(|s| s.position)
        .ok_or_else(stale)?;
    let pair = destination(&request, pos.x, pos.y).ok_or_else(stale)?;
    window_thread::call(move || {
        if binding.scene() != Some("town")
            || world::town_actor(base) != Some(actor)
            || native::read(actor + 0x9f8) != Some([0])
            || native::read(actor + 0x1f20).is_none_or(|state| u32::from_le_bytes(state) == 0x10)
            || native::read(actor + 0x11e4) != Some([4, 0, 0, 0, 4, 0, 0, 0])
        {
            return Err(DriverError::new(
                "stale_context",
                "Town actor is moving or unavailable",
            ));
        }
        let transform = native::pointer(actor + 0x208).ok_or_else(stale)?;
        let provider = match native::read(transform + 8)
            .map(usize::from_le_bytes)
            .ok_or_else(stale)?
        {
            0 => transform + 0x18,
            external => external,
        };
        // Same two layouts as world::object_position, restricted here to the bound town actor.
        let offset = match native::pointer(provider).and_then(|table| table.checked_sub(base)) {
            Some(0x933_2880) => 8,
            Some(0x933_28B8) => 0x45,
            _ => {
                return Err(DriverError::new(
                    "not_loaded",
                    "Unknown town coordinate layout",
                ));
            }
        };
        if native::read(provider + offset) != Some((pos.x as f32).to_le_bytes())
            || native::read(provider + offset + 4) != Some((pos.y as f32).to_le_bytes())
        {
            return Err(DriverError::new(
                "stale_context",
                "Town actor position changed",
            ));
        }
        // Only the window thread touches the validated local actor. Real walking opens the gate.
        unsafe { ((provider + offset) as *mut [f32; 2]).write_unaligned(pair) };
        Ok(json!({"status":"dispatched","x":pair[0],"y":pair[1]}))
    })
}

#[test]
fn town_waypoint_requires_known_route_and_fresh_position() {
    let mut r = Request {
        route: "west_coast_gate".into(),
        x: 17.,
        y: 231.,
    };
    assert_eq!(destination(&r, 17., 231.), Some([1010., 214.]));
    assert_eq!(destination(&r, 21., 231.), None);
    assert_eq!(destination(&r, 17., f64::NAN), None);
    r.route.clear();
    assert_eq!(destination(&r, 17., 231.), None);
}
