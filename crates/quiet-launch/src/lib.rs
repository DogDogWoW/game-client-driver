use serde::Deserialize;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr,
    sync::Mutex,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        Diagnostics::Debug::{
            GetErrorMode, SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX,
            SEM_NOOPENFILEERRORBOX,
        },
        Threading::{
            CreateProcessW, GetExitCodeProcess, WaitForSingleObject, CREATE_NO_WINDOW,
            CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTF_FORCEOFFFEEDBACK,
            STARTF_USEPOSITION, STARTF_USESHOWWINDOW, STARTUPINFOW,
        },
    },
    UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE},
};

pub mod window;

static ERROR_MODE_LOCK: Mutex<()> = Mutex::new(());
const BACKGROUND_MARKER: &str = "GAME_DRIVER_BACKGROUND";
const MINIMIZED_MARKER: &str = "GAME_DRIVER_MINIMIZED";
const VISIBLE_NO_ACTIVATE_MARKER: &str = "GAME_DRIVER_VISIBLE_NO_ACTIVATE";

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Background,
    Minimized,
    Visible,
    VisibleNoActivate,
}

fn wide(s: &OsStr) -> io::Result<Vec<u16>> {
    let mut units: Vec<_> = s.encode_wide().collect();
    if units.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in launch parameter",
        ));
    }
    units.push(0);
    Ok(units)
}

fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut text = String::from("\"");
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        text.extend(std::iter::repeat_n(
            '\\',
            if ch == '"' { slashes * 2 + 1 } else { slashes },
        ));
        slashes = 0;
        text.push(ch);
    }
    text.extend(std::iter::repeat_n('\\', slashes * 2));
    text.push('"');
    text
}

fn child_environment(mode: Mode) -> Vec<u16> {
    let mut variables = BTreeMap::new();
    for (key, value) in std::env::vars_os() {
        let canonical = key.to_string_lossy().to_uppercase();
        if !matches!(
            canonical.as_str(),
            BACKGROUND_MARKER | MINIMIZED_MARKER | VISIBLE_NO_ACTIVATE_MARKER
        ) {
            variables.insert(canonical, (key, value));
        }
    }
    if !matches!(mode, Mode::Visible) {
        variables.insert(
            BACKGROUND_MARKER.to_owned(),
            (OsString::from(BACKGROUND_MARKER), OsString::from("1")),
        );
    }
    let option = match mode {
        Mode::Minimized => Some(MINIMIZED_MARKER),
        Mode::VisibleNoActivate => Some(VISIBLE_NO_ACTIVATE_MARKER),
        _ => None,
    };
    if let Some(key) = option {
        variables.insert(key.to_owned(), (OsString::from(key), OsString::from("1")));
    }
    let mut block = Vec::new();
    for (key, value) in variables.into_values() {
        block.extend(key.encode_wide());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

fn startup_info(mode: Mode) -> STARTUPINFOW {
    let mut startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..STARTUPINFOW::default()
    };
    match mode {
        Mode::Background => {
            startup.dwFlags = STARTF_USESHOWWINDOW | STARTF_USEPOSITION | STARTF_FORCEOFFFEEDBACK;
            startup.dwX = window::parking_x() as u32;
            startup.wShowWindow = SW_HIDE as u16;
        }
        Mode::Minimized | Mode::VisibleNoActivate => {
            startup.dwFlags = STARTF_USESHOWWINDOW | STARTF_FORCEOFFFEEDBACK;
            startup.wShowWindow = if matches!(mode, Mode::Minimized) {
                SW_SHOWMINNOACTIVE
            } else {
                SW_SHOWNOACTIVATE
            } as u16;
        }
        Mode::Visible => {}
    }
    startup
}

pub fn spawn(command: &str, args: &[String], cwd: Option<&str>, mode: Mode) -> io::Result<Launch> {
    let path = Path::new(command);
    let batch = path
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("bat") || s.eq_ignore_ascii_case("cmd"));
    let (exe, line) = if batch {
        let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
        // cmd.exe applies its own expansion even inside double quotes.
        for value in std::iter::once(command).chain(args.iter().map(String::as_str)) {
            if value.contains(['"', '%', '\r', '\n']) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Unsupported cmd.exe wrapper argument; launch the executable directly",
                ));
            }
        }
        let script = std::iter::once(command)
            .chain(args.iter().map(String::as_str))
            .map(|v| format!("\"{v}\""))
            .collect::<Vec<_>>()
            .join(" ");
        let line = format!("{} /d /v:off /s /c \"{script}\"", quote(&comspec));
        (comspec, line)
    } else {
        let line = std::iter::once(command)
            .chain(args.iter().map(String::as_str))
            .map(quote)
            .collect::<Vec<_>>()
            .join(" ");
        (command.to_owned(), line)
    };
    let exe = wide(OsStr::new(&exe))?;
    let mut line = wide(OsStr::new(&line))?;
    let dir = cwd.map(OsStr::new).map(wide).transpose()?;
    let environment = child_environment(mode);
    let startup = startup_info(mode);
    unsafe {
        let mut process = PROCESS_INFORMATION::default();
        let mode_guard = ERROR_MODE_LOCK
            .lock()
            .map_err(|_| io::Error::other("Launch error mode lock poisoned"))?;
        let error_mode = GetErrorMode();
        SetErrorMode(
            error_mode | SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX,
        );
        let success = CreateProcessW(
            exe.as_ptr(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            environment.as_ptr().cast(),
            dir.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
            &startup,
            &mut process,
        );
        let error = (success == 0).then(io::Error::last_os_error);
        SetErrorMode(error_mode);
        drop(mode_guard);
        if let Some(error) = error {
            return Err(error);
        }
        CloseHandle(process.hThread);
        Ok(Launch {
            process: process.hProcess,
            pid: process.dwProcessId,
            wrapper: batch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::value::{Error, StrDeserializer};

    #[test]
    fn launch_modes_keep_independent_window_and_console_policies() {
        for (name, show, background, minimized, no_activate) in [
            ("background", Some(SW_HIDE), true, false, false),
            ("minimized", Some(SW_SHOWMINNOACTIVE), true, true, false),
            ("visible", None, false, false, false),
            (
                "visible_no_activate",
                Some(SW_SHOWNOACTIVATE),
                true,
                false,
                true,
            ),
        ] {
            let mode = Mode::deserialize(StrDeserializer::<Error>::new(name)).unwrap();
            let startup = startup_info(mode);
            assert_eq!(startup.dwFlags & STARTF_USESHOWWINDOW != 0, show.is_some());
            assert_eq!(
                startup.dwFlags & STARTF_USEPOSITION != 0,
                name == "background"
            );
            assert_eq!(startup.wShowWindow, show.unwrap_or_default() as u16);
            let block = String::from_utf16_lossy(&child_environment(mode));
            let contains = |key: &str| block.split('\0').any(|entry| entry == format!("{key}=1"));
            assert_eq!(contains(BACKGROUND_MARKER), background);
            assert_eq!(contains(MINIMIZED_MARKER), minimized);
            assert_eq!(contains(VISIBLE_NO_ACTIVATE_MARKER), no_activate);
        }
    }
}

pub struct Launch {
    process: HANDLE,
    pid: u32,
    wrapper: bool,
}

impl Launch {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn early_exit(&self) -> io::Result<Option<u32>> {
        match unsafe { WaitForSingleObject(self.process, 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(self.process, &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok((!self.wrapper || code != 0).then_some(code))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Launch {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.process);
        }
    }
}
