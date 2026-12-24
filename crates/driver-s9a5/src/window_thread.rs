use dnf_native::{DriverError, DriverResult};
use std::{
    ptr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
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
    task: Box<dyn FnOnce() + Send>,
}

impl Request {
    fn matches(&self, window: usize, thread: u32, message: u32, id: usize, now: Instant) -> bool {
        self.window == window
            && self.thread == thread
            && self.message == message
            && self.id == id
            && now < self.deadline
    }
}

static PENDING: Mutex<Option<Request>> = Mutex::new(None);
static MESSAGE: OnceLock<u32> = OnceLock::new();
static DISPATCH: Mutex<()> = Mutex::new(());
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

unsafe extern "system" fn receive(code: i32, removed: WPARAM, parameter: LPARAM) -> LRESULT {
    if code == 0 && removed == PM_REMOVE as WPARAM && parameter != 0 {
        let message = unsafe { &mut *(parameter as *mut MSG) };
        let request = PENDING.lock().ok().and_then(|mut pending| {
            let request = pending.as_ref()?;
            request
                .matches(
                    message.hwnd as usize,
                    unsafe { GetCurrentThreadId() },
                    message.message,
                    message.wParam,
                    Instant::now(),
                )
                .then(|| pending.take())
                .flatten()
        });
        if let Some(request) = request {
            message.message = WM_NULL;
            message.wParam = 0;
            (request.task)();
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, removed, parameter) }
}

pub(crate) fn call<T: Send + 'static>(
    task: impl FnOnce() -> DriverResult<T> + Send + 'static,
) -> DriverResult<T> {
    let unavailable = |message: &'static str| DriverError::new("window_unavailable", message);
    let _dispatch = DISPATCH
        .lock()
        .map_err(|_| unavailable("S9A5 dispatch queue unavailable"))?;
    let window = crate::window::main()?;
    let mut owner = 0;
    let thread = unsafe { GetWindowThreadProcessId(window, &mut owner) };
    if thread == 0 || owner != std::process::id() {
        return Err(unavailable("S9A5 window ownership changed"));
    }
    let message = if let Some(&message) = MESSAGE.get() {
        message
    } else {
        let name: Vec<_> = "GameDriver.S9A5.WindowThread.1\0".encode_utf16().collect();
        let message = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        if message == 0 {
            return Err(unavailable("Could not register S9A5 game-thread dispatch"));
        }
        *MESSAGE.get_or_init(|| message)
    };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(1);
    let (send, result) = mpsc::sync_channel(1);
    let mut pending = PENDING
        .lock()
        .map_err(|_| unavailable("S9A5 dispatch queue unavailable"))?;
    if pending.is_some() {
        return Err(unavailable("The S9A5 game thread has a pending request"));
    }
    let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(receive), ptr::null_mut(), thread) };
    if hook.is_null() {
        return Err(unavailable(
            "Could not attach to the S9A5 game window thread",
        ));
    }
    *pending = Some(Request {
        window: window as usize,
        thread,
        message,
        id,
        deadline,
        task: Box::new(move || {
            let _ = send.send(task());
        }),
    });
    drop(pending);
    let dispatched = unsafe { PostMessageW(window, message, id, 0) } != 0;
    let response =
        dispatched.then(|| result.recv_timeout(deadline.saturating_duration_since(Instant::now())));
    let removed = PENDING.lock().is_ok_and(|mut pending| {
        pending.as_ref().is_some_and(|request| request.id == id) && pending.take().is_some()
    });
    unsafe { UnhookWindowsHookEx(hook) };
    dispatch_result(response, removed)
}

fn dispatch_result<T>(
    response: Option<Result<DriverResult<T>, mpsc::RecvTimeoutError>>,
    removed: bool,
) -> DriverResult<T> {
    match response {
        Some(Ok(result)) => result,
        Some(Err(_)) if !removed => Err(DriverError::new(
            "OUTCOME_UNKNOWN",
            "The game thread took the request but did not confirm an outcome",
        )),
        _ => Err(DriverError::new(
            "window_unavailable",
            "The S9A5 game window did not receive dispatch",
        )),
    }
}

#[test]
fn s9a5_dispatch_requires_the_original_window_and_distinguishes_late_receipts() {
    let now = Instant::now();
    let request = Request {
        window: 1,
        thread: 2,
        message: 3,
        id: 4,
        deadline: now + Duration::from_secs(1),
        task: Box::new(|| {}),
    };
    assert!(request.matches(1, 2, 3, 4, now));
    for (window, thread, message, id) in [(2, 2, 3, 4), (1, 3, 3, 4), (1, 2, 4, 4), (1, 2, 3, 5)] {
        assert!(!request.matches(window, thread, message, id, now));
    }
    assert!(!request.matches(1, 2, 3, 4, request.deadline));
    let expired = Some(Err(mpsc::RecvTimeoutError::Timeout));
    assert_eq!(
        dispatch_result::<()>(expired.clone(), true)
            .unwrap_err()
            .code,
        "window_unavailable"
    );
    assert_eq!(
        dispatch_result::<()>(expired, false).unwrap_err().code,
        "OUTCOME_UNKNOWN"
    );
    assert_eq!(
        dispatch_result::<()>(None, false).unwrap_err().code,
        "window_unavailable"
    );
    assert_eq!(dispatch_result(Some(Ok(Ok(7))), false).unwrap(), 7);
}
