use crate::modules::unknown;
use crate::{
    game_menu::{active_popup, popup_binding, popup_range},
    native::{pointer, read},
    roster::{reference, Binding},
    window_thread,
};
use driver_api::{DriverError, DriverResult};
use serde_json::{json, Value};

const ARCHER: u32 = 16;
const MODULE_MANAGER: usize = 0xC59_8F58;
const ROSTER_TABLE: usize = 0x813_AC88;
const NAME_TABLE: usize = 0x9B5_4F10;
const SET_CREATE_MODE: usize = 0x77_FDE0;
const SET_JOB: usize = 0x77_F6B0;
const OPEN_NAME: usize = 0x77_6F60;
const SET_NAME: usize = 0x63B_C5D0;
const GET_NAME: usize = 0x63B_A100;
const CHECK_NAME: usize = 0x77_ED30;
const OPEN_CONFIRMATION: usize = 0x75_B8E0;
const NAME_NOTICE: usize = 1730;
const CREATE_BUTTON: usize = 0x11d0;
const BUTTON_TABLE: usize = 0x9B4_BEB8;
const POPUP: usize = 1864;
const POPUP_TABLE: usize = 0x9A7_3090;
const POPUP_UPDATE: usize = 0x5C4_3EC0;
const POPUP_ACCEPT: usize = 0x5C4_25B0;
const CLICKED_CONTROL: usize = 0xC08_C2A0;

fn native_binding() -> Option<usize> {
    let base = popup_binding()?;
    (read(base + SET_CREATE_MODE + 0x0a)? == *b"\x89\x91\xa8\x01\x00\x00"
        && read(base + SET_JOB + 0x1b)? == *b"\x89\x91\x04\x12\x00\x00"
        && read(base + OPEN_NAME)? == *b"\x48\x83\xec\x28\xe8\xe7\xbf\x00\x00"
        && read(base + SET_NAME + 0x13)? == *b"\xff\x90\x20\x02\x00\x00"
        && read(base + CHECK_NAME + 0xd)? == *b"\xbf\xac\x02\x00\x00"
        && read(base + OPEN_CONFIRMATION)? == *b"\x48\x8b\xc4\x57\x48\x81\xec\x90\x04\x00\x00"
        && pointer(base + NAME_TABLE + 0x218)? == base + GET_NAME
        && pointer(base + POPUP_TABLE + 0x10)? == base + POPUP_UPDATE
        && pointer(base + POPUP_TABLE + 0x308)? == base + POPUP_ACCEPT
        && read(base + POPUP_UPDATE)? == *b"\x40\x53\x48\x83\xec\x20\x48\x8b\xd9"
        && read(base + POPUP_ACCEPT + 0xd)? == *b"\x8b\x89\x40\x05\x00\x00")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    native_binding().is_some()
}

fn unavailable() -> DriverError {
    DriverError::new(
        "not_loaded",
        "The native S9A5 character creation form is unavailable",
    )
}

fn stale(message: &'static str) -> DriverError {
    DriverError::new("stale_context", message)
}

fn u32_at(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

fn current_module(base: usize) -> Option<usize> {
    pointer(pointer(base + MODULE_MANAGER)? + 0x1d8)
}

fn form(base: usize, roster: Binding) -> DriverResult<(usize, usize, usize)> {
    if roster.scene() != Some("character_select") || !roster.ready() {
        return Err(unavailable());
    }
    let module = current_module(base)
        .filter(|&module| pointer(module) == Some(base + ROSTER_TABLE))
        .ok_or_else(unavailable)?;
    let pane = pointer(module + 0x11a0).ok_or_else(unavailable)?;
    let editor = pointer(module + 0x11b0)
        .filter(|&editor| pointer(editor) == Some(base + NAME_TABLE))
        .ok_or_else(unavailable)?;
    Ok((module, pane, editor))
}

fn confirmation_open(base: usize) -> Option<bool> {
    let (first, end) = popup_range(base, POPUP)?;
    if first == end {
        Some(false)
    } else {
        active_popup(base, POPUP, POPUP_TABLE).map(|_| true)
    }
}

fn state(base: usize, module: usize, pane: usize) -> Value {
    json!({
        "job": u32_at(module + 0x1204),
        "creationMode": u32_at(module + 0x1a8),
        "namePanelOpen": read::<1>(pane + 0xc0).map(|flag| flag == [1]),
        "createButtonReady": pointer(module + CREATE_BUTTON).filter(|&button|pointer(button)==Some(base+BUTTON_TABLE))
            .and_then(|button| read::<2>(button+0xc0)).map(|flags|flags==[1,1]),
        "confirmationOpen": confirmation_open(base),
        "pending": read::<1>(module + 0x1201).map(|flag| flag == [1]),
    })
}

pub(crate) fn valid_name(name: &str, job: u32) -> bool {
    job == ARCHER
        && (4..=12).contains(&name.len())
        && name.bytes().all(|c| c.is_ascii_alphanumeric())
}

fn encoded_name(name: &str, job: u32) -> DriverResult<Vec<u16>> {
    if !valid_name(name, job) {
        return Err(DriverError::new(
            "invalid_params",
            "Use Archer job 16 and a 4–12 character ASCII letter or digit name",
        ));
    }
    Ok(name.encode_utf16().chain(std::iter::once(0)).collect())
}

fn matches_name(base: usize, editor: usize, expected: &[u16]) -> bool {
    let get: unsafe extern "system" fn(usize) -> usize =
        unsafe { std::mem::transmute(base + GET_NAME) };
    let name = unsafe { get(editor) };
    name != 0 && matches_text(name, expected)
}

fn matches_text(address: usize, expected: &[u16]) -> bool {
    expected
        .iter()
        .enumerate()
        .all(|(index, character)| read(address + index * 2) == Some(character.to_le_bytes()))
}

fn confirmed_name(module: usize, expected: &[u16]) -> bool {
    let stored = module + 0x14e0;
    let capacity = read(stored + 0x20).map(usize::from_le_bytes);
    if read(stored + 0x18).map(usize::from_le_bytes) != Some(expected.len() - 1) {
        return false;
    }
    let text = match capacity {
        Some(7) => Some(stored + 8),
        Some(8..=512) => pointer(stored + 8),
        _ => None,
    };
    text.is_some_and(|text| matches_text(text, expected))
}

fn confirmation(base: usize, job: u32) -> Option<usize> {
    active_popup(base, POPUP, POPUP_TABLE)
        .filter(|&popup| u32_at(popup + 0x540) == Some(1) && u32_at(popup + 0x544) == Some(job))
}

fn name_notice_open(base: usize) -> Option<bool> {
    let (begin, end) = popup_range(base, NAME_NOTICE)?;
    let bytes = end.checked_sub(begin)?;
    if bytes % 8 != 0 || bytes > 16 * 8 {
        return None;
    }
    for slot in (begin..end).step_by(8) {
        let owner = pointer(pointer(slot)? + 0x20)?;
        if read::<2>(owner + 0x36)? == [1, 0] {
            return Some(true);
        }
    }
    Some(false)
}

fn click_confirmation(base: usize, popup: usize, job: u32) -> DriverResult<()> {
    if confirmation(base, job) != Some(popup) {
        return Err(stale("S9A5 character creation confirmation changed"));
    }
    let control = pointer(popup + 0x4e8)
        .filter(|&control| read::<2>(control + 0xc0) == Some([1, 1]))
        .ok_or_else(|| stale("The native character creation control is disabled"))?;
    let id = u32_at(control + 0x258)
        .filter(|&id| id != u32::MAX)
        .ok_or_else(unavailable)?;
    let previous = u32_at(base + CLICKED_CONTROL).ok_or_else(unavailable)?;
    let dispatch: unsafe extern "system" fn(usize) =
        unsafe { std::mem::transmute(base + POPUP_UPDATE) };
    // Deliver the real control ID through the same game-thread event slot read by this popup.
    let click = (base + CLICKED_CONTROL) as *mut u32;
    unsafe {
        click.write(id);
        dispatch(popup);
        click.write(previous);
    }
    if u32_at(base + CLICKED_CONTROL) != Some(previous) {
        return Err(unknown(
            "Character creation was dispatched but control restoration was not confirmed",
        ));
    }
    Ok(())
}

fn form_reference(epoch: u64, base: usize, module: usize, pane: usize, editor: usize) -> String {
    reference(
        "creation",
        epoch,
        (module, pane, editor, active_popup(base, POPUP, POPUP_TABLE)),
    )
}

pub(crate) fn inspect(roster: Binding, epoch: u64) -> DriverResult<Value> {
    window_thread::call(move || {
        let base = native_binding().ok_or_else(unavailable)?;
        let (module, pane, editor) = form(base, roster)?;
        let mut value = state(base, module, pane);
        value["windowRef"] = json!(form_reference(epoch, base, module, pane, editor));
        value["validationNotice"] = json!(name_notice_open(base));
        Ok(value)
    })
}

pub(crate) struct Target {
    pub window_ref: String,
    pub name: String,
    pub job: u32,
}

fn change(
    roster: Binding,
    epoch: u64,
    target: Target,
    write: impl FnOnce(usize, usize, usize, usize, u32, Vec<u16>) -> DriverResult<&'static str>
        + Send
        + 'static,
) -> DriverResult<Value> {
    let name = encoded_name(&target.name, target.job)?;
    window_thread::call(move || {
        let base = native_binding().ok_or_else(unavailable)?;
        let (module, pane, editor) = form(base, roster)?;
        if form_reference(epoch, base, module, pane, editor) != target.window_ref
            || read(module + 0x1201) != Some([0])
        {
            return Err(stale("The creation form changed or a request is pending"));
        }
        let status = write(base, module, pane, editor, target.job, name)?;
        if current_module(base) != Some(module) || pointer(module + 0x11a0) != Some(pane) {
            return Err(unknown("The creation form changed after dispatch"));
        }
        let mut result = state(base, module, pane);
        result["status"] = json!(status);
        result["dispatched"] = json!(true);
        Ok(result)
    })
}

pub(crate) fn prepare(roster: Binding, epoch: u64, target: Target) -> DriverResult<Value> {
    change(
        roster,
        epoch,
        target,
        move |base, module, pane, editor, job, name| {
            if confirmation_open(base) != Some(false) {
                return Err(stale(
                    "A S9A5 character creation confirmation is already open",
                ));
            }
            let choose_job: unsafe extern "system" fn(usize, u32) =
                unsafe { std::mem::transmute(base + SET_JOB) };
            let enter_creation: unsafe extern "system" fn(usize, u32) =
                unsafe { std::mem::transmute(base + SET_CREATE_MODE) };
            let open_name: unsafe extern "system" fn(usize) =
                unsafe { std::mem::transmute(base + OPEN_NAME) };
            let set_name: unsafe extern "system" fn(usize, *const u16) =
                unsafe { std::mem::transmute(base + SET_NAME) };
            let check_name: unsafe extern "system" fn(*const u16) =
                unsafe { std::mem::transmute(base + CHECK_NAME) };
            unsafe {
                enter_creation(module, 1);
                choose_job(module, job);
                open_name(module);
            }
            if form(base, roster).ok() != Some((module, pane, editor))
                || read(pane + 0xc0) != Some([1])
                || u32_at(module + 0x1a8) != Some(1)
                || u32_at(module + 0x1204) != Some(job)
            {
                return Err(unknown(
                    "The native S9A5 name panel did not open for the requested job",
                ));
            }
            unsafe { set_name(editor, name.as_ptr()) };
            if !matches_name(base, editor, &name) {
                return Err(unknown(
                    "The native S9A5 name field did not match the requested name",
                ));
            }
            unsafe { check_name(name.as_ptr()) };
            Ok("name_check_dispatched")
        },
    )
}

pub(crate) fn open_confirmation(
    roster: Binding,
    epoch: u64,
    target: Target,
) -> DriverResult<Value> {
    change(
        roster,
        epoch,
        target,
        |base, module, pane, editor, job, name| {
            let enabled = pointer(module + CREATE_BUTTON).is_some_and(|button| {
                pointer(button) == Some(base + BUTTON_TABLE)
                    && read::<2>(button + 0xc0) == Some([1, 1])
            });
            if read(pane + 0xc0) != Some([1])
                || read(module + 0x1200) != Some([0])
                || u32_at(module + 0x1a8) != Some(1)
                || u32_at(module + 0x1204) != Some(job)
                || !enabled
                || !matches_name(base, editor, &name)
                || name_notice_open(base) != Some(false)
                || confirmation_open(base) != Some(false)
            {
                return Err(stale(
                    "Finish the S9A5 name check and dismiss its notice first",
                ));
            }
            let open: unsafe extern "system" fn(usize) =
                unsafe { std::mem::transmute(base + OPEN_CONFIRMATION) };
            // Same native confirmation transition as a successful name validation.
            unsafe { open(module) };
            if !confirmed_name(module, &name) || confirmation(base, job).is_none() {
                return Err(unknown(
                    "Opening the creation confirmation was not observed",
                ));
            }
            Ok("creation_confirmation_open")
        },
    )
}

fn submitted(pending: Option<[u8; 1]>) -> DriverResult<&'static str> {
    if pending != Some([1]) {
        return Err(unknown(
            "Character creation was submitted without a confirmed pending flag",
        ));
    }
    Ok("create_dispatched")
}

pub(crate) fn submit(
    roster: Binding,
    epoch: u64,
    target: Target,
    grow: u32,
) -> DriverResult<Value> {
    if grow != 0 {
        return Err(DriverError::new(
            "invalid_params",
            "Only base Archer creation is supported",
        ));
    }
    change(roster, epoch, target, |base, module, _, _, job, name| {
        if u32_at(module + 0x1204) != Some(job) || !confirmed_name(module, &name) {
            return Err(stale(
                "The native S9A5 creation form no longer matches the requested character",
            ));
        }
        let popup = confirmation(base, job)
            .filter(|&popup| matches_text(popup + 0x550, &name))
            .ok_or_else(|| stale("Wait for the native S9A5 character creation confirmation"))?;
        click_confirmation(base, popup, job)?;
        submitted(read(module + 0x1201))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s9a5_creation_validates_base_career_name_and_unknown_submission() {
        for name in ["A123", "Z01234567891"] {
            assert!(valid_name(name, 16));
        }
        for name in ["abc", "abcde12345678", "AB C", "名称AB"] {
            assert!(!valid_name(name, 16));
        }
        assert!(!valid_name("A123", 17));
        assert_eq!(submitted(None).unwrap_err().code, "OUTCOME_UNKNOWN");
        assert_eq!(submitted(Some([0])).unwrap_err().code, "OUTCOME_UNKNOWN");
        assert_eq!(submitted(Some([1])).unwrap(), "create_dispatched");
    }
}
