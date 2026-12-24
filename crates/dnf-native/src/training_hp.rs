//! Only the player's buffcontrol/IDC_COMBOX_BUF_HPMAX. Selection is a native
//! combo event. HP and any lock remain the training panel's responsibility.
use super::{DriverError, DriverResult};
use serde_json::{json, Value};

pub struct Selection {
    percent: i32,
    index: Option<usize>,
}

impl Selection {
    pub fn from_args(args: &Value, invalid: fn() -> DriverError) -> DriverResult<Self> {
        Self::new(
            args["percent"].as_u64().ok_or_else(invalid)?,
            args.get("index")
                .map(|n| n.as_u64().ok_or_else(invalid))
                .transpose()?,
        )
    }

    pub fn new(percent: u64, index: Option<u64>) -> DriverResult<Self> {
        if percent > 100 || index.is_some_and(|i| i > 100) {
            return Err(DriverError::new(
                "invalid_params",
                "Expected an empty object or an integral percent with optional matching index",
            ));
        }
        Ok(Self {
            percent: percent as i32,
            index: index.map(|i| i as usize),
        })
    }
}

#[test]
fn training_hp_args_keep_missing_index_distinct_from_null_and_zero() {
    let parse = |args: Value| {
        Selection::from_args(&args, || {
            DriverError::new("invalid_params", "Invalid selector")
        })
    };
    assert_eq!(parse(json!({"percent":0})).unwrap().index, None);
    assert_eq!(
        parse(json!({"percent":100,"index":0})).unwrap().index,
        Some(0)
    );
    assert!(parse(json!({"percent":50,"index":null})).is_err());
    assert!(parse(json!({"percent":50,"index":101})).is_err());
    assert!(parse(json!({"percent":-1})).is_err());
    assert!(parse(json!({"index":0})).is_err());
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
    if let Some(Selection {
        percent: value,
        index,
    }) = selection
    {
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
    let percent = |n| Some(Selection::new(n, None).unwrap());
    let indexed = |n, i| Some(Selection::new(n, Some(i)).unwrap());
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
    assert!(Selection::new(101, None).is_err());
    assert!(Selection::new(50, Some(101)).is_err());
    assert!(run(indexed(50, 3)).is_err());
    assert!(run(indexed(10, 5)).is_err());
    assert_eq!(run(indexed(10, 4)).unwrap()["selectedIndex"], 4);
    assert_eq!(run(indexed(10, 3)).unwrap()["originalIndex"], 4);
    assert_eq!(run(indexed(10, 3)).unwrap()["status"], "observed");
    assert_eq!(fired.get(), 4);
}
