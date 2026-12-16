use crate::{
    native::{image, pointer, read},
    roster::Binding,
    window_thread,
};
use driver_dnf::{ActionOutcome, ActionPhase, DriverError, DriverResult};
use serde_json::{json, Value};

pub(crate) const EXTENSION: &str = "s9a5.dungeon_catalogue";
const TABLE: usize = 0x9AF_4CC8;
const ROW_SIZE: usize = 0x98;
const SELECT: usize = 0x61F_68F0;
const CONFIRM: usize = 0x61F_0B10;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Choice {
    dungeon_id: u32,
    difficulty_index: u8,
}

impl Choice {
    fn value(self) -> Value {
        json!({"dungeonId": self.dungeon_id, "difficultyIndex": self.difficulty_index})
    }
}

struct Catalogue {
    region: u32,
    selected: Option<Choice>,
    rows: Vec<(usize, Choice)>,
}

fn binding() -> Option<usize> {
    let base = image()?;
    (pointer(base + TABLE + 8)? == base + 0x61C_70F0
        && read(base + 0x480_F6D0)? == *b"\x48\x8b\x81\xe8\x01\x00\x00\xc3"
        && read(base + 0x61F_0B4A)? == *b"\x4c\x63\x87\x10\x08\x00\x00\x45\x85\xc0"
        && read(base + 0x61F_7A36)?
            == *b"\x49\x69\xc7\x98\x00\x00\x00\x42\x80\xbc\x00\x85\x00\x00\x00\x00"
        && read(base + 0x61D_F79B)? == *b"\x8b\x40\x10\x48\x8b\x5c\x24\x38")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    binding().is_some()
}

fn controls() -> Option<usize> {
    let base = binding()?;
    (read(base + 0x61F_0A73)? == *b"\x8b\xd7\x48\x8b\xcb\x44\x8b\x40\x10\xe8\x6f\x5e\x00\x00"
        && read(base + 0x251_40C6)? == *b"\x48\x8b\xc8\x33\xd2\xe8\x40\xca\xcd\x03"
        && read(base + 0x61F_4802)? == *b"\x41\xc7\x87\xe0\x06\x00\x00\x01\x00\x00\x00")
        .then_some(base)
}

pub(crate) fn controls_supported() -> bool {
    controls().is_some()
}

fn word(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

fn capture(scene: Binding) -> DriverResult<Catalogue> {
    let unavailable = || DriverError::new("not_loaded", "S9A5 dungeon catalogue is unavailable");
    let base = binding().ok_or_else(unavailable)?;
    if scene.scene() != Some("dungeon_select") {
        return Err(DriverError::new(
            "wrong_scene",
            "Open the native dungeon selection first",
        ));
    }
    let module = scene.dungeon_selector().ok_or_else(unavailable)?;
    if pointer(module) != Some(base + TABLE) {
        return Err(unavailable());
    }
    let begin = pointer(module + 0x7f8).ok_or_else(unavailable)?;
    let len = pointer(module + 0x800)
        .and_then(|end| end.checked_sub(begin))
        .filter(|len| *len > 0 && len % ROW_SIZE == 0 && len / ROW_SIZE <= 256)
        .ok_or_else(unavailable)?;
    let region = word(module + 0x978).ok_or_else(unavailable)?;
    let index = word(module + 0x810).ok_or_else(unavailable)? as usize;
    let mut rows = Vec::new();
    for (slot, row) in (begin..begin + len).step_by(ROW_SIZE).enumerate() {
        let dungeon_id = word(row).ok_or_else(unavailable)?;
        let difficulty = word(row + 0x10).ok_or_else(unavailable)?;
        if i32::try_from(dungeon_id).is_ok() {
            let difficulty_index = u8::try_from(difficulty).map_err(|_| unavailable())?;
            rows.push((
                slot,
                Choice {
                    dungeon_id,
                    difficulty_index,
                },
            ));
        }
    }
    let selected = rows
        .iter()
        .find(|(slot, _)| *slot == index)
        .map(|&(_, choice)| choice);
    Ok(Catalogue {
        region,
        selected,
        rows,
    })
}

pub(crate) fn catalogue(scene: Binding) -> DriverResult<Value> {
    window_thread::call(move || {
        let snapshot = capture(scene)?;
        let candidates: Vec<_> = snapshot
            .rows
            .into_iter()
            .map(|(_, choice)| choice.value())
            .collect();
        Ok(
            json!({"regionId":snapshot.region,"selected":snapshot.selected.map(Choice::value),"candidates":candidates}),
        )
    })
}

pub(crate) fn act(
    scene: Binding,
    dungeon_id: u32,
    difficulty_index: u8,
    confirm: bool,
) -> DriverResult<ActionOutcome> {
    if dungeon_id == 0 || difficulty_index > 5 {
        return Err(DriverError::new(
            "invalid_input",
            "Expected a dungeon ID and difficulty index from 0 to 5",
        ));
    }
    let choice = Choice {
        dungeon_id,
        difficulty_index,
    };
    window_thread::call(move || {
        let snapshot = capture(scene)?;
        let unavailable =
            || DriverError::new("not_loaded", "S9A5 native dungeon controls are unavailable");
        let base = controls().ok_or_else(unavailable)?;
        let module = scene.dungeon_selector().ok_or_else(unavailable)?;
        if word(module + 0x6e0) != Some(0) {
            return Err(DriverError::new(
                "entry_pending",
                "The native dungeon selector is busy",
            ));
        }
        let status = if confirm {
            if snapshot.selected != Some(choice) {
                return Err(DriverError::new(
                    "selection_mismatch",
                    "The selected dungeon or difficulty has changed",
                ));
            }
            let enter: unsafe extern "system" fn(usize, u8) -> u8 =
                unsafe { std::mem::transmute(base + CONFIRM) };
            // Reuse the confirm button's ordinary native route and its entry checks.
            if unsafe { enter(module, 0) } != 1 {
                return Err(DriverError::new(
                    "entry_declined",
                    "The client did not accept the current selection",
                ));
            }
            ActionPhase::Dispatched
        } else {
            if snapshot.selected != Some(choice) {
                let mut rows = snapshot
                    .rows
                    .into_iter()
                    .filter(|(_, row)| row.dungeon_id == dungeon_id);
                let (index, _) = rows.next().ok_or_else(|| {
                    DriverError::new(
                        "dungeon_unavailable",
                        "The current list does not contain the requested dungeon",
                    )
                })?;
                if rows.next().is_some() {
                    return Err(DriverError::new(
                        "dungeon_ambiguous",
                        "The current list contains duplicate dungeon IDs",
                    ));
                }
                let select: unsafe extern "system" fn(usize, i32, i32) -> u8 =
                    unsafe { std::mem::transmute(base + SELECT) };
                unsafe { select(module, index as i32, i32::from(difficulty_index)) };
                if capture(scene)?.selected != Some(choice) {
                    return Err(DriverError::new(
                        "selection_unobserved",
                        "The client did not select the requested dungeon and difficulty",
                    ));
                }
            }
            ActionPhase::Observed
        };
        Ok(ActionOutcome {
            status,
            detail: json!({"transport":"native_ui","dungeonId":dungeon_id,"difficultyIndex":difficulty_index}),
        })
    })
}
