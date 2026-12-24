//! Only signal the existing driver worker. The log cursor and parser stay on that worker.
#![cfg(windows)]
use driver_api::ActionWaker;
use std::fs::{File, OpenOptions};
use std::os::windows::{
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_IO_PENDING, WAIT_OBJECT_0},
    Storage::FileSystem::{
        ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
        FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::{
        Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, INFINITE},
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
    },
};

pub struct Watch {
    wake: ActionWaker,
    dirty: Arc<AtomicBool>,
    worker: Option<(Arc<OwnedHandle>, JoinHandle<()>)>,
}

impl Watch {
    pub fn new(wake: ActionWaker) -> Self {
        Self {
            wake,
            dirty: Arc::new(AtomicBool::new(false)),
            worker: None,
        }
    }

    pub fn notified(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    pub fn notify(&self) {
        signal(&self.dirty, &self.wake);
    }

    pub fn begin_read(&mut self, path: &Path) {
        self.dirty.store(false, Ordering::Release);
        if self
            .worker
            .as_ref()
            .is_none_or(|(_, task)| task.is_finished())
        {
            self.worker = self.start(path);
        }
    }

    fn start(&self, path: &Path) -> Option<(Arc<OwnedHandle>, JoinHandle<()>)> {
        let name = path.file_name()?.to_str()?.to_owned();
        let directory = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
            .open(path.parent()?)
            .ok()?;
        let stop = Arc::new(event()?);
        let stopped = stop.clone();
        let done = event()?;
        let dirty = self.dirty.clone();
        let wake = self.wake.clone();
        let task = thread::Builder::new()
            .name("dnf-client-log".into())
            .spawn(move || {
                listen(directory, &name, &stopped, done, || signal(&dirty, &wake));
            })
            .ok()?;
        Some((stop, task))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some((stop, task)) = self.worker.take() {
            unsafe { SetEvent(stop.as_raw_handle()) };
            let _ = task.join();
        }
    }
}

fn signal(dirty: &AtomicBool, wake: &ActionWaker) {
    if !dirty.swap(true, Ordering::AcqRel) {
        wake();
    }
}

fn event() -> Option<OwnedHandle> {
    let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn listen(directory: File, name: &str, stop: &OwnedHandle, done: OwnedHandle, wake: impl Fn()) {
    let dir = directory.as_raw_handle();
    let handles = [stop.as_raw_handle(), done.as_raw_handle()];
    let mut words = [0u32; 4096]; // DWORD-aligned FILE_NOTIFY_INFORMATION records.
    let mut first = true;
    loop {
        let mut op = OVERLAPPED {
            hEvent: handles[1],
            ..Default::default()
        };
        let mut count = 0;
        unsafe {
            ResetEvent(handles[1]);
            if ReadDirectoryChangesW(
                dir,
                words.as_mut_ptr().cast(),
                std::mem::size_of_val(&words) as u32,
                0,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_SIZE
                    | FILE_NOTIFY_CHANGE_LAST_WRITE,
                std::ptr::null_mut(),
                &mut op,
                None,
            ) == 0
                && GetLastError() != ERROR_IO_PENDING
            {
                return;
            }
            if first {
                first = false;
                wake(); // Cover writes racing the initial attachment.
            }
            if WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) != WAIT_OBJECT_0 + 1 {
                // Retain the request buffer and OVERLAPPED until cancellation has completed.
                CancelIoEx(dir, &op);
                GetOverlappedResult(dir, &op, &mut count, 1);
                return;
            }
            if GetOverlappedResult(dir, &op, &mut count, 0) == 0 {
                return;
            }
        }
        let bytes =
            unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), count as usize) };
        if relevant(bytes, name) {
            wake();
        }
    }
}

// A zero-byte completion (overflow) or malformed buffer requires an offset-based catch-up.
// Client filenames are ASCII. Ignore unrelated logs, including the driver's own operation log.
fn relevant(mut bytes: &[u8], name: &str) -> bool {
    while bytes.len() >= 12 {
        let next = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        if len % 2 != 0 || len > bytes.len() - 12 {
            return true;
        }
        if len == name.len() * 2
            && bytes[12..12 + len]
                .chunks_exact(2)
                .zip(name.bytes())
                .all(|(pair, b)| pair[1] == 0 && pair[0].eq_ignore_ascii_case(&b))
        {
            return true;
        }
        if next == 0 {
            return false;
        }
        if next < 12 + len || next > bytes.len() {
            return true;
        }
        bytes = &bytes[next..];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combined_records_filter_by_whole_name_and_overflow_requests_catch_up() {
        fn record(name: &str, more: bool) -> Vec<u8> {
            let len = 12 + name.len() * 2;
            let mut data = vec![0; len.next_multiple_of(4)];
            let next = if more { data.len() as u32 } else { 0 };
            data[..4].copy_from_slice(&next.to_le_bytes());
            data[8..12].copy_from_slice(&((len - 12) as u32).to_le_bytes());
            for (i, c) in name.bytes().enumerate() {
                data[12 + 2 * i] = c;
            }
            data
        }
        let name = "client-9-ABC.log";
        let other = record("GameNative-9-ABC.log", true);
        assert!(!relevant(
            &[other.clone(), record("client-19-ABC.log", false)].concat(),
            name
        ));
        assert!(relevant(
            &[other, record("client-9-abc.log", false)].concat(),
            name
        ));
        assert!(relevant(&[], name));
        assert!(relevant(&[0xff; 16], name));
    }
}
