use super::{
    inventory::Inventory,
    readback::{self, stale, Actor, Notice, Scene, NAME_LIMIT},
};
use driver_api::{ActionOutcome, DriverResult};
use std::{mem::size_of, ptr, sync::OnceLock, time::Instant};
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
fn address(preferred: usize) -> usize {
    static BASE: OnceLock<usize> = OnceLock::new();
    let base = match BASE.get() {
        Some(base) => *base,
        None => {
            let current = unsafe { GetModuleHandleW(ptr::null()) } as usize;
            if current == 0 {
                return 0;
            }
            *BASE.get_or_init(|| current)
        }
    };
    base + (preferred - IMAGE_BASE)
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

// Read adjacent fields in one call, without extending past the last field.
fn words<const N: usize>(at: usize) -> Option<[usize; N]> {
    let mut bytes = [[0; size_of::<usize>()]; N];
    read_bytes(at, bytes.as_flattened_mut())?;
    Some(bytes.map(usize::from_le_bytes))
}

fn word(at: usize) -> Option<usize> {
    let [value] = words(at)?;
    Some(value)
}

fn pointer(at: usize) -> Option<usize> {
    // Every fixed field read through a native object is below this offset.
    word(at).filter(|&value| value != 0 && value.checked_add(0xC3BC).is_some())
}

fn byte(at: usize) -> Option<u8> {
    let mut bytes = [0];
    read_bytes(at, &mut bytes)?;
    Some(bytes[0])
}

fn text(at: usize, limit: usize) -> Option<String> {
    readback::terminated(limit, |index| {
        let mut bytes = [0; 2];
        read_bytes(at.checked_add(index * 2)?, &mut bytes)?;
        Some(u16::from_le_bytes(bytes))
    })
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

// The caller has already verified the current scene on this UI thread.
pub(super) fn town_actor() -> Option<Actor> {
    let manager = pointer(address(LOCAL_PLAYER_MANAGER))?;
    let object = pointer(manager + 0x70)?;
    let name = text(pointer(object + 0x30)?, NAME_LIMIT)?;
    (pointer(manager + 0x70) == Some(object)).then_some(Actor { object, name })
}

pub(super) fn roster_ready(manager: usize) -> Option<bool> {
    Some(byte(manager + 0x9c)? == 1 && byte(manager + 0x10c)? == 0)
}

pub(super) fn roster(manager: usize) -> Option<Vec<String>> {
    if roster_ready(manager) != Some(true) {
        return None;
    }
    let [begin, end] = words(manager + 0xb8)?;
    let rows = readback::rows(begin, end, |at| text(pointer(at)?, NAME_LIMIT))?;
    (words(manager + 0xb8)? == [begin, end] && roster_ready(manager) == Some(true)).then_some(rows)
}

fn selection_clear() -> Option<()> {
    let windows = pointer(address(WINDOW_MANAGER))?;
    for id in [0x404, 0x406, 0x405, 0x2D6] {
        if registered_window(windows, id)?.is_some() {
            return None;
        }
    }
    Some(())
}

pub(super) fn select_character(
    name: &str,
    expected: Option<usize>,
    enabled: impl Fn() -> bool,
) -> DriverResult<ActionOutcome> {
    let Scene::CharacterSelect(manager) = scene() else {
        return Err(stale());
    };
    if !enabled() {
        return Err(stale());
    }
    selection_clear().ok_or_else(stale)?;
    let rows = roster(manager).ok_or_else(stale)?;
    let row = readback::unique_row(&rows, name, expected).ok_or_else(stale)?;
    let selected = word(manager + 0x108).ok_or_else(stale)?;
    if !enabled() {
        return Err(stale());
    }
    type Focus = unsafe extern "thiscall" fn(usize, i32);
    type Enter = unsafe extern "thiscall" fn(usize, i32, i32, i32);
    type Guard = unsafe extern "thiscall" fn(usize) -> u8;
    let focus: Focus = unsafe { std::mem::transmute(address(FOCUS_CHARACTER)) };
    let enter: Enter = unsafe { std::mem::transmute(address(ENTER_CHARACTER)) };
    let confirmation: Guard = unsafe { std::mem::transmute(address(ENTRY_CONFIRMATION)) };
    let restriction: Guard = unsafe { std::mem::transmute(address(ENTRY_RESTRICTION)) };
    readback::enter_character(
        row,
        selected,
        || unsafe { focus(manager, row as i32) },
        || {
            if scene() != Scene::CharacterSelect(manager)
                || selection_clear().is_none()
                || word(manager + 0x108) != Some(row)
                || roster_ready(manager) != Some(true)
            {
                return false;
            }
            // Changing focus may synchronously rebuild or reorder the list.
            if selected != row
                && !roster(manager)
                    .is_some_and(|now| readback::unique_row(&now, name, Some(row)) == Some(row))
            {
                return false;
            }
            enabled()
                && unsafe { confirmation(manager) } == 0
                && unsafe { restriction(manager) } == 0
                && word(manager + 0x108) == Some(row)
                && roster_ready(manager) == Some(true)
                && enabled()
        },
        || {
            unsafe { enter(manager, row as i32, 0, 0) };
            byte(manager + 0x10c) == Some(1)
        },
    )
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
    if native_gate != 0 && word(native_gate.checked_add(8)?)? == 1 {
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
        let actor_checker = word(actor.checked_add(0x643c)?)?;
        if actor_checker != 0 {
            checker = actor_checker;
        }
    }
    if word(checker)? != address(0x04D2_63C4) {
        return None;
    }
    Some(word(checker.checked_add(0x4c)?)? != 0)
}

pub(super) fn key_notice() -> Option<Notice> {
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
    readback::matches_notice(size, |line| {
        let object = pointer(start + line * 4)?;
        text(pointer(object + 0x18)?, 100)
    })
    .then_some(Notice {
        window,
        button,
        lines: start,
    })
}

pub(super) fn confirm_key_notice(expected: Notice, deadline: Instant) -> Option<()> {
    if key_notice()? != expected || Instant::now() >= deadline {
        return None;
    }
    let window = expected.window;
    type Confirm = unsafe extern "thiscall" fn(usize);
    let confirm: Confirm = unsafe { std::mem::transmute(address(CONFIRM_NOTICE)) };
    unsafe { confirm(window) };
    Some(())
}

// The manager retains live objects by native window ID. A complete empty vector
// proves absence. A retained object is tested for visibility through its XUI parents.
fn registered_window(manager: usize, id: i32) -> Option<Option<usize>> {
    let entries = manager + 0x104 + 20 * id as usize;
    let [begin, end, capacity] = words(entries + 4)?;
    if !(begin <= end && end <= capacity) || (begin == 0 && capacity != 0) {
        return None;
    }
    match end - begin {
        0 => Some(None),
        4 => Some(Some(pointer(begin)?)),
        _ => None,
    }
}

fn is_visible(control: usize) -> Option<bool> {
    readback::visible(
        control,
        |control| byte(control.checked_add(0x60)?),
        |control| {
            let [parent, owner] = words(control.checked_add(0x84)?)?;
            if parent == 0 && owner == 0 {
                return Some(0);
            }
            if parent == 0 || owner == 0 || word(owner.checked_add(4)?)? == 0 {
                return None;
            }
            Some(parent)
        },
    )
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
        Some(Inventory::Open { window, root })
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

#[test]
fn s5a3_window_words_keep_bounds_and_reject_incomplete_reads() {
    let fields = [1usize, 4, 8, 12];
    let base = fields.as_ptr() as usize;
    assert_eq!(words(base + 4), Some([4, 8, 12]));
    assert_eq!(words(base + 8), Some([8, 12]));
    assert_eq!(word(base), Some(1));
    assert_eq!(words::<3>(0), None);
}
