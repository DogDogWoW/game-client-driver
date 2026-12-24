use crate::Mode;
use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering},
        Mutex,
    },
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL},
    System::Threading::GetCurrentThreadId,
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetSystemMetrics, GetWindowLongW,
            GetWindowThreadProcessId, SetWindowsHookExW, UnhookWindowsHookEx, CBTACTIVATESTRUCT,
            CBT_CREATEWNDW, GWL_STYLE, HCBT_ACTIVATE, HCBT_CREATEWND, HCBT_MOVESIZE, HWND_MESSAGE,
            SM_CXVIRTUALSCREEN, SM_XVIRTUALSCREEN, SWP_NOMOVE, WH_CBT, WINDOWPOS, WM_NCDESTROY,
            WM_WINDOWPOSCHANGING, WS_CHILD,
        },
    },
};

static HOOK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static BLOCKED: AtomicU32 = AtomicU32::new(0);
static PARK_WINDOWS: AtomicBool = AtomicBool::new(false);
static RETRY_PARKING: AtomicBool = AtomicBool::new(false);
// Serialize setup and teardown only. The window callbacks never take this lock.
static STARTUP: Mutex<StartupState> = Mutex::new(StartupState::Disabled);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartupState {
    Disabled,
    Active { interactive: bool },
    Released,
    Unknown,
}

pub fn startup_state() -> StartupState {
    *STARTUP.lock().unwrap_or_else(|err| err.into_inner())
}

pub fn install() -> bool {
    let marked = |name| std::env::var_os(name).as_deref() == Some("1".as_ref());
    install_hook(if !marked(crate::BACKGROUND_MARKER) {
        Mode::Visible
    } else if marked(crate::MINIMIZED_MARKER) {
        Mode::Minimized
    } else if marked(crate::VISIBLE_NO_ACTIVATE_MARKER) {
        Mode::VisibleNoActivate
    } else {
        Mode::Background
    })
}

fn install_hook(mode: Mode) -> bool {
    let mut state = STARTUP.lock().unwrap_or_else(|err| err.into_inner());
    if !HOOK.load(Ordering::Acquire).is_null() {
        return false;
    }
    if matches!(mode, Mode::Visible) {
        *state = StartupState::Disabled;
        return true;
    }
    PARK_WINDOWS.store(matches!(mode, Mode::Background), Ordering::Relaxed);
    RETRY_PARKING.store(false, Ordering::Relaxed);
    // SPV1 calls Init on the game's UI thread before its windows are created.
    unsafe {
        let thread = GetCurrentThreadId();
        let hook = SetWindowsHookExW(WH_CBT, Some(filter), null_mut(), thread);
        if hook.is_null() {
            *state = StartupState::Unknown;
            return false;
        }
        HOOK.store(hook, Ordering::Release);
        *state = StartupState::Active {
            interactive: matches!(mode, Mode::VisibleNoActivate),
        };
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

fn block_activation(foreground_pid: u32, by_mouse: bool) -> bool {
    foreground_pid != std::process::id() && !by_mouse
}

unsafe extern "system" fn filter(code: i32, window: WPARAM, data: LPARAM) -> LRESULT {
    if data != 0 && !HOOK.load(Ordering::Acquire).is_null() {
        match code as u32 {
            HCBT_CREATEWND if PARK_WINDOWS.load(Ordering::Relaxed) => {
                let creation = &*(data as *const CBT_CREATEWNDW);
                if let Some(settings) = creation.lpcs.as_mut() {
                    // Keep the display surface available without putting it on a monitor.
                    if settings.style as u32 & WS_CHILD == 0 && settings.hwndParent != HWND_MESSAGE
                    {
                        settings.x = parking_x();
                        if SetWindowSubclass(window as HWND, Some(park_window_position), 0, 0) == 0
                        {
                            RETRY_PARKING.store(true, Ordering::Relaxed);
                        }
                    }
                }
            }
            HCBT_MOVESIZE
                if PARK_WINDOWS.load(Ordering::Relaxed)
                    && RETRY_PARKING.load(Ordering::Relaxed) =>
            {
                retry_parking(window as HWND, &mut *(data as *mut RECT));
            }
            HCBT_ACTIVATE => {
                let mut foreground_pid = 0;
                GetWindowThreadProcessId(GetForegroundWindow(), &mut foreground_pid);
                let activation = &*(data as *const CBTACTIVATESTRUCT);
                if block_activation(foreground_pid, activation.fMouse != 0) {
                    BLOCKED.fetch_add(1, Ordering::Relaxed);
                    return 1;
                }
            }
            _ => {}
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, window, data)
}

// Some controls cannot be subclassed until creation has finished. Keep the
// proposed size and retry on the owner thread without showing or activating it.
unsafe fn retry_parking(window: HWND, bounds: &mut RECT) {
    if GetWindowLongW(window, GWL_STYLE) as u32 & WS_CHILD != 0 {
        return;
    }
    let width = bounds.right.saturating_sub(bounds.left);
    bounds.left = parking_x();
    bounds.right = bounds.left.saturating_add(width);
    SetWindowSubclass(window, Some(park_window_position), 0, 0);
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
    release_on_ready(false);
}

/// Once an interactive client is ready, let the user switch to it via the shell.
/// Removing the startup filter does not activate or reposition the window.
pub fn interactive_ready() {
    release_on_ready(true);
}

fn release_on_ready(interactive: bool) {
    let mut state = STARTUP.lock().unwrap_or_else(|err| err.into_inner());
    if *state == (StartupState::Active { interactive }) {
        remove_hook(&mut state, unhook);
    }
}

pub fn release() {
    let mut state = STARTUP.lock().unwrap_or_else(|err| err.into_inner());
    remove_hook(&mut state, unhook);
}

fn unhook(hook: *mut c_void) -> bool {
    unsafe { UnhookWindowsHookEx(hook) != 0 }
}

fn remove_hook(state: &mut StartupState, remove: fn(*mut c_void) -> bool) {
    let hook = HOOK.load(Ordering::Acquire);
    if hook.is_null() {
        return;
    }
    if remove(hook) {
        HOOK.store(null_mut(), Ordering::Release);
        *state = StartupState::Released;
    } else {
        // Keep the handle for explicit cleanup. Repeated samples must not retry.
        *state = StartupState::Unknown;
    }
}

pub fn blocked() -> u32 {
    BLOCKED.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowRect, IsWindowVisible, SetWindowPos, ShowWindow,
        SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, WS_OVERLAPPEDWINDOW,
    };

    static WINDOW_TEST: Mutex<()> = Mutex::new(());

    #[test]
    fn suppress_programmatic_activation_without_blocking_user_clicks() {
        let our_pid = std::process::id();
        let other_pid = our_pid.wrapping_add(1);
        assert!(block_activation(other_pid, false));
        assert!(block_activation(0, false));
        assert!(!block_activation(other_pid, true));
        assert!(!block_activation(our_pid, false));
    }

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
    fn interactive_startup_releases_once_and_preserves_failed_cleanup() {
        let _guard = WINDOW_TEST.lock().unwrap();
        assert!(install_hook(Mode::Visible));
        interactive_ready();
        release();
        assert_eq!(startup_state(), StartupState::Disabled);
        assert!(install_hook(Mode::VisibleNoActivate));
        finish_startup();
        assert_eq!(startup_state(), StartupState::Active { interactive: true });
        let original = HOOK.load(Ordering::Acquire);
        assert!(!original.is_null());
        remove_hook(&mut STARTUP.lock().unwrap(), |_| false);
        assert_eq!(startup_state(), StartupState::Unknown);
        assert!(!install_hook(Mode::Background));
        interactive_ready();
        assert_eq!(startup_state(), StartupState::Unknown);
        assert_eq!(HOOK.load(Ordering::Acquire), original);
        release();
        assert_eq!(startup_state(), StartupState::Released);

        assert!(install_hook(Mode::VisibleNoActivate));
        std::thread::spawn(interactive_ready).join().unwrap();
        assert_eq!(startup_state(), StartupState::Released);
        interactive_ready();
        release();
        assert_eq!(startup_state(), StartupState::Released);
        assert!(HOOK.load(Ordering::Acquire).is_null());
    }

    #[test]
    fn background_parks_windows_while_minimized_keeps_the_position() {
        let _guard = WINDOW_TEST.lock().unwrap();
        assert!(install_hook(Mode::Background));
        interactive_ready();
        assert_eq!(startup_state(), StartupState::Active { interactive: false });
        assert!(!HOOK.load(Ordering::Acquire).is_null());
        let window = create_test_window();
        let parked = !window.is_null() && !unsafe { on_screen(window) };
        let move_stays_parked = || unsafe {
            SetWindowPos(
                window,
                null_mut(),
                20,
                20,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            ) != 0
                && !on_screen(window)
        };
        let stays_parked = parked && move_stays_parked();

        // Simulate a failed installation at creation, then a later move.
        let mut proposed = RECT {
            left: 17,
            right: 345,
            top: 23,
            bottom: 78,
        };
        let retried = stays_parked
            && unsafe { RemoveWindowSubclass(window, Some(park_window_position), 0) != 0 }
            && {
                unsafe { retry_parking(window, &mut proposed) };
                move_stays_parked()
            };
        let visible = retried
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
        assert_eq!(
            (proposed.left, proposed.right),
            (parking_x(), parking_x() + 328)
        );
        assert_eq!((proposed.top, proposed.bottom), (23, 78));
        assert!(retried);
        assert!(visible);

        assert!(install_hook(Mode::Minimized));
        interactive_ready();
        assert_eq!(startup_state(), StartupState::Active { interactive: false });
        let window = create_test_window();
        let mut bounds = RECT::default();
        let keeps_position = !window.is_null()
            && unsafe { GetWindowRect(window, &mut bounds) } != 0
            && bounds.left == 10;
        if !window.is_null() {
            unsafe { DestroyWindow(window) };
        }
        finish_startup();
        assert_eq!(startup_state(), StartupState::Released);
        assert!(keeps_position);
    }
}
