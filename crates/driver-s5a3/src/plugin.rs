use super::{
    driver::{key_notice_ref, Inventory, NativeUi, S5a3Driver},
    native, window_thread,
};
use driver_dnf::{ActionOutcome, ActionPhase, DriverError, DriverResult, Snapshot};
use quiet_launch::window as startup_window;
use serde_json::json;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    ptr,
    sync::Mutex,
    thread,
    time::{Duration, Instant},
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
        IsWindowVisible, PostMessageW, GW_OWNER, WM_CLOSE,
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

fn main_window_candidate(window: HWND, pid: u32) -> bool {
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

fn window_ready() -> Option<bool> {
    resolve_main_window(std::process::id())
        .ok()
        .map(|window| window.is_some())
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
        detail: json!({"message":"WM_CLOSE","target":"main_window","pid":pid}),
    })
}

fn blocked(window: HWND) -> Option<bool> {
    if unsafe { IsWindowEnabled(window) } == 0 {
        Some(true)
    } else {
        native::modal()
    }
}

fn native_snapshot() -> DriverResult<Snapshot> {
    window_thread::call(|window| {
        let (scene, ready) = match native::scene() {
            native::Scene::CharacterSelect(manager) => {
                ("character_select", Some(native::roster_ready(manager)))
            }
            native::Scene::Town => ("town", None),
            native::Scene::Unknown => ("unknown", None),
        };
        let modal = match blocked(window) {
            Some(false) => None,
            Some(true) => Some("s5a3_blocking_ui".into()),
            None => Some("unknown".into()),
        };
        let notice = (scene == "town" && modal.is_some() && native::key_notice().is_some())
            .then(key_notice_ref);
        if scene == "town" {
            startup_window::release();
        }
        Snapshot {
            scene: scene.into(),
            character: native::character(),
            modal,
            details: json!({"character_roster_ready":ready,"key_notice_confirmation":notice,
                "client_window":{"visible":unsafe{IsWindowVisible(window) != 0},
                    "foreground":unsafe{GetForegroundWindow() == window},
                    "onScreen":unsafe{startup_window::on_screen(window)}},
                "audio":quiet_audio::status(), "startup_activations_blocked":startup_window::blocked()}),
            ..Snapshot::default()
        }
    })
}

fn read_inventory() -> DriverResult<Option<Inventory>> {
    window_thread::call(|_| match native::scene() {
        native::Scene::Town => native::inventory(),
        _ => None,
    })
}

fn set_inventory(open: bool) -> DriverResult<ActionOutcome> {
    let invoked = window_thread::call(move |window| {
        if !matches!(native::scene(), native::Scene::Town) || blocked(window) != Some(false) {
            return None;
        }
        let before = native::inventory()?.is_open();
        if before != open {
            native::change_inventory(open)?;
        }
        Some(before != open)
    })?
    .ok_or_else(|| {
        DriverError::new(
            "stale_context",
            "S5A3 inventory scene, window or modal is ambiguous",
        )
    })?;

    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        if read_inventory()
            .ok()
            .flatten()
            .is_some_and(|state| state.is_open() == open)
        {
            return Ok(ActionOutcome {
                status: ActionPhase::Observed,
                detail: json!({"panel":"inventory","open":open,"dispatched":invoked}),
            });
        }
        thread::sleep(Duration::from_millis(15));
    }
    Ok(ActionOutcome {
        status: ActionPhase::Dispatched,
        detail: json!({"panel":"inventory","requestedOpen":open,"dispatched":invoked}),
    })
}

fn read_roster() -> DriverResult<Vec<String>> {
    window_thread::call(|_| match native::scene() {
        native::Scene::CharacterSelect(manager) => native::roster(manager),
        _ => None,
    })?
    .ok_or_else(|| DriverError::new("not_loaded", "S5A3 character roster is unavailable"))
}

fn select_character(name: String) -> DriverResult<ActionOutcome> {
    window_thread::call(move |window| {
        if unsafe { IsWindowEnabled(window) } == 0 {
            return None;
        }
        native::select_character(&name)?;
        Some(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: json!({"requestedCharacter":name}),
        })
    })?
    .ok_or_else(|| {
        DriverError::new(
            "stale_context",
            "S5A3 character could not be selected in the current roster",
        )
    })
}

fn confirm_notice() -> DriverResult<ActionOutcome> {
    window_thread::call(|window| {
        if unsafe { IsWindowEnabled(window) } == 0
            || !matches!(native::scene(), native::Scene::Town)
        {
            return None;
        }
        native::confirm_key_notice()?;
        Some(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: json!({"notice":"key_binding"}),
        })
    })?
    .ok_or_else(|| {
        DriverError::new(
            "stale_context",
            "The S5A3 key-binding notice is no longer available",
        )
    })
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
        return 0;
    }
    quiet_audio::start();
    let endpoint = format!(r"\\.\pipe\game-driver-{}", std::process::id());
    match thread::Builder::new()
        .name("game-driver-s5a3".into())
        .spawn(move || {
            let native = (native::inventory_binding_matches() && native::roster_binding_matches())
                .then_some(NativeUi {
                    snapshot: native_snapshot,
                    inventory: read_inventory,
                    set_inventory,
                    roster: read_roster,
                    select_character,
                    confirm_notice,
                });
            if let Err(error) = automation_runtime::serve(
                &endpoint,
                driver_dnf::DnfAdapter(S5a3Driver::new(request_close, window_ready, native)),
            ) {
                eprintln!("S5A3 driver endpoint stopped: {error}");
            }
        }) {
        Ok(handle) => {
            *worker = Some(handle);
            1
        }
        Err(_) => {
            startup_window::release();
            unsafe { SetLastError(ERROR_DLL_INIT_FAILED) };
            0
        }
    }
}
