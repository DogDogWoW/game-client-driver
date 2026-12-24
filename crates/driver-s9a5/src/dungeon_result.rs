use crate::{
    client_log::ClientLog,
    native::{image, pointer, read},
    roster::Binding,
    window_thread, world,
};
use driver_api::{DriverError, DriverResult};
use serde::Deserialize;
use serde_json::{json, Value};
use std::num::NonZeroU64;

const POPUP_MANAGER: usize = 0xC5B_7D70;
const RESULT_TABLE: usize = 0x9AC_8278;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    expected_run_id: Option<NonZeroU64>,
    expected_visit_id: Option<NonZeroU64>,
}

impl Request {
    fn matches(&self, run: u64, visit: u64) -> bool {
        self.expected_run_id
            .is_none_or(|expected| expected.get() == run)
            && self
                .expected_visit_id
                .is_none_or(|expected| expected.get() == visit)
    }
}

fn layout() -> Option<usize> {
    let base = image()?;
    (read(base + 0x5B1_35F0)? == *b"\x48\x8b\x81\x00\xba\x02\x00\xc3"
        && read(base + 0x5F5_0402)? == *b"\x89\x5f\x0c\x4c\x8d\xb7\x60\x02\x00\x00")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    world::supported() && layout().is_some()
}

pub(crate) fn query(
    log: &mut ClientLog,
    binding: Binding,
    request: Request,
) -> DriverResult<Value> {
    log.refresh();
    let run = log.dungeon_run().ok_or_else(unavailable)?;
    let Some((dungeon, visit, false)) = log.room_progress() else {
        return Err(unavailable());
    };
    if !request.matches(run, visit) {
        return Err(changed());
    }

    let (cell, stage) = window_thread::call(move || {
        let base = layout().ok_or_else(unavailable)?;
        let cell = world::dungeon_cell(base, binding).ok_or_else(unavailable)?;
        let stage = stage(base).ok_or_else(unavailable)?;
        Ok((cell, stage))
    })?;
    log.refresh();
    if log.dungeon_run() != Some(run) || log.room_progress() != Some((dungeon, visit, false)) {
        return Err(changed());
    }
    Ok(
        json!({"room":{"dungeonId":dungeon,"runId":run,"visitId":visit,"mapIndex":cell.map_index,
        "cell":[cell.x,cell.y]},"stage":stage}),
    )
}

fn stage(base: usize) -> Option<i32> {
    let manager = pointer(base + POPUP_MANAGER)?;
    let panel = pointer(manager + 0x2ba00)?;
    if pointer(panel)? != base + RESULT_TABLE {
        return None;
    }
    read(panel + 0xc).map(i32::from_le_bytes)
}

fn unavailable() -> DriverError {
    DriverError::new("not_loaded", "The S9A5 dungeon result state is unavailable")
}

fn changed() -> DriverError {
    DriverError::new(
        "room_changed",
        "The S9A5 dungeon result belongs to a different room visit",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settlement_stage_never_reuses_another_run_or_visit() {
        let expected: Request =
            serde_json::from_value(json!({"expectedRunId":9,"expectedVisitId":12})).unwrap();
        assert!(expected.matches(9, 12));
        assert!(!expected.matches(9, 13));
        assert!(!expected.matches(10, 12));
        assert!(serde_json::from_value::<Request>(json!({"expectedVisitId":0})).is_err());
        assert!(serde_json::from_value::<Request>(json!({"visitId":12})).is_err());
        assert!(serde_json::from_value::<Request>(json!({}))
            .unwrap()
            .matches(8, 14));
    }
}
