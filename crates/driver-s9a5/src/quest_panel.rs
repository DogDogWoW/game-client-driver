use crate::{
    game_menu::{active_popup, popup_binding, popup_range},
    native::{pointer, read},
    roster::{reference, Binding},
    window_thread,
};
use driver_api::{DriverError, DriverResult};
use serde_json::{json, Value};

const DIALOGUE: usize = 1003;
const DIALOGUE_TABLE: usize = 0x9AA_A1E8;
const UPDATE: usize = 0x5E0_5190;
const CONTROL_PRESSED: usize = 0xC08_C2A0;
const CONTROL_CLICKED: usize = 0xC08_C2B8;
const BOOK_POPUP: usize = 122;
const BOOK_TABLE: usize = 0x82B_B2E0;
const OPEN_BOOK: usize = 0x5B2_3960;
const UPDATE_BOOK_LIST: usize = 0x640_8020;
const BOOK_LISTENER_TABLE: usize = 0x82B_B628;
const BOOK_LISTENER: usize = 0xF5_77A0;
const COMPLETE_BOOK_QUEST: usize = 0xF4_F060;
const BOOK_BUTTON_TABLE: usize = 0x9B4_BEB8;
const SELECT_BOOK_TAB: usize = 0xF5_E440;
const BOOK_TAB_CALLBACK: usize = 0xF5_5F80;

#[derive(Clone, Copy)]
pub(crate) enum Decision {
    Accept,
    Complete,
}

struct Dialogue {
    address: usize,
    quest_id: Option<u16>,
    mode: u32,
    accept: Option<u32>,
    complete: Option<u32>,
}

impl Dialogue {
    fn window_ref(&self, epoch: u64) -> String {
        reference(
            "dialogue",
            epoch,
            (
                self.address,
                self.quest_id,
                self.mode,
                self.accept,
                self.complete,
            ),
        )
    }

    fn snapshot(&self, epoch: u64) -> Value {
        json!({"questId":self.quest_id,"mode":self.mode,"windowRef":self.window_ref(epoch),
            "canAccept":self.accept.is_some(),"canComplete":self.complete.is_some()})
    }
}

fn layout() -> Option<usize> {
    let base = popup_binding()?;
    (pointer(base + DIALOGUE_TABLE + 0x10)? == base + UPDATE
        && read(base + UPDATE)? == *b"\x48\x8b\xc4\x55\x41\x54\x41\x55\x41\x56\x41\x57"
        && read(base + 0x5E0_5802)? == *b"\x48\x8b\x8e\xd8\x06\x00\x00"
        && read(base + 0x5E0_5EE6)? == *b"\x48\x8b\x8e\xc8\x06\x00\x00"
        && read(base + 0x636_8F52)? == *b"\x39\x05\x60\x33\xd2\x05")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    layout().is_some()
}

fn not_loaded() -> DriverError {
    DriverError::new(
        "not_loaded",
        "The native S9A5 quest dialogue is unavailable",
    )
}

fn u32_at(address: usize) -> Option<u32> {
    read(address).map(u32::from_le_bytes)
}

fn quest_id(address: usize) -> Option<u16> {
    quest_object_id(pointer(address)?)
}

fn quest_object_id(quest: usize) -> Option<u16> {
    u32_at(quest)
        .and_then(|id| u16::try_from(id).ok())
        .filter(|&id| id != 0)
}

fn control_id(dialogue: usize, offset: usize) -> Option<u32> {
    visible_control_id(pointer(dialogue + offset)?)
}

fn visible_control_id(control: usize) -> Option<u32> {
    let [visible, enabled] = read(control + 0xc0)?;
    if visible == 0 || enabled == 0 {
        return None;
    }
    u32_at(control + 0x258).filter(|&id| id != u32::MAX)
}

fn dialogues(base: usize) -> Option<Vec<Dialogue>> {
    let (begin, end) = popup_range(base, DIALOGUE)?;
    let size = end.checked_sub(begin)?;
    if size % 8 != 0 || size > 16 * 8 {
        return None;
    }
    let mut result = Vec::new();
    for slot in (begin..end).step_by(8) {
        let address = pointer(slot)?;
        if pointer(address)? != base + DIALOGUE_TABLE {
            return None;
        }
        result.push(Dialogue {
            address,
            quest_id: quest_id(address + 0x5c0),
            mode: u32_at(address + 0xaec)?,
            accept: control_id(address, 0x6d8),
            complete: control_id(address, 0x6c8).or_else(|| control_id(address, 0x1230)),
        });
    }
    Some(result)
}

struct BookRow {
    id: u16,
    quest: usize,
    control: u32,
}

fn book_rows(base: usize, book: usize) -> Option<(usize, Vec<BookRow>)> {
    let list = pointer(pointer(book + 0x2508)? + 0x5d0)?;
    // These callbacks are installed by the quest book when it builds the list for the active tab.
    if !matches!(pointer(list + 8)?.checked_sub(base)?, 0xF4_EF20 | 0xF5_D860) {
        return None;
    }
    let count = u32_at(list + 0x3c)? as usize;
    if count > 128 {
        return None;
    }
    let mut rows = Vec::new();
    if count > 0 {
        let nodes = pointer(list + 0x90)?;
        let buttons = pointer(list + 0x98)?;
        for index in 0..count {
            // The native click reader pairs these visible nodes and controls by the same index.
            if let Some(row) = (|| {
                let quest = pointer(pointer(nodes + index * 8)? + 0x48)?;
                Some(BookRow {
                    id: quest_object_id(quest)?,
                    quest,
                    control: visible_control_id(pointer(buttons + index * 16)?)?,
                })
            })() {
                rows.push(row);
            }
        }
    }
    Some((list, rows))
}

fn feed_control_event(slot: usize, control: u32, callback: impl FnOnce()) -> DriverResult<()> {
    let previous = u32_at(slot).ok_or_else(not_loaded)?;
    let state = slot as *mut u32;
    unsafe { state.write(control) };
    callback();
    unsafe { state.write(previous) };
    check_restored(previous, u32_at(slot))
}

fn check_restored(previous: u32, restored: Option<u32>) -> DriverResult<()> {
    if restored != Some(previous) {
        return Err(crate::modules::unknown(
            "The quest control was dispatched but restoration was not confirmed",
        ));
    }
    Ok(())
}

fn active_book(base: usize) -> Option<usize> {
    // The native popup manager considers its live kind bucket the authority for open windows.
    active_popup(base, BOOK_POPUP, BOOK_TABLE)
}

fn book_tabs(base: usize, book: usize) -> Option<Vec<u8>> {
    let tabs = pointer(book + 0x938)?;
    let state = pointer(tabs + 0x5e8)?;
    if pointer(state + 8)? != base + BOOK_TAB_CALLBACK
        || pointer(state + 0x70)? != book
        || read::<2>(tabs + 0xc0)? != [1, 1]
    {
        return None;
    }
    let start = pointer(state + 0x80)?;
    let size = pointer(state + 0x88)?.checked_sub(start)?;
    if size % 16 != 0 || size > 7 * 16 {
        return None;
    }
    Some(
        (0..size / 16)
            .take(6)
            .filter_map(|index| {
                let control = pointer(start + index * 16)?;
                let owner = pointer(start + index * 16 + 8)?;
                (u32_at(owner + 8)? != 0 && read::<2>(control + 0xc0)? == [1, 1])
                    .then_some(index as u8)
            })
            .collect(),
    )
}

fn book_button(base: usize, book: usize, button: Decision) -> Option<u32> {
    let slot = book
        + match button {
            Decision::Accept => 0x2608,
            Decision::Complete => 0x2618,
        };
    let widget = pointer(slot)?;
    let owner = pointer(slot + 8)?;
    if pointer(widget)? != base + BOOK_BUTTON_TABLE || u32_at(owner + 8)? == 0 {
        return None;
    }
    visible_control_id(widget)
}

fn click_book(base: usize, book: usize, quest: u16, decision: Decision) -> DriverResult<Value> {
    let stale = || {
        DriverError::new(
            "stale_context",
            "The expected S9A5 quest book button is not active",
        )
    };
    if quest_id(book + 0x848) != Some(quest) {
        return Err(stale());
    }
    let id = book_button(base, book, decision).ok_or_else(stale)?;
    if matches!(decision, Decision::Complete) {
        if read(base + COMPLETE_BOOK_QUEST)
            != Some(*b"\x48\x8b\xc4\x55\x48\x8b\xec\x48\x83\xec\x70")
            || read(base + 0xF5_7B63) != Some(*b"\x49\x8b\xcc\xe8\xf5\x74\xff\xff")
        {
            return Err(not_loaded());
        }
        // This is the callback for the selected book's visible Complete button.
        let complete: unsafe extern "system" fn(usize) =
            unsafe { std::mem::transmute(base + COMPLETE_BOOK_QUEST) };
        unsafe { complete(book) };
        return Ok(json!({"questId":quest,"dispatched":true}));
    }
    let listener = book + 0x4e8;
    if pointer(listener) != Some(base + BOOK_LISTENER_TABLE)
        || pointer(base + BOOK_LISTENER_TABLE) != Some(base + BOOK_LISTENER)
        || read(base + BOOK_LISTENER)
            != Some(*b"\x4c\x89\x4c\x24\x20\x44\x89\x44\x24\x18\x89\x54\x24\x10")
    {
        return Err(not_loaded());
    }
    let dispatch: unsafe extern "system" fn(usize, u32, u32, usize, usize) =
        unsafe { std::mem::transmute(base + BOOK_LISTENER) };
    // The book's listener resolves this real widget and runs the current quest's normal action.
    unsafe { dispatch(listener, id, 13, 0, 0) };
    Ok(json!({"questId":quest,"dispatched":true}))
}

fn book_base(binding: Binding) -> DriverResult<usize> {
    let base = layout()
        .filter(|_| binding.scene() == Some("town"))
        .ok_or_else(not_loaded)?;
    if read(base + OPEN_BOOK) != Some(*b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x63\xfa")
        || read(base + UPDATE_BOOK_LIST)
            != Some(*b"\x48\x89\x5c\x24\x10\x48\x89\x74\x24\x18\x48\x89\x7c\x24\x20")
        || read(base + 0x636_8D52) != Some(*b"\x39\x05\x48\x35\xd2\x05")
        || read(base + SELECT_BOOK_TAB)
            != Some(*b"\x48\x8b\x89\x38\x09\x00\x00\xe9\xe4\x54\x45\x05")
    {
        return Err(not_loaded());
    }
    Ok(base)
}

fn unique_row(rows: &[BookRow], id: u16) -> Option<&BookRow> {
    let mut matching = rows.iter().filter(|row| row.id == id);
    // The same object can occur under several chapter headings.
    matching
        .next()
        .filter(|first| matching.all(|row| row.quest == first.quest))
}

fn book_ref(book: usize, epoch: u64) -> String {
    reference(
        "book",
        epoch,
        (book, u32_at(book + 0x7d0), pointer(book + 0x848)),
    )
}

fn book_snapshot(base: usize, epoch: u64) -> DriverResult<Value> {
    let (first, end) = popup_range(base, BOOK_POPUP).ok_or_else(not_loaded)?;
    if first == end {
        return Ok(json!({"open":false,"windowRef":null}));
    }
    let book = active_book(base).ok_or_else(not_loaded)?;
    let ids = book_rows(base, book).map(|(_, rows)| {
        let mut ids = Vec::new();
        for row in rows {
            if !ids.contains(&row.id) {
                ids.push(row.id);
            }
        }
        ids
    });
    let selected = quest_id(book + 0x848);
    let mut value = json!({
        "open":true,"windowRef":book_ref(book,epoch),
        "selectedQuestId":selected,"questIds":ids,"visibleTabs":book_tabs(base,book),
        "canAccept":selected.is_some() && book_button(base,book,Decision::Accept).is_some(),
        "canComplete":selected.is_some() && book_button(base,book,Decision::Complete).is_some()
    });
    if let Some(page) = u32_at(book + 0x7d0).filter(|v| *v < 6) {
        value["page"] = json!(page);
    }
    Ok(value)
}

pub(crate) fn book(binding: Binding, epoch: u64) -> DriverResult<Value> {
    window_thread::call(move || book_snapshot(book_base(binding)?, epoch))
}

fn after_dispatch(verified: bool) -> DriverResult<Value> {
    if !verified {
        return Err(DriverError::new(
            "OUTCOME_UNKNOWN",
            "Quest book control was invoked but the new selection is unconfirmed",
        ));
    }
    Ok(json!({"dispatched":true}))
}

pub(crate) fn open(binding: Binding) -> DriverResult<Value> {
    window_thread::call(move || {
        let base = book_base(binding)?;
        let (first, end) = popup_range(base, BOOK_POPUP).ok_or_else(not_loaded)?;
        if first != end {
            active_book(base).ok_or_else(not_loaded)?;
            return Ok(json!({"dispatched":false,"alreadyOpen":true}));
        }
        let manager = pointer(base + 0xC5B_7D70).ok_or_else(not_loaded)?;
        let show: unsafe extern "system" fn(usize, u32) -> usize =
            unsafe { std::mem::transmute(base + OPEN_BOOK) };
        unsafe { show(manager, 0) };
        after_dispatch(active_book(base).is_some())
    })
}

fn with_book(
    binding: Binding,
    epoch: u64,
    expected: String,
    write: impl FnOnce(usize, usize) -> DriverResult<Value> + Send + 'static,
) -> DriverResult<Value> {
    window_thread::call(move || {
        let base = book_base(binding)?;
        let book = active_book(base)
            .filter(|&book| book_ref(book, epoch) == expected)
            .ok_or_else(|| DriverError::new("stale_context", "The quest book changed"))?;
        write(base, book)
    })
}

pub(crate) fn select_page(
    binding: Binding,
    epoch: u64,
    expected: String,
    page: u8,
    tab: u8,
) -> DriverResult<Value> {
    with_book(binding, epoch, expected, move |base, book| {
        if u32_at(book + 0x7d0) != Some(u32::from(page))
            || !book_tabs(base, book).is_some_and(|tabs| tabs.contains(&tab))
        {
            return Err(DriverError::new(
                "stale_context",
                "The requested page is not visible on the current book",
            ));
        }
        if tab == page {
            return Ok(json!({"dispatched":false,"alreadySelected":true}));
        }
        let select: unsafe extern "system" fn(usize, u32) =
            unsafe { std::mem::transmute(base + SELECT_BOOK_TAB) };
        unsafe { select(book, u32::from(tab)) };
        after_dispatch(
            active_book(base) == Some(book) && u32_at(book + 0x7d0) == Some(u32::from(tab)),
        )
    })
}

pub(crate) fn select(
    binding: Binding,
    epoch: u64,
    expected: String,
    page: u8,
    id: u16,
) -> DriverResult<Value> {
    with_book(binding, epoch, expected, move |base, book| {
        if u32_at(book + 0x7d0) != Some(u32::from(page)) {
            return Err(DriverError::new(
                "stale_context",
                "The quest book page changed",
            ));
        }
        let stale = || {
            DriverError::new(
                "stale_context",
                "The requested S9A5 quest is not a unique visible quest in the quest book",
            )
        };
        let (list, rows) = book_rows(base, book).ok_or_else(stale)?;
        let row = unique_row(&rows, id).ok_or_else(stale)?;
        let update: unsafe extern "system" fn(usize) =
            unsafe { std::mem::transmute(base + UPDATE_BOOK_LIST) };
        feed_control_event(base + CONTROL_PRESSED, row.control, || unsafe {
            update(list)
        })?;
        after_dispatch(active_book(base) == Some(book) && quest_id(book + 0x848) == Some(id))
    })
}

pub(crate) fn submit_book(
    binding: Binding,
    epoch: u64,
    expected: String,
    id: u16,
    decision: Decision,
) -> DriverResult<Value> {
    with_book(binding, epoch, expected, move |base, book| {
        click_book(base, book, id, decision)
    })
}

fn dialogue_base(binding: Binding) -> DriverResult<usize> {
    layout()
        .filter(|_| matches!(binding.scene(), Some("town" | "dungeon_loading")))
        .ok_or_else(not_loaded)
}

pub(crate) fn dialogue(binding: Binding, epoch: u64) -> DriverResult<Value> {
    window_thread::call(move || {
        let rows = dialogues(dialogue_base(binding)?).ok_or_else(not_loaded)?;
        let entries = rows
            .iter()
            .map(|row| row.snapshot(epoch))
            .collect::<Vec<_>>();
        let mut value = if entries.len() == 1 {
            entries[0].clone()
        } else {
            json!({})
        };
        value["open"] = json!(!entries.is_empty());
        value["dialogues"] = Value::Array(entries);
        Ok(value)
    })
}

fn unique_dialogue(
    rows: &[Dialogue],
    epoch: u64,
    expected: &str,
    id: u16,
    decision: Decision,
) -> DriverResult<(usize, u32)> {
    let mut matching = rows.iter().filter_map(|dialogue| {
        if dialogue.quest_id != Some(id) {
            return None;
        }
        let control = match decision {
            Decision::Accept => dialogue.accept,
            Decision::Complete => dialogue.complete,
        }?;
        Some((dialogue, control))
    });
    matching
        .next()
        .filter(|(dialogue, _)| matching.next().is_none() && dialogue.window_ref(epoch) == expected)
        .map(|(dialogue, control)| (dialogue.address, control))
        .ok_or_else(|| {
            DriverError::new(
                "stale_context",
                "The expected quest dialogue is absent, stale or ambiguous",
            )
        })
}

pub(crate) fn submit_dialogue(
    binding: Binding,
    epoch: u64,
    expected: String,
    id: u16,
    decision: Decision,
) -> DriverResult<Value> {
    window_thread::call(move || {
        let base = dialogue_base(binding)?;
        let rows = dialogues(base).ok_or_else(not_loaded)?;
        let (address, control) = unique_dialogue(&rows, epoch, &expected, id, decision)?;
        let slot = match decision {
            Decision::Accept if read(address + 0xb7e) == Some([1]) => CONTROL_PRESSED,
            _ => CONTROL_CLICKED,
        };
        let update: unsafe extern "system" fn(usize) =
            unsafe { std::mem::transmute(base + UPDATE) };
        feed_control_event(base + slot, control, || unsafe { update(address) })?;
        Ok(json!({"questId":id,"dispatched":true}))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn s9a5_quest_button_restores_once_and_lost_readback_is_unknown() {
        let mut control = 19u32;
        let address = std::ptr::addr_of_mut!(control) as usize;
        let mut seen = Vec::new();
        feed_control_event(address, 8, || seen.push(u32_at(address))).unwrap();
        assert_eq!(seen, vec![Some(8)]);
        assert_eq!(control, 19);
        for sample in [None, Some(8)] {
            assert_eq!(
                check_restored(19, sample).unwrap_err().code,
                "OUTCOME_UNKNOWN"
            );
        }
    }

    #[test]
    fn s9a5_book_checks_object_identity_and_post_dispatch_evidence() {
        let row = |quest| BookRow {
            id: 8,
            quest,
            control: 5,
        };
        assert!(unique_row(&[row(1), row(1)], 8).is_some());
        assert!(unique_row(&[row(1), row(2)], 8).is_none());
        assert!(unique_row(&[row(1)], 9).is_none());
        assert_eq!(after_dispatch(false).unwrap_err().code, "OUTCOME_UNKNOWN");
        assert_eq!(after_dispatch(true).unwrap()["dispatched"], true);
    }

    #[test]
    fn s9a5_dialogue_refuses_ambiguous_changed_or_missing_controls() {
        let row = |address| Dialogue {
            address,
            quest_id: Some(8),
            mode: 2,
            accept: Some(9),
            complete: None,
        };
        let expected = row(1).window_ref(7);
        assert_eq!(
            unique_dialogue(&[row(1)], 7, &expected, 8, Decision::Accept).unwrap(),
            (1, 9)
        );
        assert!(unique_dialogue(&[row(1), row(2)], 7, &expected, 8, Decision::Accept).is_err());
        assert!(unique_dialogue(&[row(1)], 8, &expected, 8, Decision::Accept).is_err());
        assert!(unique_dialogue(&[row(1)], 7, &expected, 8, Decision::Complete).is_err());
        assert!(unique_dialogue(&[row(1)], 7, &expected, 9, Decision::Accept).is_err());
    }
}
