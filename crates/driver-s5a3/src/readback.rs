//! Bounded S5A3 reads. Nothing in a damaged or incomplete sample is a write baseline.
use driver_api::{ActionOutcome, ActionPhase, DriverError, DriverResult};
use serde_json::json;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Scene {
    CharacterSelect(usize),
    Town,
    #[default]
    Unknown,
}

impl Scene {
    pub fn name(self) -> &'static str {
        match self {
            Self::CharacterSelect(_) => "character_select",
            Self::Town => "town",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Actor {
    pub object: usize,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Notice {
    pub window: usize,
    pub button: usize,
    pub lines: usize,
}

#[derive(Default)]
pub(super) struct Frame {
    pub scene: Scene,
    pub actor: Option<Actor>,
    pub roster_ready: Option<bool>,
    pub modal: Option<bool>,
    pub notice: Option<Notice>,
}

impl Frame {
    // All inputs are read on the owning window thread. The scene is decoded
    // once. A state read never enumerates the roster or the inventory.
    pub fn read(
        scene: impl FnOnce() -> Scene,
        actor: impl FnOnce() -> Option<Actor>,
        ready: impl FnOnce(usize) -> Option<bool>,
        blocked: impl FnOnce() -> Option<bool>,
        notice: impl FnOnce() -> Option<Notice>,
    ) -> Self {
        let scene = scene();
        let modal = (scene != Scene::Unknown).then(blocked).flatten();
        let actor = (scene == Scene::Town).then(actor).flatten();
        let roster_ready = match scene {
            Scene::CharacterSelect(manager) => ready(manager),
            _ => None,
        };
        let notice = (actor.is_some() && modal == Some(true))
            .then(notice)
            .flatten();
        Self {
            scene,
            actor,
            roster_ready,
            modal,
            notice,
        }
    }

    pub fn interactive(&self, responding: Option<bool>, on_screen: Option<bool>) -> bool {
        responding == Some(true)
            && on_screen == Some(true)
            && match self.scene {
                Scene::CharacterSelect(_) => self.roster_ready == Some(true),
                Scene::Town => self.actor.is_some(),
                Scene::Unknown => false,
            }
    }
}

pub(super) const NAME_LIMIT: usize = 32;
pub(super) const ROSTER_STRIDE: usize = 0x450;
pub(super) const KEY_NOTICE_TEXT: &str =
    "正在修改当前空格键的快捷键。为了更好的键盘操作，请将设置的功能更改为其它按键。";

pub(super) fn terminated(
    limit: usize,
    mut unit: impl FnMut(usize) -> Option<u16>,
) -> Option<String> {
    let mut units = Vec::with_capacity(20);
    for index in 0..limit {
        let value = unit(index)?;
        if value == 0 {
            return (!units.is_empty())
                .then(|| String::from_utf16(&units).ok())
                .flatten();
        }
        units.push(value);
    }
    None
}

pub(super) fn rows(
    begin: usize,
    end: usize,
    mut name: impl FnMut(usize) -> Option<String>,
) -> Option<Vec<String>> {
    let bytes = end.checked_sub(begin)?;
    if (begin == 0 && end != 0) || bytes % ROSTER_STRIDE != 0 || bytes / ROSTER_STRIDE > 400 {
        return None;
    }
    (0..bytes / ROSTER_STRIDE)
        .map(|row| name(begin + row * ROSTER_STRIDE))
        .collect()
}

pub(super) fn matches_notice(bytes: usize, mut line: impl FnMut(usize) -> Option<String>) -> bool {
    if bytes == 0 || bytes % 4 != 0 || bytes > 40 {
        return false;
    }
    let mut expected = KEY_NOTICE_TEXT.chars();
    for index in 0..bytes / 4 {
        let Some(text) = line(index) else {
            return false;
        };
        if text
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .any(|ch| expected.next() != Some(ch))
        {
            return false;
        }
    }
    expected.next().is_none()
}

pub(super) fn visible(
    mut control: usize,
    mut flag: impl FnMut(usize) -> Option<u8>,
    mut parent: impl FnMut(usize) -> Option<usize>,
) -> Option<bool> {
    for _ in 0..32 {
        match flag(control)? {
            0 => return Some(false),
            1 => {}
            _ => return None,
        }
        control = parent(control)?;
        if control == 0 {
            return Some(true);
        }
    }
    None
}

pub(super) fn unique_row(rows: &[String], name: &str, expected: Option<usize>) -> Option<usize> {
    let indexed = rows.iter().map(String::as_str).enumerate();
    dnf_views::unique_named(indexed, name)
        .ok()
        .filter(|&row| expected.is_none_or(|slot| slot == row))
}

pub(super) fn stale() -> DriverError {
    DriverError::new(
        "stale_context",
        "The S5A3 scene, actor or native control changed",
    )
}

pub(super) fn enter_character(
    row: usize,
    selected: usize,
    focus: impl FnOnce(),
    can_enter: impl FnOnce() -> bool,
    enter: impl FnOnce() -> bool,
) -> DriverResult<ActionOutcome> {
    if selected != row {
        focus();
    }
    if !can_enter() {
        if selected == row {
            return Err(stale());
        }
        return Ok(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: json!({"dispatched":true,"partial":true,"slot":row,
                "entryDispatched":false,"focusDispatched":true,"code":"FOCUS_ONLY"}),
        });
    }
    let acknowledged = enter();
    let mut detail = json!({"slot":row,"dispatched":true,"entryDispatched":true,
        "entryAcknowledged":acknowledged,"transport":"native_ui"});
    if !acknowledged {
        detail["pending"] = json!(true);
        detail["code"] = json!("OUTCOME_UNKNOWN");
    }
    Ok(ActionOutcome {
        status: ActionPhase::Dispatched,
        detail,
    })
}
