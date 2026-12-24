use crate::{
    native,
    room_enemies::{CombatSample, EnemyStatus},
};
use driver_api::{DriverError, DriverResult};
use std::{ffi::OsStr, net::IpAddr};

const HP_UPDATE: usize = 0xbb0;
const MONSTER_HP_UPDATE: usize = 0x526_C3A0;
const STORM_MONSTER_HP_UPDATE: usize = 0x592_4FB0;

pub(crate) fn enabled() -> bool {
    cfg!(debug_assertions)
        && authorized(
            std::env::var_os("GAME_DRIVER_S9A5_ROOM_TEST").as_deref(),
            std::env::args().nth(1).as_deref(),
        )
        && native::image().is_some_and(|base| {
            // The native monster path sets HP to zero with the local actor and the final flag set.
            native::read(base + 0x526_3623)
                == Some(*b"\x4c\x8b\xc0\x41\xb1\x01\x33\xd2\x48\x8b\xcf\xff\x93\xb0\x0b\x00\x00")
        })
}

fn authorized(setting: Option<&OsStr>, argument: Option<&str>) -> bool {
    setting == Some(OsStr::new("1"))
        && argument.is_some_and(|argument| {
            let mut fields = argument.split('?');
            fields.next() == Some("99")
                && fields
                    .next()
                    .and_then(|ip| ip.parse::<IpAddr>().ok())
                    .is_some_and(|ip| ip.is_loopback())
        })
}

pub(crate) fn apply(
    base: usize,
    combat: &CombatSample,
    uid: u32,
    damage: Option<i64>,
    scripted: bool,
    before_submit: impl FnOnce() -> DriverResult<()>,
) -> DriverResult<(usize, i64, i64)> {
    if !enabled() {
        return Err(DriverError::new(
            "test_room_disabled",
            "Room validation is not enabled",
        ));
    }
    let enemies = if scripted {
        &combat.scripted_enemies
    } else {
        &combat.enemies
    };
    let enemy = enemies
        .iter()
        .find(|enemy| enemy.uid == uid && enemy.status == EnemyStatus::Alive)
        .ok_or_else(|| {
            DriverError::new(
                "enemy_changed",
                "The selected living monster is no longer in this room",
            )
        })?;
    let remaining = target_hp(enemy.hp, damage, scripted).ok_or_else(|| {
        DriverError::new("invalid_params", "Scripted enemies require positive damage")
    })?;
    let entry = native::pointer(enemy.object).and_then(|table| native::pointer(table + HP_UPDATE));
    let updater =
        entry
            .filter(|&address| match address.checked_sub(base) {
                Some(MONSTER_HP_UPDATE) => {
                    native::read(address)
                        == Some(*b"\x40\x53\x55\x56\x57\x41\x54\x41\x55\x41\x56\x41\x57")
                }
                Some(STORM_MONSTER_HP_UPDATE) => native::read(address)
                    == Some(
                        *b"\x48\x89\x5c\x24\x10\x48\x89\x6c\x24\x18\x48\x89\x7c\x24\x20\x41\x56",
                    ),
                _ => false,
            })
            .ok_or_else(|| {
                DriverError::new(
                    "unsupported_monster",
                    "The native HP update for this monster is unverified",
                )
            })?;
    let update: unsafe extern "system" fn(usize, i64, usize, u8) =
        unsafe { std::mem::transmute(updater) };
    before_submit()?;
    unsafe { update(enemy.object, remaining, combat.player_object, 1) };
    Ok((enemy.object, enemy.hp, remaining))
}

fn target_hp(hp: i64, damage: Option<i64>, scripted: bool) -> Option<i64> {
    if scripted {
        return damage
            .filter(|&amount| amount > 0)
            .map(|amount| hp.saturating_sub(amount).max(1));
    }
    Some(damage.map_or(0, |amount| hp.saturating_sub(amount).max(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_needs_an_explicit_switch_and_a_loopback_target() {
        let on = Some(OsStr::new("1"));
        let local = std::net::Ipv4Addr::LOCALHOST;
        for address in [format!("99?{local}"), "99?::1?test".into()] {
            assert!(authorized(on, Some(&address)));
            assert!(!authorized(None, Some(&address)));
            assert!(!authorized(Some(OsStr::new("0")), Some(&address)));
        }
        for address in [
            format!("99?{}", std::net::Ipv4Addr::UNSPECIFIED),
            "99?localhost".into(),
            "99?".into(),
            format!("7?{local}"),
            String::new(),
        ] {
            assert!(!authorized(on, Some(&address)));
        }
        if !cfg!(debug_assertions) {
            assert!(!enabled());
        }
    }

    #[test]
    fn scripted_damage_cannot_request_zero_hp() {
        assert_eq!(target_hp(20, Some(10), true), Some(10));
        assert_eq!(target_hp(20, Some(i64::MAX), true), Some(1));
        assert_eq!(target_hp(20, None, true), None);
        assert_eq!(target_hp(20, Some(0), true), None);
        assert_eq!(target_hp(20, Some(20), false), Some(0));
        assert_eq!(target_hp(20, None, false), Some(0));
    }
}
