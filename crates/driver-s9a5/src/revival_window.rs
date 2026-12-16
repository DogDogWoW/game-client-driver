use crate::native::{pointer, read};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RevivalWindow {
    state: i32,
    displayed_seconds: Option<i32>,
    auto_return_armed: bool,
}

pub(crate) fn sample(base: usize) -> Option<RevivalWindow> {
    if read(base + 0x1C7_3790)? != *b"\x8b\x81\xb0\x00\x00\x00\xc3"
        || read(base + 0x4B7_6BC7)? != *b"\x44\x89\xbe\xb4\x00\x00\x00"
    {
        return None;
    }
    let manager = pointer(base + 0xC5B_7D70)?;
    let controller = pointer(manager + 0x2b9e8)?;
    if pointer(controller)? != base + 0x923_4EA8 {
        return None;
    }
    let state = i32::from_le_bytes(read(controller + 0xb0)?);
    if !(1..=6).contains(&state) {
        return None;
    }
    let seconds = i32::from_le_bytes(read(controller + 0xb4)?);
    Some(RevivalWindow {
        state,
        displayed_seconds: (matches!(state, 2 | 6) && seconds >= 0).then_some(seconds),
        auto_return_armed: read(controller + 0xb8)? == [1],
    })
}
