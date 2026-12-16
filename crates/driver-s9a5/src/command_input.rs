use crate::native::{pointer, read};

pub(crate) const POLL: usize = 0x64F_0E60;
pub(crate) const SLOT: usize = 3;
const COMMAND_KEYS: usize = 0xDA4_6BE0;
const PENDING_FRAME: usize = 0xDA4_6B48;

pub(crate) fn matches(base: usize, table: usize) -> bool {
    pointer(table + SLOT * size_of::<usize>()) == Some(base + POLL)
        && read(base + POLL) == Some(*b"\x40\x57\x48\x83\xec\x30\x48\xc7\x44\x24\x20\xfe")
        && read(base + 0x644_B50E) == Some(*b"\x48\x8b\x05\x33\xb6\x5f\x07\x48\x8b\x48\x08")
}

pub(crate) fn registered(base: usize, logical: u32) -> bool {
    pointer(base + COMMAND_KEYS)
        .and_then(|list| entries(list, 4))
        .is_some_and(|list| {
            list.step_by(4)
                .any(|entry| read(entry).map(u32::from_le_bytes) == Some(logical))
        })
}

// Only called from the keyboard poller, between the native record writer
// and the same thread's publish call. Keep actual device samples intact.
pub(crate) fn set_pressed(base: usize, logical: u32) -> bool {
    let Some(entries) = pointer(base + PENDING_FRAME)
        .and_then(|frame| pointer(frame + 8))
        .and_then(|keys| entries(keys, 8))
    else {
        return false;
    };
    let mut found = false;
    for entry in entries.step_by(8) {
        if read(entry).map(u32::from_le_bytes) != Some(logical) {
            continue;
        }
        match read(entry + 4).map(u32::from_le_bytes) {
            Some(0) => {
                unsafe { ((entry + 4) as *mut u32).write(0x80) };
                found = true;
            }
            Some(0x80) => found = true,
            _ => {}
        }
    }
    found
}

fn entries(values: usize, stride: usize) -> Option<std::ops::Range<usize>> {
    let begin = pointer(values + 8)?;
    let end = pointer(values + 0x10)?;
    let bytes = end.checked_sub(begin)?;
    (bytes % stride == 0 && bytes / stride <= 134).then_some(begin..end)
}
