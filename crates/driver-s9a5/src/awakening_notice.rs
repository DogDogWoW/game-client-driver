use crate::{
    game_menu::{active_popup, popup_binding},
    native::{pointer, read},
};
use dnf_native::{ActionOutcome, ActionPhase, DriverError, DriverResult, UiNode};
use serde_json::json;

const POPUP: usize = 2518;
const SKILL_PANEL: usize = 1153;
const POPUP_TABLE: usize = 0x875_FD50;
const PANEL_TABLE: usize = 0x924_0D38;
const SINK: usize = 0x4e8;
const SINK_TABLE: usize = 0x876_0098;
const HANDLE_CLICK: usize = 0x24F_F090;
const CLOSE_POPUP: usize = 0x270_7BB0;
const CONTROL_ID: u32 = 1;
const CLICK_EVENT: u32 = 13;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Notice {
    popup: usize,
    skill_panel: usize,
}

fn binding() -> Option<usize> {
    let base = popup_binding()?;
    (pointer(base + SINK_TABLE)? == base + HANDLE_CLICK
        && pointer(base + POPUP_TABLE + 0xe0)? == base + CLOSE_POPUP
        && read(base + HANDLE_CLICK + 0x2d)? == *b"\x83\xfb\x01\x75\x17\x83\xfe\x0d\x75\x12")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    binding().is_some()
}

impl Notice {
    pub(crate) fn active() -> Option<Self> {
        let base = binding()?;
        let popup = active_popup(base, POPUP, POPUP_TABLE)?;
        let skill_panel = active_popup(base, SKILL_PANEL, PANEL_TABLE)?;
        (pointer(popup + SINK)? == base + SINK_TABLE).then_some(Self { popup, skill_panel })
    }

    pub(crate) fn dispatch(self) -> DriverResult<ActionOutcome> {
        let base = binding()
            .filter(|_| Self::active() == Some(self))
            .ok_or_else(stale)?;
        let callback: unsafe extern "system" fn(usize, u32, u32, usize, usize) -> u32 =
            unsafe { std::mem::transmute(base + HANDLE_CLICK) };
        unsafe { callback(self.popup + SINK, CONTROL_ID, CLICK_EVENT, 0, 0) };
        Ok(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: json!({"popupType": POPUP, "controlId": CONTROL_ID, "transport": "native_ui"}),
        })
    }
}

pub(crate) fn button_id(epoch: u64) -> String {
    format!("s9a5:awakening_notice:{epoch}:confirm")
}

pub(crate) fn node(epoch: u64) -> UiNode {
    UiNode {
        id: button_id(epoch),
        role: "button".into(),
        control_name: Some("awakening_notice_confirm".into()),
        text: Some("确认".into()),
        visible: Some(true),
        actions: vec!["dnf.ui.acknowledge_awakening".into()],
        ..UiNode::default()
    }
}

pub(crate) fn stale() -> DriverError {
    DriverError::new("stale_node", "Refresh the active S9A5 awakening notice")
}
