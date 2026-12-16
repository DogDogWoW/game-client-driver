//! S9A5 409360 replaces the current Falke order and starts skill 73's timer.
use super::{pointer, read, word};
use serde_json::{json, Value};

pub(super) fn sample(base: usize, actor: (usize, usize)) -> Option<Value> {
    super::with_skill(base, actor, (101, 73), 0x8095cd0, |hawk| {
        let control = pointer(hawk.checked_add(0x2b8)?)?;
        let reference = pointer(hawk.checked_add(0x2c0)?)?;
        let bird = reference.checked_sub(0x30)?;
        if word(control.checked_add(8)?)? == 0
            || pointer(actor.0.checked_add(0x230)?)? != pointer(bird.checked_add(0x230)?)?
            || pointer(actor.0.checked_add(0x228)?)? != pointer(bird.checked_add(0x228)?)?
        {
            return None;
        }
        // 47ce2a0 dispatches passive-object state changes to 73's +68.
        // Passive objects have different template and state getters from actors.
        let table = pointer(bird)?;
        if pointer(table.checked_add(0xba0)?)? != base + 0x47ce2a0
            || pointer(table.checked_add(0x100)?)? != base + 0x505ea40
            || pointer(table.checked_add(0x230)?)? != base + 0x505ef30
            || read(base + 0x505ea40)? != *b"\x8b\x81\x38\x2c\x00\x00\xc3"
            || read(base + 0x505ef30)? != *b"\x8b\x81\x58\x2b\x00\x00\xc3"
            || read(base + 0x4067cd)? != *b"\x48\x8d\x43\x28"
            || read(base + 0x40807f)? != *b"\xf3\x0f\x10\x76\x48"
            || word(bird.checked_add(0x2c38)?)? != 109117515
        {
            return None;
        }
        let stage = word(bird.checked_add(0x2b58)?)?;
        if !matches!(stage, 4..=10) {
            return None;
        }
        let order = find_order(hawk, control, reference)?;
        let skill = word(order)?;
        let rate = f32::from_bits(word(order.checked_add(0x48)?)?);
        if !matches!(skill, 96 | 97) || !rate.is_finite() || rate <= 0. {
            return None;
        }
        let start = command_start(base, hawk);
        (word(control + 8)? != 0
            && pointer(hawk + 0x2b8)? == control
            && pointer(hawk + 0x2c0)? == reference
            && word(bird + 0x2b58)? == stage
            && word(order)? == skill)
            .then(
                || json!({"skillId":skill, "stage":stage, "ratePercent":rate, "startTickMs":start}),
            )
    })
}

// 4066E0 returns node + 28 after comparing the bird's weak reference.
// A bounded list walk avoids reconstructing the native hash.
fn find_order(hawk: usize, control: usize, reference: usize) -> Option<usize> {
    let head = pointer(hawk.checked_add(0x270)?)?;
    let count = usize::from_le_bytes(read(hawk.checked_add(0x278)?)?);
    if !(1..=16).contains(&count) {
        return None;
    }
    let first = pointer(head)?;
    let mut node = first;
    let mut found = None;
    for _ in 0..count {
        if node == head || node % 8 != 0 {
            return None;
        }
        if pointer(node.checked_add(0x18)?) == Some(control)
            && pointer(node.checked_add(0x20)?) == Some(reference)
        {
            if found.is_some() {
                return None;
            }
            found = Some(node.checked_add(0x28)?);
        }
        node = pointer(node)?;
    }
    (node == head && pointer(head)? == first && pointer(hawk + 0x270)? == head).then_some(found)?
}

// 409635 calls 631D410 with zero elapsed time. Only clock 0 is comparable.
fn command_start(base: usize, hawk: usize) -> Option<u32> {
    if read(base + 0x40962b)? != *b"\x48\x8d\x8b\x68\x03\x00\x00\x45\x33\xc0\xe8\xd6\x3d\xf1\x05"
        || read(base + 0x631d455)? != *b"\x2b\xf8\x89\x7b\x10\x89\x73\x18"
    {
        return None;
    }
    let timer = hawk.checked_add(0x368)?;
    if pointer(timer)? != base + 0x9b426b0 || word(timer + 8)? != 0 || word(timer + 12)? != 3 {
        return None;
    }
    Some(word(timer + 16)?.wrapping_neg())
}

#[test]
fn hunter_falke_rejects_expired_mismatched_and_ambiguous_orders() {
    let mut hawk = [0usize; 80];
    let mut head = [0usize; 2];
    let mut first = [0usize; 6];
    let mut last = [0usize; 6];
    let data = hawk.as_ptr() as usize;
    let end = head.as_ptr() as usize;
    hawk[0x270 / 8] = end;
    hawk[0x278 / 8] = 2;
    head[0] = first.as_ptr() as usize;
    first[0] = last.as_ptr() as usize;
    last[0] = end;
    first[3] = 10;
    first[4] = 20;
    last[3] = 12;
    last[4] = 20;
    std::hint::black_box((&hawk, &head, &first, &last));
    assert_eq!(
        find_order(data, 12, 20),
        Some(last.as_ptr() as usize + 0x28)
    );
    assert_eq!(find_order(data, 12, 21), None);
    first[3] = 12;
    std::hint::black_box(&first);
    assert_eq!(find_order(data, 12, 20), None);
    first[0] = end;
    std::hint::black_box(&first);
    assert_eq!(find_order(data, 12, 20), None);
}
