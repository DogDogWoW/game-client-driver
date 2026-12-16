use driver_dnf::{DriverError, DriverResult};
use serde_json::{json, Value};
use std::ptr;
use windows_sys::core::BOOL;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MapVirtualKeyExW, MAPVK_VK_TO_VSC_EX, VK_DOWN, VK_ESCAPE, VK_LEFT,
        VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowThreadProcessId,
        IsWindowVisible, GW_OWNER,
    },
};

const MAIN_CLASS: &str = "地下城与勇士";

fn belongs_to(window: HWND, pid: u32) -> bool {
    let mut owner = 0;
    (unsafe { GetWindowThreadProcessId(window, &mut owner) }) != 0 && owner == pid
}

fn main_candidate(window: HWND, pid: u32) -> bool {
    if !belongs_to(window, pid)
        || unsafe { IsWindowVisible(window) } == 0
        || !unsafe { GetWindow(window, GW_OWNER) }.is_null()
    {
        return false;
    }
    let mut class = [0; 32];
    let length = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    class[..length as usize]
        .iter()
        .copied()
        .eq(MAIN_CLASS.encode_utf16())
}

struct Windows {
    pid: u32,
    main: HWND,
    ambiguous: bool,
    visible_on_screen: u32,
}

unsafe extern "system" fn visit(window: HWND, parameter: LPARAM) -> BOOL {
    let windows = unsafe { &mut *(parameter as *mut Windows) };
    if belongs_to(window, windows.pid) && unsafe { IsWindowVisible(window) } != 0 {
        if unsafe { quiet_launch::window::on_screen(window) } {
            windows.visible_on_screen += 1;
        }
        if main_candidate(window, windows.pid) {
            windows.ambiguous |= !windows.main.is_null();
            windows.main = window;
        }
    }
    1
}

fn enumerate() -> Option<Windows> {
    let mut windows = Windows {
        pid: std::process::id(),
        main: ptr::null_mut(),
        ambiguous: false,
        visible_on_screen: 0,
    };
    let ok = unsafe { EnumWindows(Some(visit), &mut windows as *mut Windows as LPARAM) } != 0;
    ok.then_some(windows)
}

pub(crate) fn snapshot() -> Value {
    let windows = enumerate();
    let ready = windows.as_ref().and_then(|windows| {
        (!windows.ambiguous).then(|| main_candidate(windows.main, windows.pid))
    });
    let main = windows
        .as_ref()
        .filter(|_| ready == Some(true))
        .map(|w| w.main);
    let foreground = unsafe { GetForegroundWindow() };
    json!({
        "ready": ready,
        "visible": main.map(|window| unsafe { IsWindowVisible(window) } != 0),
        "foreground": main.map(|window| window == foreground),
        "onScreen": main.map(|window| unsafe { quiet_launch::window::on_screen(window) }),
        "foregroundProcess": (!foreground.is_null()).then(|| belongs_to(foreground, std::process::id())),
        "visibleOnScreenCount": windows.map(|windows| windows.visible_on_screen),
    })
}

pub(crate) fn main() -> DriverResult<HWND> {
    enumerate()
        .filter(|windows| !windows.ambiguous && main_candidate(windows.main, windows.pid))
        .map(|windows| windows.main)
        .ok_or_else(|| {
            DriverError::new(
                "window_unavailable",
                "No unique S9A5 main window for this process",
            )
        })
}

pub(crate) fn key_scan(key: &str) -> DriverResult<u8> {
    let key = key.to_ascii_uppercase();
    let vk = match key.as_str() {
        "ESC" | "ESCAPE" => VK_ESCAPE,
        "ENTER" | "RETURN" => VK_RETURN,
        "SPACE" => VK_SPACE,
        "TAB" => VK_TAB,
        "LEFT" => VK_LEFT,
        "RIGHT" => VK_RIGHT,
        "UP" => VK_UP,
        "DOWN" => VK_DOWN,
        _ => match key.as_bytes() {
            [letter @ (b'A'..=b'Z' | b'0'..=b'9')] => u16::from(*letter),
            _ => return Err(DriverError::new("unsupported_key", "Unsupported S9A5 key")),
        },
    };
    let window = main()?;
    let thread = unsafe { GetWindowThreadProcessId(window, ptr::null_mut()) };
    let layout = unsafe { GetKeyboardLayout(thread) };
    let scan = unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC_EX, layout) };
    match scan {
        1..=0x7f if matches!(vk, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN) => Ok(0x80 | scan as u8),
        1..=0x7f => Ok(scan as u8),
        0xe001..=0xe07f => Ok(0x80 | scan as u8),
        _ => Err(DriverError::new(
            "unsupported_key",
            "Client layout has no scan code",
        )),
    }
}
