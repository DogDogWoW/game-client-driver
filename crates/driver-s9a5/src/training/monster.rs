use super::{Binding, ClientLog, Panel, binding, context, read, window_thread};
use driver_dnf::{
    DriverError, DriverResult,
    training_monster::{self, Picker},
};
use serde_json::Value;
pub(crate) const NAME: &str = "s9a5.training_monster";

pub(crate) fn request(
    log: &mut ClientLog,
    roster: Option<Binding>,
    selection: Option<u32>,
) -> DriverResult<Value> {
    let stale = || DriverError::new("wrong_scene", "The training panel is not active");
    let (roster, visit) = context(log, roster).map_err(|_| stale())?;
    window_thread::call(move || {
        let base = binding().ok_or_else(stale)?;
        let panel = Panel::active(roster, visit).map_err(|_| stale())?;
        let current = || {
            let now = Panel::active(roster, visit).ok()?;
            if now.actor != panel.actor || now.popup != panel.popup {
                return None;
            }
            Some(now.popup)
        };
        apply(base, selection, current)
    })
}

fn ptr(address: usize) -> Option<usize> {
    read(address)
        .map(usize::from_le_bytes)
        .filter(|p| *p >= 0x10000)
}
fn apply(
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
    training_monster::request(
        wanted,
        inspect,
        |index| picker(base, current()?, index),
        |ui| unsafe {
            let invoke: unsafe extern "system" fn(usize, &u32, &usize, &usize) =
                std::mem::transmute(base + super::INVOKE);
            invoke(ui.listener, &super::CLICK_BUTTON2, &0, &0);
            Ok(())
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
