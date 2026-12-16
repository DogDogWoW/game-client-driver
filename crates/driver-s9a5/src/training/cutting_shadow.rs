//! Observe the 109 skill's search independently of training damage rows. The
//! selection set is consumed before the dummy attacks and is not a hit list.
use super::{Binding, ClientLog, Panel, binding, context, hunter, pointer, read, window_thread};
use crate::room_enemies::{self, EnemyStatus};
use driver_dnf::{DriverError, DriverResult};
use serde_json::{json, Value};

pub(crate) fn request(log: &mut ClientLog, roster: Option<Binding>) -> DriverResult<Value> {
    let stale = || DriverError::new("wrong_scene", "Expected the Vigilante in training");
    let (roster, visit) = context(log, roster).map_err(|_| stale())?;
    window_thread::call(move || {
        let base = binding().ok_or_else(stale)?;
        let panel = Panel::active(roster, visit).map_err(|_| stale())?;
        if hunter::career(base, panel.actor) != Some((16, 4)) { return Err(stale()); }
        let result = sample(base, roster, panel.actor).ok_or_else(stale)?;
        let current = Panel::active(roster, visit).map_err(|_| stale())?;
        (current.actor == panel.actor && current.popup == panel.popup).then_some(result).ok_or_else(stale)
    })
}

fn sample(base: usize, roster: Binding, actor: (usize, usize)) -> Option<Value> {
    // 3F6EB4 invokes 4937AD0 in mode 3. It compares rank first. On a tie
    // 109's override at 3F42B0 selects greater order, then shorter distance.
    if read(base + 0x3f6ea7)? != *b"\x41\xb8\x03\x00\x00\x00\x48\x8d\x55\x8f\x48\x8b\xcf\xe8\x17\x0c\x54\x04"
        || pointer(base + 0x8090a90 + 0x810)? != base + 0x3f42b0
        || read(base + 0x493be20)? != *b"\x40\x53\x48\x83\xec\x30\x4c\x8d\x0d\xdb\x14\x76\x07\xc7\x44\x24\x20\x00\x00\x00\x00"
        || read(base + 0x50cfe80)? != *b"\x48\x83\xec\x28\x48\x8b\x01\xba\x03\x00\x00\x00\xff\x90\xc0\x11\x00\x00"
        || read(base + 0x5044090)? != *b"\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x48\x89\x7c\x24\x20\x41"
        || pointer(pointer(actor.0)? + 0x18)? != base + 0x5044090
    { return None; }
    let room = room_enemies::training_sample(base, roster, true).ok()?;
    if room.player_object != actor.0 || !room.single_player { return None; }
    let rank: unsafe extern "system" fn(usize) -> i32 = unsafe { std::mem::transmute(base + 0x493be20) };
    let order: unsafe extern "system" fn(usize) -> i64 = unsafe { std::mem::transmute(base + 0x50cfe80) };
    let distance: unsafe extern "system" fn(usize, usize, bool) -> i32 = unsafe { std::mem::transmute(base + 0x5044090) };
    let mut targets = Vec::new();
    for enemy in room.enemies.iter().chain(&room.scripted_enemies) {
        if enemy.status != EnemyStatus::Alive { continue; }
        let object = enemy.object;
        let control = pointer(pointer(object + 0x38)? + 8)?;
        let position = hunter::movement::projectile_position(base, (object, control));
        let key = (pointer(pointer(object)? + 0xbc0)? == base + 0x50cfe80)
            .then(|| unsafe { order(object) });
        targets.push(json!({"uid":enemy.uid,"hp":enemy.hp,"position":position,"rank":unsafe { rank(object) },
            "order":key,"distance":unsafe { distance(actor.0, object, false) }}));
    }
    let mut result = hunter::with_skill(base, actor, (137, 109), 0x8090a90, |skill| {
        if read(base + 0x3f677a)? != *b"\x48\x8b\x86\x40\x03\x00\x00"
            || read(base + 0x3f6794)? != *b"\x48\x8b\x86\x48\x03\x00\x00\x48\x8d\x48\xd0"
            || read(base + 0x3f6f92)? != *b"\x48\x8d\x8f\x20\x03\x00\x00\xe8\x32\xfd\xfc\xff"
            || read(base + 0x3c6d4d)? != *b"\x49\x8b\x41\x28\x48\x85\xc0\x74\x0c\x44\x39\x78\x08\x74\x06\x49\x8b\x41\x30"
        { return None; }
        let resolve = |reference: usize| {
            let control = pointer(reference)?;
            let object = pointer(reference.checked_add(8)?)?.checked_sub(0x30)?;
            let target = room.enemies.iter().chain(&room.scripted_enemies).find(|enemy| enemy.object == object)?;
            (pointer(pointer(object + 0x38)? + 8)? == control).then_some(target.uid)
        };
        let selected = resolve(skill.checked_add(0x340)?);
        let candidates = set_uids(skill.checked_add(0x320)?, resolve);
        let volley = volley(base, actor, skill, &room);
        Some(json!({"selectedUid":selected,"candidates":candidates,"volley":volley}))
    }).unwrap_or_else(|| json!({"selectedUid":null,"candidates":null,"volley":null}));
    result["targets"] = json!(targets);
    result["hits"] = Value::Null;
    result["sequence"] = Value::Null;
    Some(result)
}

// std::set of weak target references. Preserve only UIDs validated against
// this room's live object and its current control block.
fn set_uids(set: usize, resolve: impl Fn(usize) -> Option<u32>) -> Option<Vec<u32>> {
    let mut found = Vec::new();
    for node in tree_nodes(set)? {
        let uid = resolve(node.checked_add(0x28)?)?;
        if found.contains(&uid) { return None; }
        found.push(uid);
    }
    Some(found)
}

// 3F546D advances each timer before target lookup and contact (3F5598).
// Expirations are independent evidence of scheduling, not successful hits.
fn volley(base: usize, actor: (usize, usize), skill: usize, room: &room_enemies::CombatSample) -> Option<Vec<Value>> {
    if read(base + 0x3f4a35)? != *b"\xff\x90\x18\x01\x00\x00\x8b\xd0"
        || read(base + 0x5045130)? != *b"\x8b\x81\xf8\x01\x00\x00\xc1\xe0\x10\x0b\x81\xfc\x01\x00\x00\xc3"
        || read(base + 0x3f5427)? != *b"\x4c\x8d\x7b\x28\x49\x3b\x9d\xe0\x02\x00\x00"
        || read(base + 0x3f6205)? != *b"\x48\xff\x8f\xe8\x02\x00\x00"
        || read(base + 0x3f5469)? != *b"\x48\x8d\x4f\x20\xe8\x4e\xc4\xe1\x05"
        || read(base + 0x3f5485)? != *b"\x8b\x57\x1c\xe8\xd3\x62\xe9\x04"
        || read(base + 0x62118e9)? != *b"\x8b\x41\x04\x83\xf8\xff\x74\x05\x39\x41\x10"
        || read(base + 0x6211910)? != *b"\xff\x41\x10\xc3"
    { return None; }
    let head = pointer(skill.checked_add(0x2e0)?)?;
    let entry = pointer(head)?;
    match usize::from_le_bytes(read(skill.checked_add(0x2e8)?)?) {
        0 if entry == head => return Some(vec![]),
        1 if entry != head && pointer(entry)? == head => (),
        _ => return None,
    }
    let control = pointer(entry.checked_add(0x18)?)?;
    if read::<4>(control.checked_add(8)?)? == [0; 4] { return None; }
    let dummy = pointer(entry.checked_add(0x20)?)?.checked_sub(0x30)?;
    if pointer(pointer(dummy.checked_add(0x38)?)?.checked_add(8)?)? != control
        || pointer(pointer(dummy)?.checked_add(0x100)?)? != base + 0x505ea40
        || u32::from_le_bytes(read(dummy.checked_add(0x2c38)?)?) != 109117578
        || pointer(dummy.checked_add(0x23c0)?)? != actor.1
        || pointer(dummy.checked_add(0x23c8)?)? != actor.0 + 0x30
    { return None; }
    let mut by_id = std::collections::BTreeMap::new();
    for enemy in room.enemies.iter().chain(&room.scripted_enemies) {
        if enemy.status != EnemyStatus::Alive { continue; }
        let high = u32::from_le_bytes(read(enemy.object.checked_add(0x1f8)?)?);
        if pointer(pointer(enemy.object)?.checked_add(0x118)?)? != base + 0x5045130
            || by_id.insert((high << 16) | enemy.uid, enemy.uid).is_some()
        { return None; }
    }
    let mut timers = Vec::new();
    for node in tree_nodes(entry.checked_add(0x28)?)? {
        let key = u32::from_le_bytes(read(node.checked_add(0x1c)?)?);
        let uid = by_id.remove(&key)?;
        timers.push(timer(uid, read(node.checked_add(0x20)?)?)?);
    }
    (pointer(head)? == entry).then_some(timers)
}

fn timer(uid: u32, raw: [u8; 20]) -> Option<Value> {
    let interval = i32::from_le_bytes(raw[..4].try_into().ok()?);
    let limit = i32::from_le_bytes(raw[4..8].try_into().ok()?);
    let ticks = i32::from_le_bytes(raw[16..].try_into().ok()?);
    (interval >= 0 && limit > 0 && (0..=limit).contains(&ticks))
        .then(|| json!({"uid":uid,"intervalMs":interval,"limit":limit,"ticks":ticks}))
}

#[test]
fn cutting_shadow_timer_distinguishes_expiry_from_hits() {
    let mut data = [0; 20];
    data[0] = 50;
    data[4] = 3;
    data[16] = 2;
    assert_eq!(timer(17, data), Some(json!({"uid":17,"intervalMs":50,"limit":3,"ticks":2})));
    data[16] = 4;
    assert!(timer(17, data).is_none());
}

fn tree_nodes(set: usize) -> Option<Vec<usize>> {
    let head = pointer(set.checked_add(8)?)?;
    let size = usize::from_le_bytes(read(set.checked_add(16)?)?);
    if size > 128 || read::<1>(head.checked_add(0x19)?)? != [1] { return None; }
    let mut pending = vec![pointer(head.checked_add(8)?)?];
    let mut found = Vec::new();
    while let Some(node) = pending.pop() {
        if node == head { continue; }
        if found.len() >= size || read::<1>(node.checked_add(0x19)?)? != [0] { return None; }
        if found.contains(&node) { return None; }
        found.push(node);
        pending.extend([pointer(node)?, pointer(node.checked_add(16)?)?]);
    }
    (found.len() == size && pointer(set + 8)? == head).then_some(found)
}

#[test]
fn cutting_shadow_set_rejects_recycled_and_duplicate_entries() {
    let mut node = [0usize; 7];
    let mut head = [0usize; 4];
    let set = [0, head.as_ptr() as usize, 1];
    node[0] = set[1];
    node[2] = set[1];
    head[1] = node.as_ptr() as usize;
    head[3] = 0x100;
    std::hint::black_box((&head, &set, &node));
    let address = set.as_ptr() as usize;
    assert_eq!(set_uids(address, |_| Some(23)), Some(vec![23]));
    assert!(set_uids(address, |_| None).is_none());
    node[0] = head[1];
    std::hint::black_box(&node);
    assert!(set_uids(address, |_| Some(23)).is_none());
}
