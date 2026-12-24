//! Synthetic layouts only. No client build or production Mock advertises these fixtures.
use driver_api::{ApiVersion, DriverError, DriverInfo, DriverResult, DRIVER_API_VERSION};
use driver_dnf_core::{sample, BasicDriver, DriverV1, Kind, ModuleDriver, Registry};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const API: ApiVersion = ApiVersion { major: 1, minor: 2 };
const CONTAINERS: &[&str] = &["main", "avatar", "pet"];
const GROUPS: &[&str] = &["equipment", "avatar", "pet"];

#[derive(Default)]
struct Fixture {
    equipment: &'static [&'static str],
    // The test changes the active window independently of read-only queries.
    window: Arc<Mutex<Window>>,
}

#[derive(Default)]
struct Window {
    selected: u8,
    generation: u32,
}

impl Window {
    fn reference(&self, index: u8) -> String {
        format!("store/{}/{index}", self.generation)
    }
}

fn town(value: Value, complete: bool) -> Value {
    sample(value, json!({"scene":"town","character":"A"}), complete)
}

fn parts(fixture: &Fixture, args: &Value) -> Value {
    let group = args["group"].as_str().unwrap_or("equipment");
    let parts = match group {
        "equipment" => fixture.equipment,
        "avatar" => &["top", "weapon"],
        "pet" => &["red", "blue"],
        _ => panic!("unadvertised group reached the reader"),
    };
    json!({"group":group,"parts":parts})
}

fn driver(fixture: Fixture) -> impl DriverV1 {
    let mut registry = Registry::<BasicDriver<Fixture>>::new();
    registry.catalog(include_str!("container-contracts.json"));
    registry.catalog(include_str!("../../../contracts/warehouse.json"));
    registry.query("inventory.containers", &["town"], |_, _| {
        let containers: Vec<_> = CONTAINERS.iter().map(|c| json!({"container":c})).collect();
        Ok(town(json!({"containers":containers}), true))
    });
    registry.query("inventory.slots", &["town"], |_, args| {
        let container = args["container"].as_str().unwrap_or("main");
        let slot = match container {
            "main" => json!({"slot":5,"occupancy":"occupied","instanceId":"item-A"}),
            "avatar" => json!({"slot":5,"occupancy":"empty"}),
            "pet" => json!({"slot":5,"occupancy":"unknown"}),
            _ => panic!("unadvertised container reached the reader"),
        };
        Ok(town(
            json!({"container":container,"slots":[slot]}),
            slot["occupancy"] != "unknown",
        ))
    });
    registry.limits(
        Kind::Query,
        "inventory.slots",
        "1.0",
        json!({"container":{"enum":CONTAINERS}}),
    );
    registry.query("equipment.parts", &["town"], |d, args| {
        Ok(town(parts(&d.client, &args), true))
    });
    registry.query("equipment.slots", &["town"], |d, args| {
        let mut value = parts(&d.client, &args);
        let slots: Vec<_> = value["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|part| json!({"part":part,"group":value["group"],"occupancy":"empty"}))
            .collect();
        value["slots"] = json!(slots);
        Ok(town(value, true))
    });
    for id in ["equipment.parts", "equipment.slots"] {
        registry.limits(Kind::Query, id, "1.0", json!({"group":{"enum":GROUPS}}));
    }
    registry.query("warehouse.list", &["town"], |d, _| {
        let window = d.client.window.lock().unwrap();
        let warehouses = [1, 2].map(|index| {
            json!({
                "ownerType":"character","ownerRef":"char/A","warehouseRef":window.reference(index),
                "index":index,"selected":window.selected == index
            })
        });
        Ok(town(json!({"warehouses":warehouses}), true))
    });
    registry.query("warehouse.slots", &["town"], |d, args| {
        let window = d.client.window.lock().unwrap();
        if args["ownerRef"] != "char/A" || args["warehouseRef"] != window.reference(window.selected)
        {
            return Err(DriverError::new("stale_target", "Warehouse window changed"));
        }
        Ok(town(
            json!({"ownerRef":args["ownerRef"],"warehouseRef":args["warehouseRef"],
            "slots":[{"slot":5,"occupancy":"occupied","itemId":42,"count":1,
                "instanceId":format!("item/{}",window.selected)}]}),
            true,
        ))
    });
    ModuleDriver::new(
        BasicDriver {
            client: fixture,
            info: DriverInfo {
                driver: "fixture".into(),
                build: "test".into(),
                api: DRIVER_API_VERSION,
                capabilities: vec![],
                extensions: vec![],
            },
            state: |_| Ok(json!({"scene":"town","character":"A"})),
        },
        registry,
    )
}

fn query(d: &mut impl DriverV1, id: &str, args: Value) -> DriverResult<Value> {
    d.extension_for_api(
        "dnf.query",
        json!({"id":id,"contractVersion":"1.0","args":args}),
        API,
    )
}

fn choices(d: &mut impl DriverV1, id: &str, key: &str) -> Value {
    let description = d
        .extension_for_api(
            "dnf.contracts",
            json!({"type":"query","id":id,"contractVersion":"1.0"}),
            API,
        )
        .unwrap();
    let [row] = description["contracts"].as_array().unwrap().as_slice() else {
        panic!("expected exactly one contract for {id}");
    };
    assert_eq!(row["implementation"], "implemented");
    assert_eq!(row["binding"]["name"], "dnf.query");
    row["options"]["limits"][key]["enum"].clone()
}

#[test]
fn inventory_defaults_to_main_and_keeps_empty_distinct_from_unknown() {
    let mut d = driver(Fixture::default());
    let listed = query(&mut d, "inventory.containers", json!({})).unwrap();
    let names: Vec<_> = listed["value"]["containers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["container"].as_str().unwrap())
        .collect();
    assert_eq!(
        choices(&mut d, "inventory.slots", "container"),
        json!(names)
    );
    assert_eq!(
        query(&mut d, "inventory.slots", json!({})).unwrap()["value"]["container"],
        "main"
    );
    for (name, occupancy) in [
        ("main", "occupied"),
        ("avatar", "empty"),
        ("pet", "unknown"),
    ] {
        assert!(names.contains(&name));
        let result = query(&mut d, "inventory.slots", json!({"container":name})).unwrap();
        assert_eq!(result["value"]["container"], name);
        assert_eq!(result["value"]["slots"][0]["occupancy"], occupancy);
        assert_eq!(result["complete"], occupancy != "unknown");
    }
    assert_eq!(
        query(&mut d, "inventory.slots", json!({"container":"rune"}))
            .unwrap_err()
            .code,
        "missing_option"
    );
}

#[test]
fn equipment_uses_group_and_part_names_across_layouts() {
    for (equipment, earring) in [
        (&["weapon", "top"][..], false),
        (&["top", "earring", "weapon"][..], true),
    ] {
        let mut d = driver(Fixture {
            equipment,
            ..Fixture::default()
        });
        for id in ["equipment.parts", "equipment.slots"] {
            assert_eq!(choices(&mut d, id, "group"), json!(GROUPS));
            assert_eq!(
                query(&mut d, id, json!({"group":"unlisted"}))
                    .unwrap_err()
                    .code,
                "missing_option"
            );
        }
        let default = query(&mut d, "equipment.parts", json!({})).unwrap();
        assert_eq!(default["value"]["group"], "equipment");
        assert_eq!(default["complete"], true);
        assert_eq!(
            default["value"]["parts"]
                .as_array()
                .unwrap()
                .contains(&json!("earring")),
            earring
        );
        for group in GROUPS {
            let args = json!({"group":group});
            let names = query(&mut d, "equipment.parts", args.clone()).unwrap();
            let read = query(&mut d, "equipment.slots", args).unwrap();
            let slots = read["value"]["slots"].as_array().unwrap();
            assert_eq!(
                slots.iter().any(|s| s["part"] == "earring"),
                *group == "equipment" && earring
            );
            for part in names["value"]["parts"].as_array().unwrap() {
                assert!(slots
                    .iter()
                    .any(|s| s["group"] == *group && s["part"] == *part));
            }
        }
    }
}

#[test]
fn warehouse_slot_identity_includes_owner_selected_store_and_generation() {
    let fixture = Fixture::default();
    let window = fixture.window.clone();
    let show = |index| {
        let mut view = window.lock().unwrap();
        view.selected = index;
        view.generation += 1;
    };
    show(1);
    let mut d = driver(fixture);
    let selected = |d: &mut _, expected| {
        let list = query(d, "warehouse.list", json!({})).unwrap();
        let entries = list["value"]["warehouses"].as_array().unwrap();
        let target = |entry: &Value| json!({"ownerRef":entry["ownerRef"],"warehouseRef":entry["warehouseRef"]});
        let other = entries.iter().find(|e| e["selected"] == false).unwrap();
        assert_eq!(
            query(d, "warehouse.slots", target(other)).unwrap_err().code,
            "stale_target"
        );
        let entry = entries.iter().find(|e| e["selected"] == true).unwrap();
        assert_eq!(entry["index"], expected);
        assert_eq!(entry["ownerType"], "character");
        target(entry)
    };
    let read = |d: &mut _, target: &Value| query(d, "warehouse.slots", target.clone());
    let first = selected(&mut d, 1);
    let a = read(&mut d, &first).unwrap();
    // An index is a label, not a substitute for the sampled reference.
    assert_eq!(
        read(&mut d, &json!({"ownerRef":first["ownerRef"],"index":1}))
            .unwrap_err()
            .code,
        "INVALID_PARAMS"
    );
    let mut wrong_owner = first.clone();
    wrong_owner["ownerRef"] = json!("account/A");
    assert_eq!(read(&mut d, &wrong_owner).unwrap_err().code, "stale_target");
    show(2);
    assert_eq!(read(&mut d, &first).unwrap_err().code, "stale_target");
    let second = selected(&mut d, 2);
    assert_eq!(first["ownerRef"], second["ownerRef"]);
    assert_ne!(first["warehouseRef"], second["warehouseRef"]);
    let b = read(&mut d, &second).unwrap();
    let (a, b) = (&a["value"]["slots"][0], &b["value"]["slots"][0]);
    for key in ["slot", "itemId", "count"] {
        assert_eq!(a[key], b[key]);
    }
    assert_ne!(a["instanceId"], b["instanceId"]);
    show(2); // Same store after a window rebuild.
    assert_eq!(read(&mut d, &second).unwrap_err().code, "stale_target");
    let refreshed = selected(&mut d, 2);
    assert!(read(&mut d, &refreshed).is_ok());
    show(1);
    assert_eq!(read(&mut d, &first).unwrap_err().code, "stale_target");
    let reopened = selected(&mut d, 1);
    assert!(read(&mut d, &reopened).is_ok());
}
