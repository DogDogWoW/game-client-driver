use crate::native::{image, pointer, read};
use driver_dnf::{DriverError, DriverResult};
use serde_json::{json, Value};

pub(crate) const EXTENSION: &str = "s9a5.action_binding";
const MANAGER: usize = 0xC59_EE50;
const ACTION_LIST: usize = 0xC59_ED90;
const ACTION_LIMIT: usize = 0x92;
const UNBOUND: u16 = 0x86;

pub(crate) fn supported() -> bool {
    image().is_some_and(|base| {
        read(base + 0x4B6_8CD2) == Some(*b"\x48\x8d\x05\x77\x61\xa3\x07")
            && read(base + 0x4B6_882B)
                == Some(*b"\x8b\xb9\x40\x07\x00\x00\x48\x8d\xa9\xd8\x06\x00\x00")
            && read(base + 0x4B6_6F37) == Some(*b"\x4c\x8b\x35\x52\x7e\xa3\x07")
    })
}

pub(crate) struct Binding {
    action: String,
    mode: i32,
    pub(crate) logical: Option<usize>,
}

impl Binding {
    pub(crate) fn describe(&self, scan: u8) -> Value {
        json!({"actionId":self.action,"mode":self.mode,"engineKeyIndex":self.logical,"scanCode":scan})
    }
}

/// Read the live mode and the named engine binding on the client's window thread.
pub(crate) fn resolve(action: String) -> DriverResult<Binding> {
    if !matches!(
        action.as_bytes(),
        [b'I', b'0'..=b'9', b'0'..=b'9'] | b"K10" | b"K11"
    ) {
        return Err(DriverError::new(
            "invalid_input",
            "Expected an S9A5 I-code binding, K10, or K11",
        ));
    }
    let unavailable = || DriverError::new("not_loaded", "S9A5 action bindings are unavailable");
    let base = image().filter(|_| supported()).ok_or_else(unavailable)?;
    let id = action_id(base, &action).ok_or_else(|| {
        DriverError::new(
            "binding_unknown",
            "S9A5 action is absent from the current action list",
        )
    })?;
    let (mode, node) = active_mode(base).ok_or_else(unavailable)?;
    let entry = u16::from_le_bytes(read(node + 0x20 + 2 * id).ok_or_else(unavailable)?);
    Ok(Binding {
        action,
        mode,
        logical: (entry < UNBOUND).then_some(entry.into()),
    })
}

fn action_id(base: usize, action: &str) -> Option<usize> {
    let head = pointer(base + ACTION_LIST)?;
    let mut node = pointer(head)?;
    let label = action.as_bytes();
    let expected = [label[0], 0, label[1], 0, label[2], 0];
    for _ in 0..256 {
        if node == head {
            break;
        }
        let len = usize::from_le_bytes(read(node + 0x28)?);
        let capacity = usize::from_le_bytes(read(node + 0x30)?);
        if len == 3 && capacity < 8 && read(node + 0x18)? == expected {
            let id = usize::try_from(i32::from_le_bytes(read(node + 0x38)?)).ok()?;
            return (id <= ACTION_LIMIT).then_some(id);
        }
        node = pointer(node)?;
    }
    None
}

fn active_mode(base: usize) -> Option<(i32, usize)> {
    let manager = base + MANAGER;
    let mode = i32::from_le_bytes(read(manager + 0x740)?);
    let head = pointer(manager + 0x6e0)?;
    let mut node = pointer(head + 8)?;
    for _ in 0..32 {
        if node == head || read(node + 0x19)? != [0] {
            break;
        }
        let index = i32::from_le_bytes(read(node + 0x1c)?);
        match mode.cmp(&index) {
            std::cmp::Ordering::Equal => return Some((mode, node)),
            std::cmp::Ordering::Less => node = pointer(node)?,
            std::cmp::Ordering::Greater => node = pointer(node + 0x10)?,
        }
    }
    None
}
