#![cfg(windows)]

use serde_json::{json, Value};
use std::{
    sync::{
        mpsc::{sync_channel, SyncSender},
        Mutex, Once,
    },
    thread,
    time::Duration,
};
use windows::core::{implement, Interface, Ref, Result, HRESULT};
use windows::Win32::{
    Media::Audio::{
        eMultimedia, eRender, AudioSessionStateExpired, AudioSessionStateInactive,
        IAudioSessionControl, IAudioSessionControl2, IAudioSessionManager2,
        IAudioSessionNotification, IAudioSessionNotification_Impl, IMMDeviceEnumerator,
        ISimpleAudioVolume, MMDeviceEnumerator,
    },
    System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED},
};

static START: Once = Once::new();
static AUDIO: Mutex<Option<Value>> = Mutex::new(None);

#[implement(IAudioSessionNotification)]
struct SessionWake(SyncSender<()>);

impl IAudioSessionNotification_Impl for SessionWake_Impl {
    fn OnSessionCreated(&self, _session: Ref<'_, IAudioSessionControl>) -> Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

pub fn status() -> Value {
    AUDIO
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| json!({"status":"not_started"}))
}

fn report(value: Value) {
    *AUDIO.lock().unwrap() = Some(value);
}

/// Start the audio worker before the game publishes its playback streams.
pub fn start() {
    START.call_once(|| {
        report(json!({"status":"starting"}));
        if let Err(error) = thread::Builder::new()
            .name("quiet-audio".into())
            .spawn(worker)
        {
            report(json!({"status":"failed","error":error.to_string()}));
        }
    });
}

fn worker() {
    if let Err(error) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() } {
        report(json!({"status":"failed","error":error.to_string()}));
        return;
    }
    let pid = std::process::id();
    let (wake, changed) = sync_channel(1);
    let notification: IAudioSessionNotification = SessionWake(wake).into();
    let manager = unsafe { default_manager() }.ok();
    let (_default_volume, default_premuted, notifications) = match manager.as_ref() {
        Some(manager) => unsafe {
            // GUID_NULL with cross-process disabled is this process's default session.
            let default_volume = manager.GetSimpleAudioVolume(None, 0).ok().filter(|volume| {
                volume.SetMute(true, std::ptr::null()).is_ok()
                    && volume.GetMute().is_ok_and(|muted| muted.as_bool())
            });
            let default_premuted = default_volume.is_some()
                && manager
                    .GetAudioSessionControl(None, 0)
                    .and_then(|session| session.GetState())
                    .is_ok_and(|state| state == AudioSessionStateInactive);
            let notifications = manager.RegisterSessionNotification(&notification).is_ok()
                && manager
                    .GetSessionEnumerator()
                    .and_then(|sessions| sessions.GetCount())
                    .is_ok();
            (default_volume, default_premuted, notifications)
        },
        None => (None, false, false),
    };
    loop {
        let result = unsafe { mute_sessions(pid) };
        let mut value =
            result.unwrap_or_else(|error| json!({"status":"failed","error":error.to_string()}));
        value["defaultSessionPremuted"] = json!(default_premuted);
        value["sessionNotifications"] = json!(notifications);
        report(value);
        let _ = changed.recv_timeout(Duration::from_millis(100));
    }
}

unsafe fn default_manager() -> Result<IAudioSessionManager2> {
    let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
    device.Activate(CLSCTX_ALL, None)
}

unsafe fn mute_sessions(pid: u32) -> Result<Value> {
    let manager = default_manager()?;
    let sessions = manager.GetSessionEnumerator()?;
    let mut matched = 0;
    let mut muted = 0;
    let mut failure = None;
    for index in 0..sessions.GetCount()? {
        let session = sessions.GetSession(index)?;
        let scope: IAudioSessionControl2 = session.cast()?;
        let mut owner = 0;
        // Keep the native HRESULT. A success flag for a shared process session
        // returns the creator's PID, which alone is insufficient to claim it.
        let scope_result = (scope.vtable().GetProcessId)(scope.as_raw(), &mut owner);
        if scope_result != HRESULT(0)
            || owner != pid
            || session.GetState()? == AudioSessionStateExpired
        {
            continue;
        }
        matched += 1;
        let result: Result<bool> = (|| {
            let volume: ISimpleAudioVolume = session.cast()?;
            if !volume.GetMute()?.as_bool() {
                volume.SetMute(true, std::ptr::null())?;
            }
            Ok(volume.GetMute()?.as_bool())
        })();
        match result {
            Ok(true) => muted += 1,
            Ok(false) => failure = Some("Core Audio did not confirm session mute".into()),
            Err(error) => failure = Some(error.to_string()),
        }
    }
    let status = if failure.is_some() {
        "failed"
    } else if matched == 0 {
        "waiting_for_session"
    } else {
        "muted"
    };
    Ok(json!({"status":status,"sessionCount":matched,"mutedCount":muted,"error":failure}))
}
