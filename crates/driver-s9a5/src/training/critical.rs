use super::{Binding, ClientLog, Panel, binding, context, read, window_thread};
use driver_dnf::{
    DriverError, DriverResult,
    training_critical::{self, Checkbox},
};
use serde_json::Value;
pub(crate) const NAME: &str = "s9a5.training_critical";

pub(crate) fn request(
    log: &mut ClientLog,
    roster: Option<Binding>,
    selection: Option<bool>,
) -> DriverResult<Value> {
    let stale = || DriverError::new("wrong_scene", "The training panel is not active");
    let (roster, visit) = context(log, roster).map_err(|_| stale())?;
    window_thread::call(move || {
        let base = binding().ok_or_else(stale)?;
        let panel = Panel::active(roster, visit).map_err(|_| stale())?;
        let sample = || {
            let now = Panel::active(roster, visit).ok()?;
            if now.actor != panel.actor || now.popup != panel.popup {
                return None;
            }
            checkbox(base, now.popup)
        };
        apply(base, selection, sample)
    })
}

// Use the same silent setter as the summon panel, then publish the native
// checkbox event once to its verified listener. Never set combat attributes.
fn apply(
    base: usize,
    wanted: Option<bool>,
    sample: impl Fn() -> Option<Checkbox>,
) -> DriverResult<Value> {
    training_critical::request(
        wanted,
        sample,
        |control, checked| unsafe {
            let set: unsafe extern "system" fn(usize, bool) = std::mem::transmute(base + 0x601a620);
            set(control, checked);
        },
        |item| unsafe {
            let publish: unsafe extern "system" fn(usize, &u32, &usize, &usize) =
                std::mem::transmute(base + 0x2763d0);
            publish(
                item.listener,
                &23,
                &usize::from(item.checked),
                &item.control,
            );
        },
    )
}

fn checkbox(base: usize, panel: usize) -> Option<Checkbox> {
    if read(base + 0x4a64ad7)? != *b"\x48\x8b\x8b\x70\x08\x00\x00"
        || read(base + 0x4a64ae3)? != *b"\x48\x8d\x05\xa6\x12\xff\xff"
        || read(base + 0x4a64b06)? != *b"\xba\x17\x00\x00\x00"
        || read(base + 0x4a55dfb)? != *b"\xe8\xa0\x02\x8f\x01"
        || read(base + 0x4a55e12)? != *b"\xba\x07\x00\x00\x00"
        || read(base + 0x6345a02)?
            != *b"\x44\x0f\xb6\x8f\xe8\x0a\x00\x00\x48\x89\x7c\x24\x20\x41\xb8\x17\x00\x00\x00"
        || read(base + 0x63460a0)? != *b"\x0f\xb6\x81\xe8\x0a\x00\x00\xc3"
        || read(base + 0x601a620)? != *b"\x88\x91\xe8\x0a\x00\x00\xc3"
        || read(base + 0x4a5e5b2)? != *b"\xe8\x69\xc0\x5b\x01"
        || read(base + 0x2763d0)? != *b"\x4d\x8b\x09\x48\x8b\xc1\x48\x63\x49\x10"
    {
        return None;
    }
    let ptr = |at: usize, offset: usize| {
        read(at.checked_add(offset)?)
            .map(usize::from_le_bytes)
            .filter(|&p| p >= 0x10000)
    };
    let control = ptr(panel, 0x870)?;
    let owner = ptr(panel, 0x870 + 8)?;
    let listener = ptr(ptr(control, 0x508)?, 0x58 + 23 * 0x40)?;
    if i32::from_le_bytes(read(owner.checked_add(8)?)?) <= 0
        || ptr(control, 0)? != base + 0x9b46de8
        || super::native_name(control.checked_add(0x1a8)?)?.as_str() != "cbMaxCritical"
        || ptr(listener, 0)? != base + 0x9219768
        || ptr(listener, 8)? != base + 0x4a55d90
        || read::<4>(listener.checked_add(0x10)?)? != [0; 4]
        || ptr(listener, 0x20)? != panel
        || ptr(base + 0x9219768, 0x10)? != base + 0x2763d0
    {
        return None;
    }
    let [visible @ 0..=1, enabled @ 0..=1] = read(control.checked_add(0xc0)?)? else {
        return None;
    };
    let [checked @ 0..=1] = read(control.checked_add(0xae8)?)? else {
        return None;
    };
    Some(Checkbox {
        control,
        listener,
        checked: checked == 1,
        visible: visible == 1,
        enabled: enabled == 1,
    })
}
