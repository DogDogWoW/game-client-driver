use crate::{invalid, session, Failure};
use serde_json::json;
use std::{
    ffi::OsString,
    io,
    os::windows::{ffi::OsStringExt, io::FromRawHandle, io::OwnedHandle},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{sleep, Instant};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        SystemInformation::GetSystemTimeAsFileTime,
        Threading::{
            GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

fn ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

pub fn now() -> u64 {
    let mut time = FILETIME::default();
    unsafe { GetSystemTimeAsFileTime(&mut time) };
    ticks(time)
}

fn is_new_image(pid: u32, expected: &Path, started: u64) -> io::Result<bool> {
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    if unsafe { GetProcessTimes(raw, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if ticks(created) < started {
        return Ok(false);
    }
    let mut image = vec![0; 32768];
    let mut size = image.len() as u32;
    if unsafe { QueryFullProcessImageNameW(raw, 0, image.as_mut_ptr(), &mut size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let image = PathBuf::from(OsString::from_wide(&image[..size as usize])).canonicalize()?;
    Ok(image
        .to_string_lossy()
        .eq_ignore_ascii_case(&expected.to_string_lossy()))
}

pub async fn find(
    expected: &Path,
    started: u64,
    limit: Duration,
    child: &quiet_launch::Launch,
) -> Result<(String, u32), Failure> {
    let deadline = Instant::now() + limit;
    let prefix = session::driver_endpoint("");
    let mut inaccessible = None;
    loop {
        let mut found = None;
        for endpoint in session::sessions()? {
            let Some(pid) = endpoint
                .strip_prefix(&prefix)
                .and_then(|suffix| suffix.parse::<u32>().ok())
            else {
                continue;
            };
            match is_new_image(pid, expected, started) {
                Ok(true) => match session::ready(&endpoint, Duration::ZERO).await {
                    Ok(actual_pid) if actual_pid == pid => {
                        if found.is_some() {
                            return Err(invalid("multiple newly started clients match launch.clientExe; specify the exact pipe"));
                        }
                        found = Some((endpoint, pid));
                    }
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                        return Err(error.into())
                    }
                    _ => {}
                },
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    inaccessible = Some(error)
                }
                _ => {}
            }
        }
        if let Some(target) = found {
            return Ok(target);
        }
        check_exit(child)?;
        if Instant::now() >= deadline {
            if let Some(error) = inaccessible {
                return Err(error.into());
            }
            return Err(Failure::Remote(
                json!({"code":"TARGET_TIMEOUT","message":"no newly started client with the configured image published its pipe","clientExe":expected}),
            ));
        }
        sleep(Duration::from_millis(100)).await;
    }
}

pub fn check_exit(child: &quiet_launch::Launch) -> Result<(), Failure> {
    if let Some(code) = child.early_exit()? {
        return Err(Failure::Remote(json!({
            "code":"LAUNCH_EXITED","pid":child.pid(),"exitCode":code,
            "exitCodeHex":format!("0x{code:08X}")
        })));
    }
    Ok(())
}

pub async fn wait_for_exit(child: &quiet_launch::Launch) -> Failure {
    loop {
        if let Err(error) = check_exit(child) {
            return error;
        }
        sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn launched_process_exit_returns_the_original_exit_code() {
    let command = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
    let args = ["/d".into(), "/c".into(), "exit 23".into()];
    let child = quiet_launch::spawn(&command, &args, None, quiet_launch::Mode::Background).unwrap();
    let error = tokio::time::timeout(Duration::from_secs(5), wait_for_exit(&child))
        .await
        .expect("the child process should exit");
    let detail = error.json();
    assert_eq!(detail["code"], "LAUNCH_EXITED");
    assert_eq!(detail["pid"], child.pid());
    assert_eq!(detail["exitCode"], 23);
}

pub async fn ready(
    endpoint: &str,
    limit: Duration,
    child: &quiet_launch::Launch,
) -> Result<u32, Failure> {
    let deadline = Instant::now() + limit;
    loop {
        match session::ready(endpoint, Duration::ZERO).await {
            Ok(pid) => return Ok(pid),
            Err(error) => {
                check_exit(child)?;
                if Instant::now() >= deadline
                    || !(error.kind() == io::ErrorKind::NotFound
                        || error.raw_os_error() == Some(231))
                {
                    return Err(error.into());
                }
            }
        }
        sleep(Duration::from_millis(50)).await;
    }
}
