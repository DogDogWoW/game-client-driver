//! Only the player's buffcontrol/IDC_COMBOX_BUF_HPMAX. Selection is a native
//! combo event. HP and any lock remain the training panel's responsibility.
use super::{ApiVersion, DriverError, DriverResult, Extension};
use serde_json::{Value, json};

pub fn descriptor(name: &str) -> Extension {
    Extension {
        name: name.into(),
        version: ApiVersion::V1,
        params: json!({"type":"object","additionalProperties":false,"properties":{
            "percent":{"type":"integer","minimum":0,"maximum":100},
            "index":{"type":"integer","minimum":0,"maximum":100}},
            "dependentRequired":{"index":["percent"]}}),
        result: json!({"type":"object","required":["status","selectedIndex","percent","options"]}),
    }
}

pub struct Selection {
    percent: i32,
    index: Option<usize>,
}

pub fn parse(params: Value) -> DriverResult<Option<Selection>> {
    if params == json!({}) {
        return Ok(None);
    }
    if let Some(n @ 0..=100) = params.get("percent").and_then(Value::as_u64) {
        if params == json!({"percent":n}) {
            return Ok(Some(Selection { percent: n as i32, index: None }));
        }
        if let Some(i @ 0..=100) = params.get("index").and_then(Value::as_u64) {
            if params == json!({"percent":n,"index":i}) {
                return Ok(Some(Selection { percent: n as i32, index: Some(i as usize) }));
            }
        }
    }
    Err(DriverError::new(
        "invalid_params",
        "Expected an empty object or an integral percent with optional matching index",
    ))
}

#[derive(PartialEq)]
pub struct Menu {
    pub control: usize,
    pub listener: usize,
    pub index: usize,
    pub options: Vec<i32>,
    pub visible: bool,
    pub enabled: bool,
}

pub fn request(
    selection: Option<Selection>,
    sample: impl Fn() -> Option<Menu>,
    select: impl FnOnce(usize, usize),
    invoke: impl FnOnce(&Menu),
) -> DriverResult<Value> {
    let stale = || DriverError::new("stale_node", "Refresh the training health selector");
    let pending = || {
        DriverError::new(
            "outcome_unknown",
            "Selection changed or could not be verified. Read back before any further action",
        )
    };
    let mut menu = sample().ok_or_else(stale)?;
    let original_index = menu.index;
    let original = *menu.options.get(menu.index).ok_or_else(stale)?;
    let mut submitted = false;
    if let Some(Selection { percent: value, index }) = selection {
        if !menu.enabled || !menu.visible {
            return Err(stale());
        }
        let mut matches = menu
            .options
            .iter()
            .enumerate()
            .filter(|(i, n)| **n == value && index.is_none_or(|expected| *i == expected));
        let index = matches
            .next()
            .filter(|_| matches.next().is_none())
            .map(|(i, _)| i)
            .ok_or_else(|| DriverError::new("invalid_params", "No unique matching HP option"))?;
        if index != menu.index {
            if sample().as_ref() != Some(&menu) {
                return Err(stale());
            }
            select(menu.control, index);
            menu.index = index;
            if sample().as_ref() != Some(&menu) {
                return Err(pending());
            }
            invoke(&menu);
            submitted = true;
            if sample().as_ref() != Some(&menu) {
                return Err(pending());
            }
        }
    }
    Ok(
        json!({"status":if submitted {"submitted"} else {"observed"},
        "supportsIndex":true,"originalIndex":original_index,
        "transport":submitted.then_some("native_combo_event_24"),"selectedIndex":menu.index,
        "percent":menu.options[menu.index],"originalPercent":original,"options":menu.options,
        "visible":menu.visible,"enabled":menu.enabled,"locked":null}),
    )
}

#[test]
fn training_hp_only_publishes_once_after_confirmed_selection() {
    use std::cell::Cell;
    let current = Cell::new(0);
    let fired = Cell::new(0);
    let menu = || {
        Some(Menu {
            control: 1,
            listener: 2,
            index: current.get(),
            options: vec![0, 50, 100, 10, 10],
            visible: true,
            enabled: true,
        })
    };
    let run = |n| {
        request(
            n,
            menu,
            |_, i| current.set(i),
            |_| fired.set(fired.get() + 1),
        )
    };
    let percent = |n: i32| parse(json!({"percent":n})).unwrap();
    let indexed = |n: i32, i: usize| parse(json!({"percent":n,"index":i})).unwrap();
    assert_eq!(run(None).unwrap()["percent"], 0);
    assert_eq!(run(None).unwrap()["supportsIndex"], true);
    assert!(run(percent(10)).is_err());
    assert!(run(percent(77)).is_err());
    assert!(request(percent(50), menu, |_, _| {}, |_| unreachable!()).is_err());
    assert_eq!(run(percent(50)).unwrap()["status"], "submitted");
    assert_eq!(run(percent(50)).unwrap()["status"], "observed");
    assert_eq!(fired.get(), 1);
    assert_eq!(run(percent(0)).unwrap()["percent"], 0);
    assert_eq!(fired.get(), 2);
    assert!(parse(json!({"percent":-1})).is_err());
    assert!(parse(json!({"index":0})).is_err());
    assert!(parse(json!({"percent":10,"index":null})).is_err());
    assert!(run(indexed(50, 3)).is_err());
    assert!(run(indexed(10, 5)).is_err());
    assert_eq!(run(indexed(10, 4)).unwrap()["selectedIndex"], 4);
    assert_eq!(run(indexed(10, 3)).unwrap()["originalIndex"], 4);
    assert_eq!(run(indexed(10, 3)).unwrap()["status"], "observed");
    assert_eq!(fired.get(), 4);
}
