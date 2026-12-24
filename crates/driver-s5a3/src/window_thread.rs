use driver_api::{DriverError, DriverResult};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    ptr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Condvar, Mutex, OnceLock,
    },
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{
        CallNextHookEx, GetWindowThreadProcessId, PostMessageW, RegisterWindowMessageW,
        SetWindowsHookExW, UnhookWindowsHookEx, MSG, PM_REMOVE, WH_GETMESSAGE, WM_NULL,
    },
};

#[derive(Clone, Copy, Eq, PartialEq)]
struct Key {
    window: usize,
    thread: u32,
    message: u32,
    id: usize,
}

struct Request {
    key: Key,
    deadline: Instant,
    run: Box<dyn FnOnce() + Send>,
}

struct Queue {
    pending: Option<Request>,
    running: Option<usize>,
    attached: bool,
    unreleased: Option<usize>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            pending: None,
            running: None,
            attached: false,
            unreleased: None,
        }
    }

    fn claim(&mut self, key: Key, now: Instant) -> Option<Request> {
        let request = self.pending.as_ref()?;
        if request.key != key || now >= request.deadline {
            return None;
        }
        self.running = Some(key.id);
        self.pending.take()
    }

    // The receiver and the timeout path arbitrate under the same lock.
    // Only removing a still-unclaimed request proves non-execution.
    fn cancel(&mut self, id: usize) -> bool {
        self.pending
            .take_if(|request| request.key.id == id)
            .is_some()
    }

    fn finish(&mut self, id: usize) {
        if self.running == Some(id) {
            self.running = None;
        }
    }

    fn ready(&self) -> DriverResult<()> {
        if self.unreleased.is_some() {
            return Err(DriverError::new(
                "WINDOW_RELEASE_UNCONFIRMED",
                "The S5A3 dispatch hook is not released",
            ));
        }
        if self.running.is_some() || self.attached {
            return Err(DriverError::new(
                "ACTION_BUSY",
                "A S5A3 dispatch is still pending",
            ));
        }
        Ok(())
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static IDLE: Condvar = Condvar::new();
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

pub(super) fn write_ready() -> DriverResult<()> {
    QUEUE
        .lock()
        .map_err(|_| unavailable("S5A3 dispatch queue unavailable"))?
        .ready()
}

pub(super) fn cleanup() {
    if let Ok(mut queue) = QUEUE.lock() {
        if let Some(hook) = queue.unreleased {
            if unsafe { UnhookWindowsHookEx(hook as _) } != 0 {
                queue.unreleased = None;
            }
        }
    }
}

unsafe extern "system" fn receive(code: i32, removed: WPARAM, parameter: LPARAM) -> LRESULT {
    if code == 0 && removed == PM_REMOVE as WPARAM && parameter != 0 {
        let message = unsafe { &mut *(parameter as *mut MSG) };
        let key = Key {
            window: message.hwnd as usize,
            thread: unsafe { GetCurrentThreadId() },
            message: message.message,
            id: message.wParam,
        };
        let request = QUEUE
            .lock()
            .ok()
            .and_then(|mut q| q.claim(key, Instant::now()));
        if let Some(request) = request {
            message.message = WM_NULL;
            message.wParam = 0;
            // Unwinding must not escape the system callback. A missing reply
            // after this point is always ambiguous to the waiting caller.
            let _ = catch_unwind(AssertUnwindSafe(request.run));
            if let Ok(mut q) = QUEUE.lock() {
                q.finish(key.id);
                IDLE.notify_one();
            }
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, removed, parameter) }
}

fn unavailable(message: &'static str) -> DriverError {
    DriverError::new("window_unavailable", message)
}

fn timeout(claimed: bool) -> DriverError {
    if claimed {
        DriverError::new(
            "OUTCOME_UNKNOWN",
            "The S5A3 window claimed the operation but did not return a receipt",
        )
    } else {
        DriverError::new(
            "dispatch_timeout",
            "The S5A3 window did not claim the request before expiry",
        )
    }
}

fn dispatch_message() -> DriverResult<u32> {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    cached_message(&MESSAGE, || {
        let name: Vec<_> = "GameClient.S5A3.WindowThread.1\0".encode_utf16().collect();
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    })
}

fn cached_message(cache: &OnceLock<u32>, register: impl FnOnce() -> u32) -> DriverResult<u32> {
    if let Some(id) = cache.get() {
        return Ok(*id);
    }
    let message = register();
    if message == 0 {
        return Err(unavailable("Could not register the S5A3 dispatch message"));
    }
    Ok(*cache.get_or_init(|| message))
}

pub(super) fn call<T: Send + 'static>(
    deadline: Instant,
    read_or_change: impl FnOnce(HWND) -> DriverResult<T> + Send + 'static,
) -> DriverResult<T> {
    let window = super::plugin::resolve_main_window(std::process::id())?
        .ok_or_else(|| unavailable("No unique S5A3 game window"))?;
    call_on(window, deadline, read_or_change)
}

pub(super) fn call_on<T: Send + 'static>(
    window: HWND,
    deadline: Instant,
    read_or_change: impl FnOnce(HWND) -> DriverResult<T> + Send + 'static,
) -> DriverResult<T> {
    let pid = std::process::id();
    let mut owner = 0;
    let thread = unsafe { GetWindowThreadProcessId(window, &mut owner) };
    if thread == 0 || owner != pid {
        return Err(unavailable("S5A3 game window ownership changed"));
    }
    let message = dispatch_message()?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let key = Key {
        window: window as usize,
        thread,
        message,
        id,
    };
    let (send, result) = mpsc::sync_channel(1);
    let failure = || unavailable("S5A3 dispatch queue unavailable");
    let queue = QUEUE.lock().map_err(|_| failure())?;
    let (mut queue, _) = IDLE
        .wait_timeout_while(
            queue,
            deadline.saturating_duration_since(Instant::now()),
            |q| q.running.is_some() || q.attached,
        )
        .map_err(|_| failure())?;
    if Instant::now() >= deadline {
        return Err(timeout(false));
    }
    queue.ready()?;
    let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(receive), ptr::null_mut(), thread) };
    if hook.is_null() {
        return Err(unavailable(
            "Could not attach to the S5A3 game window thread",
        ));
    }
    queue.attached = true;
    queue.pending = Some(Request {
        key,
        deadline,
        run: Box::new(move || {
            let window = key.window as HWND;
            let reply = if !super::plugin::main_window_candidate(window, pid) {
                Err(unavailable(
                    "S5A3 game window ownership changed before dispatch",
                ))
            } else if Instant::now() >= deadline {
                Err(timeout(false))
            } else {
                read_or_change(window)
            };
            let _ = send.send(reply);
        }),
    });
    drop(queue);

    let posted = unsafe { PostMessageW(window, message, id, 0) } != 0;
    let reply = posted
        .then(|| {
            result
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok()
        })
        .flatten();
    let cancelled = QUEUE.lock().is_ok_and(|mut q| q.cancel(id));
    let released = unsafe { UnhookWindowsHookEx(hook) } != 0;
    // A reply may arrive concurrently with cancellation. The callback sends
    // only after the native call returns; its final queue cleanup may be late.
    if let Ok(mut queue) = QUEUE.lock() {
        if reply.is_some() {
            queue.finish(id);
        }
        queue.attached = false;
        if !released {
            queue.unreleased = Some(hook as usize);
        }
        IDLE.notify_one();
    }
    finish_receipt(reply, &result, posted, cancelled)
}

fn finish_receipt<T>(
    reply: Option<DriverResult<T>>,
    result: &mpsc::Receiver<DriverResult<T>>,
    posted: bool,
    cancelled: bool,
) -> DriverResult<T> {
    if !posted && cancelled {
        return Err(unavailable("The S5A3 game window refused dispatch"));
    }
    reply
        .or_else(|| result.try_recv().ok())
        .unwrap_or_else(|| Err(timeout(!cancelled)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn s5a3_window_message_caches_only_success_and_consumes_one_late_receipt() {
        let cache = OnceLock::new();
        let mut registered = 0;
        assert!(cached_message(&cache, || {
            registered += 1;
            0
        })
        .is_err());
        for _ in 0..4 {
            assert_eq!(
                cached_message(&cache, || {
                    registered += 1;
                    77
                })
                .unwrap(),
                77
            );
        }
        assert_eq!(registered, 2);

        let (send, result) = mpsc::sync_channel(1);
        assert_eq!(
            finish_receipt(None, &result, false, true).unwrap_err().code,
            "window_unavailable"
        );
        assert_eq!(
            finish_receipt(None, &result, true, true).unwrap_err().code,
            "dispatch_timeout"
        );
        send.send(Ok(17)).unwrap();
        assert_eq!(finish_receipt(None, &result, true, false).unwrap(), 17);
        assert_eq!(
            finish_receipt(None, &result, true, false).unwrap_err().code,
            "OUTCOME_UNKNOWN"
        );
    }

    #[test]
    fn s5a3_claim_is_exclusive_and_expiry_proves_no_dispatch() {
        let mut q = Queue::new();
        let key = Key {
            window: 11,
            thread: 12,
            message: 13,
            id: 14,
        };
        let now = Instant::now();
        let deadline = now + Duration::from_millis(400);
        let request = || Request {
            key,
            deadline,
            run: Box::new(|| panic!("must not dispatch")),
        };
        q.pending = Some(request());
        for wrong in [
            Key { window: 9, ..key },
            Key { thread: 9, ..key },
            Key { message: 9, ..key },
            Key { id: 9, ..key },
        ] {
            assert!(q.claim(wrong, now).is_none());
        }
        assert!(q.claim(key, deadline).is_none());
        assert!(!q.cancel(9));
        assert!(q.cancel(key.id));
        assert_eq!(timeout(false).code, "dispatch_timeout");
        assert!(q.claim(key, now).is_none());
        q.pending = Some(request());
        assert!(q.claim(key, now).is_some());
        assert!(!q.cancel(key.id));
        assert_eq!(timeout(true).code, "OUTCOME_UNKNOWN");
        assert!(q.claim(key, now).is_none());
        assert_eq!(q.ready().unwrap_err().code, "ACTION_BUSY");
        q.finish(9);
        assert!(q.ready().is_err());
        q.finish(key.id);
        q.unreleased = Some(1);
        assert_eq!(q.ready().unwrap_err().code, "WINDOW_RELEASE_UNCONFIRMED");
    }
}
