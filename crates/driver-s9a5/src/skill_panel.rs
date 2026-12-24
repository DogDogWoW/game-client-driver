use crate::{
    game_menu::{active_popup, popup_binding, popup_range},
    inventory,
    learning_dialog::{self, Dialog},
    native::{pointer, read},
    roster::Binding,
    skill_bar, window_thread,
};
use driver_api::{DriverError, DriverResult};
use serde_json::{json, Value};
use std::cmp::Ordering;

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
pub(crate) enum Direction {
    Increase,
    Decrease,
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

fn stale() -> DriverError {
    DriverError::new(
        "stale_node",
        "Read the current skill grid and its owner again",
    )
}

#[derive(Default)]
pub(crate) struct Window {
    sequence: u64,
    current: Option<Grid>,
}

// This key stays inside the client. No native pointer is a public reference.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Grid {
    epoch: u64,
    actor: (usize, usize),
    panel: usize,
    slider: usize,
    grid: usize,
    page: (u32, u32),
    selected: Option<usize>,
    position: u32,
    max: u32,
}

impl Grid {
    fn active(scene: Binding, base: usize, epoch: u64) -> Option<Self> {
        let (panel, slider) = active_slider(base)?;
        let grid = pointer(panel + 0x5d8)?;
        let position = word(slider + 0x5f4)?;
        let max = word(slider + 0x5f8)?;
        (position <= max).then_some(Self {
            epoch,
            actor: inventory::town_actor(scene, base)?,
            panel,
            slider,
            grid,
            page: (word(grid + 0xb0)?, word(grid + 0xb4)?),
            selected: pointer(grid + 0xc8),
            position,
            max,
        })
    }

    fn same_owner(&self, scene: Binding, base: usize) -> bool {
        inventory::town_actor(scene, base) == Some(self.actor)
            && active_popup(base, POPUP, PANEL_TABLE) == Some(self.panel)
            && pointer(self.panel + 0x5d8) == Some(self.grid)
            && word(self.grid + 0xb0) == Some(self.page.0)
            && word(self.grid + 0xb4) == Some(self.page.1)
    }

    fn require(&self, scene: Binding, base: usize) -> DriverResult<()> {
        if Self::active(scene, base, self.epoch) != Some(*self) {
            return Err(stale());
        }
        Ok(())
    }

    fn lesson(self, base: usize, skill: u32, expected: u32, target: u32) -> bool {
        let Some(cell) = self.selected else {
            return false;
        };
        let Some(delta) = dnf_skill::level_delta(expected.into(), target.into()) else {
            return false;
        };
        pointer(self.grid + 0xc8) == Some(cell)
            && matching_cell(base, self.grid, skill) == Some(cell)
            && single_pending_delta(self.grid, skill) == Some(delta)
            && draft_level(base, cell) == Some(target)
            && skill_bar::learned_level(base, self.actor, skill) == Some(expected)
    }
}

fn button_state(base: usize, panel: usize) -> Option<[u8; 2]> {
    let button = native_control(panel, LEARN_BUTTON)?;
    (pointer(button)? == base + BUTTON_TABLE).then_some(())?;
    read(button + 0xc0)
}

impl Window {
    fn issue(&mut self, key: Grid) -> DriverResult<String> {
        if self.current != Some(key) {
            self.sequence = self.sequence.checked_add(1).ok_or_else(stale)?;
            self.current = Some(key);
        }
        Ok(format!("s9a5:grid:{}", self.sequence))
    }

    pub(crate) fn consume(&mut self, reference: &str, epoch: u64) -> DriverResult<Grid> {
        if reference != format!("s9a5:grid:{}", self.sequence)
            || self.current.is_none_or(|grid| grid.epoch != epoch)
        {
            return Err(stale());
        }
        self.current.take().ok_or_else(stale)
    }

    pub(crate) fn read_grid(
        &mut self,
        scene: Binding,
        epoch: u64,
    ) -> DriverResult<(Value, Value, bool)> {
        let read = window_thread::call(move || {
            let base = binding().ok_or_else(stale)?;
            let actor = inventory::town_actor(scene, base).ok_or_else(stale)?;
            let character = inventory::character_name(actor.0);
            if popup_range(base, POPUP).is_some_and(|(first, end)| first == end) {
                return Ok(None);
            }
            let key = Grid::active(scene, base, epoch).ok_or_else(stale)?;
            let selection = select_binding() == Some(base);
            let levels = selection && draft_binding() == Some(base);
            let selected = key
                .selected
                .filter(|_| selection)
                .and_then(|cell| cell_skill(base, cell));
            let level = key
                .selected
                .filter(|_| levels)
                .and_then(|cell| draft_level(base, cell));
            let delta = selected.and_then(|skill| single_pending_delta(key.grid, skill));
            let mut complete = levels;
            let mut skills = Vec::new();
            if selection {
                if let Some(cells) = grid_cells(key.grid) {
                    for entry in cells {
                        let Some(cell) = pointer(entry) else {
                            complete = false;
                            continue;
                        };
                        let Some(skill) = cell_skill(base, cell) else {
                            complete = false;
                            continue;
                        };
                        let level = levels.then(|| draft_level(base, cell)).flatten();
                        complete &= level.is_some();
                        skills.push(json!({"skillId":skill,"level":level,"selected":Some(cell)==key.selected}));
                    }
                } else {
                    complete = false;
                }
            }
            key.require(scene, base)?;
            let value = json!({"open":true,"data":{"position":key.position,"maxPosition":key.max,
                "selectedSkillId":selected,"level":level,"pendingDelta":delta,"skills":skills}});
            Ok(Some((key, value, character, complete)))
        });
        let (key, mut value, character, complete) = match read {
            Ok(Some(result)) => result,
            other => {
                self.current = None;
                other?;
                return Ok((json!({"open":false}), json!({"levelSource":"draft"}), true));
            }
        };
        value["windowRef"] = json!(self.issue(key)?);
        Ok((
            value,
            json!({"character":character,"levelSource":"draft"}),
            complete,
        ))
    }

    pub(crate) fn read_learning(
        &mut self,
        scene: Binding,
        epoch: u64,
    ) -> DriverResult<(Value, Value)> {
        let queried = window_thread::call(move || {
            let base = learn_binding().ok_or_else(stale)?;
            let actor = inventory::town_actor(scene, base).ok_or_else(stale)?;
            let character = inventory::character_name(actor.0);
            let scope = json!({"character":character,"levelSource":"learned"});
            let dialog = Dialog::active(base).is_some();
            let (begin, end) = popup_range(base, POPUP).ok_or_else(stale)?;
            let Some(key) = Grid::active(scene, base, epoch) else {
                return Ok((
                    None,
                    json!({"open":begin!=end,"confirmOpen":dialog,"ready":false,
                    "bound":false,"step":null}),
                    scope,
                ));
            };
            let skill = key.selected.and_then(|cell| cell_skill(base, cell));
            let level = key.selected.and_then(|cell| draft_level(base, cell));
            let learned = skill.and_then(|id| skill_bar::learned_level(base, key.actor, id));
            let button = button_state(base, key.panel);
            let ready = character.is_some()
                && button == Some([1, 1])
                && matches!((skill,learned,level),(Some(id),Some(old),Some(new)) if key.lesson(base,id,old,new));
            key.require(scene, base)?;
            let mut value = json!({"open":true,"confirmOpen":false,"ready":ready,"bound":ready,
                "selected":skill.is_some(),"step":ready.then_some("learn"),
                "buttonVisible":button.map(|v|v[0]==1),"buttonEnabled":button.map(|v|v[1]==1)});
            if let Some(id) = skill {
                value["skillId"] = json!(id);
            }
            if let Some(level) = level {
                value["level"] = json!(level);
            }
            if let Some(learned) = learned {
                value["learnedLevel"] = json!(learned);
            }
            Ok((Some(key), value, scope))
        });
        let (key, mut learn, scope) = match queried {
            Ok(row) => row,
            Err(error) => {
                self.current = None;
                return Err(error);
            }
        };
        if let Some(key) = key {
            let reference = self.issue(key)?;
            if learn["ready"] == true {
                learn["windowRef"] = json!(reference);
            }
        } else {
            self.current = None;
        }
        Ok((learning_value(learn), scope))
    }
}

fn learning_value(learn: Value) -> Value {
    json!({"learnDialog":learn["confirmOpen"],"learn":learn,"cost":null,"quests":null})
}

fn changed_after_submit() -> DriverError {
    DriverError::new(
        "OUTCOME_UNKNOWN",
        "Read back the original skill action before proceeding",
    )
}

pub(crate) fn draft(
    scene: Binding,
    key: Grid,
    expected_skill: u32,
    expected_level: u32,
    direction: Direction,
) -> DriverResult<Value> {
    window_thread::call(move || {
        let unavailable = stale;
        let base = draft_binding().ok_or_else(unavailable)?;
        key.require(scene, base)?;
        let Grid { panel, grid, .. } = key;
        let cell = key.selected.ok_or_else(unavailable)?;
        let skill = cell_skill(base, cell).ok_or_else(unavailable)?;
        let before = draft_level(base, cell).ok_or_else(unavailable)?;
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

        let selected = || {
            key.same_owner(scene, base)
                && active_slider(base) == Some((panel, key.slider))
                && pointer(grid + 0xc8) == Some(cell)
                && cell_skill(base, cell) == Some(skill)
        };
        if !selected() {
            return Err(changed_after_submit());
        }
        let level = draft_level(base, cell).ok_or_else(changed_after_submit)?;
        let accepted = accepted.unwrap_or_else(|| Some(level) == before.checked_sub(1));
        if direction == Direction::Decrease && accepted {
            select_skill(base, panel, skill);
            if !selected() || draft_level(base, cell) != Some(level) {
                return Err(changed_after_submit());
            }
        }
        let pending_delta = single_pending_delta(grid, skill);
        Ok(
            json!({"dispatched":true,"dispatchPath":"native_skill_editor","skillId":skill,
            "beforeLevel":before,"level":level,"accepted":accepted,"pendingDelta":pending_delta}),
        )
    })
}

#[derive(Clone, Copy)]
pub(crate) struct Learning {
    pub(crate) epoch: u64,
    key: Grid,
    skill: u32,
    expected: u32,
    level: u32,
    dialog: Dialog,
}

impl Learning {
    fn matches(self, scene: Binding) -> bool {
        let Some(base) = learn_binding() else {
            return false;
        };
        self.key.same_owner(scene, base)
            && Dialog::active(base) == Some(self.dialog)
            && self.key.lesson(base, self.skill, self.expected, self.level)
    }

    pub(crate) fn visible(self, scene: Binding) -> DriverResult<bool> {
        window_thread::call(move || Ok(self.matches(scene)))
    }

    pub(crate) fn read(
        self,
        scene: Binding,
        node: String,
        listed: bool,
    ) -> DriverResult<(Value, Value)> {
        window_thread::call(move || {
            if !self.matches(scene) {
                return Err(learning_dialog::stale());
            }
            let character =
                inventory::character_name(self.key.actor.0).ok_or_else(learning_dialog::stale)?;
            let mut learn = json!({"open":true,"confirmOpen":true,"bound":true,"ready":listed,
                "step":"confirm","skillId":self.skill,"learnedLevel":self.expected,"level":self.level,
                "selected":true,"confirmEnabled":true});
            if listed {
                learn["windowRef"] = json!(node);
            }
            Ok((
                learning_value(learn),
                json!({"character":character,"levelSource":"learned"}),
            ))
        })
    }

    pub(crate) fn confirm(
        self,
        scene: Binding,
        character: String,
        skill: u32,
        expected: u32,
        level: u32,
    ) -> DriverResult<Value> {
        if (self.skill, self.expected, self.level) != (skill, expected, level) {
            return Err(learning_dialog::stale());
        }
        window_thread::call(move || {
            if !self.matches(scene)
                || inventory::character_name(self.key.actor.0).as_deref()
                    != Some(character.as_str())
            {
                return Err(learning_dialog::stale());
            }
            self.dialog.dispatch()?;
            Ok(
                json!({"skillId":skill,"learnedLevel":expected,"level":level,"dispatched":true,
                "popupType":learning_dialog::POPUP,"dispatchPath":"native_ui"}),
            )
        })
    }
}

pub(crate) fn request_learn(
    scene: Binding,
    key: Grid,
    character: String,
    skill: u32,
    expected: u32,
    level: u32,
) -> DriverResult<(Value, Option<Learning>)> {
    window_thread::call(move || {
        let base = learn_binding().ok_or_else(stale)?;
        key.require(scene, base)?;
        if inventory::character_name(key.actor.0).as_deref() != Some(character.as_str())
            || !key.lesson(base, skill, expected, level)
        {
            return Err(DriverError::new(
                "draft_changed",
                "Expected a single, owned one-level draft",
            ));
        }
        let panel = key.panel;
        if button_state(base, panel) != Some([1, 1]) {
            return Err(stale());
        }
        let click: unsafe extern "system" fn(usize, u32, u32, usize) -> u32 =
            unsafe { std::mem::transmute(base + PANEL_HANDLER) };
        unsafe { click(panel + 0x4e8, LEARN_BUTTON, 13, 0) };
        let purpose = active_popup(base, learning_dialog::POPUP, learning_dialog::TABLE)
            .and_then(|popup| word(popup + 0x538));
        let dialog = Dialog::active(base)
            .map(|dialog| Learning {
                epoch: key.epoch,
                key,
                skill,
                expected,
                level,
                dialog,
            })
            .filter(|pending| pending.matches(scene));
        Ok((
            json!({"dispatched":true,"dispatchPath":"native_ui","skillId":skill,
            "learnedLevel":expected,"level":level,"controlId":LEARN_BUTTON,
            "confirmationPurpose":purpose,"learningDialogPurpose":purpose==Some(learning_dialog::PURPOSE),
            "confirmationBound":dialog.is_some()}),
            dialog,
        ))
    })
}

fn grid_cells(grid: usize) -> Option<std::iter::StepBy<std::ops::Range<usize>>> {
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
    Some((begin..end).step_by(stride))
}

fn matching_cell(base: usize, grid: usize, id: u32) -> Option<usize> {
    let mut hits = grid_cells(grid)?.filter_map(|entry| {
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

pub(crate) fn select(scene: Binding, key: Grid, id: u32, level: u32) -> DriverResult<Value> {
    window_thread::call(move || {
        let base = draft_binding().ok_or_else(stale)?;
        key.require(scene, base)?;
        let cell = matching_cell(base, key.grid, id).ok_or_else(|| {
            DriverError::new(
                "skill_unavailable",
                "The requested skill is absent or ambiguous on this page",
            )
        })?;
        if draft_level(base, cell) != Some(level) {
            return Err(stale());
        }
        let previous = key.selected.and_then(|cell| cell_skill(base, cell));
        select_skill(base, key.panel, id);
        if !key.same_owner(scene, base)
            || active_slider(base) != Some((key.panel, key.slider))
            || pointer(key.grid + 0xc8) != Some(cell)
            || cell_skill(base, cell) != Some(id)
            || draft_level(base, cell) != Some(level)
        {
            return Err(changed_after_submit());
        }
        Ok(
            json!({"dispatched":true,"dispatchPath":"native_skill_grid","beforeSkillId":previous,"skillId":id,"level":level}),
        )
    })
}

pub(crate) fn scroll(scene: Binding, key: Grid, requested: i32) -> DriverResult<Value> {
    window_thread::call(move || {
        let base = binding().ok_or_else(stale)?;
        key.require(scene, base)?;
        if requested < 0 || requested as u32 > key.max {
            return Err(DriverError::new(
                "invalid_params",
                "Position exceeds the current scroll range",
            ));
        }
        let set_scroll: unsafe extern "system" fn(usize, i32) =
            unsafe { std::mem::transmute(base + SET_SCROLL) };
        unsafe { set_scroll(key.panel, requested) };
        let current = Grid::active(scene, base, key.epoch)
            .filter(|v| {
                v.actor == key.actor
                    && v.panel == key.panel
                    && v.slider == key.slider
                    && v.grid == key.grid
            })
            .ok_or_else(changed_after_submit)?;
        Ok(
            json!({"dispatched":true,"dispatchPath":"native_skill_grid","before":key.position,
            "position":current.position,"maxPosition":current.max}),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_grid_references_are_single_use_and_scope_bound() {
        let mut window = Window::default();
        let key = Grid {
            epoch: 9,
            actor: (1, 2),
            panel: 3,
            slider: 4,
            grid: 5,
            page: (0, 1),
            selected: Some(6),
            position: 0,
            max: 8,
        };
        let first = window.issue(key).unwrap();
        assert_eq!(first, window.issue(key).unwrap());
        assert!(window.consume(&first, 10).is_err());
        let next = window.issue(Grid { position: 1, ..key }).unwrap();
        assert!(window.consume(&first, 9).is_err());
        assert!(window.consume(&next, 9).is_ok());
        assert!(window.consume(&next, 9).is_err());
        let reopened = window.issue(key).unwrap();
        assert_ne!(reopened, first);
        assert_ne!(
            window
                .issue(Grid {
                    actor: (2, 3),
                    ..key
                })
                .unwrap(),
            reopened
        );
        assert_ne!(window.issue(Grid { epoch: 10, ..key }).unwrap(), first);
    }

    #[test]
    fn skill_learning_requires_one_exact_level_delta() {
        assert_eq!(dnf_skill::level_delta(0, 1), Some(1));
        assert_eq!(dnf_skill::level_delta(1, 0), Some(-1));
        for (from, to) in [(1, 1), (0, 2), (4, 1), (u32::MAX, 0), (0, u32::MAX)] {
            assert!(dnf_skill::level_delta(from.into(), to.into()).is_none());
        }
    }
}
