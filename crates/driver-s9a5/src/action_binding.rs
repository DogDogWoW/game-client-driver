use crate::native::{image, pointer, read};
use dnf_native::{DriverError, DriverResult};
use serde_json::{json, Value};

const MANAGER: usize = 0xC59_EE50;
const ACTION_LIST: usize = 0xC59_ED90;
const ACTION_LIMIT: usize = 0x92;
const UNBOUND: u16 = 0x86;

pub(crate) fn supported() -> bool {
    image().is_some_and(matches_build)
}

fn matches_build(base: usize) -> bool {
    read(base + 0x4B6_8CD2) == Some(*b"\x48\x8d\x05\x77\x61\xa3\x07")
        && read(base + 0x4B6_882B) == Some(*b"\x8b\xb9\x40\x07\x00\x00\x48\x8d\xa9\xd8\x06\x00\x00")
        && read(base + 0x4B6_6F37) == Some(*b"\x4c\x8b\x35\x52\x7e\xa3\x07")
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

pub(crate) fn valid(action: &str) -> bool {
    matches!(
        action.as_bytes(),
        [b'I', b'0'..=b'9', b'0'..=b'9'] | b"K10" | b"K11"
    )
}

/// Resolve one press, a chord, or all four directions against a single
/// current mode. No binding survives the window-thread callback.
pub(crate) fn resolve<const N: usize>(actions: [String; N]) -> DriverResult<[Binding; N]> {
    if actions.iter().any(|action| !valid(action)) {
        return Err(DriverError::new(
            "invalid_input",
            "Expected an S9A5 I-code binding, K10, or K11",
        ));
    }
    let unavailable = || DriverError::new("not_loaded", "S9A5 action bindings are unavailable");
    let base = image()
        .filter(|&base| matches_build(base))
        .ok_or_else(unavailable)?;
    let head = pointer(base + ACTION_LIST).ok_or_else(unavailable)?;
    let first = pointer(head).ok_or_else(unavailable)?;
    let labels = actions.each_ref().map(|action| {
        let label = action.as_bytes();
        [label[0], 0, label[1], 0, label[2], 0]
    });
    let ids = action_ids(head, first, labels, read).ok_or_else(|| {
        DriverError::new(
            "binding_unknown",
            "S9A5 action is absent from the current action list",
        )
    })?;
    let (mode, node) = active_mode(base).ok_or_else(unavailable)?;
    let mut bindings = actions.map(|action| Binding {
        action,
        mode,
        logical: None,
    });
    for (binding, id) in bindings.iter_mut().zip(ids) {
        let entry = u16::from_le_bytes(read(node + 0x20 + 2 * id).ok_or_else(unavailable)?);
        binding.logical = (entry < UNBOUND).then_some(entry.into());
    }
    Ok(bindings)
}

// The linked-list pointer, short UTF-16 label, length, capacity and ID all
// belong to the same native record. Read each visited record once.
fn action_ids<const N: usize>(
    head: usize,
    mut node: usize,
    labels: [[u8; 6]; N],
    mut sample: impl FnMut(usize) -> Option<[u8; 0x3c]>,
) -> Option<[usize; N]> {
    let mut ids = [usize::MAX; N];
    for _ in 0..256 {
        if node == 0 || node == head {
            break;
        }
        let data = sample(node)?;
        let length = usize::from_le_bytes(data[0x28..0x30].try_into().ok()?);
        let capacity = usize::from_le_bytes(data[0x30..0x38].try_into().ok()?);
        if length == 3 && capacity < 8 {
            for (id, label) in ids.iter_mut().zip(labels.iter()) {
                if *id == usize::MAX && data[0x18..0x1e] == *label {
                    *id = u32::from_le_bytes(data[0x38..0x3c].try_into().ok()?) as usize;
                    if *id > ACTION_LIMIT {
                        return None;
                    }
                }
            }
            if !ids.contains(&usize::MAX) {
                return Some(ids);
            }
        }
        node = usize::from_le_bytes(data[..8].try_into().ok()?);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s9a5_binding_group_uses_one_bounded_list_walk_without_cache() {
        let record = |index: usize| {
            let mut data = [0u8; 0x3c];
            data[..8].copy_from_slice(&(index + 1).to_le_bytes());
            data[0x18..0x1e].copy_from_slice(&[b'I', 0, b'0', 0, b'0' + index as u8, 0]);
            data[0x28] = 3;
            data[0x30] = 7;
            data[0x38] = index as u8;
            data
        };
        let labels = [4, 2, 1, 3].map(|id| [b'I', 0, b'0', 0, b'0' + id, 0]);
        let mut seen = vec![];
        let ids = action_ids(5, 1, labels, |i| {
            seen.push(i);
            Some(record(i))
        });
        assert_eq!(ids, Some([4, 2, 1, 3]));
        assert_eq!(seen, [1, 2, 3, 4]);
        let mut cycle = 0;
        assert_eq!(
            action_ids(5, 1, labels, |_| {
                cycle += 1;
                Some(record(1))
            }),
            None
        );
        assert_eq!(cycle, 256);
        for (field, invalid) in [(0x28, 4), (0x30, 8), (0x38, 0xff)] {
            assert!(action_ids(5, 1, labels, |i| {
                let mut data = record(i);
                if i == 2 {
                    data[field] = invalid;
                }
                Some(data)
            })
            .is_none());
        }
    }
}
