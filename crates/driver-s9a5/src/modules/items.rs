//! Inventory reads share the same native bag and equipment models as panels.
use super::*;
use inventory::{WearContainer, WearItem};

fn context(d: &mut S9a5Driver) -> DriverResult<(roster::Binding, u64)> {
    d.client_log.refresh();
    let binding = d
        .roster
        .filter(|_| d.client_log.character_select_entered() == Some(true))
        .ok_or_else(inventory::unavailable)?;
    Ok((binding, d.client_log.control_epoch()))
}

fn slot_known(row: &Value) -> bool {
    if row["occupancy"] == "unknown" {
        return false;
    }
    row["occupancy"] == "empty" || row["occupied"] == false || row["itemId"].is_u64()
}

fn inventory_complete(items: &Value) -> bool {
    items.as_object().is_some_and(|groups| {
        !groups.is_empty()
            && groups.values().all(|group| {
                group
                    .as_array()
                    .is_some_and(|rows| rows.iter().all(slot_known))
            })
    })
}

fn wearable_request_valid(p: &Value) -> bool {
    serde_json::from_value::<WearItem>(p.clone()).is_ok_and(|item| item.destination().is_ok())
}

pub(super) fn register(r: &mut Registry<S9a5Driver>, d: &S9a5Driver) {
    if !super::native_available(d, || {
        d.client_log.available() && d.roster.is_some() && inventory::supported()
    }) {
        for id in ["warehouse.list", "warehouse.slots"] {
            r.disabled(Kind::Query, id, "1.0", "inventory_model_unavailable");
        }
        r.disabled(
            Kind::Query,
            "inventory.wearable_slots",
            "1.1",
            "inventory_model_unavailable",
        );
        r.disabled(
            Kind::Action,
            "equipment.change_worn_item",
            "1.1",
            "inventory_model_unavailable",
        );
        return;
    }

    r.query("warehouse.list", TOWN, |d, _| {
        let (binding, epoch) = context(d)?;
        let value = inventory::warehouses(binding, epoch)?;
        // The two loaded models do not prove how many other vaults exist.
        let scope = json!({"characterId":value["characterId"],"coverage":"loaded_models"});
        Ok(sample(value, scope, false))
    });
    r.options(
        Kind::Query,
        "warehouse.list",
        "1.0",
        json!({
        "containers":["personal_vault","account_vault"],"exhaustive":false,
        "ownerRefScope":"instance_character","warehouseGoldOwner":"account"}),
    );
    r.options(
        Kind::Query,
        "warehouse.slots",
        "1.0",
        json!({
        "containers":["personal_vault","account_vault"],"implicitSwitch":false,
        "warehouseGoldOwner":"account"}),
    );
    r.query("warehouse.slots", TOWN, |d, p| {
        let (binding, epoch) = context(d)?;
        let value = inventory::warehouse_slots(
            binding,
            epoch,
            parse(p["ownerRef"].clone())?,
            parse(p["warehouseRef"].clone())?,
        )?;
        let complete = value["slots"]
            .as_array()
            .is_some_and(|slots| slots.iter().all(slot_known))
            && (value["owner"] != "account" || value["warehouseGold"].is_u64());
        Ok(sample(value, p, complete))
    });

    let runes = super::native_available(d, || {
        inventory::binding().is_some_and(talisman_inventory::rune_supported)
    });
    let groups = [
        WearContainer::Main,
        WearContainer::Avatar,
        WearContainer::Pet,
        WearContainer::Talisman,
        WearContainer::Jade,
    ];
    let mut parts = serde_json::Map::new();
    let mut names = Vec::new();
    let mut allowed_parts = std::collections::BTreeSet::new();
    for group in groups {
        if super::native_available(d, || {
            inventory::binding().is_some_and(|base| group.matches_build(base))
        }) {
            names.push(group.name());
            let available = group.part_names(runes);
            allowed_parts.extend(available.iter().copied());
            parts.insert(group.name().into(), json!(available));
        }
    }
    r.query_version("inventory.wearable_slots", "1.1", TOWN, |d, p| {
        let (binding, _) = context(d)?;
        let group = parse::<WearContainer>(p["container"].clone())?;
        let value = inventory::wearables(binding, group)?;
        let scope = json!({"characterId":value["characterId"],"container":group.name()});
        let complete = inventory_complete(&value["inventory"]);
        Ok(sample(value, scope, complete))
    });
    r.limits(
        Kind::Query,
        "inventory.wearable_slots",
        "1.1",
        json!({"container":{"enum":names}}),
    );
    if !super::native_available(d, inventory::wear_supported) {
        r.disabled(
            Kind::Action,
            "equipment.change_worn_item",
            "1.1",
            "wear_controls_unavailable",
        );
        return;
    }
    r.action_version(
        "equipment.change_worn_item",
        "1.1",
        ActionCapability {
            kind: "dnf.equipment.change_worn_item",
            evidence: ActionEvidence::DispatchOnly,
            transport: "native_inventory",
            scenes: TOWN,
        },
        |d, p| {
            let request = parse::<WearItem>(p)?;
            let (binding, _) = context(d)?;
            inventory::wear_item(binding, request).map(dispatched)
        },
    );
    r.options(
        Kind::Action,
        "equipment.change_worn_item",
        "1.1",
        json!({
            "partsByContainer":parts,"runeAutoReturn":runes,
            "limits":{"container":{"enum":names},"bagSlot":{"maximum":319},"wornSlot":{"enum":allowed_parts}}
        }),
    );
    r.check_action_args("equipment.change_worn_item", "1.1", wearable_request_valid);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(container: &str, slot: u32, part: &str) -> Value {
        json!({"characterId":4,"container":container,"bagSlot":slot,"bagItemId":42,
            "wornSlot":part,"wornItemId":null})
    }

    #[test]
    fn s9a5_worn_ends_require_explicit_null_and_different_templates() {
        let mut p = request("main", 9, "top");
        assert!(wearable_request_valid(&p));
        p["wornItemId"] = json!(42);
        assert!(!wearable_request_valid(&p));
        p["wornItemId"] = json!(43);
        assert!(wearable_request_valid(&p));
        p["bagItemId"] = Value::Null;
        assert!(wearable_request_valid(&p));
        for key in [
            "bagItemId",
            "wornItemId",
            "characterId",
            "container",
            "wornSlot",
            "bagSlot",
        ] {
            let mut missing = p.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(!wearable_request_valid(&missing), "{key}");
        }
        p["wornItemId"] = Value::Null;
        assert!(!wearable_request_valid(&p));
    }

    #[test]
    fn s9a5_all_wearable_partitions_and_socket_return_are_checked() {
        for (group, part, first, last) in [
            ("main", "weapon", 9, 64),
            ("avatar", "weapon", 0, 119),
            ("pet", "pet", 0, 159),
            ("pet", "pet_artifact_blue", 160, 215),
            ("talisman", "talisman_1", 0, 79),
            ("talisman", "rune_9", 80, 319),
            ("jade", "jade", 0, 99),
            ("jade", "blue_3", 100, 199),
        ] {
            assert!(
                wearable_request_valid(&request(group, first, part)),
                "{group}/{part}"
            );
            assert!(wearable_request_valid(&request(group, last, part)));
            if first > 0 {
                assert!(!wearable_request_valid(&request(group, first - 1, part)));
            }
            assert!(!wearable_request_valid(&request(group, last + 1, part)));
            assert!(!wearable_request_valid(&request(group, first, "invalid")));
        }
        let mut rune = request("talisman", 0, "rune_1");
        assert!(!wearable_request_valid(&rune));
        rune["bagItemId"] = Value::Null;
        rune["wornItemId"] = json!(7);
        assert!(wearable_request_valid(&rune));
        rune["bagSlot"] = json!(80);
        assert!(!wearable_request_valid(&rune));
        rune["bagItemId"] = json!(22);
        assert!(!wearable_request_valid(&rune));
    }

    #[test]
    fn s9a5_inventory_missing_template_and_unknown_occupancy_remain_incomplete() {
        assert!(!inventory_complete(
            &json!({"slots":[{"occupancy":"unknown"}]})
        ));
        assert!(!inventory_complete(
            &json!({"slots":[{"occupancy":"occupied","itemId":null}]})
        ));
        assert!(!inventory_complete(&json!({"runes":[{"itemId":null}]})));
        assert!(inventory_complete(
            &json!({"slots":[{"occupancy":"empty"}],"worn":[{"occupied":false}],"sockets":[{"occupied":true,"itemId":8}]})
        ));
    }
}
