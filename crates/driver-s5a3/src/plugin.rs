use super::{
    driver::{NativeUi, S5a3Driver, CALL_LIMIT},
    inventory::{InventoryRead, PanelRequest},
    modules, native,
    readback::{stale, Actor, Frame, Notice, Scene},
    window_thread,
};
use driver_api::{ActionOutcome, ActionPhase, DriverError, DriverResult};
use quiet_launch::window::{self as startup_window, StartupState};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    ptr,
    sync::Mutex,
    thread,
    time::Instant,
};
use windows_sys::core::BOOL;
use windows_sys::Win32::{
    Foundation::{SetLastError, ERROR_DLL_INIT_FAILED, ERROR_REVISION_MISMATCH, HWND, LPARAM},
    System::LibraryLoader::{
        GetModuleHandleExW, GetModuleHandleW, GetProcAddress,
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
    },
    UI::Input::KeyboardAndMouse::IsWindowEnabled,
    UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowThreadProcessId,
        IsHungAppWindow, IsIconic, IsWindowVisible, PostMessageW, GW_OWNER, WM_CLOSE,
    },
};

#[repr(C)]
pub struct Version {
    magic: u32,
    size: u32,
    host_api: u32,
    component: u32,
    config: u32,
    minimum_config: u32,
    native_api: u32,
    flags: u32,
}

#[no_mangle]
pub static ClientPatchPluginVersion: Version = Version {
    magic: 0x3156_5053,
    size: std::mem::size_of::<Version>() as u32,
    host_api: 0x0001_0000,
    component: 0x0001_0000,
    config: 0,
    minimum_config: 0,
    native_api: 0,
    flags: 0,
};

static WORKER: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);

pub(super) fn main_window_candidate(window: HWND, pid: u32) -> bool {
    let mut owner_pid = 0;
    unsafe {
        if GetWindowThreadProcessId(window, &mut owner_pid) == 0
            || owner_pid != pid
            || IsWindowVisible(window) == 0
            || !GetWindow(window, GW_OWNER).is_null()
        {
            return false;
        }
        let mut class = [0u16; 32];
        let length = GetClassNameW(window, class.as_mut_ptr(), class.len() as i32);
        length > 0
            && class[..length as usize]
                .iter()
                .copied()
                .eq("地下城与勇士".encode_utf16())
    }
}

pub(super) fn resolve_main_window(pid: u32) -> DriverResult<Option<HWND>> {
    struct Search {
        pid: u32,
        window: HWND,
        ambiguous: bool,
    }
    unsafe extern "system" fn visit(window: HWND, parameter: LPARAM) -> BOOL {
        let search = unsafe { &mut *(parameter as *mut Search) };
        if main_window_candidate(window, search.pid) {
            if !search.window.is_null() {
                search.ambiguous = true;
                return 0;
            }
            search.window = window;
        }
        1
    }

    let mut search = Search {
        pid,
        window: ptr::null_mut(),
        ambiguous: false,
    };
    let enumerated = unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    if search.ambiguous {
        return Err(DriverError::new(
            "window_unavailable",
            "Multiple main windows for this process",
        ));
    }
    if enumerated == 0 {
        return Err(DriverError::new(
            "window_unavailable",
            "Main window enumeration failed",
        ));
    }
    if search.window.is_null() {
        return Ok(None);
    }
    if !main_window_candidate(search.window, pid) {
        return Err(DriverError::new(
            "window_unavailable",
            "Main window changed during enumeration",
        ));
    }
    Ok(Some(search.window))
}

fn request_close() -> DriverResult<ActionOutcome> {
    let pid = std::process::id();
    let window = resolve_main_window(pid)?.ok_or_else(|| {
        DriverError::new(
            "window_unavailable",
            "No unique main window for this process",
        )
    })?;
    if unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } == 0 {
        return Err(DriverError::new(
            "window_unavailable",
            "The main window refused WM_CLOSE",
        ));
    }
    Ok(ActionOutcome {
        status: ActionPhase::Dispatched,
        detail: json!({"dispatched":true,"message":"WM_CLOSE","target":"main_window","pid":pid}),
    })
}

fn blocked(window: HWND) -> Option<bool> {
    if unsafe { IsWindowEnabled(window) } == 0 {
        Some(true)
    } else {
        native::modal()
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

fn startup_write_ready() -> DriverResult<()> {
    if startup_window::startup_state() == StartupState::Unknown {
        return Err(DriverError::new(
            "WINDOW_RELEASE_UNCONFIRMED",
            "The S5A3 startup protection could not be released",
        ));
    }
    Ok(())
}

fn write_ready() -> DriverResult<()> {
    startup_write_ready()?;
    window_thread::write_ready()
}

fn snapshot(native_bound: bool) -> (Frame, Value) {
    state_from(native_bound, resolve_main_window, |window| {
        window_thread::call_on(window, Instant::now() + CALL_LIMIT, |window| {
            Ok(Frame::read(
                native::scene,
                native::town_actor,
                native::roster_ready,
                || blocked(window),
                || {
                    if unsafe { IsWindowEnabled(window) } == 0 {
                        None
                    } else {
                        native::key_notice()
                    }
                },
            ))
        })
    })
}

fn state_from(
    native_bound: bool,
    resolve: impl FnOnce(u32) -> DriverResult<Option<HWND>>,
    sample: impl FnOnce(HWND) -> DriverResult<Frame>,
) -> (Frame, Value) {
    let pid = std::process::id();
    let resolved = resolve(pid).ok();
    let mut window = resolved.flatten();
    let mut ready = resolved.map(|w| w.is_some());
    let mut frame = window
        .filter(|_| native_bound)
        .and_then(|w| sample(w).ok())
        .unwrap_or_default();
    // Check the same handle after the native callback. A changed window is
    // unverified, distinct from a successful enumeration proving absence.
    if window.is_some_and(|w| !main_window_candidate(w, pid)) {
        ready = None;
        window = None;
        frame = Frame::default();
    }
    let responding = window.map(|w| unsafe { IsHungAppWindow(w) == 0 });
    let on_screen = window.map(|w| unsafe { startup_window::on_screen(w) });
    let minimized = window.map(|w| unsafe { IsIconic(w) != 0 });
    let enabled = window.map(|w| unsafe { IsWindowEnabled(w) != 0 });
    if minimized == Some(false) && enabled == Some(true) && frame.interactive(responding, on_screen)
    {
        // This only releases a visible_no_activate session. Parking and
        // minimized protection last until service teardown.
        startup_window::interactive_ready();
    }
    let (startup, active) = startup_fields(startup_window::startup_state());
    let foreground = unsafe { GetForegroundWindow() };
    let mut owner = 0;
    let foreground_pid =
        (unsafe { GetWindowThreadProcessId(foreground, &mut owner) } != 0).then_some(owner);
    let blocked = write_ready().err().map(|err| err.code);
    (
        frame,
        json!({
            "client_window":{"ready":ready,"visible":window.map(|w|unsafe{IsWindowVisible(w)!=0}),
                "responding":responding,"onScreen":on_screen,"minimized":minimized,"enabled":enabled,
                "foreground":window.zip(foreground_pid).map(|(w,_)|w==foreground),
                "foregroundProcess":foreground_pid.map(|id|id==pid),
                "quietStartupState":startup,"quietStartupActive":active,
                "dispatchBlocked":blocked},
            "audio":quiet_audio::status(),"startup_activations_blocked":startup_window::blocked()
        }),
    )
}

fn current_inventory() -> Option<InventoryRead> {
    if native::scene() != Scene::Town {
        return None;
    }
    Some(InventoryRead {
        actor: native::town_actor()?,
        state: native::inventory()?,
    })
}

fn read_inventory(deadline: Instant) -> DriverResult<Option<InventoryRead>> {
    window_thread::call(deadline, |_| Ok(current_inventory()))
}

fn set_inventory(request: &PanelRequest, deadline: Instant) -> DriverResult<Actor> {
    let request = request.clone();
    window_thread::call(deadline, move |window| {
        let read = current_inventory().ok_or_else(stale)?;
        let modal = blocked(window);
        startup_write_ready()?;
        if Instant::now() >= deadline {
            return Err(DriverError::new(
                "dispatch_timeout",
                "The panel request expired before native dispatch",
            ));
        }
        request.commit(read, modal, native::change_inventory)
    })
}

fn read_roster() -> DriverResult<(usize, Vec<String>)> {
    window_thread::call(Instant::now() + CALL_LIMIT, |_| {
        let rows = match native::scene() {
            Scene::CharacterSelect(manager) => native::roster(manager).map(|rows| (manager, rows)),
            _ => None,
        };
        rows.ok_or_else(|| DriverError::new("not_loaded", "S5A3 character roster is unavailable"))
    })
}

fn select_character(name: String, slot: Option<usize>) -> DriverResult<ActionOutcome> {
    let deadline = Instant::now() + CALL_LIMIT;
    window_thread::call(deadline, move |window| {
        native::select_character(&name, slot, || {
            Instant::now() < deadline
                && unsafe { IsWindowEnabled(window) != 0 }
                && main_window_candidate(window, std::process::id())
        })
    })
}

fn confirm_notice(actor: Actor, notice: Notice) -> DriverResult<ActionOutcome> {
    let deadline = Instant::now() + CALL_LIMIT;
    window_thread::call(deadline, move |window| {
        if unsafe { IsWindowEnabled(window) } == 0
            || native::scene() != Scene::Town
            || native::town_actor() != Some(actor)
            || native::modal() != Some(true)
        {
            return Err(stale());
        }
        native::confirm_key_notice(notice, deadline).ok_or_else(stale)?;
        Ok(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: json!({"dispatched":true,"notice":"key_binding"}),
        })
    })
}

// Own the startup hook before spawn, covering an unstarted closure, pipe
// startup failure, normal service termination and unwinding alike.
struct StartupProtection;

impl Drop for StartupProtection {
    fn drop(&mut self) {
        window_thread::cleanup();
        startup_window::release();
    }
}

fn executable_matches() -> io::Result<bool> {
    let mut exe = File::open(std::env::current_exe()?)?;
    let mut dos = [0u8; 64];
    exe.read_exact(&mut dos)?;
    if &dos[..2] != b"MZ" {
        return Ok(false);
    }
    let pe_offset = u32::from_le_bytes(dos[60..64].try_into().unwrap());
    exe.seek(SeekFrom::Start(pe_offset.into()))?;
    let mut pe = [0u8; 84];
    exe.read_exact(&mut pe)?;
    Ok(&pe[..4] == b"PE\0\0"
        && u16::from_le_bytes(pe[4..6].try_into().unwrap()) == 0x014c
        && u32::from_le_bytes(pe[8..12].try_into().unwrap()) == 0x5c24_898c
        && u16::from_le_bytes(pe[24..26].try_into().unwrap()) == 0x010b
        && u32::from_le_bytes(pe[80..84].try_into().unwrap()) == 0x06ef_3000)
}

#[no_mangle]
pub extern "C" fn ClientPatchPluginInit() -> i32 {
    let Ok(mut worker) = WORKER.lock() else {
        unsafe { SetLastError(ERROR_DLL_INIT_FAILED) };
        return 0;
    };
    if worker.as_ref().is_some_and(|worker| !worker.is_finished()) {
        return 1;
    }
    if !executable_matches().unwrap_or(false) {
        unsafe { SetLastError(ERROR_REVISION_MISMATCH) };
        return 0;
    }
    let host = unsafe { GetModuleHandleW(ptr::null()) };
    let Some(version) =
        (unsafe { GetProcAddress(host, c"ClientPatchPluginHostVersion".as_ptr().cast()) })
    else {
        unsafe { SetLastError(ERROR_REVISION_MISMATCH) };
        return 0;
    };
    let version = unsafe { &*(version as *const Version) };
    if version.magic != ClientPatchPluginVersion.magic
        || version.size < ClientPatchPluginVersion.size
        || version.host_api >> 16 != ClientPatchPluginVersion.host_api >> 16
        || version.host_api < ClientPatchPluginVersion.host_api
    {
        unsafe { SetLastError(ERROR_REVISION_MISMATCH) };
        return 0;
    }
    let mut module = ptr::null_mut();
    if unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            (ClientPatchPluginInit as *const ()).cast(),
            &mut module,
        )
    } == 0
    {
        return 0;
    }
    if !startup_window::install() {
        unsafe { SetLastError(ERROR_DLL_INIT_FAILED) };
        return 0;
    }
    let protection = StartupProtection;
    let endpoint = format!(r"\\.\pipe\game-driver-{}", std::process::id());
    match thread::Builder::new()
        .name("game-driver-s5a3".into())
        .spawn(move || {
            let _protection = protection;
            let native = (native::inventory_binding_matches() && native::roster_binding_matches())
                .then_some(NativeUi {
                    inventory: read_inventory,
                    set_inventory,
                    roster: read_roster,
                    select_character,
                    confirm_notice,
                });
            if let Err(error) = automation_runtime::serve(
                &endpoint,
                modules::assemble(S5a3Driver::new(
                    request_close,
                    snapshot,
                    write_ready,
                    native,
                )),
            ) {
                eprintln!("S5A3 driver endpoint stopped: {error}");
            }
        }) {
        Ok(handle) => {
            quiet_audio::start();
            *worker = Some(handle);
            1
        }
        Err(_) => {
            unsafe { SetLastError(ERROR_DLL_INIT_FAILED) };
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s5a3_window_snapshot_uses_one_enumeration_and_rejects_changed_handles() {
        for (resolved, expected) in [
            (Ok(None), json!(false)),
            (Err(stale()), Value::Null),
            (Ok(Some(ptr::null_mut())), Value::Null),
        ] {
            let mut enumerations = 0;
            let (frame, details) = state_from(
                true,
                |_| {
                    enumerations += 1;
                    resolved
                },
                |_| {
                    Ok(Frame {
                        scene: Scene::Town,
                        ..Frame::default()
                    })
                },
            );
            assert_eq!(enumerations, 1);
            assert_eq!(frame.scene, Scene::Unknown);
            assert_eq!(details["client_window"]["ready"], expected);
        }
        let _ = state_from(
            false,
            |_| Ok(Some(ptr::null_mut())),
            |_| panic!("native disabled"),
        );
    }

    #[test]
    fn s5a3_startup_readback_and_service_cleanup_are_distinct() {
        for (state, expected) in [
            (StartupState::Unknown, ("unknown", None)),
            (StartupState::Disabled, ("disabled", Some(false))),
            (
                StartupState::Active { interactive: false },
                ("active", Some(true)),
            ),
            (
                StartupState::Active { interactive: true },
                ("active", Some(true)),
            ),
            (StartupState::Released, ("released", Some(false))),
        ] {
            assert_eq!(startup_fields(state), expected);
        }
        for started in [false, true] {
            assert!(startup_window::install());
            let before = startup_window::startup_state();
            let guard = StartupProtection;
            let worker = move || {
                let _guard = guard;
            };
            if started {
                worker()
            } else {
                drop(worker)
            }
            let expected = match before {
                StartupState::Active { .. } => StartupState::Released,
                StartupState::Disabled => StartupState::Disabled,
                _ => panic!("unexpected startup state"),
            };
            assert_eq!(startup_window::startup_state(), expected);
        }
    }
}
