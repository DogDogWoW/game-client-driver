use super::driver::Inventory;
use std::{mem::size_of, ptr};
use windows_sys::Win32::System::{
    Diagnostics::Debug::ReadProcessMemory, LibraryLoader::GetModuleHandleW,
    Threading::GetCurrentProcess,
};

const IMAGE_BASE: usize = 0x0040_0000;
const WINDOW_MANAGER: usize = 0x056A_3798;
const INVENTORY: i32 = 221;
const INVENTORY_VTABLE: usize = 0x049B_D76C;
const BLOCKING_WINDOWS: [(i32, usize); 4] = [
    (1107, 0x0472_D5E4), // MainMenuWindowVer2
    (0x2D6, 0x04D0_D2EC),
    (0x4B0, 0x0462_9914),
    (0x1E3, 0x04D0_37BC), // PopupMessageWindow
];
const OPEN_WINDOW: usize = 0x032B_EA50;
const CLOSE_WINDOW: usize = 0x032B_94A0;
const SCENE_MANAGER: usize = 0x056A_2250;
const SCENE_BYTE_TABLE: usize = 0x04D4_22E8;
const LOCAL_PLAYER_MANAGER: usize = 0x056A_3758;
const CHARACTER_SELECT_VTABLE: usize = 0x04D2_041C;
const TOWN_VTABLE: usize = 0x04D2_1AFC;
const FOCUS_CHARACTER: usize = 0x036D_1CF0;
const ENTER_CHARACTER: usize = 0x036D_2E30;
const ENTRY_CONFIRMATION: usize = 0x036C_4830;
const ENTRY_RESTRICTION: usize = 0x036C_AE10;
const KEY_NOTICE: i32 = 0x2D6;
const KEY_NOTICE_VTABLE: usize = 0x04D0_D2EC;
const CONFIRM_NOTICE: usize = 0x0335_D810;
const KEY_NOTICE_TEXT: &str =
    "正在修改当前空格键的快捷键。为了更好的键盘操作，请将设置的功能更改为其它按键。";

pub(super) enum Scene {
    CharacterSelect(usize),
    Town,
    Unknown,
}

fn address(preferred: usize) -> usize {
    (unsafe { GetModuleHandleW(ptr::null()) } as usize) + (preferred - IMAGE_BASE)
}

fn read_bytes(at: usize, bytes: &mut [u8]) -> Option<()> {
    let mut copied = 0;
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            at as _,
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            &mut copied,
        )
    };
    (ok != 0 && copied == bytes.len()).then_some(())
}

fn word(at: usize) -> Option<usize> {
    let mut bytes = [0; size_of::<usize>()];
    read_bytes(at, &mut bytes)?;
    Some(usize::from_le_bytes(bytes))
}

fn pointer(at: usize) -> Option<usize> {
    word(at).filter(|&value| value != 0)
}

fn byte(at: usize) -> Option<u8> {
    let mut bytes = [0];
    read_bytes(at, &mut bytes)?;
    Some(bytes[0])
}

fn text(at: usize, limit: usize) -> Option<String> {
    let mut codepoints = Vec::with_capacity(20);
    for index in 0..limit {
        let mut bytes = [0; 2];
        read_bytes(at + index * 2, &mut bytes)?;
        let value = u16::from_le_bytes(bytes);
        if value == 0 {
            return (!codepoints.is_empty())
                .then(|| String::from_utf16(&codepoints).ok())
                .flatten();
        }
        codepoints.push(value);
    }
    None
}

fn matches<const N: usize>(preferred: usize, expected: [u8; N]) -> bool {
    let mut bytes = [0; N];
    read_bytes(address(preferred), &mut bytes).is_some() && bytes == expected
}

pub(super) fn inventory_binding_matches() -> bool {
    matches(0x024A_779D, [0x68, 0xdd, 0, 0, 0, 0x83, 0xcb, 0xff, 0x50])
        && matches(OPEN_WINDOW, [0x55, 0x8b, 0xec, 0x6a, 0xff, 0x68])
        && matches(
            CLOSE_WINDOW,
            [0x55, 0x8b, 0xec, 0x83, 0xec, 0x28, 0x8b, 0x45, 0x08],
        )
        && matches(
            0x037E_AE60,
            [
                0x55, 0x8b, 0xec, 0x51, 0x8b, 0x81, 0x88, 0, 0, 0, 0x81, 0xc1, 0x84, 0, 0, 0,
            ],
        )
        && matches(0x008C_FE80, [0x8a, 0x41, 0x60, 0xc3])
        && matches(
            CONFIRM_NOTICE,
            [0x55, 0x8b, 0xec, 0x83, 0xec, 0x18, 0x53, 0x8b, 0xd9],
        )
}

pub(super) fn roster_binding_matches() -> bool {
    matches(
        0x037D_F430,
        [0x55, 0x8b, 0xec, 0x8b, 0x45, 0x08, 0x0f, 0xb6, 0x08],
    ) && matches(
        FOCUS_CHARACTER,
        [
            0x55, 0x8b, 0xec, 0x56, 0x8b, 0xf1, 0x8b, 0x86, 0xa8, 0, 0, 0,
        ],
    ) && matches(ENTER_CHARACTER, [0x55, 0x8b, 0xec, 0x6a, 0xff, 0x68])
        && matches(
            ENTRY_CONFIRMATION,
            [0x55, 0x8b, 0xec, 0x51, 0x56, 0x8b, 0xf1],
        )
        && matches(
            ENTRY_RESTRICTION,
            [0x55, 0x8b, 0xec, 0x51, 0x53, 0x56, 0x57, 0x8b, 0xf9],
        )
}

pub(super) fn scene() -> Scene {
    let Some(manager) = pointer(address(SCENE_MANAGER)) else {
        return Scene::Unknown;
    };
    let mut index = [0u8; 4];
    if read_bytes(manager + 0xAC, &mut index).is_none() {
        return Scene::Unknown;
    }
    for (offset, value) in index.iter_mut().enumerate() {
        let Some(decoded) = byte(address(SCENE_BYTE_TABLE) + *value as usize) else {
            return Scene::Unknown;
        };
        *value = decoded.wrapping_sub(offset as u8);
    }
    let (module, vtable) = match u32::from_le_bytes(index) {
        0 => (0xB0, CHARACTER_SELECT_VTABLE),
        1 => (0xB4, TOWN_VTABLE),
        _ => return Scene::Unknown,
    };
    let Some(active) = pointer(manager + module) else {
        return Scene::Unknown;
    };
    if word(active) != Some(address(vtable)) {
        return Scene::Unknown;
    }
    if module == 0xB0 {
        Scene::CharacterSelect(active)
    } else {
        Scene::Town
    }
}

pub(super) fn character() -> Option<String> {
    if !matches!(scene(), Scene::Town) {
        return None;
    }
    let manager = pointer(address(LOCAL_PLAYER_MANAGER))?;
    let actor = pointer(manager + 0x70)?;
    text(pointer(actor + 0x30)?, 32)
}

pub(super) fn roster_ready(manager: usize) -> bool {
    byte(manager + 0x9c) == Some(1) && byte(manager + 0x10c) == Some(0)
}

pub(super) fn roster(manager: usize) -> Option<Vec<String>> {
    if !roster_ready(manager) {
        return None;
    }
    let begin = word(manager + 0xb8)?;
    let end = word(manager + 0xbc)?;
    let rows = end.checked_sub(begin)?;
    if rows % 0x450 != 0 || rows / 0x450 > 400 {
        return None;
    }
    (0..rows / 0x450)
        .map(|row| text(pointer(begin + row * 0x450)?, 32))
        .collect()
}

pub(super) fn select_character(name: &str) -> Option<()> {
    let Scene::CharacterSelect(manager) = scene() else {
        return None;
    };
    let windows = pointer(address(WINDOW_MANAGER))?;
    for id in [0x404, 0x406, 0x405, 0x2D6] {
        if registered_window(windows, id)?.is_some() {
            return None;
        }
    }
    let rows = roster(manager)?;
    let mut matches = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.as_str() == name);
    let (row, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    type Focus = unsafe extern "thiscall" fn(usize, i32);
    type Enter = unsafe extern "thiscall" fn(usize, i32, i32, i32);
    type Guard = unsafe extern "thiscall" fn(usize) -> u8;
    let focus: Focus = unsafe { std::mem::transmute(address(FOCUS_CHARACTER)) };
    let enter: Enter = unsafe { std::mem::transmute(address(ENTER_CHARACTER)) };
    let confirmation: Guard = unsafe { std::mem::transmute(address(ENTRY_CONFIRMATION)) };
    let restriction: Guard = unsafe { std::mem::transmute(address(ENTRY_RESTRICTION)) };
    if word(manager + 0x108)? != row {
        unsafe { focus(manager, row as i32) };
    }
    if word(manager + 0x108)? != row
        || !roster_ready(manager)
        || unsafe { confirmation(manager) } != 0
        || unsafe { restriction(manager) } != 0
    {
        return None;
    }
    unsafe { enter(manager, row as i32, 0, 0) };
    (byte(manager + 0x10c) == Some(1)).then_some(())
}

pub(super) fn modal() -> Option<bool> {
    let manager = pointer(address(WINDOW_MANAGER))?;
    for (id, vtable) in BLOCKING_WINDOWS {
        if let Some(gate) = registered_window(manager, id)? {
            if word(gate)? != address(vtable) {
                return None;
            }
            if is_visible(pointer(gate + 0x30)?)? {
                return Some(true);
            }
        }
    }
    let native_gate = word(manager + 0xC3BC)?;
    if native_gate != 0 && word(native_gate + 8)? == 1 {
        return Some(true);
    }
    let active_actor = word(address(0x057B_6FB4))?;
    let actor = if active_actor == 0 {
        word(address(0x057B_6FB0))?
    } else {
        active_actor
    };
    let mut checker = address(0x056A_3C50);
    if actor != 0 {
        let vtable = pointer(actor)?;
        if word(vtable + 0xD18)? != address(0x0276_91A0) {
            return None;
        }
        let actor_checker = word(actor + 0x643c)?;
        if actor_checker != 0 {
            checker = actor_checker;
        }
    }
    if word(checker)? != address(0x04D2_63C4) {
        return None;
    }
    Some(word(checker + 0x4c)? != 0)
}

pub(super) fn key_notice() -> Option<usize> {
    let manager = pointer(address(WINDOW_MANAGER))?;
    let window = registered_window(manager, KEY_NOTICE)??;
    let vtable = pointer(window)?;
    if vtable != address(KEY_NOTICE_VTABLE)
        || word(vtable + 0x7c)? != address(CONFIRM_NOTICE)
        || word(window + 0x1b8)? != 0
        || !is_visible(pointer(window + 0x30)?)?
    {
        return None;
    }
    let button = pointer(window + 0x1b0)?;
    if !is_visible(button)? || byte(button + 0x61)? == 0 {
        return None;
    }
    let wrapper = pointer(window + 0x38)?;
    let lines = pointer(wrapper + 0x3bc)?;
    let start = pointer(lines + 0x10)?;
    let size = word(lines + 0x14)?.checked_sub(start)?;
    if size == 0 || size % 4 != 0 || size > 40 {
        return None;
    }
    let body = (0..size / 4)
        .map(|line| {
            let object = pointer(start + line * 4)?;
            text(pointer(object + 0x18)?, 100)
        })
        .collect::<Option<String>>()?;
    body.chars()
        .filter(|ch| !ch.is_whitespace())
        .eq(KEY_NOTICE_TEXT.chars())
        .then_some(window)
}

pub(super) fn confirm_key_notice() -> Option<()> {
    let window = key_notice()?;
    type Confirm = unsafe extern "thiscall" fn(usize);
    let confirm: Confirm = unsafe { std::mem::transmute(address(CONFIRM_NOTICE)) };
    unsafe { confirm(window) };
    Some(())
}

// The manager retains live objects by native window ID. A complete empty vector
// proves absence. A retained object is tested for visibility through its XUI parents.
fn registered_window(manager: usize, id: i32) -> Option<Option<usize>> {
    let entries = manager + 0x104 + 20 * id as usize;
    let begin = word(entries + 4)?;
    let end = word(entries + 8)?;
    let capacity = word(entries + 12)?;
    if !(begin <= end && end <= capacity) || (begin == 0 && capacity != 0) {
        return None;
    }
    match end - begin {
        0 => Some(None),
        4 => Some(Some(pointer(begin)?)),
        _ => None,
    }
}

fn is_visible(mut control: usize) -> Option<bool> {
    for _ in 0..32 {
        match byte(control + 0x60)? {
            0 => return Some(false),
            1 => {}
            _ => return None,
        }
        let parent = word(control + 0x84)?;
        let owner = word(control + 0x88)?;
        if parent == 0 && owner == 0 {
            return Some(true);
        }
        if parent == 0 || owner == 0 || word(owner + 4)? == 0 {
            return None;
        }
        control = parent;
    }
    None
}

pub(super) fn inventory() -> Option<Inventory> {
    let manager = pointer(address(WINDOW_MANAGER))?;
    let Some(window) = registered_window(manager, INVENTORY)? else {
        return Some(Inventory::Closed);
    };
    if word(window)? != address(INVENTORY_VTABLE) {
        return None;
    }
    let root = pointer(window + 0x30)?;
    if is_visible(root)? {
        Some(Inventory::Open(window))
    } else {
        Some(Inventory::Closed)
    }
}

// Only call after checking the matching executable and sampling the action
// preconditions on this window thread. Closing is committed at the next UI tick.
pub(super) fn change_inventory(open: bool) -> Option<()> {
    let manager = pointer(address(WINDOW_MANAGER))?;
    if open {
        type Open = unsafe extern "thiscall" fn(usize, i32, i32, i32) -> usize;
        let call: Open = unsafe { std::mem::transmute(address(OPEN_WINDOW)) };
        unsafe { call(manager, INVENTORY, 0, 0) };
    } else {
        type Close = unsafe extern "thiscall" fn(usize, i32, i32, i32) -> i32;
        let call: Close = unsafe { std::mem::transmute(address(CLOSE_WINDOW)) };
        unsafe { call(manager, INVENTORY, -1, 0) };
    }
    Some(())
}
