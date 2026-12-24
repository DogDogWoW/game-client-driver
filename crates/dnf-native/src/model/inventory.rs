use crate::{DriverEvent, Occupancy, PanelSlot};
use serde_json::json;
use std::collections::BTreeMap;

/// Describe a balanced quantity change across two slots in adjacent samples.
/// It cannot establish what operation caused the change.
pub fn inventory_stack_redistributions(
    character: &str,
    before: &[PanelSlot],
    after: &[PanelSlot],
) -> Vec<DriverEvent> {
    if before.len() != after.len()
        || before
            .iter()
            .zip(after)
            .any(|(old, new)| old.slot != new.slot)
    {
        return Vec::new();
    }
    let mut changes = BTreeMap::<u32, Vec<Option<StackDelta<'_>>>>::new();
    for (old, new) in before.iter().zip(after) {
        if (old.occupancy, old.item_id, old.count) == (new.occupancy, new.item_id, new.count) {
            continue;
        }
        if let Some(id) = old.item_id.or(new.item_id) {
            changes
                .entry(id)
                .or_default()
                .push(stack_delta(old, new, id));
            if let Some(new_id) = new.item_id.filter(|&new_id| new_id != id) {
                changes.entry(new_id).or_default().push(None);
            }
        }
    }
    changes.into_iter().filter_map(|(item, changes)| {
        let [Some(first), Some(second)] = changes.as_slice() else { return None; };
        let (from, to) = if first.delta < 0 { (first, second) } else { (second, first) };
        if to.delta <= 0 || from.delta != -to.delta || from.category != to.category || from.container != to.container {
            return None;
        }
        Some(DriverEvent {
            kind: "inventory.stack_redistributed".into(),
            data: json!({"character":character,"container":from.container,"category":from.category,
                "itemId":item,"count":to.delta,"evidence":"balanced_slot_counts",
                "from":{"slot":from.slot,"beforeCount":from.before,"afterCount":from.after},
                "to":{"slot":to.slot,"beforeCount":to.before,"afterCount":to.after}}),
        })
    }).collect()
}

struct StackDelta<'a> {
    slot: &'a str,
    container: &'a str,
    category: &'a str,
    before: u32,
    after: u32,
    delta: i64,
}

fn stack_delta<'a>(before: &'a PanelSlot, after: &'a PanelSlot, id: u32) -> Option<StackDelta<'a>> {
    let known_count = |slot: &PanelSlot| match slot.occupancy {
        Occupancy::Empty if slot.item_id.is_none() && slot.count.is_none() => Some(0),
        Occupancy::Occupied if slot.item_id == Some(id) => slot.count.filter(|&count| count > 0),
        _ => None,
    };
    let container = after.container.as_deref()?;
    let category = after.category.as_deref()?;
    if before.container.as_deref() != Some(container)
        || before.category.as_deref() != Some(category)
    {
        return None;
    }
    let (before, after_count) = (known_count(before)?, known_count(after)?);
    Some(StackDelta {
        slot: &after.slot,
        container,
        category,
        before,
        after: after_count,
        delta: i64::from(after_count) - i64::from(before),
    })
}

/// Report unique equipment IDs that appear in different slots of the same bag.
pub fn inventory_equipment_relocations(
    character: &str,
    before: &[PanelSlot],
    after: &[PanelSlot],
) -> Vec<DriverEvent> {
    if before.len() != after.len() {
        return Vec::new();
    }

    let mut slots_by_item = BTreeMap::<(&str, u32), [(Option<&PanelSlot>, bool); 2]>::new();
    let mut unreadable = std::collections::BTreeSet::new();
    for (old, new) in before.iter().zip(after) {
        if old.slot != new.slot || old.container != new.container || old.category != new.category {
            return Vec::new();
        }
        let Some(container) = new.container.as_deref() else {
            continue;
        };
        if new.category.as_deref() != Some("equipment") {
            continue;
        }
        for (index, row) in [old, new].into_iter().enumerate() {
            match (row.occupancy, row.item_id) {
                (Occupancy::Empty, None) => {}
                (Occupancy::Occupied, Some(id)) => {
                    let (slot, duplicate) =
                        &mut slots_by_item.entry((container, id)).or_default()[index];
                    *duplicate |= slot.replace(row).is_some();
                }
                _ => {
                    unreadable.insert(container);
                }
            }
        }
    }

    slots_by_item
        .into_iter()
        .filter_map(|((container, item_id), slots)| {
            let [(Some(from), false), (Some(to), false)] = slots else {
                return None;
            };
            if from.slot == to.slot || unreadable.contains(container) {
                return None;
            }
            let instance = match (from.instance_id.as_deref(), to.instance_id.as_deref()) {
                (Some(old), Some(new)) if old != new => return None,
                (Some(old), Some(_)) => Some(old),
                _ => None,
            };
            let evidence = if instance.is_some() {
                "matching_instance_id"
            } else {
                "balanced_slot_item_ids"
            };
            Some(DriverEvent {
                kind: "inventory.equipment_relocated".into(),
                data: json!({"character":character,"container":container,"category":"equipment",
                    "itemId":item_id,"instanceId":instance,"evidence":evidence,
                    "from":{"slot":from.slot},"to":{"slot":to.slot}}),
            })
        })
        .collect()
}

#[cfg(test)]
#[test]
fn stack_redistribution_requires_two_known_balanced_changes() {
    let slot = |name: &str, count: Option<u32>| PanelSlot {
        slot: name.into(),
        container: Some("main".into()),
        category: Some("consumable".into()),
        occupancy: if count == Some(0) {
            Occupancy::Empty
        } else {
            Occupancy::Occupied
        },
        item_id: (count != Some(0)).then_some(500),
        count: count.filter(|&count| count > 0),
        ..Default::default()
    };
    let before = [
        slot("65", Some(3)),
        slot("70", Some(0)),
        slot("71", Some(3)),
    ];
    let after = [
        slot("65", Some(1)),
        slot("70", Some(2)),
        slot("71", Some(3)),
    ];
    let events = inventory_stack_redistributions("QA", &before, &after);
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].data["from"],
        json!({"slot":"65","beforeCount":3,"afterCount":1})
    );
    assert_eq!(
        events[0].data["to"],
        json!({"slot":"70","beforeCount":0,"afterCount":2})
    );
    for third in [slot("71", Some(2)), slot("71", None)] {
        let ambiguous = [after[0].clone(), after[1].clone(), third];
        assert!(inventory_stack_redistributions("QA", &before, &ambiguous).is_empty());
    }
    assert!(inventory_stack_redistributions("QA", &before, &before).is_empty());
    assert!(inventory_stack_redistributions("QA", &before, &after[..2]).is_empty());
    let unbalanced = [after[0].clone(), slot("70", Some(1)), after[2].clone()];
    assert!(inventory_stack_redistributions("QA", &before, &unbalanced).is_empty());
}

#[cfg(test)]
#[test]
fn equipment_relocation_requires_unique_known_item_ids() {
    let slot = |name: &str, item_id: Option<u32>, instance: Option<&str>| PanelSlot {
        slot: name.into(),
        container: Some("main".into()),
        category: Some("equipment".into()),
        occupancy: if item_id.is_some() {
            Occupancy::Occupied
        } else {
            Occupancy::Empty
        },
        item_id,
        instance_id: instance.map(str::to_owned),
        ..Default::default()
    };
    let before = [
        slot("9", Some(10), Some("a")),
        slot("10", Some(11), None),
        slot("11", None, None),
    ];
    let after = [
        slot("9", Some(11), None),
        slot("10", None, None),
        slot("11", Some(10), Some("a")),
    ];
    let events = inventory_equipment_relocations("QA", &before, &after);
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0].data,
        json!({"character":"QA","container":"main","category":"equipment",
        "itemId":10,"instanceId":"a","evidence":"matching_instance_id","from":{"slot":"9"},"to":{"slot":"11"}})
    );
    assert_eq!(events[1].data["evidence"], "balanced_slot_item_ids");
    assert!(events[1].data["instanceId"].is_null());

    let mut replacement = after.clone();
    replacement[2].instance_id = Some("b".into());
    assert_eq!(
        inventory_equipment_relocations("QA", &before, &replacement).len(),
        1
    );
    replacement[1].occupancy = Occupancy::Unknown;
    assert!(inventory_equipment_relocations("QA", &before, &replacement).is_empty());

    let mut duplicate = before.clone();
    duplicate[2] = slot("11", Some(10), Some("b"));
    assert_eq!(
        inventory_equipment_relocations("QA", &duplicate, &after).len(),
        1
    );
    assert!(inventory_equipment_relocations("QA", &before, &after[..2]).is_empty());
}
