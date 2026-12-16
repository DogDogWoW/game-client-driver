use crate::{
    game_menu::{active_popup, popup_binding, popup_range},
    learning_dialog::{self, Dialog},
    native::{pointer, read},
    roster::Binding,
    window_thread,
};
use driver_dnf::{DriverError, DriverResult};
use serde_json::{json, Value};
use std::cmp::Ordering;

pub(crate) const EXTENSION: &str = "s9a5.skill_panel_scroll";
pub(crate) const SELECT_EXTENSION: &str = "s9a5.skill_panel_select";
pub(crate) const DRAFT_EXTENSION: &str = "s9a5.skill_panel_draft";
pub(crate) const LEARN_EXTENSION: &str = "s9a5.skill_panel_learn";
const POPUP: usize = 1153;
const PANEL_TABLE: usize = 0x924_0D38;
const PANEL_SINK_TABLE: usize = 0x924_1080;
const PANEL_HANDLER: usize = 0x4BD_DF30;
const SET_SCROLL: usize = 0x4BE_A8A0;
const SCROLLBAR: u32 = 101;
const BAR_TABLE: usize = 0x9B6_1718;
const SLIDER_TABLE: usize = 0x9B5_FC48;
const SELECT_SKILL: usize = 0x4BE_86D0;
const SKILL_ID_TABLE: usize = 0x92C_D3D0;
const SKILL_ID_GETTER: usize = 0x1E_7A60;
const LEVEL_TABLE: usize = 0x92C_D380;
const LEVEL_GETTER: usize = 0x4E6_6A30;
const COPY_CONTROL: usize = 0x4E4_7CD0;
const EDIT_DRAFT: usize = 0x4BD_C320;
const LEARN_BUTTON: u32 = 1001;
const BUTTON_TABLE: usize = 0x9B4_BEB8;

fn binding() -> Option<usize> {
    let base = popup_binding()?;
    (pointer(base + PANEL_SINK_TABLE)? == base + PANEL_HANDLER
        && read(base + SET_SCROLL + 0x23)? == *b"\x8b\xfa\x4c\x8b\xf1\x41\xb8\x65\x00\x00\x00"
        && read(base + 0x63F_D343)? == *b"\x8b\xb1\xf4\x05\x00\x00\x8b\x81\xf8\x05\x00\x00")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    binding().is_some()
}

fn select_binding() -> Option<usize> {
    let base = binding()?;
    (read(base + SELECT_SKILL + 0x14)?
        == *b"\x48\x8b\xf9\x45\x33\xc0\x48\x8b\x89\xd8\x05\x00\x00\xe8\x1a\x1c\x27\x00"
        && pointer(base + SKILL_ID_TABLE + 0x18)? == base + SKILL_ID_GETTER
        && read(base + SKILL_ID_GETTER)? == *b"\x48\x8d\x41\x08\xc3")
        .then_some(base)
}

pub(crate) fn select_supported() -> bool {
    select_binding().is_some()
}

fn draft_binding() -> Option<usize> {
    let base = select_binding()?;
    (pointer(base + LEVEL_TABLE + 0x18)? == base + LEVEL_GETTER
        && read(base + COPY_CONTROL)? == *b"\x48\x89\x54\x24\x10\x48\x83\xec\x18\x48\xc7\x44"
        && read(base + EDIT_DRAFT + 0x21)?
            == *b"\x41\x8b\xe8\x48\x8b\xfa\x48\x8b\xf1\x48\x83\x3a\x00")
        .then_some(base)
}

pub(crate) fn draft_supported() -> bool {
    draft_binding().is_some()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Increase,
    Decrease,
}

impl Direction {
    fn parse(value: Option<&Value>) -> Option<Self> {
        match value {
            None => Some(Self::Increase),
            Some(value) => match value.as_str() {
                Some("increase") => Some(Self::Increase),
                Some("decrease") => Some(Self::Decrease),
                _ => None,
            },
        }
    }

    fn delta(self) -> i32 {
        match self {
            Self::Increase => 1,
            Self::Decrease => -1,
        }
    }
}

fn learn_binding() -> Option<usize> {
    let base = draft_binding()?;
    (read(base + 0x4BD_F49E)? == *b"\x41\x8d\x87\x17\xfc\xff\xff"
        && read(base + 0x4E5_FAD4)? == *b"\xba\x13\x00\x00\x00")
        .then_some(base)
}

pub(crate) fn learn_supported() -> bool {
    learn_binding().is_some()
}

fn word(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

pub(crate) fn native_control(panel: usize, id: u32) -> Option<usize> {
    let controls = pointer(pointer(panel + 0x4f8)? + 0x40)?;
    let head = pointer(controls + 0x88)?;
    let hash = id
        .to_le_bytes()
        .into_iter()
        .fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
    let mask = usize::from_le_bytes(read(controls + 0xb8)?);
    let bucket =
        pointer(controls + 0xa0)?.checked_add(((hash as usize) & mask).checked_mul(16)?)?;
    let first = pointer(bucket)?;
    let mut node = pointer(bucket + 8)?;
    for _ in 0..32 {
        if node == head {
            return None;
        }
        if word(node + 0x10)? == id {
            let control = pointer(node + 0x18)?;
            return (word(pointer(node + 0x20)? + 8)? != 0 && word(control + 0x1c8)? == id)
                .then_some(control);
        }
        if node == first {
            return None;
        }
        node = pointer(node + 8)?;
    }
    None
}

fn active_slider(base: usize) -> Option<(usize, usize)> {
    let panel = active_popup(base, POPUP, PANEL_TABLE)?;
    if pointer(panel + 0x4e8)? != base + PANEL_SINK_TABLE
        || pointer(panel + 0x5d8).is_none()
        || [2518, 2768]
            .into_iter()
            .any(|kind| !matches!(popup_range(base, kind), Some((start, end)) if start == end))
    {
        return None;
    }
    let bar = native_control(panel, SCROLLBAR)?;
    let slider = pointer(bar + 0x5e0)?;
    (pointer(bar)? == base + BAR_TABLE && pointer(slider)? == base + SLIDER_TABLE)
        .then_some((panel, slider))
}

fn tree_node(head: usize, key_order: impl Fn(usize) -> Option<Ordering>) -> Option<usize> {
    let mut node = pointer(head + 8)?;
    for _ in 0..32 {
        if node == head || read::<1>(node + 0x19)? != [0] {
            return None;
        }
        match key_order(node)? {
            Ordering::Less => node = pointer(node)?,
            Ordering::Greater => node = pointer(node + 0x10)?,
            Ordering::Equal => return Some(node),
        }
    }
    None
}

fn cell_property(cell: usize, id: u32) -> Option<usize> {
    let property = tree_node(pointer(cell + 0x270)?, |node| {
        Some(id.cmp(&word(node + 0x20)?))
    })?;
    pointer(property + 0x28)
}

fn cell_skill(base: usize, cell: usize) -> Option<u32> {
    let value = cell_property(cell, 2)?;
    (pointer(value)? == base + SKILL_ID_TABLE).then_some(())?;
    word(value + 8)
}

fn draft_level(base: usize, cell: usize) -> Option<u32> {
    let value = cell_property(cell, 0)?;
    if pointer(value)? != base + LEVEL_TABLE {
        return None;
    }
    let get_level: unsafe extern "system" fn(usize) -> usize =
        unsafe { std::mem::transmute(base + LEVEL_GETTER) };
    let level = unsafe { get_level(value) };
    (level == value + 0x18).then_some(())?;
    word(level)
}

fn single_pending_delta(grid: usize, skill: u32) -> Option<i32> {
    let pending = pointer(grid + 0xe8)?;
    if pointer(grid + 0xf0)?.checked_sub(pending)? != 8 || word(pending)? != skill {
        return None;
    }
    read(pending + 4).map(i32::from_le_bytes)
}

fn decrease(base: usize, panel: usize, grid: usize, skill: u32, before: u32) -> DriverResult<()> {
    let unavailable = || {
        DriverError::new(
            "not_loaded",
            "S9A5 native skill level editor is unavailable",
        )
    };
    let target = before
        .checked_sub(1)
        .and_then(|level| u8::try_from(level).ok())
        .ok_or_else(|| DriverError::new("invalid_level", "The selected level cannot be lowered"))?;
    let id = u16::try_from(skill)
        .map_err(|_| unavailable())?
        .to_le_bytes();
    if read(base + 0x4BD_58BF) != Some(*b"\x41\x0f\xb7\x3f\x45\x33\xc0")
        || read(base + 0x4BD_5929) != Some(*b"\x45\x0f\xb6\x67\x02\x45\x33\xc0")
        || read(base + 0x4BD_5BEB) != Some(*b"\x44\x8b\xcf\x41\xb8\x03\x00\x00\x00")
        || read(base + 0x4E5_EA96) != Some(*b"\xff\xcf\x44\x8b\xc7")
    {
        return Err(unavailable());
    }
    let selected_skill: unsafe extern "system" fn(usize) -> usize =
        unsafe { std::mem::transmute(base + 0x4E5_A100) };
    let draft_delta: unsafe extern "system" fn(usize, u32) -> i32 =
        unsafe { std::mem::transmute(base + 0x4E5_9130) };
    let learned_level: unsafe extern "system" fn(usize, u32) -> i32 =
        unsafe { std::mem::transmute(base + 0x535_9B00) };
    let object = unsafe { selected_skill(grid) };
    if object == 0
        || pointer(object) != Some(base + 0x934_1838)
        || word(object + 0xa8) != Some(skill)
    {
        return Err(unavailable());
    }
    let current = unsafe { learned_level(object, 0).checked_add(draft_delta(grid, skill)) };
    if current.and_then(|level| u32::try_from(level).ok()) != Some(before) {
        return Err(DriverError::new(
            "selection_changed",
            "Refresh the selected skill and its draft level",
        ));
    }
    let set_level: unsafe extern "system" fn(usize, *const [u8; 4]) =
        unsafe { std::mem::transmute(base + 0x4BD_5880) };
    // The native editor takes a packed skill ID and target level.
    unsafe { set_level(panel, &[id[0], id[1], target, 0]) };
    Ok(())
}

pub(crate) fn draft(scene: Binding, args: Value) -> DriverResult<Value> {
    let invalid = || {
        DriverError::new(
            "invalid_params",
            "Expected an empty object or skill_id, expected_level and optional direction",
        )
    };
    let args = args.as_object().ok_or_else(invalid)?;
    let request = if args.is_empty() {
        None
    } else {
        let field = |name| {
            args.get(name)
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(invalid)
        };
        if args.len() != 2 + usize::from(args.contains_key("direction")) {
            return Err(invalid());
        }
        let direction = Direction::parse(args.get("direction")).ok_or_else(invalid)?;
        Some((field("skill_id")?, field("expected_level")?, direction))
    };
    window_thread::call(move || {
        let unavailable =
            || DriverError::new("not_loaded", "S9A5 active skill selection is unavailable");
        if scene.scene() != Some("town") {
            return Err(unavailable());
        }
        let base = draft_binding().ok_or_else(unavailable)?;
        let (panel, _) = active_slider(base).ok_or_else(unavailable)?;
        let grid = pointer(panel + 0x5d8).ok_or_else(unavailable)?;
        let cell = pointer(grid + 0xc8).ok_or_else(unavailable)?;
        let skill = cell_skill(base, cell).ok_or_else(unavailable)?;
        let before = draft_level(base, cell).ok_or_else(unavailable)?;
        let Some((expected_skill, expected_level, direction)) = request else {
            return Ok(json!({"skill_id":skill,"level":before,
                "pending_delta":single_pending_delta(grid, skill)}));
        };
        if expected_skill != skill
            || expected_level != before
            || matching_cell(base, grid, skill) != Some(cell)
        {
            return Err(DriverError::new(
                "selection_changed",
                "Refresh the selected skill and its draft level",
            ));
        }
        let accepted = if direction == Direction::Decrease {
            decrease(base, panel, grid, skill, before)?;
            None
        } else {
            let owner = pointer(cell + 0x20).ok_or_else(unavailable)?;
            if word(owner + 8).filter(|&count| count != 0).is_none() {
                return Err(unavailable());
            }
            let acquire: unsafe extern "system" fn(usize, *mut [usize; 2], u32) -> usize =
                unsafe { std::mem::transmute(base + COPY_CONTROL) };
            let edit: unsafe extern "system" fn(usize, *mut [usize; 2], u32) -> u8 =
                unsafe { std::mem::transmute(base + EDIT_DRAFT) };
            let mut control = [0; 2];
            // Acquire the UI reference using the client helper. The edit consumes the copy.
            Some(unsafe {
                acquire(cell, &mut control, 0);
                edit(panel, &mut control, 2) != 0
            })
        };
        let selected = active_slider(base)
            .filter(|&(active, _)| active == panel)
            .filter(|_| pointer(panel + 0x5d8) == Some(grid) && pointer(grid + 0xc8) == Some(cell));
        let level = selected.and_then(|_| draft_level(base, cell));
        let accepted =
            accepted.unwrap_or_else(|| level.is_some() && level == before.checked_sub(1));
        if direction == Direction::Decrease && accepted {
            select_skill(base, panel, skill);
        }
        let pending_delta = selected.and_then(|_| single_pending_delta(grid, skill));
        Ok(
            json!({"status":"dispatched","skill_id":skill,"before_level":before,
            "level":level,"accepted":accepted,"pending_delta":pending_delta}),
        )
    })
}

fn single_change(
    base: usize,
    panel: usize,
    skill: u32,
    level: u32,
    direction: Direction,
) -> Option<()> {
    let grid = pointer(panel + 0x5d8)?;
    let cell = pointer(grid + 0xc8)?;
    (single_pending_delta(grid, skill)? == direction.delta()
        && cell_skill(base, cell)? == skill
        && draft_level(base, cell)? == level)
        .then_some(())
}

#[derive(Clone, Copy)]
pub(crate) struct Learning {
    panel: usize,
    skill: u32,
    level: u32,
    direction: Direction,
    dialog: Dialog,
}

impl Learning {
    fn matches(self, scene: Binding) -> bool {
        let Some(base) = learn_binding() else {
            return false;
        };
        scene.scene() == Some("town")
            && active_popup(base, POPUP, PANEL_TABLE) == Some(self.panel)
            && Dialog::active(base) == Some(self.dialog)
            && single_change(base, self.panel, self.skill, self.level, self.direction).is_some()
    }

    pub(crate) fn visible(self, scene: Binding) -> DriverResult<bool> {
        window_thread::call(move || Ok(self.matches(scene)))
    }

    pub(crate) fn confirm(self, scene: Binding) -> DriverResult<driver_dnf::ActionOutcome> {
        window_thread::call(move || {
            if !self.matches(scene) {
                return Err(learning_dialog::stale());
            }
            self.dialog.dispatch()?;
            Ok(driver_dnf::ActionOutcome {
                status: driver_dnf::ActionPhase::Dispatched,
                detail: json!({"skill_id":self.skill,"level":self.level,
                    "popupType":learning_dialog::POPUP,"transport":"native_ui"}),
            })
        })
    }
}

pub(crate) fn request_learn(
    scene: Binding,
    args: Value,
) -> DriverResult<(Value, Option<Learning>)> {
    let invalid = || {
        DriverError::new(
            "invalid_params",
            "Expected skill_id, expected_level and optional direction",
        )
    };
    let args = args
        .as_object()
        .filter(|args| args.len() == 2 + usize::from(args.contains_key("direction")))
        .ok_or_else(invalid)?;
    let field = |name| {
        args.get(name)
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(invalid)
    };
    let skill = field("skill_id")?;
    let level = field("expected_level")?;
    let direction = Direction::parse(args.get("direction")).ok_or_else(invalid)?;
    window_thread::call(move || {
        let unavailable =
            || DriverError::new("not_loaded", "S9A5 skill learning button is unavailable");
        if scene.scene() != Some("town") {
            return Err(unavailable());
        }
        let base = learn_binding().ok_or_else(unavailable)?;
        let (panel, _) = active_slider(base).ok_or_else(unavailable)?;
        single_change(base, panel, skill, level, direction).ok_or_else(|| {
            DriverError::new(
                "draft_changed",
                "Expected one draft level change in the requested direction for the selected S9A5 skill",
            )
        })?;
        native_control(panel, LEARN_BUTTON)
            .filter(|&button| {
                pointer(button) == Some(base + BUTTON_TABLE)
                    && read::<2>(button + 0xc0) == Some([1, 1])
            })
            .ok_or_else(unavailable)?;
        let click: unsafe extern "system" fn(usize, u32, u32, usize) -> u32 =
            unsafe { std::mem::transmute(base + PANEL_HANDLER) };
        // The skill panel's own listener dispatches the enabled Learning button.
        unsafe { click(panel + 0x4e8, LEARN_BUTTON, 13, 0) };
        let purpose = active_popup(base, learning_dialog::POPUP, learning_dialog::TABLE)
            .and_then(|popup| word(popup + 0x538));
        let dialog = Dialog::active(base).map(|dialog| Learning {
            panel,
            skill,
            level,
            direction,
            dialog,
        });
        Ok((
            json!({"status":"dispatched","skill_id":skill,"level":level,
            "controlId": LEARN_BUTTON, "confirmation_purpose": purpose,
            "learning_dialog_purpose": purpose == Some(learning_dialog::PURPOSE)}),
            dialog,
        ))
    })
}

fn matching_cell(base: usize, grid: usize, id: u32) -> Option<usize> {
    let key = (word(grid + 0xb0)?, word(grid + 0xb4)?);
    let row = tree_node(pointer(grid + 8)?, |node| {
        Some(key.cmp(&(word(node + 0x20)?, word(node + 0x24)?)))
    })?;
    let begin = pointer(row + 0x30)?;
    let end = pointer(row + 0x38)?;
    let stride = size_of::<usize>();
    let len = end.checked_sub(begin)?;
    if len % stride != 0 || len / stride > 512 {
        return None;
    }
    let mut hits = (begin..end).step_by(stride).filter_map(|entry| {
        let cell = pointer(entry)?;
        (cell_skill(base, cell)? == id).then_some(cell)
    });
    let first = hits.next()?;
    hits.next().is_none().then_some(first)
}

fn select_skill(base: usize, panel: usize, id: u32) {
    let select: unsafe extern "system" fn(usize, u32) =
        unsafe { std::mem::transmute(base + SELECT_SKILL) };
    unsafe { select(panel, id) };
}

pub(crate) fn select(scene: Binding, args: Value) -> DriverResult<Value> {
    let invalid = || {
        DriverError::new(
            "invalid_params",
            "Expected an empty object or one skill_id from 0 to 511",
        )
    };
    let args = args.as_object().ok_or_else(invalid)?;
    let requested = if args.is_empty() {
        None
    } else {
        Some(
            args.get("skill_id")
                .filter(|_| args.len() == 1)
                .and_then(Value::as_u64)
                .filter(|&skill| skill < 512)
                .ok_or_else(invalid)? as u32,
        )
    };
    window_thread::call(move || {
        let unavailable =
            || DriverError::new("not_loaded", "S9A5 active skill panel is unavailable");
        if scene.scene() != Some("town") {
            return Err(unavailable());
        }
        let base = select_binding().ok_or_else(unavailable)?;
        let (panel, _) = active_slider(base).ok_or_else(unavailable)?;
        let grid = pointer(panel + 0x5d8).ok_or_else(unavailable)?;
        let previous = pointer(grid + 0xc8).and_then(|cell| cell_skill(base, cell));
        let Some(id) = requested else {
            return Ok(json!({"skill_id":previous}));
        };
        let cell = matching_cell(base, grid, id).ok_or_else(|| {
            DriverError::new(
                "skill_unavailable",
                "Skill is absent or ambiguous on the active S9A5 page",
            )
        })?;
        select_skill(base, panel, id);
        let selected = active_slider(base)
            .filter(|&(active, _)| active == panel && pointer(active + 0x5d8) == Some(grid))
            .and_then(|_| pointer(grid + 0xc8))
            .filter(|&selected| selected == cell)
            .and_then(|selected| cell_skill(base, selected));
        Ok(json!({"status":"dispatched","before_skill_id":previous,"skill_id":selected}))
    })
}

pub(crate) fn scroll(scene: Binding, args: Value) -> DriverResult<Value> {
    let invalid = || {
        DriverError::new(
            "invalid_params",
            "Expected an empty object or one nonnegative position",
        )
    };
    let args = args.as_object().ok_or_else(invalid)?;
    let requested = if args.is_empty() {
        None
    } else {
        Some(
            args.get("position")
                .filter(|_| args.len() == 1)
                .and_then(Value::as_u64)
                .and_then(|position| i32::try_from(position).ok())
                .ok_or_else(invalid)?,
        )
    };
    window_thread::call(move || {
        let unavailable = || DriverError::new("not_loaded", "S9A5 skill scrollbar is unavailable");
        if scene.scene() != Some("town") {
            return Err(unavailable());
        }
        let base = binding().ok_or_else(unavailable)?;
        let (panel, slider) = active_slider(base).ok_or_else(unavailable)?;
        let max = word(slider + 0x5f8).ok_or_else(unavailable)?;
        let before = word(slider + 0x5f4)
            .filter(|&position| position <= max)
            .ok_or_else(unavailable)?;
        let Some(requested) = requested else {
            return Ok(json!({"position":before,"max_position":max}));
        };
        if requested as u32 > max {
            return Err(DriverError::new(
                "invalid_params",
                "Scroll position exceeds the current skill bar range",
            ));
        }
        let set_scroll: unsafe extern "system" fn(usize, i32) =
            unsafe { std::mem::transmute(base + SET_SCROLL) };
        unsafe { set_scroll(panel, requested) };
        let position = active_slider(base)
            .filter(|&current| current == (panel, slider))
            .and_then(|(_, slider)| word(slider + 0x5f4))
            .filter(|&position| position <= max);
        Ok(json!({"status":"dispatched","before":before,"position":position,"max_position":max}))
    })
}
