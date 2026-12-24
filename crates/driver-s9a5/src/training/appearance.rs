//! Observe the stored equipment slots on the owner thread. A cached costume
//! alone does not establish that it is worn. These slots do not measure pixels.
use crate::native::{read, read_into};
use serde_json::{json, Value};
use std::cmp::Ordering;

fn ptr(a: usize) -> Option<usize> {
    read(a).map(usize::from_le_bytes)
}

fn layout(base: usize, table: usize) -> bool {
    [(0x1d20, 0x517ad70), (0x14b8, 0x50ff090)].into_iter()
        .all(|(offset, target)| table.checked_add(offset).and_then(ptr) == Some(base + target))
        && read(base + 0x517ad70) == Some(*b"\x48\x8d\x81\xc8\x61\x00\x00\xc3")
        && read(base + 0x518ec3b) == Some(*b"\x48\x8d\x88\x60\x01\x00\x00")
        && read(base + 0x518ec8f) == Some(*b"\x48\x8d\x8f\x38\x02\x01\x00")
        && read(base + 0x518ecdb) == Some(*b"\xff\x90\xb8\x14\x00\x00")
        && read(base + 0x50ff101) == Some(*b"\x4c\x8d\xb3\x50\x45\x00\x00")
        && read(base + 0x50ff1ce) == Some(*b"\x48\x8d\x0c\x7f\x49\x8b\x44\xce\x08\x48\x85\xc0\x74\x0a\x39\x70\x08\x74\x05\x49\x8b\x74\xce\x10\x48\x8b\xc6\xeb")
        && read(base + 0x513b400) == Some(*b"\x48\x8d\x47\x48")
}

// A native lookup can insert a missing key. Traverse the existing nodes only.
fn find(map: usize, compare: impl Fn(usize) -> Option<Ordering>) -> Option<usize> {
    let head = ptr(map.checked_add(8)?)?;
    let mut node = ptr(head.checked_add(8)?)?;
    for _ in 0..32 {
        if node == head || node < 0x10000 || read(node.checked_add(0x19)?)? != [0] {
            return None;
        }
        match compare(node.checked_add(0x20)?)? {
            Ordering::Equal => return Some(node),
            Ordering::Less => node = ptr(node.checked_add(16)?)?,
            Ordering::Greater => node = ptr(node)?,
        }
    }
    None
}

fn number(map: usize, key: i32) -> Option<usize> {
    find(map, |address| {
        Some(i32::from_le_bytes(read(address)?).cmp(&key))
    })
}

fn path(key: usize) -> Option<Vec<u16>> {
    let len = ptr(key.checked_add(0x18)?)?;
    if !(8..=260).contains(&len) || ptr(key.checked_add(0x20)?)? < len {
        return None;
    }
    let mut bytes = vec![0; len * 2];
    if !read_into(ptr(key.checked_add(8)?)?, &mut bytes) {
        return None;
    }
    Some(
        bytes
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect(),
    )
}

// Each slot and cache entry stores a 24-byte reference to an equipment object.
fn object(reference: usize) -> Option<usize> {
    let owner = ptr(reference.checked_add(8)?)?;
    if owner == 0 || read::<4>(owner.checked_add(8)?)? == [0; 4] {
        return Some(0);
    }
    ptr(reference.checked_add(16)?).filter(|&p| p != 0)
}

fn equipped(actor: usize, index: i32, slot: i32, active: usize) -> Option<bool> {
    if active == 0 {
        return Some(false);
    }
    let form = number(actor.checked_add(0x6328)?, index)?;
    if i32::from_le_bytes(read(form.checked_add(0x28)?)?) != slot {
        return None;
    }
    let name = path(form.checked_add(0x30)?)?;
    let by_slot = number(actor.checked_add(0x10238)?, slot)?;
    let cached = find(by_slot.checked_add(0x28)?, |k| Some(path(k)?.cmp(&name)))?;
    let item = object(cached.checked_add(0x48)?)?;
    (item != 0).then_some(item == active)
}

// Match the actual action selected by the native animation getter. Keep
// registration separate from binding. Neither is proof of opaque pixels.
fn render(base: usize, player: usize, table: usize) -> Option<Value> {
    // 5FD49A4 chooses the layer payload. A live +408 override skips
    // this path, even if every layer still has an attached payload.
    if read(base + 0x5fd4111)? != *b"\x49\x8b\x85\xf8\x03\x00\x00\x48\x8b\x48\x08\x48\x8b\x39"
        || read(base + 0x5fd49a4)? != *b"\x48\x83\x7f\x28\x00\x0f\x84\xcc\x02\x00\x00"
        || read(base + 0x5fd49af)? != *b"\x49\x8b\x85\x08\x04\x00\x00"
        || read(base + 0x5fd4ac8)? != *b"\x8b\x47\x10"
        || read(base + 0x5fd4bf4)? != *b"\x48\x8b\x3f\x49\x8b\x85\xf8\x03\x00\x00"
    {
        return None;
    }
    let (ani, animation, frame, count) = crate::town_appearance::animation(base, player, table)?;
    let control = ptr(ani.checked_add(0x408)?)?;
    let suppressed = control != 0 && read::<4>(control.checked_add(8)?)? != [0; 4];
    let list = ptr(ani.checked_add(0x3f8)?)?;
    let mut costumes = serde_json::Map::new();
    let (layers, linked) = bindings(list, |id, node| {
        if matches!(id, 2800 | 2801) {
            costumes.insert(
                id.to_string(),
                costume_image(base, ani, node, id).unwrap_or(Value::Null),
            );
        }
    })?;
    (ptr(ani.checked_add(0x3f8)?)? == list).then(|| {
        json!({
            "animation":animation, "frame":frame, "frameCount":count,
            "layers":layers, "linked":linked,"costumes":costumes, "suppressed":suppressed
        })
    })
}

// 5FD49A4 falls through for a direct layer, or jumps to 5FD4C7B to
// draw the child itself. 5FD4401 loads the latter payload from ANI+528.
fn costume_payload(ani: usize, node: usize) -> Option<(usize, usize, &'static str)> {
    let child = ptr(node.checked_add(0x18)?)?;
    let layer = ptr(node.checked_add(0x28)?)?;
    if layer != 0 {
        Some((if child == 0 { ani } else { child }, layer, "layer"))
    } else if child != 0 {
        let payload = ptr(child.checked_add(0x528)?)?;
        Some((child, payload, if payload == 0 { "frame" } else { "child" }))
    } else {
        None
    }
}

fn costume_image(base: usize, ani: usize, node: usize, _id: i32) -> Option<Value> {
    if read(base + 0x5fd49c5)? != *b"\x48\x8b\x77\x18"
        || read(base + 0x5fd4c7b)? != *b"\x48\x8b\x4f\x18\x48\x85\xc9"
        || read(base + 0x5fd4401)? != *b"\x4d\x8b\x85\x28\x05\x00\x00"
        || read(base + 0x5fd49fd)? != *b"\x49\x8d\x4d\x08"
        || read(base + 0x5fd4b04)? != *b"\x48\x8d\x86\x99\x02\x00\x00"
        || read(base + 0x5fd4b99)? != *b"\x4c\x8b\x47\x28"
        || read(base + 0x6348d10)? != *b"\x0f\xb7\x41\x44\xc3"
    {
        return None;
    }
    let (child, payload, source) = costume_payload(ani, node)?;
    let frame = i32::from_le_bytes(read(child.checked_add(0x3a0)?)?);
    let image = (frame >= 0)
        .then(|| read(child.checked_add(0x299 + 0x44)?).map(u16::from_le_bytes))
        .flatten();
    let name = if payload == 0 {
        current_image_path(base, child)
    } else {
        costume_path(payload.checked_add(8)?)
    };
    Some(json!({"path":name,"frame":frame,"imageIndex":image,"source":source}))
}

// For a regular child without a layer image override, follow the frame's
// image reference and its own weak package reference, as in the ANI getter.
fn current_image_path(base: usize, child: usize) -> Option<String> {
    if read(base + 0x5fda2d7)?
        != *b"\x48\x8d\x8f\xa1\x02\x00\x00\x48\x8d\x55\xe0\x48\x8b\x09\xe8\xa6\xef\x36\x00"
        || read(base + 0x6349290)? != *b"\x4c\x8b\x81\x88\x00\x00\x00"
        || read(base + 0x6349290 + 0x15)? != *b"\x48\x8b\x81\x80\x00\x00\x00"
    {
        return None;
    }
    let reference = child.checked_add(0x2a1)?;
    let image = ptr(reference)?;
    let owner = ptr(reference.checked_add(8)?)?;
    if image == 0 || owner == 0 || read::<4>(owner.checked_add(8)?)? == [0; 4] {
        return None;
    }
    let name = costume_path(image.checked_add(0x80)?)?;
    (ptr(reference)? == image && ptr(reference.checked_add(8)?)? == owner).then_some(name)
}

fn costume_path(reference: usize) -> Option<String> {
    let pack = ptr(reference)?;
    let control = ptr(reference.checked_add(8)?)?;
    if control == 0 || read::<4>(control.checked_add(8)?)? == [0; 4] {
        return None;
    }
    let name = String::from_utf16(&path(pack.checked_add(0x38)?)?).ok()?;
    (!name.chars().any(char::is_control)
        && name.to_ascii_lowercase().ends_with(".img")
        && ptr(reference)? == pack
        && ptr(reference.checked_add(8)?)? == control)
        .then_some(name)
}

fn bindings(list: usize, mut observe: impl FnMut(i32, usize)) -> Option<(Vec<i32>, Vec<i32>)> {
    let head = ptr(list.checked_add(8)?)?;
    let count = ptr(list.checked_add(16)?)?;
    if count > 192 || head < 0x10000 {
        return None;
    }
    let mut node = ptr(head)?;
    let mut layers = Vec::with_capacity(count);
    let mut linked = Vec::new();
    for _ in 0..count {
        if node == head || node < 0x10000 {
            return None;
        }
        let row = read::<0x30>(node)?;
        let id = i32::from_le_bytes(row[0x10..0x14].try_into().ok()?);
        layers.push(id);
        observe(id, node);
        if row[0x28..] != [0; 8] || row[0x18..0x20] != [0; 8] {
            linked.push(id);
        }
        node = usize::from_le_bytes(row[..8].try_into().ok()?);
    }
    (node == head && ptr(list.checked_add(8)?)? == head && ptr(list.checked_add(16)?)? == count)
        .then_some((layers, linked))
}

pub(super) fn sample(base: usize, actor: (usize, usize)) -> Option<Value> {
    let player = actor.0;
    let table = ptr(player)?;
    if !layout(base, table) || crate::world::player_actor(base)? != actor {
        return None;
    }
    let slot = |index: usize| object(player.checked_add(0x4550 + 24 * index)?);
    // Poll the extra list only at rest to compare pre-cast and recovery.
    let render = if read::<4>(player.checked_add(0x4964)?) == Some([0; 4]) {
        render(base, player, table)
    } else {
        None
    };
    let glow = slot(38)?;
    let body = slot(39)?;
    let layers = [
        equipped(player, 0, 39, body),
        equipped(player, 1, 39, body),
        equipped(player, 2, 38, glow),
    ];
    let parts: [Option<i32>; 9] = std::array::from_fn(|i| {
        let item = slot(i)?;
        if item == 0 {
            return Some(-1);
        }
        i32::try_from(crate::inventory::item(base, item).map(|v| v.0)?).ok()
    });
    (crate::world::player_actor(base)? == actor
        && ptr(player)? == table
        && slot(38)? == glow
        && slot(39)? == body)
        .then(|| json!({"parts":parts,"render":render,"equipped":layers,"slot38":glow != 0,"slot39":body != 0}))
}

#[test]
fn vigilante_appearance_distinguishes_unbound_layers_and_incomplete_lists() {
    let mut head = [0usize; 2];
    let mut first = [0usize; 6];
    let mut last = [0usize; 6];
    let list = [0usize, head.as_ptr() as usize, 2];
    head[0] = first.as_ptr() as usize;
    first[0] = last.as_ptr() as usize;
    last[0] = list[1];
    first[2] = 545;
    last[2] = 1960;
    last[0x28 / 8] = 0x10000;
    std::hint::black_box((&list, &head, &first, &last));
    assert_eq!(
        bindings(list.as_ptr() as usize, |_, _| {}),
        Some((vec![545, 1960], vec![1960]))
    );
    last[0] = head[0];
    std::hint::black_box(&last);
    assert!(bindings(list.as_ptr() as usize, |_, _| {}).is_none());
}

#[test]
fn vigilante_appearance_empty_slot_is_distinct_from_an_unreadable_reference() {
    let slot = [0usize; 3];
    assert_eq!(object(slot.as_ptr() as usize), Some(0));
    assert_eq!(object(usize::MAX), None);
    assert_eq!(equipped(0, 2, 38, 0), Some(false));
    assert_eq!(equipped(usize::MAX, 2, 38, 1), None);
}

#[test]
fn vigilante_appearance_matches_cached_path_and_live_object() {
    let mut actor = vec![0usize; (0x10238 + 24) / 8];
    let base = actor.as_ptr() as usize;
    let mut root = [0usize; 2];
    let mut slots = [0usize; 2];
    let mut names = [0usize; 2];
    let mut form = [0usize; 11];
    let mut by_slot = [0usize; 8];
    let mut cached = [0usize; 12];
    let owner = [0usize, 1];
    let key = "costume.equ".encode_utf16().collect::<Vec<_>>();
    actor[(0x6328 + 8) / 8] = root.as_ptr() as usize;
    actor[(0x10238 + 8) / 8] = slots.as_ptr() as usize;
    root[1] = form.as_ptr() as usize;
    slots[1] = by_slot.as_ptr() as usize;
    names[1] = cached.as_ptr() as usize;
    form[4] = 2;
    form[5] = 38;
    form[7] = key.as_ptr() as usize;
    form[9] = key.len();
    form[10] = key.len();
    by_slot[4] = 38;
    by_slot[6] = names.as_ptr() as usize;
    cached[4..9].copy_from_slice(&form[6..11]);
    cached[10] = owner.as_ptr() as usize;
    cached[11] = 123;
    std::hint::black_box((
        &actor, &root, &slots, &names, &form, &by_slot, &cached, &owner, &key,
    ));
    assert_eq!(equipped(base, 2, 38, 123), Some(true));
    assert_eq!(equipped(base, 2, 38, 321), Some(false));
    assert_eq!(equipped(base, 2, 39, 123), None);
}

#[test]
fn vigilante_appearance_child_draw_has_an_independent_image() {
    let mut ani = [0usize; 0x530 / 8];
    ani[0x528 / 8] = 123;
    let child = ani.as_ptr() as usize;
    let mut node = [0usize; 6];
    node[0x18 / 8] = child;
    let address = node.as_ptr() as usize;
    std::hint::black_box((&ani, &node));
    assert_eq!(costume_payload(0, address), Some((child, 123, "child")));
    node[0x28 / 8] = 234;
    std::hint::black_box(&node);
    assert_eq!(costume_payload(0, address), Some((child, 234, "layer")));
}
