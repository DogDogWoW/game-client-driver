use super::read;
use dnf_native::training_monster::{self, Entry, Picker};
use driver_api::{DriverError, DriverResult};
use serde_json::{json, Value};

fn ptr(address: usize) -> Option<usize> {
    read(address)
        .map(usize::from_le_bytes)
        .filter(|p| *p >= 0x10000)
}
pub(crate) fn apply(
    base: usize,
    wanted: Option<u32>,
    current: impl Fn() -> Option<usize>,
) -> DriverResult<Value> {
    let slot = base + 0xc59ce18;
    let model =
        ptr(slot).ok_or_else(|| DriverError::new("stale_node", "No training selection model"))?;
    let inspect = |index: Option<u32>| {
        if current().is_none()
            || ptr(slot)? != model
            || read(base + 0x4a5d3f2)?
                != *b"\x4c\x8b\x81\xe0\x00\x00\x00\x4c\x63\x89\x80\x01\x00\x00"
            || read(base + 0x4a5d400)? != *b"\x48\x8b\x89\xe8\x00\x00\x00"
            || read(base + 0x4a5d42e)? != *b"\x4d\x69\xf1\x98\x00\x00\x00"
            || read(base + 0x4a5e254)? != *b"\x41\x8b\x46\x4c"
            || read(base + 0x4a4af84)?
                != *b"\x42\x80\xbc\x10\x80\x00\x00\x00\x00\x42\x0f\xb6\xbc\x10\x81\x00\x00\x00"
            || read(base + 0x4a61c41)? != *b"\x48\x8b\x05\xd0\xb1\xb3\x07\x8b\xb0\x80\x01\x00\x00"
        {
            return None;
        }
        let start = ptr(model.checked_add(0xe0)?)?;
        let end = ptr(model.checked_add(0xe8)?)?;
        let selected = u32::from_le_bytes(read(model.checked_add(0x180)?)?);
        training_monster::entry(
            start,
            end,
            index.unwrap_or(selected),
            read,
            super::native_name,
        )
    };
    select(
        wanted,
        inspect,
        |id| {
            let start = ptr(model.checked_add(0xe0)?)?;
            let end = ptr(model.checked_add(0xe8)?)?;
            let span = end.checked_sub(start)?;
            if span % 0x98 != 0 || !(1..=1024).contains(&(span / 0x98)) {
                return None;
            }
            // Snapshot the bounded flat list once instead of a process read
            // per row. Re-resolve after open, as the native model may change.
            let mut rows = vec![0; span];
            if !crate::native::read_into(start, &mut rows) {
                return None;
            }
            unique_index(id, span / 0x98, |index| {
                let offset = index * 0x98 + 0x4c;
                Some(u32::from_le_bytes(
                    rows[offset..offset + 4].try_into().ok()?,
                ))
            })
        },
        |index| picker(base, current()?, index),
        |ui| unsafe {
            let invoke: unsafe extern "system" fn(usize, &u32, &usize, &usize) =
                std::mem::transmute(base + super::INVOKE);
            invoke(ui.listener, &super::CLICK_BUTTON2, &0, &0);
        },
        |index| unsafe {
            // The bound tree handler consumes only the entry index at +08 and
            // header flag at +20. Only confirmed leaves are dispatched.
            let event = [0usize, index as usize, 0, 0, 0];
            let select: unsafe extern "system" fn(&[usize; 5]) =
                std::mem::transmute(base + 0x4a54ca0);
            select(&event);
        },
    )
}

// Resolve only live, unique rows. The native flat model and the visible
// picker must agree on the same unlocked, selectable leaf before and after open.
fn unique_index(id: u32, rows: usize, at: impl Fn(usize) -> Option<u32>) -> Option<u32> {
    if id == 0 || !(1..=1024).contains(&rows) {
        return None;
    }
    let mut found = None;
    for i in 0..rows {
        if at(i)? == id && found.replace(i as u32).is_some() {
            return None;
        }
    }
    found
}

fn select(
    wanted: Option<u32>,
    read: impl Fn(Option<u32>) -> Option<Entry>,
    resolve: impl Fn(u32) -> Option<u32>,
    picker: impl Fn(u32) -> Option<Picker>,
    open: impl FnOnce(&Picker),
    choose: impl FnOnce(u32),
) -> DriverResult<Value> {
    let stale = super::stale;
    let unknown = || {
        DriverError::new(
            "OUTCOME_UNKNOWN",
            "Read back the original monster selection",
        )
    };
    let mut current = read(None).ok_or_else(stale)?;
    let mut changed = false;
    if let Some(id) = wanted.filter(|&id| id != current.id) {
        let index = resolve(id).ok_or_else(stale)?;
        let ready = |item: &Entry| !item.locked && item.flags == Some(false);
        let target = read(Some(index))
            .filter(|item| item.index == index && item.id == id && ready(item))
            .ok_or_else(stale)?;
        let mut ui = picker(index).ok_or_else(stale)?;
        if !ready(&current) || ui.open || read(None).as_ref() != Some(&current) {
            return Err(stale());
        }
        open(&ui);
        ui.open = true;
        if picker(index).as_ref() != Some(&ui)
            || resolve(id) != Some(index)
            || read(None).as_ref() != Some(&current)
            || read(Some(index)).as_ref() != Some(&target)
        {
            return Err(unknown());
        }
        choose(index);
        current = read(None)
            .filter(|item| *item == target)
            .ok_or_else(unknown)?;
        ui.open = false;
        if picker(index).as_ref() != Some(&ui) {
            return Err(unknown());
        }
        changed = true;
    }
    Ok(
        json!({"index":current.index,"monsterId":current.id,"monsterName":current.name,
        "locked":current.locked,"changed":changed,"aiOff":current.flags,
        "procActionOff":current.flags,"active":null}),
    )
}

fn picker(base: usize, panel: usize, index: u32) -> Option<Picker> {
    if read(base + 0x4a6470e)? != *b"\x48\x8b\x8b\x30\x07\x00\x00"
        || read(base + 0x4a6471a)? != *b"\x48\x8d\x05\xbf\x2b\xff\xff"
        || read(base + 0x4a63b6c)? != *b"\x4c\x8d\x05\x2d\x11\xff\xff\xba\x01\x00\x00\x00"
        || read(base + 0x6408dc4)? != *b"\x48\x8b\x87\xd0\x05\x00\x00\x4c\x89\x40\x08"
        || read(base + 0x6407834)? != *b"\x48\x8b\x81\xd0\x05\x00\x00\x4c\x8b\x40\x60"
        || read(base + 0x640853f)? != *b"\x0f\xb6\x08\x88\x4d\x07"
        || read(base + 0x640860d)? != *b"\xff\x53\x08"
        || read(base + 0x4a54d3f)? != *b"\x80\x7e\x20\x00"
        || read(base + 0x4a54db2)? != *b"\x4c\x8b\x4e\x08"
        || read(base + 0x4a54e11)? != *b"\xe9\xca\x3d\x01\x00"
        || read(base + 0x4a68bef)? != *b"\x89\x91\x80\x01\x00\x00"
        || read(base + 0x2763d0)? != *b"\x4d\x8b\x09\x48\x8b\xc1\x48\x63\x49\x10"
    {
        return None;
    }
    let control = |offset: usize| {
        let slot = panel.checked_add(offset)?;
        let owner = ptr(slot.checked_add(8)?)?;
        if i32::from_le_bytes(read(owner.checked_add(8)?)?) <= 0 {
            return None;
        }
        ptr(slot)
    };
    let button = control(0x730)?;
    let container = control(0x9e0)?;
    let tree = control(0x9f0)?;
    let events = ptr(button.checked_add(0x508)?)?;
    let listener = ptr(events.checked_add(0x58 + 13 * 0x40)?)?;
    let data = ptr(tree.checked_add(0x5d0)?)?;
    if ptr(button)? != base + super::BUTTON_TABLE
        || super::native_name(button.checked_add(0x1a8)?)?.as_str() != "btnSelectMonster"
        || read::<2>(button.checked_add(0xc0)?)? != [1, 1]
        || ptr(listener)? != base + 0x9219768
        || ptr(listener.checked_add(8)?)? != base + 0x4a572e0
        || read::<4>(listener.checked_add(0x10)?)? != [0; 4]
        || ptr(listener.checked_add(0x20)?)? != panel
        || ptr(data.checked_add(8)?)? != base + 0x4a54ca0
    {
        return None;
    }
    let [open @ 0..=1] = read(container.checked_add(0xc0)?)? else {
        return None;
    };
    let leaf = training_monster::leaf(
        data,
        index,
        |p| read(p).map(usize::from_le_bytes),
        |p| Some(read::<1>(p)?[0]),
    )?;
    Some(Picker {
        button,
        listener,
        tree,
        leaf,
        open: open == 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn training_picker_matches_live_identity_and_preserves_a_partial_open() {
        assert_eq!(unique_index(81, 3, |i| Some([9, 81, 90][i])), Some(1));
        assert_eq!(unique_index(81, 3, |i| Some([81, 1, 81][i])), None);
        assert_eq!(unique_index(9, 3, |i| (i != 1).then_some(9)), None);
        assert_eq!(unique_index(9, 1025, |_| unreachable!()), None);
        let selected = Cell::new(0);
        let open = Cell::new(false);
        let read = |index: Option<u32>| {
            let index = index.unwrap_or(selected.get());
            Some(Entry {
                index,
                id: 400 + index,
                name: index.to_string(),
                locked: false,
                flags: Some(false),
            })
        };
        let run = |wanted, rebind| {
            select(
                wanted,
                read,
                |_| Some(5),
                |_| {
                    Some(Picker {
                        button: 1,
                        listener: 2,
                        tree: 3,
                        leaf: if rebind && open.get() { 7 } else { 4 },
                        open: open.get(),
                    })
                },
                |_| open.set(true),
                |i| {
                    selected.set(i);
                    open.set(false);
                },
            )
        };
        assert_eq!(run(None, false).unwrap()["changed"], false);
        assert!(!open.get());
        assert_eq!(run(Some(405), true).unwrap_err().code, "OUTCOME_UNKNOWN");
        assert!(open.get());
        assert_eq!(selected.get(), 0);
        open.set(false);
        assert_eq!(run(Some(405), false).unwrap()["monsterId"], 405);
    }
}
