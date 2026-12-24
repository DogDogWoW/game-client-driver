//! Public views of already sampled data. The caller owns scene and object lifetimes.
use serde_json::{json, Value};

pub mod dungeon;

#[derive(Debug, PartialEq, Eq)]
pub enum MatchError {
    Missing,
    Ambiguous,
}

/// Stop at the second match. A display order must never break a tie.
pub fn unique<T>(mut matches: impl Iterator<Item = T>) -> Result<T, MatchError> {
    let row = matches.next().ok_or(MatchError::Missing)?;
    if matches.next().is_some() {
        return Err(MatchError::Ambiguous);
    }
    Ok(row)
}

/// Resolve the name before checking an optional slot.
pub fn unique_named<'a, T>(
    rows: impl IntoIterator<Item = (T, &'a str)>,
    name: &str,
) -> Result<T, MatchError> {
    unique(
        rows.into_iter()
            .filter_map(|(row, candidate)| (candidate == name).then_some(row)),
    )
}

/// List identity and position independently of the local interaction menu.
pub fn town_npcs(mut town: Value) -> Option<(Value, bool)> {
    let mut complete = true;
    town.as_object_mut()?.retain(|key, _| key == "npcs");
    for npc in town.get_mut("npcs")?.as_array_mut()? {
        complete &= npc["position"].is_object();
        npc.as_object_mut()?
            .retain(|key, _| matches!(key.as_str(), "npcId" | "npcRef" | "position"));
    }
    Some((town, complete))
}

pub fn occupied_roster<S: Into<Value>>(rows: impl IntoIterator<Item = (S, String)>) -> Value {
    let characters: Vec<_> = rows
        .into_iter()
        .map(|(slot, name)| {
            let slot: Value = slot.into();
            json!({"slot":slot,"name":name})
        })
        .collect();
    json!({"characters":characters})
}

pub fn inventory_window(open: Option<bool>, reference: Option<&str>) -> Value {
    json!({"open":open,"windowRef":reference})
}

pub fn window_known(view: &Value) -> bool {
    view["open"] == false || (view["open"] == true && view["windowRef"].is_string())
}

pub fn carried_gold(character: Option<&str>, gold: Option<u64>) -> Value {
    let status = if gold.is_some() {
        "loaded"
    } else {
        "not_loaded"
    };
    json!({"status":status,"character":character,"gold":gold,"source":"client_main_wallet"})
}

pub fn wallet_known(value: &Value) -> bool {
    value["status"] == "loaded" && value["gold"].is_number()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_resolution_keeps_logical_slots_and_rejects_duplicates() {
        let rows = [(8, "A"), (3, "B"), (5, "B")];
        assert_eq!(unique_named(rows, "A"), Ok(8));
        assert_eq!(unique_named(rows, "a"), Err(MatchError::Missing));
        assert_eq!(unique_named(rows, "B"), Err(MatchError::Ambiguous));
        assert_eq!(
            occupied_roster([(8, "A".into()), (3, "B".into())]),
            json!({"characters":[{"slot":8,"name":"A"},{"slot":3,"name":"B"}]})
        );
    }

    #[test]
    fn unreadable_windows_and_wallets_are_not_closed_or_empty() {
        assert!(!window_known(&inventory_window(None, None)));
        assert!(!window_known(&inventory_window(Some(true), None)));
        assert!(window_known(&inventory_window(Some(true), Some("w"))));
        assert!(window_known(&inventory_window(Some(false), None)));
        assert!(!wallet_known(&carried_gold(Some("A"), None)));
        assert!(wallet_known(&carried_gold(Some("A"), Some(0))));
        assert_eq!(
            carried_gold(None, None),
            json!({"status":"not_loaded","character":null,"gold":null,"source":"client_main_wallet"})
        );
    }
}
