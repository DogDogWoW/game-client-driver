use dnf_native::{DriverError, DriverResult};
use quiet_launch::window::{interactive_ready, startup_state, StartupState};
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
        IsHungAppWindow, IsWindowVisible, GW_OWNER,
    },
};

const MAIN_CLASS: &str = "地下城与勇士";

fn window_pid(window: HWND) -> Option<u32> {
    if window.is_null() {
        return None;
    }
    let mut owner = 0;
    (unsafe { GetWindowThreadProcessId(window, &mut owner) } != 0).then_some(owner)
}

fn main_candidate(window: HWND, pid: u32) -> bool {
    if window_pid(window) != Some(pid)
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
    if window_pid(window) == Some(windows.pid) && unsafe { IsWindowVisible(window) } != 0 {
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

fn startup_ready(
    scene: Option<&str>,
    roster_ready: Option<bool>,
    has_position: bool,
    responding: Option<bool>,
    on_screen: Option<bool>,
) -> bool {
    responding == Some(true)
        && on_screen == Some(true)
        && match scene {
            Some("character_select") => roster_ready == Some(true),
            Some("town") => has_position,
            _ => false,
        }
}

fn startup_fields(state: StartupState) -> (&'static str, Option<bool>) {
    match state {
        StartupState::Disabled => ("disabled", Some(false)),
        StartupState::Active { .. } => ("active", Some(true)),
        StartupState::Released => ("released", Some(false)),
        StartupState::Unknown => ("unknown", None),
    }
}

pub(crate) fn snapshot(
    scene: Option<&str>,
    roster_ready: Option<bool>,
    has_position: bool,
) -> Value {
    let windows = enumerate();
    let ready = windows.as_ref().and_then(|windows| {
        (!windows.ambiguous).then(|| main_candidate(windows.main, windows.pid))
    });
    let main = windows
        .as_ref()
        .filter(|_| ready == Some(true))
        .map(|w| w.main);
    let responding = main.map(|window| unsafe { IsHungAppWindow(window) } == 0);
    let on_screen = main.map(|window| unsafe { quiet_launch::window::on_screen(window) });
    if startup_ready(scene, roster_ready, has_position, responding, on_screen) {
        interactive_ready();
    }
    let (startup, active) = startup_fields(startup_state());
    let foreground = unsafe { GetForegroundWindow() };
    let foreground_pid = window_pid(foreground);
    json!({
        "ready": ready,
        "responding": responding,
        "visible": main.map(|window| unsafe { IsWindowVisible(window) } != 0),
        "foreground": main.zip(foreground_pid).map(|(window, _)| window == foreground),
        "onScreen": on_screen,
        "foregroundProcess": foreground_pid.map(|pid| pid == std::process::id()),
        "visibleOnScreenCount": windows.map(|windows| windows.visible_on_screen),
        "quietStartupState": startup,
        "quietStartupActive": active,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_requires_a_responsive_window_and_current_native_evidence() {
        let yes = Some(true);
        let select = Some("character_select");
        let town = Some("town");
        assert!(startup_ready(select, yes, false, yes, yes));
        assert!(startup_ready(town, Some(false), true, yes, yes));
        // A missing log or binding leaves the scene unknown. A log alone
        // cannot show that the native roster is ready for interaction.
        assert!(!startup_ready(None, None, false, yes, yes));
        assert!(!startup_ready(town, Some(false), false, yes, yes));
        assert!(!startup_ready(Some("dungeon"), yes, true, yes, yes));
        for unavailable in [None, Some(false)] {
            assert!(!startup_ready(select, unavailable, true, yes, yes));
            assert!(!startup_ready(select, yes, false, unavailable, yes));
            assert!(!startup_ready(town, None, true, yes, unavailable));
        }
    }

    #[test]
    fn startup_fields_do_not_confuse_disabled_or_unconfirmed_with_released() {
        for (state, name, active) in [
            (StartupState::Disabled, "disabled", Some(false)),
            (
                StartupState::Active { interactive: true },
                "active",
                Some(true),
            ),
            (
                StartupState::Active { interactive: false },
                "active",
                Some(true),
            ),
            (StartupState::Released, "released", Some(false)),
            (StartupState::Unknown, "unknown", None),
        ] {
            assert_eq!(startup_fields(state), (name, active));
        }
    }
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

pub(crate) fn virtual_key(key: &str) -> DriverResult<u16> {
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
    Ok(vk)
}

pub(crate) fn key_scan(key: &str) -> DriverResult<u8> {
    let vk = virtual_key(key)?;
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
