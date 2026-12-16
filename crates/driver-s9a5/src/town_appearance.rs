//! Read the town model on its owning thread. The combat actor is a different object.
use crate::native::{read, read_into};
use serde_json::{Value, json};

fn ptr(address: usize) -> Option<usize> {
    read(address).map(usize::from_le_bytes)
}

// The animation keeps its original spelling as a UTF-16 basic_string.
fn animation_name(header: usize) -> Option<String> {
    let len = ptr(header.checked_add(16)?)?;
    let cap = ptr(header.checked_add(24)?)?;
    if !(5..=512).contains(&len) || len > cap {
        return None;
    }
    let address = if cap < 8 { header } else { ptr(header)? };
    let mut bytes = vec![0; 2 * (len + 1)];
    if !read_into(address, &mut bytes) || bytes[len * 2..] != [0, 0] {
        return None;
    }
    let units: Vec<_> = bytes[..len * 2]
        .chunks_exact(2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .collect();
    let path = String::from_utf16(&units).ok()?;
    (!path.chars().any(char::is_control) && path.to_ascii_lowercase().ends_with(".ani"))
        .then_some(path)
}

// The native count divides the packed frame span by 228. Zero or an
// unfinished frame table cannot certify that a special motion was loaded.
fn frame_count(base: usize, ani: usize) -> Option<u32> {
    if read(base + 0x5fbb0c8)? != *b"\x48\x8b\x81\x30\x01\x00\x00\x48\x85\xc0\x74\x25\x48\x8b\x48\x21\x48\x2b\x48\x19\x48\xb8\x09\xee\x23\xb8\x8f\xe0\x3e\x02" {
        return None;
    }
    let table = ptr(ani.checked_add(0x130)?)?;
    let start = ptr(table.checked_add(0x19)?)?;
    let span = ptr(table.checked_add(0x21)?)?.checked_sub(start)?;
    (start > 0 && span > 0 && span % 228 == 0).then_some(())?;
    (span / 228).try_into().ok()
}

pub(crate) fn animation(
    base: usize,
    actor: usize,
    table: usize,
) -> Option<(usize, Option<String>, Option<u32>, Option<u32>)> {
    if ptr(table + 0x3a8)? != base + 0x5043cd0
        || read(base + 0x5043cd0)? != *b"\x48\x8b\x81\x08\x03\x00\x00"
        || read(base + 0x5043ce4)? != *b"\x48\x8d\x81\x48\x02\x00\x00\xc3"
        || read(base + 0x286d60)? != *b"\x48\x8d\x81\x80\x00\x00\x00\xc3"
        || read(base + 0x5fbafc8)? != *b"\x8b\x81\xa0\x03\x00\x00\xc3"
        || read(base + 0x5fc6bf4)? != *b"\x48\x8d\x90\x18\x04\x00\x00\x48\x05\x30\x04\x00\x00"
    {
        return None;
    }
    let selected = actor.checked_add(0x308)?;
    let overlay = ptr(selected)?;
    let slot = if overlay == 0 {
        actor.checked_add(0x248)?
    } else {
        overlay.checked_add(0x80)?
    };
    let ani = ptr(slot)?;
    if ani == 0 { return None; }
    let name = animation_name(ani.checked_add(0x418)?);
    let frame = i32::from_le_bytes(read(ani.checked_add(0x3a0)?)?);
    let count = frame_count(base, ani);
    let current = u32::try_from(frame)
        .ok()
        .filter(|&f| count.is_none_or(|n| f < n));
    (ptr(selected)? == overlay && ptr(slot)? == ani).then_some((ani, name, current, count))
}

pub(super) fn sample(base: usize, actor: usize) -> Option<Value> {
    let table = ptr(actor)?;
    if table != base + 0x930c310
        || ptr(table + 0x988)? != base + 0x5096ef0
        || read(base + 0x5096ef0)? != *b"\x48\x8d\x81\x84\x10\x00\x00\xc3"
        || read(base + 0x5385408)? != *b"\xff\x90\x88\x09\x00\x00\x89\x68\x10"
        || ptr(table + 0x9a8)? != base + 0x50938b0
        || read(base + 0x50938b0)? != *b"\x48\x63\xc2\x8b\x84\xc1\x20\x12\x00\x00\xc3"
        || read(base + 0x5075e8c)? != *b"\x41\x8b\x96\x84\x10\x00\x00"
        || read(base + 0x50864fb)? != *b"\x44\x8b\x87\x8c\x10\x00\x00\x8b\x97\x88\x10\x00\x00"
        || read(base + 0x50711bf)? != *b"\x48\x83\xff\x09"
    {
        return None;
    }
    let identity = actor.checked_add(0x1084)?;
    let slots = actor.checked_add(0x1220)?;
    // The ordinary town avatar pass consumes nine template IDs at stride eight.
    let career = read::<20>(identity)?;
    let worn = read::<72>(slots)?;
    let (animation, frame, count) = match animation(base, actor, table) {
        Some((_, Some(name), frame, count)) => (Some(name), frame, count),
        _ => (None, None, None),
    };
    if crate::world::town_actor(base)? != actor || read(identity)? != career || read(slots)? != worn
    {
        return None;
    }
    let job = u32::from_le_bytes(career[..4].try_into().ok()?);
    let grow = u32::from_le_bytes(career[4..8].try_into().ok()?);
    let awakening = u32::from_le_bytes(career[8..12].try_into().ok()?);
    // The appearance refresh writes the clamped effect choice at +0x10.
    // This can be zero on a fully awakened character.
    let effect = u32::from_le_bytes(career[16..].try_into().ok()?);
    let parts: Vec<_> = worn
        .chunks_exact(8)
        .map(|s| i32::from_le_bytes(s[..4].try_into().unwrap()))
        .collect();
    (awakening <= 3 && parts.iter().all(|&id| id >= -1)).then(|| {
        json!({
            "job":job, "grow":grow, "awakening":awakening, "parts":parts,
            "growEffectStage":(effect <= 3).then_some(effect),
            "animation":animation, "frame":frame, "frameCount":count
        })
    })
}

#[test]
fn town_appearance_accepts_only_a_complete_animation_name() {
    let mut path: Vec<_> = "Animation/Rest.ani\0".encode_utf16().collect();
    let header = [path.as_ptr() as usize, 0, path.len() - 1, path.len() - 1];
    let address = header.as_ptr() as usize;
    assert_eq!(
        animation_name(address).as_deref(),
        Some("Animation/Rest.ani")
    );
    path[4] = 0;
    assert!(animation_name(address).is_none());
    assert!(animation_name(usize::MAX).is_none());
}
