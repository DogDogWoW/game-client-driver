use super::{Binding, ClientLog, Panel, binding, context, read, window_thread};
use driver_dnf::{
    DriverError, DriverResult,
    training_hp::{self, Menu},
};
use serde_json::Value;
pub(crate) const NAME: &str = "s9a5.training_hp";

pub(crate) fn request(
    log: &mut ClientLog,
    roster: Option<Binding>,
    selection: Option<training_hp::Selection>,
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
            menu(base, now.popup)
        };
        apply(base, selection, sample)
    })
}

// The native selector updates the list and current index without dispatching
// selection changed. Publish event 24 once to this panel's verified listener.
fn apply(
    base: usize,
    selection: Option<training_hp::Selection>,
    sample: impl Fn() -> Option<Menu>,
) -> DriverResult<Value> {
    training_hp::request(
        selection,
        sample,
        |control, index| unsafe {
            let select: unsafe extern "system" fn(usize, i32) =
                std::mem::transmute(base + 0x637e540);
            select(control, index as i32);
        },
        |menu| unsafe {
            let publish: unsafe extern "system" fn(usize, &u32, &usize, &usize) =
                std::mem::transmute(base + 0x2763d0);
            publish(menu.listener, &24, &menu.index, &menu.control);
        },
    )
}

fn menu(base: usize, panel: usize) -> Option<Menu> {
    if read(base + 0x637d100)? != *b"\x8b\x81\x60\x07\x00\x00\xc3"
        || read(base + 0x637e54d)? != *b"\x89\x91\x60\x07\x00\x00"
        || read(base + 0x6382aa6)? != *b"\x48\x69\xc0\x70\x04\x00\x00"
        || read(base + 0x637ce8a)? != *b"\x8b\xb0\x24\x04\x00\x00"
        || read(base + 0x4a648a9)? != *b"\x48\x8d\x05\x90\x89\xff\xff"
        || read(base + 0x4a648cc)? != *b"\xba\x18\x00\x00\x00"
        || read(base + 0x637bc70)? != *b"\x41\xb8\x18\x00\x00\x00\x4c\x63\xcd"
        || read(base + 0x2763d0)? != *b"\x4d\x8b\x09\x48\x8b\xc1\x48\x63\x49\x10"
    {
        return None;
    }
    let ptr = |a: usize, o: usize| {
        read(a.checked_add(o)?)
            .map(usize::from_le_bytes)
            .filter(|&v| v >= 0x10000)
    };
    let word = |a: usize, o: usize| read(a.checked_add(o)?).map(i32::from_le_bytes);
    let control = ptr(panel, 0x610)?;
    let list = ptr(control, 0x668)?;
    let events = ptr(control, 0x508)?;
    let listener = ptr(events, 0x58 + 24 * 0x40)?;
    if word(ptr(panel, 0x618)?, 8)? <= 0
        || word(ptr(control, 0x670)?, 8)? <= 0
        || read::<1>(list.checked_add(8)?)? == [0]
        || ptr(listener, 0)? != base + 0x9219768
        || ptr(listener, 8)? != base + 0x4a5d240
        || word(listener, 0x10)? != 0
        || ptr(listener, 0x20)? != panel
        || ptr(base + 0x9219768, 0x10)? != base + 0x2763d0
    {
        return None;
    }
    let start = ptr(list, 0x5f0)?;
    let end = ptr(list, 0x5f8)?;
    let span = end.checked_sub(start)?;
    if span % 0x470 != 0 || !(1..=101).contains(&(span / 0x470)) {
        return None;
    }
    let options = (0..span / 0x470)
        .map(|i| word(start + i * 0x470, 0x424))
        .collect::<Option<Vec<_>>>()?;
    let index = usize::try_from(word(control, 0x760)?).ok()?;
    let [visible, enabled] = read(control.checked_add(0xc0)?)?;
    (index < options.len() && options.iter().all(|n| (0..=100).contains(n))).then_some(Menu {
        control,
        listener,
        index,
        options,
        visible: visible == 1,
        enabled: enabled == 1,
    })
}
