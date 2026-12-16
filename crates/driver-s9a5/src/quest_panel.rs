use crate::{
    game_menu::{active_popup, popup_binding, popup_range},
    native::{pointer, read},
    roster::Binding,
    window_thread,
};
use driver_dnf::{ApiVersion, DriverError, DriverResult, Extension};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) const READ: &str = "s9a5.quest_dialogue";
pub(crate) const CLICK: &str = "s9a5.click_quest_dialogue";
pub(crate) const BOOK: &str = "s9a5.quest_book";
pub(crate) const CLICK_BOOK: &str = "s9a5.click_quest_book";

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

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Button {
    Accept,
    Complete,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Click {
    quest_id: u16,
    button: Button,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BookRequest {
    #[serde(default)]
    open: bool,
    select_quest_id: Option<u16>,
    select_tab: Option<u8>,
}

struct Dialogue {
    address: usize,
    quest_id: Option<u16>,
    mode: u32,
    accept: Option<u32>,
    complete: Option<u32>,
}

impl Dialogue {
    fn snapshot(&self) -> Value {
        json!({"questId":self.quest_id,"mode":self.mode,"accept":self.accept.is_some(),
            "complete":self.complete.is_some()})
    }
}

pub(crate) fn extensions() -> [Extension; 4] {
    let click = |name: &str| Extension {
        name: name.into(),
        version: ApiVersion::V1,
        params: json!({"type":"object","additionalProperties":false,"required":["questId","button"],
            "properties":{"questId":{"type":"integer","minimum":1,"maximum":65535},
                "button":{"enum":["accept","complete"]}}}),
        result: json!({"type":"object","required":["questId","status"]}),
    };
    [
        Extension {
            name: READ.into(),
            version: ApiVersion::V1,
            params: json!({"type":"object","additionalProperties":false}),
            result: json!({"type":"object","required":["dialogues"]}),
        },
        click(CLICK),
        Extension {
            name: BOOK.into(),
            version: ApiVersion::V1,
            params: json!({"type":"object","additionalProperties":false,"properties":{
                "open":{"type":"boolean"},"selectQuestId":{"type":"integer","minimum":1,"maximum":65535},
                "selectTab":{"type":"integer","minimum":0,"maximum":5}}}),
            result: json!({"type":"object","required":["open","selectedQuestId","visibleQuestIds","activeTab","visibleTabs"]}),
        },
        click(CLICK_BOOK),
    ]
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
    DriverError::new("not_loaded", "The native S9A5 quest dialogue is unavailable")
}

fn invalid() -> DriverError {
    DriverError::new("invalid_params", "Invalid S9A5 quest dialogue parameters")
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

fn book_button(base: usize, book: usize, button: Button) -> Option<u32> {
    let slot = book
        + match button {
            Button::Accept => 0x2608,
            Button::Complete => 0x2618,
        };
    let widget = pointer(slot)?;
    let owner = pointer(slot + 8)?;
    if pointer(widget)? != base + BOOK_BUTTON_TABLE || u32_at(owner + 8)? == 0 {
        return None;
    }
    visible_control_id(widget)
}

fn click_book(base: usize, click: Click) -> DriverResult<Value> {
    let stale = || {
        DriverError::new(
            "stale_context",
            "The expected S9A5 quest book button is not active",
        )
    };
    let book = active_book(base)
        .filter(|&book| quest_id(book + 0x848) == Some(click.quest_id))
        .ok_or_else(stale)?;
    let id = book_button(base, book, click.button).ok_or_else(stale)?;
    if matches!(click.button, Button::Complete) {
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
        return Ok(json!({"questId":click.quest_id,"status":"dispatched"}));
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
    Ok(json!({"questId":click.quest_id,"status":"dispatched"}))
}

fn quest_book(base: usize, request: BookRequest) -> DriverResult<Value> {
    if read(base + OPEN_BOOK) != Some(*b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x63\xfa")
        || read(base + UPDATE_BOOK_LIST)
            != Some(*b"\x48\x89\x5c\x24\x10\x48\x89\x74\x24\x18\x48\x89\x7c\x24\x20")
        || read(base + 0x636_8D52) != Some(*b"\x39\x05\x48\x35\xd2\x05")
        || read(base + SELECT_BOOK_TAB)
            != Some(*b"\x48\x8b\x89\x38\x09\x00\x00\xe9\xe4\x54\x45\x05")
    {
        return Err(not_loaded());
    }
    let active = || active_book(base);
    if request.open && active().is_none() {
        let manager = pointer(base + 0xC5B_7D70).ok_or_else(not_loaded)?;
        let show: unsafe extern "system" fn(usize, u32) -> usize =
            unsafe { std::mem::transmute(base + OPEN_BOOK) };
        // Ordinary quest book activation uses the native popup wrapper and its own creation parameters.
        unsafe { show(manager, 0) };
    }
    if let Some(tab) = request.select_tab {
        let book = active()
            .filter(|&book| book_tabs(base, book).is_some_and(|tabs| tabs.contains(&tab)))
            .ok_or_else(|| {
                DriverError::new(
                    "stale_context",
                    "The requested S9A5 quest book tab is not visible",
                )
            })?;
        if u32_at(book + 0x7d0) != Some(u32::from(tab)) {
            let select: unsafe extern "system" fn(usize, u32) =
                unsafe { std::mem::transmute(base + SELECT_BOOK_TAB) };
            unsafe { select(book, u32::from(tab)) };
        }
    }
    if let Some(id) = request.select_quest_id {
        let stale = || {
            DriverError::new(
                "stale_context",
                "The requested S9A5 quest is not a unique visible quest in the quest book",
            )
        };
        let (list, rows) = active()
            .and_then(|book| book_rows(base, book))
            .ok_or_else(stale)?;
        let mut matching = rows.iter().filter(|row| row.id == id);
        // One quest can appear under several visible chapter headings.
        let row = matching
            .next()
            .filter(|first| matching.all(|row| row.quest == first.quest))
            .ok_or_else(stale)?;
        let update: unsafe extern "system" fn(usize) =
            unsafe { std::mem::transmute(base + UPDATE_BOOK_LIST) };
        feed_control_event(base + CONTROL_PRESSED, row.control, || unsafe {
            update(list)
        })?;
    }
    let book = active();
    let rows = book
        .and_then(|address| book_rows(base, address))
        .map_or_else(Vec::new, |(_, rows)| {
            let mut ids = Vec::new();
            for row in rows {
                if !ids.contains(&row.id) {
                    ids.push(row.id);
                }
            }
            ids
        });
    let selected = book.and_then(|address| quest_id(address + 0x848));
    let tab = book
        .and_then(|address| u32_at(address + 0x7d0))
        .filter(|&tab| tab < 6);
    let tabs = book
        .and_then(|address| book_tabs(base, address))
        .unwrap_or_default();
    let active_button = |button| {
        selected.is_some()
            && book
                .and_then(|address| book_button(base, address, button))
                .is_some()
    };
    Ok(
        json!({"open":book.is_some(),"selectedQuestId":selected,"visibleQuestIds":rows,
        "activeTab":tab,"visibleTabs":tabs,"accept":active_button(Button::Accept),"complete":active_button(Button::Complete)}),
    )
}

pub(crate) fn invoke(name: &str, binding: Binding, args: Value) -> DriverResult<Value> {
    if name == CLICK_BOOK {
        let click: Click = serde_json::from_value(args).map_err(|_| invalid())?;
        return window_thread::call(move || {
            let base = layout()
                .filter(|_| binding.scene() == Some("town"))
                .ok_or_else(not_loaded)?;
            click_book(base, click)
        });
    }
    if name == BOOK {
        let request: BookRequest = serde_json::from_value(args).map_err(|_| invalid())?;
        if request.select_quest_id == Some(0)
            || request.select_tab.is_some_and(|tab| tab > 5)
            || (request.select_tab.is_some() && request.select_quest_id.is_some())
        {
            return Err(invalid());
        }
        return window_thread::call(move || {
            let base = layout()
                .filter(|_| binding.scene() == Some("town"))
                .ok_or_else(not_loaded)?;
            quest_book(base, request)
        });
    }
    let click = match name {
        READ if args.as_object().is_some_and(|fields| fields.is_empty()) => None,
        CLICK => Some(serde_json::from_value::<Click>(args).map_err(|_| invalid())?),
        _ => return Err(invalid()),
    };
    window_thread::call(move || {
        let base = layout()
            .filter(|_| matches!(binding.scene(), Some("town" | "dungeon_loading")))
            .ok_or_else(not_loaded)?;
        let observed = dialogues(base).ok_or_else(not_loaded)?;
        let Some(click) = click else {
            return Ok(
                json!({"dialogues": observed.iter().map(Dialogue::snapshot).collect::<Vec<_>>() }),
            );
        };
        let stale = || {
            DriverError::new(
                "stale_context",
                "The expected S9A5 quest dialogue button is not active",
            )
        };
        let mut matching = observed.iter().filter_map(|dialogue| {
            if dialogue.quest_id != Some(click.quest_id) {
                return None;
            }
            let control = match click.button {
                Button::Accept => dialogue.accept,
                Button::Complete => dialogue.complete,
            }?;
            Some((dialogue.address, control))
        });
        let (address, control) = matching
            .next()
            .filter(|_| matching.next().is_none())
            .ok_or_else(stale)?;
        let slot = match click.button {
            // A displayed dialogue consumes its accept button on the native pressed event.
            Button::Accept if read(address + 0xb7e) == Some([1]) => CONTROL_PRESSED,
            _ => CONTROL_CLICKED,
        };
        let update: unsafe extern "system" fn(usize) =
            unsafe { std::mem::transmute(base + UPDATE) };
        // Feed the visible widget's ID to this popup instance and let the game handle the action.
        feed_control_event(base + slot, control, || unsafe { update(address) })?;
        Ok(json!({"questId":click.quest_id,"status":"dispatched"}))
    })
}
