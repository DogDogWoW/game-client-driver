use super::*;
use game_menu::Destination;

pub(super) fn register(r: &mut Registry<S9a5Driver>, d: &S9a5Driver) {
    r.action_version("ui.close_client", "1.0", CLOSE, |d, args| {
        if !close_target(&args) {
            return Err(invalid());
        }
        d.action_ready()?;
        if d.holding() || d.room.running() {
            return Err(DriverError::new(
                "ACTION_BUSY",
                "Wait for the active action to release its controls",
            ));
        }
        let result = close()?;
        d.closing = true;
        Ok(result)
    });
    r.check_action_args("ui.close_client", "1.0", close_target);
    let active = || d.client_log.available() && d.roster.is_some();
    if native_available(d, || active() && game_menu::supported()) {
        r.action("dnf.ui.open_game_menu", TOWN, open_menu);
        r.query("ui.menu_target", TOWN, |d, p| {
            if p["target"] != "return_to_roster" { return Err(invalid()); }
            d.client_log.refresh();
            let (epoch, binding, dungeon) = d.menu_context().ok_or_else(game_menu::stale)?;
            let target = Destination::CharacterSelect;
            let button = window_thread::call(move || {
                if Destination::for_scene(binding.scene(), dungeon) != Some(target) {
                    return Err(game_menu::stale());
                }
                game_menu::MenuButton::active(target).ok_or_else(game_menu::stale)
            })?;
            d.menu_button = Some((epoch, button));
            Ok(sample(json!({"target":"return_to_roster","node":target.button_id(epoch),"dispatched":false}),
                json!({"scene":"town","menuEpoch":epoch}), true))
        });
        r.limits(
            Kind::Query,
            "ui.menu_target",
            "1.0",
            json!({"target":{"enum":["return_to_roster"]}}),
        );
        r.action("dnf.character.return_to_roster", TOWN, |d, p| {
            select_menu(d, &p, Destination::CharacterSelect)
        });
        r.action("dnf.ui.return_to_town", DUNGEON, |d, p| {
            if p["acceptPenalty"] != true {
                return Err(invalid());
            }
            select_menu(d, &p, Destination::Town)
        });
    } else {
        r.disabled(Kind::Query, "ui.menu_target", "1.0", "menu_unavailable");
        for id in [
            "ui.open_game_menu",
            "character.return_to_roster",
            "ui.return_to_town",
        ] {
            r.disabled(Kind::Action, id, "1.0", "menu_unavailable");
        }
    }
    if native_available(d, || active() && awakening_notice::supported()) {
        r.action("dnf.ui.acknowledge_awakening", TOWN, acknowledge);
    } else {
        r.disabled(
            Kind::Action,
            "ui.acknowledge_awakening",
            "1.0",
            "notice_unavailable",
        );
    }
}

fn close_target(p: &Value) -> bool {
    p["confirm"] == true && p["pid"] == std::process::id()
}

fn open_menu(d: &mut S9a5Driver, args: Value) -> DriverResult<ActionOutcome> {
    d.client_log.refresh();
    let (_, button, _) = d
        .hud_menu
        .take_if(|(id, _, epoch)| args["node"] == *id && *epoch == d.client_log.control_epoch())
        .ok_or_else(game_menu::stale)?;
    let binding = d
        .roster
        .filter(|_| !d.client_log.room_input_blocked() && d.client_log.dungeon_entry().is_none())
        .ok_or_else(game_menu::stale)?;
    window_thread::call(move || {
        if binding.scene() != Some("town") {
            return Err(game_menu::stale());
        }
        button.dispatch()
    })
}

fn acknowledge(d: &mut S9a5Driver, args: Value) -> DriverResult<ActionOutcome> {
    d.client_log.refresh();
    let (_, notice) = d
        .awakening_notice
        .take_if(|(epoch, _)| {
            d.client_log.awakening_notice_epoch() == Some(*epoch)
                && args["node"] == awakening_notice::button_id(*epoch)
        })
        .ok_or_else(awakening_notice::stale)?;
    let binding = d.roster.ok_or_else(awakening_notice::stale)?;
    window_thread::call(move || {
        if binding.scene() != Some("town") {
            return Err(awakening_notice::stale());
        }
        notice.dispatch()
    })
}

fn select_menu(d: &mut S9a5Driver, p: &Value, target: Destination) -> DriverResult<ActionOutcome> {
    d.client_log.refresh();
    let (epoch, binding, dungeon) = d.menu_context().ok_or_else(game_menu::stale)?;
    if target == Destination::Town
        && (d.client_log.room_visit().is_none()
            || d.client_log.room_visit() != p["expectedVisitId"].as_u64())
    {
        return Err(game_menu::stale());
    }
    let (_, button) = d
        .menu_button
        .take_if(|(seen, button)| {
            *seen == epoch && target == button.destination && p["node"] == target.button_id(epoch)
        })
        .ok_or_else(game_menu::stale)?;
    window_thread::call(move || {
        if Destination::for_scene(binding.scene(), dungeon) != Some(target) {
            return Err(game_menu::stale());
        }
        button.dispatch()
    })
}
