use crate::{
    game_menu::{active_popup, popup_binding},
    native::{pointer, read},
};
use driver_api::{DriverError, DriverResult};

pub(crate) const POPUP: usize = 2768;
pub(crate) const PURPOSE: u32 = 0x13;
pub(crate) const TABLE: usize = 0x824_E3A8;
const BUTTON_TABLE: usize = 0x9B4_BEB8;
const WRAPPER_TABLE: usize = 0x824_E848;
const WRAPPER_CALL: usize = 0xBE_DB30;
const LEARN_TABLE: usize = 0x92C_CCA0;
const LEARN_CALL: usize = 0x4E4_D280;
const ACQUIRE_BUTTON: usize = 0x633_4E50;
const DISPATCH_EVENT: usize = 0x633_9AD0;
const RELEASE_REF: usize = 0x1D_D950;
const CLICK: u32 = 13;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Dialog {
    popup: usize,
    button: usize,
    source: [usize; 2],
    events: usize,
    wrapper: usize,
    business: usize,
}

fn word(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

impl Dialog {
    pub(crate) fn active(base: usize) -> Option<Self> {
        let popup = active_popup(base, POPUP, TABLE)?;
        if word(popup + 0x538)? != PURPOSE
            || word(popup + 0x568)? != 2
            || word(popup + 0x5a0)? != 0xe
        {
            return None;
        }
        let controls = pointer(pointer(popup + 0x4f8)? + 0x40)?;
        let head = pointer(controls + 0xd8)?;
        let node = named_ok(head)?;
        let button = pointer(node + 0x38)?;
        let owner = pointer(node + 0x40)?;
        let source = [pointer(button + 0x178)?, pointer(button + 0x180)?];
        if pointer(button)? != base + BUTTON_TABLE
            || read::<2>(button + 0xc0)? != [1, 1]
            || source != [pointer(popup + 0xc0)?, pointer(popup + 0xc8)?]
            || word(owner + 8)? == 0
            || word(source[1] + 8)? == 0
        {
            return None;
        }
        let events = pointer(button + 0x508)?;
        let wrapper = pointer(events + 0x58 + CLICK as usize * 0x40)?;
        let business = pointer(wrapper + 0x40)?;
        if pointer(wrapper)? != base + WRAPPER_TABLE
            || pointer(base + WRAPPER_TABLE + 0x10)? != base + WRAPPER_CALL
            || pointer(wrapper + 0x48)? != popup
            || word(wrapper + 0x54)? != PURPOSE
            || pointer(business)? != base + LEARN_TABLE
            || pointer(base + LEARN_TABLE + 0x10)? != base + LEARN_CALL
        {
            return None;
        }
        Some(Self {
            popup,
            button,
            source,
            events,
            wrapper,
            business,
        })
    }

    pub(crate) fn dispatch(self) -> DriverResult<()> {
        let base = popup_binding().ok_or_else(stale)?;
        if Self::active(base) != Some(self)
            || read(base + ACQUIRE_BUTTON)
                != Some(*b"\x48\x8b\x81\x80\x01\x00\x00\x4c\x8b\xc9\x48\x85")
            || read(base + DISPATCH_EVENT)
                != Some(*b"\x4c\x8b\xdc\x53\x56\x57\x48\x81\xec\xa0\x00\x00")
            || read(base + RELEASE_REF) != Some(*b"\x40\x53\x48\x83\xec\x20\x48\x8b\x59\x08")
        {
            return Err(stale());
        }
        let acquire: unsafe extern "system" fn(usize, *mut [usize; 2]) -> usize =
            unsafe { std::mem::transmute(base + ACQUIRE_BUTTON) };
        let release: unsafe extern "system" fn(*mut [usize; 2]) =
            unsafe { std::mem::transmute(base + RELEASE_REF) };
        let dispatch: unsafe extern "system" fn(usize, *mut [usize; 2], u32, usize, usize) =
            unsafe { std::mem::transmute(base + DISPATCH_EVENT) };
        let mut acquired = [0; 2];
        unsafe { acquire(self.button, &mut acquired) };
        if acquired != self.source {
            unsafe { release(&mut acquired) };
            return Err(stale());
        }
        // The native dispatcher clones the registered handler and consumes the button reference.
        unsafe { dispatch(self.events, &mut acquired, CLICK, 0, 0) };
        Ok(())
    }
}

fn named_ok(head: usize) -> Option<usize> {
    const NAME: &[u8; 22] = b"o\x00k\x00C\x00a\x00n\x00c\x00e\x00l\x00_\x00o\x00k\x00";
    let mut node = pointer(head)?;
    for _ in 0..128 {
        if node == head {
            return None;
        }
        let length = usize::from_le_bytes(read(node + 0x28)?);
        let capacity = usize::from_le_bytes(read(node + 0x30)?);
        if length == 11 && capacity >= length && read(pointer(node + 0x18)?)? == *NAME {
            return Some(node);
        }
        node = pointer(node)?;
    }
    None
}

pub(crate) fn stale() -> DriverError {
    DriverError::new(
        "stale_node",
        "Refresh the original S9A5 skill learning confirmation",
    )
}
