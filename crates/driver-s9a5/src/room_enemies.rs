use crate::{
    native::{image, pointer, read},
    revival_window::{self, RevivalWindow},
    roster::Binding,
    world::{self, DungeonCell},
};
use dnf_native::Position;
use driver_api::{DriverError, DriverResult};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

const ROW_SIZE: usize = 0x18;
const PLAYER_TYPE: u32 = 0x111;
const MONSTER_TYPE: u32 = 0x211;
const REGISTRY_TABLE: usize = 0x933_2020;
const STAGE_TABLE: usize = 0x933_DD30;
const ACTOR_KIND_METHOD: usize = 0x504_7E10;
const TEMPLATE_GETTER: usize = 0x505_EA40;
const UID_GETTER: usize = 0x504_5DD0;
const TEAM_GETTER: usize = 0x521_0880;
const DEATH_CHECK: usize = 0x50D_5A00;
const CURRENT_HP: usize = 0x50C_FE40;
const HP_STATE: usize = 0x50C_C210;
const ROOM_CLEAR_EXCLUSION_GETTER: usize = 0x50D_00D0;
const ROOM_CLEAR_EXCLUSION_SETTER: usize = 0x50F_0C20;
const ROOM_CLEAR_EXCLUSION_FLAG: usize = 0x51b4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum EnemyStatus {
    Alive,
    Dead,
    Unknown,
}

#[derive(Debug, Serialize)]
pub(crate) struct Enemy {
    #[serde(skip)]
    pub(crate) object: usize,
    pub(crate) uid: u32,
    #[serde(rename = "templateId", skip_serializing_if = "Option::is_none")]
    pub(crate) template_id: Option<u32>,
    pub(crate) position: Option<Position>,
    pub(crate) status: EnemyStatus,
    pub(crate) hp: i64,
}

pub(crate) struct CombatSample {
    pub(crate) cell: DungeonCell,
    pub(crate) player_position: Position,
    pub(crate) player_alive: bool,
    pub(crate) player_hp: i64,
    pub(crate) revival_window: Option<RevivalWindow>,
    pub(crate) player_object: usize,
    pub(crate) player_owner: usize,
    pub(crate) single_player: bool,
    pub(crate) enemies: Vec<Enemy>,
    pub(crate) scripted_enemies: Vec<Enemy>,
    pub(crate) scripted_complete: bool,
}

pub(crate) fn supported() -> bool {
    world::supported() && image().is_some_and(layout_matches)
}

fn layout_matches(base: usize) -> bool {
    // The native indexer at 0x5288cf0 uses this live-entity vector and 24-byte rows.
    read(base + 0x528_8CF4)
        == Some(*b"\x4c\x8b\x91\xb8\x01\x00\x00\x48\xb8\xab\xaa\xaa\xaa\xaa\xaa\xaa\x2a\x4c\x8b\x81\xc0\x01\x00\x00")
        && read(base + 0x523_F416) == Some(*b"\xc7\x86\xf4\x01\x00\x00\x11\x02\x00\x00")
        && read(base + ACTOR_KIND_METHOD) == Some(*b"\x8b\x81\xf4\x01\x00\x00\x23\xc2\x3b\xc2\x0f\x94\xc0\xc3")
        && read(base + UID_GETTER) == Some(*b"\x8b\x81\xfc\x01\x00\x00\xc3")
        && read(base + TEAM_GETTER) == Some(*b"\x8b\x81\xa0\x11\x00\x00\xc3")
        && read(base + DEATH_CHECK) == Some(*b"\x80\xb9\x60\x49\x00\x00\x01\x0f\x94\xc0\xc3")
        && read(base + CURRENT_HP) == Some(*b"\x48\x83\xec\x28\x48\x8b\x01\xff\x90\x10\x12\x00\x00\x48\x8b\x00\x48\x83\xc4\x28\xc3")
        && read(base + HP_STATE) == Some(*b"\x48\x8d\x81\xe8\x3d\x00\x00\xc3")
        && read(base + ROOM_CLEAR_EXCLUSION_GETTER) == Some(*b"\x0f\xb6\x81\xb4\x51\x00\x00\xc3")
        && read(base + ROOM_CLEAR_EXCLUSION_SETTER) == Some(*b"\x88\x91\xb4\x51\x00\x00\xc3")
}

fn word(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Registry {
    actor: (usize, usize),
    stage: usize,
    owner: usize,
    cell: DungeonCell,
    begin: usize,
    end: usize,
}

// 423E66 and 424264 select these passive templates. The +230 getter
// used by 423AE9 is separate from the owner's action state.
pub(crate) fn skill_objects(
    templates: &[u32],
    base: usize,
    binding: Binding,
    actor: (usize, usize),
    position: fn(usize, (usize, usize)) -> Option<serde_json::Value>,
) -> Option<Vec<serde_json::Value>> {
    let current = registry(base, binding)?;
    if current.actor != actor
        || !supported()
        || read(base + TEMPLATE_GETTER)? != *b"\x8b\x81\x38\x2c\x00\x00\xc3"
        || read(base + 0x505ef30)? != *b"\x8b\x81\x58\x2b\x00\x00\xc3"
        || read(base + 0x505efe0)? != *b"\x48\x8b\x81\xc0\x23\x00\x00"
        || read(base + 0x505eff3)? != *b"\x48\x8b\x89\xc8\x23\x00\x00"
    {
        return None;
    }
    let mut objects = Vec::new();
    for row in (current.begin..current.end).step_by(ROW_SIZE) {
        let control = usize::from_le_bytes(read(row + 8)?);
        if control == 0 || word(control.checked_add(8)?)? == 0 {
            continue;
        }
        let object = pointer(row + 0x10)?.checked_sub(0x30)?;
        if word(object.checked_add(0x1f4)?)? == PLAYER_TYPE && object != actor.0 {
            return None;
        }
        let table = pointer(object)?;
        if pointer(table + 0x100)? != base + TEMPLATE_GETTER {
            continue;
        }
        let template = word(object + 0x2c38)?;
        if !templates.contains(&template) {
            continue;
        }
        if pointer(object + 0x230)? != current.stage
            || pointer(pointer(object + 0x38)? + 8)? != control
            || pointer(table + 0x110)? != base + UID_GETTER
            || pointer(table + 0x230)? != base + 0x505ef30
            || pointer(table + 0x800)? != base + 0x505efe0
        {
            return None;
        }
        let owned = pointer(object + 0x23c0) == Some(actor.1)
            && pointer(object + 0x23c8) == Some(actor.0 + 0x30);
        let source = owned.then(|| word(actor.0 + 0x1fc)).flatten();
        let (_, animation, frame, count) =
            crate::town_appearance::animation(base, object, table).unwrap_or_default();
        let coords = position(base, (object, control));
        objects.push(serde_json::json!({"template":template,"uid":word(object + 0x1fc)?,"state":word(object + 0x2b58)?,
            "owner":source,"owned":owned,"position":coords,"animation":animation,"frame":frame,"frameCount":count}));
    }
    (registry(base, binding)? == current).then_some(objects)
}

fn registry(base: usize, binding: Binding) -> Option<Registry> {
    let actor = world::player_actor(base)?;
    let map_stage = world::dungeon_stage(base, binding)?;
    let owner = pointer(actor.0 + 0x228)?;
    let stage = pointer(actor.0 + 0x230)?;
    if word(owner + 8)? == 0
        || pointer(stage)? != base + REGISTRY_TABLE
        || pointer(map_stage)? != base + STAGE_TABLE
        || pointer(map_stage + 0x1d8)? != owner
        || pointer(map_stage + 0x1e0)? != stage
        || pointer(stage + 0x2c0)? != map_stage
        || pointer(pointer(stage + 0x1b0)?)? != stage + 0x1b0
    {
        return None;
    }
    let begin = pointer(stage + 0x1b8)?;
    let end = pointer(stage + 0x1c0)?;
    let size = end.checked_sub(begin)?;
    if begin % 8 != 0 || size % ROW_SIZE != 0 || size / ROW_SIZE > 2048 {
        return None;
    }
    let cell = world::dungeon_cell(base, binding)?;
    Some(Registry {
        actor,
        stage,
        owner,
        cell,
        begin,
        end,
    })
}

fn matches_health_layout(base: usize, table: usize) -> bool {
    [
        (0xa40, TEAM_GETTER),
        (0xa48, DEATH_CHECK),
        (0xbb8, CURRENT_HP),
        (0x1210, HP_STATE),
    ]
    .into_iter()
    .all(|(slot, target)| table.checked_add(slot).and_then(pointer) == Some(base + target))
}

pub(crate) fn player_hp(base: usize, object: usize) -> Option<i64> {
    if !layout_matches(base) || !matches_health_layout(base, pointer(object)?) {
        return None;
    }
    let (hp, status) = health(object)?;
    (status != EnemyStatus::Unknown).then_some(hp)
}

fn health(object: usize) -> Option<(i64, EnemyStatus)> {
    let hp = i64::from_le_bytes(read(object + 0x3de8)?);
    let status = match (hp, read(object + 0x4960)?) {
        (1.., [0]) => EnemyStatus::Alive,
        (..=0, [1]) => EnemyStatus::Dead,
        _ => EnemyStatus::Unknown,
    };
    Some((hp, status))
}

fn blocks_room_clear(flag: [u8; 1]) -> Option<bool> {
    match flag {
        [0] => Some(true),
        [1] => Some(false),
        _ => None,
    }
}

/// Read the live-entity table on the game window thread.
pub(crate) fn sample(
    base: usize,
    binding: Binding,
    include_scripted: bool,
) -> Option<CombatSample> {
    sample_stage(base, binding, include_scripted, &mut "")
}

pub(crate) fn training_sample(
    base: usize,
    binding: Binding,
    include_scripted: bool,
) -> DriverResult<CombatSample> {
    let mut stage = "";
    sample_stage(base, binding, include_scripted, &mut stage)
        .ok_or_else(|| DriverError::new(stage, "Training room observation incomplete"))
}

fn sample_stage(
    base: usize,
    binding: Binding,
    include_scripted: bool,
    stage: &mut &'static str,
) -> Option<CombatSample> {
    *stage = "training_layout_unavailable";
    if !layout_matches(base) {
        return None;
    }
    *stage = "training_registry_unavailable";
    let current = registry(base, binding)?;
    *stage = "training_player_unavailable";
    let (player, player_owner) = current.actor;
    if !matches_health_layout(base, pointer(player)?) {
        return None;
    }
    let player_team = word(player + 0x11a0)?;
    let (player_hp, status) = health(player)?;
    let player_alive = match status {
        EnemyStatus::Alive => true,
        EnemyStatus::Dead => false,
        EnemyStatus::Unknown => return None,
    };
    let player_position = world::object_position(base, player)?;
    let mut player_seen = false;
    let mut single_player = true;
    let mut seen = BTreeSet::new();
    let mut enemies = Vec::new();
    let mut scripted_enemies = BTreeMap::new();
    let mut scripted_rows = 0;
    *stage = "training_actor_unavailable";
    for row in (current.begin..current.end).step_by(ROW_SIZE) {
        let control = usize::from_le_bytes(read(row + 8)?);
        if control == 0 || word(control.checked_add(8)?)? == 0 {
            continue;
        }
        let object = pointer(row + 0x10)?.checked_sub(0x30)?;
        let kind = word(object.checked_add(0x1f4)?)?;
        if kind & 0x11 != 0x11 {
            continue;
        }
        let table = pointer(object)?;
        if table.checked_add(0x80).and_then(pointer) != Some(base + ACTOR_KIND_METHOD)
            || pointer(object + 0x230)? != current.stage
            || pointer(pointer(object + 0x38)?.checked_add(8)?)? != control
        {
            return None;
        }
        if kind == PLAYER_TYPE {
            if object == player && control == player_owner && !player_seen {
                player_seen = true;
            } else {
                single_player = false;
            }
            continue;
        }
        if !matches_health_layout(base, table) {
            return None;
        }
        if word(object + 0x11a0)? == player_team {
            continue;
        }
        if kind != MONSTER_TYPE
            || table.checked_add(0x110).and_then(pointer) != Some(base + UID_GETTER)
        {
            return None;
        }
        // S9A5 excludes these actors from its own room-clear scan.
        let scripted = !blocks_room_clear(read(object + ROOM_CLEAR_EXCLUSION_FLAG)?)?;
        if scripted && !include_scripted {
            continue;
        }
        let uid = word(object + 0x1fc)?;
        if scripted {
            scripted_rows += 1;
            if uid != 0 {
                scripted_enemies
                    .entry(uid)
                    .and_modify(|entry| *entry = None)
                    .or_insert_with(|| {
                        let (hp, status) = health(object)?;
                        let template_id = if pointer(table + 0x100) == Some(base + TEMPLATE_GETTER)
                            && read(base + TEMPLATE_GETTER)
                                == Some(*b"\x8b\x81\x38\x2c\x00\x00\xc3")
                        {
                            word(object + 0x2c38).filter(|&id| id != 0)
                        } else {
                            None
                        };
                        Some(Enemy {
                            object,
                            uid,
                            template_id,
                            position: world::object_position(base, object),
                            status,
                            hp,
                        })
                    });
            }
            continue;
        }
        if uid == 0 || !seen.insert(uid) {
            return None;
        }
        let (hp, status) = health(object)?;
        enemies.push(Enemy {
            object,
            uid,
            template_id: None,
            position: world::object_position(base, object),
            status,
            hp,
        });
    }
    *stage = "training_owner_changed";
    let scripted_enemies: Vec<_> = scripted_enemies
        .into_values()
        .flatten()
        .filter(|enemy| !seen.contains(&enemy.uid))
        .collect();
    (player_seen && registry(base, binding) == Some(current)).then_some(CombatSample {
        cell: current.cell,
        player_position,
        player_alive,
        player_hp,
        revival_window: (!player_alive)
            .then(|| revival_window::sample(base))
            .flatten(),
        player_object: player,
        player_owner,
        single_player,
        enemies,
        scripted_complete: scripted_rows == scripted_enemies.len()
            && scripted_enemies
                .iter()
                .all(|enemy| enemy.status != EnemyStatus::Unknown),
        scripted_enemies,
    })
}

#[cfg(test)]
mod tests {
    use super::blocks_room_clear;

    #[test]
    fn room_clear_exclusion_uses_native_actor_flag() {
        assert_eq!(blocks_room_clear([0]), Some(true));
        assert_eq!(blocks_room_clear([1]), Some(false));
        assert_eq!(blocks_room_clear([2]), None);
    }
}
