use driver_dnf::{DriverError, DriverResult};
use std::{
    ptr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Mutex,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{
        CallNextHookEx, GetWindowThreadProcessId, PostMessageW, RegisterWindowMessageW,
        SetWindowsHookExW, UnhookWindowsHookEx, MSG, PM_REMOVE, WH_GETMESSAGE, WM_NULL,
    },
};

struct Request {
    window: usize,
    thread: u32,
    message: u32,
    id: usize,
    deadline: Instant,
    run: Box<dyn FnOnce() + Send>,
}

static PENDING: Mutex<Option<Request>> = Mutex::new(None);
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

unsafe extern "system" fn receive(code: i32, removed: WPARAM, parameter: LPARAM) -> LRESULT {
    if code == 0 && removed == PM_REMOVE as WPARAM && parameter != 0 {
        let message = unsafe { &mut *(parameter as *mut MSG) };
        let request = PENDING.lock().ok().and_then(|mut pending| {
            let request = pending.as_ref()?;
            (request.window == message.hwnd as usize
                && request.thread == unsafe { GetCurrentThreadId() }
                && request.message == message.message
                && request.id == message.wParam)
                .then(|| pending.take())
                .flatten()
        });
        if let Some(request) = request {
            message.message = WM_NULL;
            message.wParam = 0;
            if Instant::now() < request.deadline {
                (request.run)();
            }
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, removed, parameter) }
}

fn unavailable(message: &'static str) -> DriverError {
    DriverError::new("window_unavailable", message)
}

pub(super) fn call<T: Send + 'static>(
    read_or_change: impl FnOnce(HWND) -> T + Send + 'static,
) -> DriverResult<T> {
    let pid = std::process::id();
    let window = super::plugin::resolve_main_window(pid)?
        .ok_or_else(|| unavailable("No unique S5A3 game window"))?;
    let mut owner = 0;
    let thread = unsafe { GetWindowThreadProcessId(window, &mut owner) };
    if thread == 0 || owner != pid {
        return Err(unavailable("S5A3 game window ownership changed"));
    }
    let name: Vec<_> = "DnfDriver.S5A3.WindowThread.1\0".encode_utf16().collect();
    let message = unsafe { RegisterWindowMessageW(name.as_ptr()) };
    if message == 0 {
        return Err(unavailable("Could not register the S5A3 dispatch message"));
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let window_id = window as usize;
    let deadline = Instant::now() + Duration::from_millis(400);
    let (send, result) = mpsc::sync_channel(1);
    let mut pending = PENDING
        .lock()
        .map_err(|_| unavailable("S5A3 dispatch queue unavailable"))?;
    if pending.is_some() {
        return Err(unavailable("S5A3 game window already has a pending request"));
    }
    let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(receive), ptr::null_mut(), thread) };
    if hook.is_null() {
        return Err(unavailable(
            "Could not attach to the S5A3 game window thread",
        ));
    }
    *pending = Some(Request {
        window: window_id,
        thread,
        message,
        id,
        deadline,
        run: Box::new(move || {
            let _ = send.send(read_or_change(window_id as HWND));
        }),
    });
    drop(pending);
    let reply = if unsafe { PostMessageW(window, message, id, 0) } == 0 {
        Err(unavailable("The S5A3 game window refused dispatch"))
    } else {
        result
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| {
                DriverError::new(
                    "dispatch_timeout",
                    "S5A3 game window did not confirm the request",
                )
            })
    };
    if let Ok(mut pending) = PENDING.lock() {
        if pending.as_ref().is_some_and(|request| request.id == id) {
            pending.take();
        }
    }
    unsafe { UnhookWindowsHookEx(hook) };
    reply
}
