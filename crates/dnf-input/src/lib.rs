//! Captured key tables and chord rules. Each version supplies its own binding IDs.
use serde_json::{json, Value};

pub const KEY_COUNT: usize = 134;
pub type KeyTable = [u8; KEY_COUNT * 4];

pub fn run_lead(first: &str, lead_frames: u64) -> bool {
    lead_frames > 0 && matches!(first, "I02" | "I04")
}

pub fn valid_chord(
    first: &str,
    second: &str,
    run: bool,
    lead_frames: u64,
    allowed: impl Fn(&str) -> bool,
) -> bool {
    first != second && allowed(first) && allowed(second) && (!run || run_lead(first, lead_frames))
}

pub fn scan_code(keys: &[u8], logical: usize) -> Option<u8> {
    let offset = logical.checked_mul(4)?;
    let bytes = keys.get(offset..offset.checked_add(4)?)?;
    let code = u32::from_le_bytes(bytes.try_into().ok()?);
    u8::try_from(code).ok().filter(|&code| code != 0)
}

/// The client exposes every requested index, including unbound keys.
pub fn key_bindings(table: Option<&KeyTable>, ids: Option<Vec<usize>>) -> Value {
    let Some(table) = table else {
        return json!({"status":"not_ready","reason":"keyboard_unavailable"});
    };
    let rows: Vec<_> = ids
        .unwrap_or_else(|| (0..KEY_COUNT).collect())
        .into_iter()
        .map(|id| json!({"engineKeyIndex":id,"scanCode":scan_code(table,id)}))
        .collect();
    json!({"status":"ready","source":"native_keyboard","bindings":rows})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_checks_both_bindings_before_allowing_a_run() {
        let allowed = |id: &str| matches!(id, "I02" | "I04" | "K10");
        assert!(valid_chord("K10", "I04", false, 0, allowed));
        assert!(valid_chord("I02", "K10", true, 1, allowed));
        assert!(valid_chord("I04", "K10", true, 1, allowed));
        for (a, b, lead) in [
            ("I04", "I04", 1),
            ("I02", "X10", 1),
            ("K10", "I02", 1),
            ("I02", "K10", 0),
        ] {
            assert!(!valid_chord(a, b, true, lead, allowed));
        }
    }

    #[test]
    fn scan_codes_reject_unbound_truncated_and_oversized_values() {
        for code in [0u32, 1, 2, 255, 256, 257, u32::MAX] {
            let bytes = code.to_le_bytes();
            let expected = (1..=255).contains(&code).then_some(code as u8);
            assert_eq!(scan_code(&bytes, 0), expected);
            for n in 0..4 {
                assert_eq!(scan_code(&bytes[..n], 0), None);
            }
            for index in [1, usize::MAX / 4, usize::MAX] {
                assert_eq!(scan_code(&bytes, index), None);
            }
        }
    }

    #[test]
    fn binding_query_distinguishes_missing_table_all_empty_and_repeated_ids() {
        let mut keys = [0; KEY_COUNT * 4];
        keys[133 * 4] = 255;
        assert_eq!(
            key_bindings(None, None),
            json!({"status":"not_ready","reason":"keyboard_unavailable"})
        );
        let read = |ids| key_bindings(Some(&keys), ids);
        assert_eq!(read(None)["bindings"].as_array().unwrap().len(), 134);
        assert_eq!(read(Some(vec![]))["bindings"], json!([]));
        assert_eq!(
            read(Some(vec![133, 0, 133])),
            json!({
                "status":"ready","source":"native_keyboard",
                "bindings":[{"engineKeyIndex":133,"scanCode":255},
                            {"engineKeyIndex":0,"scanCode":null},
                            {"engineKeyIndex":133,"scanCode":255}]
            })
        );
    }
}
