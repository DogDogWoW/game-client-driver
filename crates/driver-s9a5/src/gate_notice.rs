//! Short-lived town notices at the Airship rear gate. Read only the active
//! native notice, on the same UI thread and tick as the town coordinates.
use crate::game_menu::{active_popup, popup_binding};
use crate::native::{pointer, read};
use crate::skill_panel::native_control;
use dnf_native::Position;
use serde_json::{json, Value};

const NOTICE: usize = 1795;
const NOTICE_TABLE: usize = 0x9200c18;
const BOX_TABLE: usize = 0x9b56398;

pub(crate) fn sample(base: usize, pos: &Position) -> Option<Value> {
    // World bounds of the gate, including the saved approach position. This
    // narrows sampling only. Crossing the rectangle does not prove admission.
    if !(1300.0..=1531.0).contains(&pos.x) || !(214.0..=474.0).contains(&pos.y) {
        return None;
    }
    if popup_binding()? != base {
        return None;
    }
    let popup = active_popup(base, NOTICE, NOTICE_TABLE)?;
    // NoticeTextWindow.xui, control 2. 49E5EE0 submits each message segment
    // to 63C3FA0. 63C4330 stores the formatted text on each line at +38.
    if read(base + 0x49db0d2)? != *b"\x48\x8d\x05\x3f\x5b\x82\x04\x48\x89\x06"
        || read(base + 0x49e5f17)?
            != *b"\x41\xb8\x02\x00\x00\x00\x48\x8d\x55\x17\xe8\x5a\x3b\xa0\x00"
        || read(base + 0x49e63a5)? != *b"\x48\x8b\x4d\x87\xe8\xf2\xdb\x9d\x01"
        || read(base + 0x63c405d)? != *b"\x48\x8b\x8e\xc0\x05\x00\x00"
        || read(base + 0x63ca63c)? != *b"\x48\x8b\x48\x58\x48\x8b\x40\x60\x48\x2b\xc1"
        || read(base + 0x63c5225)? != *b"\x48\x8d\x4b\x38"
        || read(base + 0x63c523c)? != *b"\x49\x8b\xd5\xe8\x6c\xee\xe1\xf9"
        || read(base + 0x49e4a42)? != *b"\x44\x89\xa7\xf8\x05\x00\x00"
    {
        return None;
    }
    let kind = u32::from_le_bytes(read(popup.checked_add(0x5f8)?)?);
    let control = native_control(popup, 2)?;
    if pointer(control)? != base + BOX_TABLE || read(control.checked_add(0xc0)?)? != [1] {
        return None;
    }
    let data = pointer(control.checked_add(0x5c0)?)?;
    let messages = lines(data)?;
    (active_popup(base, NOTICE, NOTICE_TABLE)? == popup
        && native_control(popup, 2)? == control
        && pointer(control + 0x5c0)? == data
        && read(control + 0xc0)? == [1])
    .then(|| json!({"popupType":NOTICE,"noticeType":kind,"lines":messages}))
}

fn lines(data: usize) -> Option<Vec<String>> {
    let begin = pointer(data.checked_add(0x58)?)?;
    let end = pointer(data.checked_add(0x60)?)?;
    let size = end.checked_sub(begin)?;
    if size == 0 || size % 8 != 0 || size > 16 * 8 {
        return None;
    }
    let mut result = Vec::new();
    for slot in (begin..end).step_by(8) {
        let row = pointer(slot)?;
        let text = crate::training::hud_text(row.checked_add(0x40)?)?;
        if !text.is_empty() {
            result.push(text);
        }
    }
    (!result.is_empty() && pointer(data + 0x58)? == begin && pointer(data + 0x60)? == end)
        .then_some(result)
}

#[test]
fn gate_notice_reads_text_fragments_and_rejects_partial_vectors() {
    let mut data = [0usize; 13];
    let mut row = [0usize; 12];
    row[8] = usize::from_le_bytes([0xe0, 0x65, 0xd5, 0x6c, 0, 0, 0, 0]);
    row[10] = 2;
    row[11] = 7;
    let rows = [row.as_ptr() as usize];
    let address = data.as_ptr() as usize;
    data[11] = rows.as_ptr() as usize;
    data[12] = data[11] + 8;
    std::hint::black_box((&data, &rows, &row));
    assert_eq!(lines(address), Some(vec!["无法".to_string()]));
    data[12] -= 1;
    std::hint::black_box(&data);
    assert!(lines(address).is_none());
    data[12] = data[11];
    std::hint::black_box(&data);
    assert!(lines(address).is_none());
}
