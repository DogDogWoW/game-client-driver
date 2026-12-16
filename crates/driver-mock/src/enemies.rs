use driver_dnf::{DriverError, DriverResult, Position};
use serde_json::{json, Value};

pub(super) const READ: &str = "mock.dungeon_room_enemies";
pub(super) const UPDATE: &str = "mock.update_room_enemy";
pub(super) const CHANGED: &str = "scene.room_enemies_changed";
pub(super) const SETTLED: &str = "scene.enemy_death_settled";

#[derive(Debug)]
struct Enemy {
    position: Position,
    alive: bool,
    settled: bool,
}

pub(super) struct RoomEnemies {
    pub visit: u64,
    revision: u64,
    enemies: [Enemy; 2],
}

impl RoomEnemies {
    pub fn new(visit: u64) -> Self {
        Self {
            visit,
            revision: 1,
            enemies: [(24.0, 12.0), (86.0, -18.0)].map(|(x, y)| Enemy {
                position: Position { x, y },
                alive: true,
                settled: false,
            }),
        }
    }

    pub fn expected(&self, run: u64, room: u32, params: &Value) -> DriverResult<()> {
        let invalid = || DriverError::new("invalid_params", "Expected run, map and visit IDs");
        if !params.as_object().is_some_and(|fields| fields.len() == 3) {
            return Err(invalid());
        }
        let run_id = params["expectedRunId"].as_u64().ok_or_else(invalid)?;
        let map_index = params["expectedMapIndex"].as_u64().ok_or_else(invalid)?;
        let visit_id = params["expectedVisitId"].as_u64().ok_or_else(invalid)?;
        if (run_id, map_index, visit_id) != (run, u64::from(room), self.visit) {
            return Err(DriverError::new("room_mismatch", "Room visit changed"));
        }
        Ok(())
    }

    pub fn snapshot(&self, run: u64, room: u32, character: Option<&str>) -> Value {
        let enemies: Vec<_> = self
            .enemies
            .iter()
            .enumerate()
            .map(|(index, enemy)| {
                json!({"enemyId": Self::id(self.visit, index), "position": enemy.position,
                "status": if enemy.alive { "alive" } else { "dead" },
                "settlement": if enemy.settled { "confirmed" } else { "unknown" }})
            })
            .collect();
        json!({"character":character, "dungeonId":200, "runId":run, "mapIndex":room,
            "visitId":self.visit, "revision":self.revision, "coverage":"complete",
            "aliveCount":self.enemies.iter().filter(|enemy| enemy.alive).count(), "enemies":enemies})
    }

    pub fn update(&mut self, params: &Value) -> DriverResult<(bool, bool)> {
        let invalid = || {
            DriverError::new(
                "invalid_params",
                "Expected enemyId plus position, death or settlement",
            )
        };
        let id = params["enemyId"].as_str().ok_or_else(invalid)?;
        let enemy = self
            .enemies
            .iter_mut()
            .enumerate()
            .find(|(index, _)| Self::id(self.visit, *index) == id)
            .map(|(_, enemy)| enemy)
            .ok_or_else(|| {
                DriverError::new("room_mismatch", "Enemy is outside the current room visit")
            })?;
        if !params.as_object().is_some_and(|fields| fields.len() == 2) {
            return Err(invalid());
        }
        let (changed, settled) = if let Some(position) = params.get("position") {
            let position: Position =
                serde_json::from_value(position.clone()).map_err(|_| invalid())?;
            if !enemy.alive {
                return Err(invalid());
            }
            let changed = enemy.position.x != position.x || enemy.position.y != position.y;
            enemy.position = position;
            (changed, false)
        } else if params["status"] == "dead" {
            (std::mem::replace(&mut enemy.alive, false), false)
        } else if params["settlement"] == "confirmed" && !enemy.alive {
            let changed = !std::mem::replace(&mut enemy.settled, true);
            (changed, changed)
        } else {
            return Err(invalid());
        };
        if changed {
            self.revision += 1;
        }
        Ok((changed, settled))
    }

    pub fn clear(&mut self) -> bool {
        let mut changed = false;
        for enemy in &mut self.enemies {
            changed |= std::mem::replace(&mut enemy.alive, false);
        }
        if changed {
            self.revision += 1;
        }
        changed
    }

    fn id(visit: u64, index: usize) -> String {
        format!("mock-enemy-{visit}-{index}")
    }
}
