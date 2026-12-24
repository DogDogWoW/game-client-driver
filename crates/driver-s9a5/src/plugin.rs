use crate::{client_log::ClientLog, roster::Binding, S9a5Driver};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    sync::Mutex,
    thread,
};
use windows_sys::Win32::{
    Foundation::{SetLastError, ERROR_DLL_INIT_FAILED, ERROR_REVISION_MISMATCH},
    System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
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
    size: size_of::<Version>() as u32,
    host_api: 0x0001_0000,
    component: 0x0001_0000,
    config: 0,
    minimum_config: 0,
    native_api: 0,
    flags: 0,
};

static WORKER: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);

// Own the filter before spawning. A failed spawn drops the unstarted closure,
// and a failed pipe setup, normal return or unwind drops it on the worker.
struct StartupProtection;

impl Drop for StartupProtection {
    fn drop(&mut self) {
        quiet_launch::window::release();
    }
}

fn protected_worker(serve: impl FnOnce()) -> impl FnOnce() {
    let protection = StartupProtection;
    move || {
        let _protection = protection;
        serve();
    }
}

fn executable_matches() -> io::Result<bool> {
    let mut exe = File::open(std::env::current_exe()?)?;
    let mut dos = [0; 64];
    exe.read_exact(&mut dos)?;
    if &dos[..2] != b"MZ" {
        return Ok(false);
    }
    let offset = u32::from_le_bytes(dos[60..64].try_into().unwrap());
    exe.seek(SeekFrom::Start(offset.into()))?;
    let mut pe = [0; 84];
    exe.read_exact(&mut pe)?;
    Ok(&pe[..4] == b"PE\0\0"
        && u16::from_le_bytes(pe[4..6].try_into().unwrap()) == 0x8664
        && u32::from_le_bytes(pe[8..12].try_into().unwrap()) == 0x6776_5139
        && u16::from_le_bytes(pe[24..26].try_into().unwrap()) == 0x020b
        && u32::from_le_bytes(pe[80..84].try_into().unwrap()) == 0x0efe_9000)
}

fn host_matches() -> bool {
    let host_name: Vec<u16> = "GameNative.dll\0".encode_utf16().collect();
    let host = unsafe { GetModuleHandleW(host_name.as_ptr()) };
    if host.is_null() {
        return false;
    }
    let Some(version) =
        (unsafe { GetProcAddress(host, c"ClientPatchPluginHostVersion".as_ptr().cast()) })
    else {
        return false;
    };
    let version = unsafe { &*(version as *const Version) };
    version.magic == ClientPatchPluginVersion.magic
        && version.size >= ClientPatchPluginVersion.size
        && version.host_api >> 16 == ClientPatchPluginVersion.host_api >> 16
        && version.host_api >= ClientPatchPluginVersion.host_api
}

#[no_mangle]
pub extern "C" fn ClientPatchPluginInit() -> i32 {
    let Ok(mut worker) = WORKER.lock() else {
        unsafe { SetLastError(ERROR_DLL_INIT_FAILED) };
        return 0;
    };
    if let Some(handle) = worker.as_ref() {
        if !handle.is_finished() {
            return 1;
        }
        unsafe { SetLastError(ERROR_DLL_INIT_FAILED) };
        return 0;
    }
    if !executable_matches().unwrap_or(false) || !host_matches() {
        unsafe { SetLastError(ERROR_REVISION_MISMATCH) };
        return 0;
    }
    if !quiet_launch::window::install() {
        unsafe { SetLastError(ERROR_DLL_INIT_FAILED) };
        return 0;
    }
    let endpoint = format!(r"\\.\pipe\game-driver-{}", std::process::id());
    match thread::Builder::new()
        .name("game-driver-s9a5".into())
        .spawn(protected_worker(move || {
            let driver = S9a5Driver::new(ClientLog::open(), Binding::resolve());
            if let Err(error) =
                automation_runtime::serve(&endpoint, crate::modules::assemble(driver))
            {
                eprintln!("S9A5 driver endpoint stopped: {error}");
            }
        })) {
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

#[test]
fn startup_cleanup_covers_unstarted_and_finished_workers() {
    use quiet_launch::window::{install, startup_state, StartupState};

    for run in [false, true] {
        assert!(install());
        let before = startup_state();
        let worker = protected_worker(move || {
            let expected = if before == StartupState::Disabled {
                ("disabled", false)
            } else {
                ("active", true)
            };
            for _ in 0..2 {
                let window = crate::window::snapshot(None, None, false);
                assert_eq!(window["quietStartupState"], expected.0);
                assert_eq!(window["quietStartupActive"], expected.1);
                assert_eq!(startup_state(), before);
            }
        });
        if run {
            thread::spawn(worker).join().unwrap();
        } else {
            drop(worker);
        }
        let expected = match before {
            StartupState::Disabled => StartupState::Disabled,
            StartupState::Active { .. } => StartupState::Released,
            other => panic!("unexpected startup state: {other:?}"),
        };
        assert_eq!(startup_state(), expected);
    }
}
