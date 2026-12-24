//! Explicit, owner-thread-only observation of the buff list and its normal
//! skill icon cache. Reading the cache never requests or loads a texture.
use serde_json::{json, Value};

type Read = fn(usize, &mut [u8]) -> bool;

fn ptr(bytes: &[u8], at: usize) -> usize {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()) as usize
}

fn int(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn live(read: Read, control: usize) -> Option<bool> {
    if control == 0 {
        return Some(false);
    }
    let mut count = [0; 4];
    read(control.checked_add(8)?, &mut count).then(|| int(&count, 0) > 0)
}

// One bounded copy of the fixed group headers and of each nonempty vector.
// An unreadable or changing header must not be reported as an empty HUD.
pub fn rows(
    read: Read,
    headers: usize,
    groups: usize,
    effect: Option<usize>,
) -> Option<Vec<Value>> {
    let (stride, entry, mode, source) = match groups {
        35 => (0x90, 0xc0, 0x18, 0x54),
        45 => (0xa8, 0x120, 0x20, 0x60),
        _ => return None,
    };
    let mut table = vec![0; groups * 32];
    if !read(headers, &mut table) {
        return None;
    }
    let mut budget = 512usize;
    let mut found = Vec::new();
    for (group, vector) in table.chunks_exact(32).enumerate() {
        let start = ptr(vector, 8);
        let end = ptr(vector, 16);
        let size = end.checked_sub(start)?;
        if end > ptr(vector, 24) || size % stride != 0 {
            return None;
        }
        if size == 0 {
            continue;
        }
        budget = budget.checked_sub(size / stride)?;
        let mut bytes = vec![0; size];
        if start == 0 || !read(start, &mut bytes) {
            return None;
        }
        for (index, slot) in bytes.chunks_exact(stride).enumerate() {
            if int(slot, 0x30) != 115 || int(slot, 0x34) != 2 {
                continue;
            }
            // The HUD draws the first effect of the nested vector. Iterating
            // the rest only computes the time used for alpha modulation.
            let first = ptr(slot, 8);
            let last = ptr(slot, 16);
            let size = last.checked_sub(first)?;
            if last > ptr(slot, 24) || size % entry != 0 {
                return None;
            }
            if size == 0 {
                continue;
            }
            let mut data = [0; 0x70];
            if first == 0 || !read(first, &mut data) {
                return None;
            }
            let row = &data[..];
            if int(row, mode) != 2 || int(row, source) != 16 || int(row, source + 4) != 115 {
                continue;
            }
            let level = int(row, source + 8);
            let linked =
                effect.is_some_and(|e| e == ptr(row, mode - 8)) && live(read, ptr(row, mode - 16))?;
            let excluded = int(row, mode + 4) == 99999;
            found.push(
                json!({"group":group,"index":index,"source":[2,16,115,level],
                "level":level,"linked":linked,"excluded":excluded}),
            );
        }
    }
    let mut check = vec![0; table.len()];
    (read(headers, &mut check) && table == check).then_some(found)
}

// The HUD passes a null actor to the icon resolver, so use the global skill
// row. The actor's private skill can have a different cache state.
pub fn icon(read: Read, skill_table: usize, cache_offset: usize) -> Option<Value> {
    let row = skill_table.checked_add((16 * 512 + 115) * 24)?;
    let mut link = [0; 24];
    if !read(row, &mut link) || !live(read, ptr(&link, 8))? {
        return None;
    }
    let skill = ptr(&link, 16).checked_sub(0x10)?;
    let mut id = [0; 4];
    let mut data = [0; 0x94];
    if !read(skill.checked_add(0xa8)?, &mut id)
        || int(&id, 0) != 115
        || !read(skill.checked_add(cache_offset)?, &mut data)
    {
        return None;
    }
    let name = &data[0x48..];
    let len = ptr(name, 16);
    let cap = ptr(name, 24);
    if !(1..=256).contains(&len) || len > cap {
        return None;
    }
    let mut path = vec![0; 2 * len];
    if cap < 8 {
        path.copy_from_slice(&name[..len * 2]);
    } else if !read(ptr(name, 0), &mut path) {
        return None;
    }
    let chars = path
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect::<Vec<_>>();
    let path = String::from_utf16(&chars).ok()?;
    let loaded = ptr(&data, 0) != 0 && live(read, ptr(&data, 8))?;
    let frame = int(&data, 0x90);
    let mut check = [0; 24];
    (read(row, &mut check) && check == link)
        .then(|| json!({"path":path,"frame":frame,"loaded":loaded}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(address: usize, out: &mut [u8]) -> bool {
        match address {
            1 | 2 => {
                let stride = if address == 1 { 0x90 } else { 0xa8 };
                out[8..16].copy_from_slice(&100u64.to_le_bytes());
                out[16..24].copy_from_slice(&(100u64 + stride).to_le_bytes());
                out[24..32].copy_from_slice(&(100u64 + stride).to_le_bytes());
            }
            100 => {
                let (first, stride) = if out.len() == 0x90 {
                    (300u64, 0xc0)
                } else {
                    (600, 0x120)
                };
                out[8..16].copy_from_slice(&first.to_le_bytes());
                out[16..24].copy_from_slice(&(first + stride).to_le_bytes());
                out[24..32].copy_from_slice(&(first + stride).to_le_bytes());
                out[0x30] = 115;
                out[0x34] = 2;
            }
            300 | 600 => {
                let (mode, source) = if address == 300 {
                    (0x18, 0x54)
                } else {
                    (0x20, 0x60)
                };
                out[mode - 16] = 200;
                out[mode - 8] = 44;
                out[mode] = 2;
                out[mode + 4..mode + 8].copy_from_slice(&(-1i32).to_le_bytes());
                out[source] = 16;
                out[source + 4] = 115;
                out[source + 8] = 1;
            }
            208 => out[0] = 1,
            _ => return false,
        }
        true
    }
    #[test]
    fn buff_115_icon_uses_global_cache_and_preserves_case() {
        fn data(address: usize, out: &mut [u8]) -> bool {
            match address {
                n if n == (16 * 512 + 115) * 24 => {
                    out[8] = 80;
                    out[16..].copy_from_slice(&0x1010u64.to_le_bytes());
                }
                88 => out[0] = 1,
                0x10a8 => out[0] = 115,
                0x1fb8 | 0x1ff8 => {
                    out[0] = u8::from(address == 0x1fb8);
                    out[8] = 80;
                    out[0x48..0x4e].copy_from_slice(b"A\0b\0C\0");
                    out[0x58] = 3;
                    out[0x60] = 7;
                    out[0x90] = 132;
                }
                _ => return false,
            }
            true
        }
        assert_eq!(
            icon(data, 0, 0xfb8),
            Some(json!({"path":"AbC","frame":132,"loaded":true}))
        );
        assert_eq!(icon(data, 0, 0xff8).unwrap()["loaded"], false);
        assert!(icon(data, 0, 0).is_none());
    }

    #[test]
    fn buff_115_does_not_report_unreadable_nested_rows_as_missing() {
        assert!(rows(
            |addr, out| addr != 300 && fixture(addr, out),
            1,
            35,
            Some(44)
        )
        .is_none());
        assert!(rows(
            |addr, out| {
                if !fixture(addr, out) {
                    return false;
                }
                if addr == 100 {
                    out[16] ^= 1;
                }
                true
            },
            2,
            45,
            Some(44)
        )
        .is_none());
    }

    #[test]
    fn buff_115_checks_both_layouts_and_effect_lifetime() {
        for (addr, count) in [(1, 35), (2, 45)] {
            let row = &rows(fixture, addr, count, Some(44)).unwrap()[0];
            assert_eq!(row["source"], json!([2, 16, 115, 1]));
            assert_eq!(row["linked"], true);
            assert_eq!(row["excluded"], false);
            assert_eq!(
                rows(fixture, addr, count, None).unwrap()[0]["linked"],
                false
            );
        }
        assert!(rows(fixture, 3, 45, None).is_none());
        assert_eq!(rows(|_, _| true, 1, 35, None), Some(vec![]));
    }
}
