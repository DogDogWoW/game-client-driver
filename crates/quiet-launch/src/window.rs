use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL},
    System::Threading::GetCurrentThreadId,
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId,
            SetWindowsHookExW, UnhookWindowsHookEx, CBTACTIVATESTRUCT, CBT_CREATEWNDW,
            HCBT_ACTIVATE, HCBT_CREATEWND, SM_CXVIRTUALSCREEN, SM_XVIRTUALSCREEN, SWP_NOMOVE,
            WH_CBT, WINDOWPOS, WM_NCDESTROY, WM_WINDOWPOSCHANGING, WS_CHILD,
        },
    },
};

static HOOK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static BLOCKED: AtomicU32 = AtomicU32::new(0);
static PARK_WINDOWS: AtomicBool = AtomicBool::new(false);
static KEEP_NO_ACTIVATE: AtomicBool = AtomicBool::new(false);

pub fn install() -> bool {
    if std::env::var_os(crate::BACKGROUND_MARKER).as_deref() != Some("1".as_ref()) {
        return true;
    }
    let minimized = std::env::var_os(crate::MINIMIZED_MARKER).as_deref() == Some("1".as_ref());
    let visible_no_activate =
        std::env::var_os(crate::VISIBLE_NO_ACTIVATE_MARKER).as_deref() == Some("1".as_ref());
    KEEP_NO_ACTIVATE.store(visible_no_activate, Ordering::Relaxed);
    install_hook(!minimized && !visible_no_activate)
}

fn install_hook(park_windows: bool) -> bool {
    PARK_WINDOWS.store(park_windows, Ordering::Relaxed);
    // SPV1 calls Init on the game's UI thread before its windows are created.
    unsafe {
        let thread = GetCurrentThreadId();
        let hook = SetWindowsHookExW(WH_CBT, Some(filter), null_mut(), thread);
        if hook.is_null() {
            return false;
        }
        HOOK.store(hook, Ordering::Release);
        true
    }
}

pub(super) fn parking_x() -> i32 {
    unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN) + 64 }
}

/// Reports overlap with a monitor for a validated game HWND.
pub unsafe fn on_screen(window: HWND) -> bool {
    !MonitorFromWindow(window, MONITOR_DEFAULTTONULL).is_null()
}

unsafe extern "system" fn filter(code: i32, window: WPARAM, data: LPARAM) -> LRESULT {
    if data != 0 && !HOOK.load(Ordering::Acquire).is_null() {
        match code as u32 {
            HCBT_CREATEWND if PARK_WINDOWS.load(Ordering::Relaxed) => {
                let creation = &*(data as *const CBT_CREATEWNDW);
                if let Some(settings) = creation.lpcs.as_mut() {
                    // Keep the display surface available without putting it on a monitor.
                    if settings.style as u32 & WS_CHILD == 0 {
                        settings.x = parking_x();
                        SetWindowSubclass(window as HWND, Some(park_window_position), 0, 0);
                    }
                }
            }
            HCBT_ACTIVATE => {
                let mut foreground_pid = 0;
                GetWindowThreadProcessId(GetForegroundWindow(), &mut foreground_pid);
                let activation = &*(data as *const CBTACTIVATESTRUCT);
                if foreground_pid != std::process::id() && activation.fMouse == 0 {
                    BLOCKED.fetch_add(1, Ordering::Relaxed);
                    return 1;
                }
            }
            _ => {}
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, window, data)
}

unsafe extern "system" fn park_window_position(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_NCDESTROY || HOOK.load(Ordering::Acquire).is_null() {
        RemoveWindowSubclass(window, Some(park_window_position), id);
        return DefSubclassProc(window, message, wparam, lparam);
    }
    let result = DefSubclassProc(window, message, wparam, lparam);
    if message == WM_WINDOWPOSCHANGING && lparam != 0 {
        let position = &mut *(lparam as *mut WINDOWPOS);
        if position.flags & SWP_NOMOVE == 0 {
            position.x = parking_x();
        }
    }
    result
}

/// Keep suppressing unsolicited activation for a visible, user-observable session.
/// Mouse activation remains available, and startup failures can still call release.
pub fn finish_startup() {
    if !KEEP_NO_ACTIVATE.load(Ordering::Relaxed) {
        release();
    }
}

pub fn release() {
    let hook = HOOK.swap(null_mut(), Ordering::AcqRel);
    if !hook.is_null() {
        unsafe { UnhookWindowsHookEx(hook) };
    }
}

pub fn blocked() -> u32 {
    BLOCKED.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowRect, IsWindowVisible, SetWindowPos, ShowWindow,
        SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, WS_OVERLAPPEDWINDOW,
    };

    fn create_test_window() -> HWND {
        let class = [83, 84, 65, 84, 73, 67, 0]; // STATIC
        unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW,
                10,
                10,
                100,
                100,
                null_mut(),
                null_mut(),
                null_mut(),
                std::ptr::null(),
            )
        }
    }

    #[test]
    fn background_parks_windows_while_minimized_keeps_the_position() {
        assert!(install_hook(true));
        let window = create_test_window();
        let parked = !window.is_null() && !unsafe { on_screen(window) };
        let stays_parked = parked
            && unsafe {
                SetWindowPos(
                    window,
                    null_mut(),
                    20,
                    20,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                );
                !on_screen(window)
            };
        let visible = stays_parked
            && unsafe {
                ShowWindow(window, SW_SHOWNOACTIVATE);
                IsWindowVisible(window) != 0 && !on_screen(window)
            };
        if !window.is_null() {
            unsafe { DestroyWindow(window) };
        }
        release();
        assert!(parked);
        assert!(stays_parked);
        assert!(visible);

        assert!(install_hook(false));
        let window = create_test_window();
        let mut bounds = RECT::default();
        let keeps_position = !window.is_null()
            && unsafe { GetWindowRect(window, &mut bounds) } != 0
            && bounds.left == 10;
        if !window.is_null() {
            unsafe { DestroyWindow(window) };
        }
        release();
        assert!(keeps_position);
    }
}
