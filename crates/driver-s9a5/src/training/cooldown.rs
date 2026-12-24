//! S9A5 primary cooldown readback on the training panel thread.
use crate::{native::read, skill_bar};
use serde_json::{json, Value};

const CLOCKS: usize = 0xda3_3260;
const SKILL_CLOCK: usize = 0xced_8550;
const RESET_TIMER: usize = 0x958;
const COOLDOWN_BYTES: usize = 0x1d60 - 0x1b20;

fn word(address: usize) -> Option<i32> {
    read(address).map(i32::from_le_bytes)
}

// 0x631d210. Custom clocks use a virtual source and cannot be read here.
fn timer(base: usize, address: usize) -> Option<(i32, i32)> {
    let flags = word(address + 0xc)?;
    let bias = word(address + 0x10)?;
    let elapsed = if flags & 3 != 3 {
        0
    } else if flags & 4 != 0 {
        word(address + 0x14)?
    } else {
        let index = usize::try_from(word(address + 8)?)
            .ok()
            .filter(|&i| i < 16)?;
        word(base + CLOCKS + index * 4)?.wrapping_add(bias)
    };
    Some((bias, elapsed))
}

pub(super) fn reset_cycle(base: usize, panel: usize) -> Option<(i32, bool)> {
    let address = panel + RESET_TIMER;
    let (bias, elapsed) = timer(base, address)?;
    Some((bias, elapsed >= word(address + 0x18)?))
}

// 0x5354a10 and 0x5354aa0 subtract scaled elapsed time and the adjustment
// from the primary deadline. A duration of -1 has no usable time reading.
fn remaining(data: &[u8; COOLDOWN_BYTES], now: i32) -> Option<u32> {
    let field = |offset: usize| {
        let index = offset - 0x1b20;
        i32::from_le_bytes(data[index..index + 4].try_into().unwrap())
    };
    if field(0x1b20) == -1 {
        return None;
    }
    let fixed = field(0x1c88);
    let accrued = field(0x1d58);
    let rate = f32::from_bits(field(0x1d5c) as u32);
    if !rate.is_finite() {
        return None;
    }
    let elapsed = if fixed > 0 {
        fixed
    } else if rate <= 0.0 {
        accrued
    } else {
        let scaled = now.wrapping_sub(field(0x1d54)) as f32 * rate + accrued as f32;
        if !(-2147483648.0..2147483648.0).contains(&scaled) {
            return None;
        }
        scaled as i32
    };
    Some(
        field(0x1b24)
            .wrapping_sub(elapsed)
            .wrapping_sub(field(0x1b38))
            .max(0) as u32,
    )
}

pub(super) fn sample(base: usize, actor: (usize, usize)) -> Option<Value> {
    if read(base + 0x535_4a5e)? != *b"\xe8\x3d\x00\x00\x00\x8b\xc8\x8b\x87\x88\x1c\x00\x00"
        || read(base + 0x535_4ae6)? != *b"\x48\x8d\x0d\x63\x3a\xb8\x07\xe8\x1e\x87\xfc\x00\x2b\x83\x54\x1d\x00\x00"
        || read(base + 0x536_487e)? != *b"\x83\xb9\x20\x1b\x00\x00\xff\x74\xea\x33\xd2\xe8\x82\x01\xff\xff\x85\xc0\x0f\x9f\xc1"
        || word(base + SKILL_CLOCK + 0xc)? & 7 != 3
    {
        return None;
    }
    let first = skill_bar::training_skills(base, actor)?;
    let clock = timer(base, base + SKILL_CLOCK)?;
    let mut slots = Vec::new();
    for (slot, entry) in first.1.iter().enumerate() {
        let Some(&(id, skill)) = entry.as_ref() else {
            continue;
        };
        let sample = || remaining(&read(skill + 0x1b20)?, clock.1);
        let ms = sample().filter(|&value| sample() == Some(value));
        slots.push(json!({"slot":slot, "skillId":id, "cooldownMs":ms}));
    }
    (skill_bar::training_skills(base, actor)? == first && timer(base, base + SKILL_CLOCK)? == clock)
        .then(|| json!({"page":first.0, "slots":slots}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn training_reset_timer_blocks_repeat_clicks_and_unknown_clocks() {
        let mut panel = [0i32; 0x978 / 4];
        let address = panel.as_ptr() as usize;
        assert_eq!(reset_cycle(0, address), Some((0, true)));
        panel[0x964 / 4] = 7;
        panel[0x968 / 4] = -700;
        panel[0x96c / 4] = 1999;
        panel[0x970 / 4] = 2000;
        std::hint::black_box(&panel);
        assert_eq!(reset_cycle(0, address), Some((-700, false)));
        panel[0x96c / 4] = 2000;
        std::hint::black_box(&panel);
        assert_eq!(reset_cycle(0, address), Some((-700, true)));
        panel[0x964 / 4] = 3;
        panel[0x960 / 4] = 0x270f;
        std::hint::black_box(&panel);
        assert_eq!(reset_cycle(0, address), None);
    }

    #[test]
    fn training_cooldown_uses_the_primary_clock_and_reserved_duration() {
        let mut bytes = [0u8; COOLDOWN_BYTES];
        let put = |data: &mut [u8], offset: usize, n: i32| {
            let i = offset - 0x1b20;
            data[i..i + 4].copy_from_slice(&n.to_le_bytes());
        };
        put(&mut bytes, 0x1b24, 5000);
        put(&mut bytes, 0x1b38, 50);
        put(&mut bytes, 0x1d54, 2000);
        put(&mut bytes, 0x1d58, 100);
        put(&mut bytes, 0x1d5c, 1.5f32.to_bits() as i32);
        assert_eq!(remaining(&bytes, 3000), Some(3350));
        assert_eq!(remaining(&bytes, 6000), Some(0));
        put(&mut bytes, 0x1c88, 1500);
        assert_eq!(remaining(&bytes, 3000), Some(3450));
        put(&mut bytes, 0x1b20, -1);
        assert_eq!(remaining(&bytes, 3000), None);
        put(&mut bytes, 0x1b20, 100);
        put(&mut bytes, 0x1d5c, f32::NAN.to_bits() as i32);
        assert_eq!(remaining(&bytes, 3000), None);
    }
}
