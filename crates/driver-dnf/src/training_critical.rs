//! Only CharacterControlPanel/MaxCritical/cbMaxCritical. A checked control
//! does not attest to a particular hit or replace separate combat evidence.
use super::{ApiVersion, DriverError, DriverResult, Extension};
use serde_json::{Value, json};

pub fn descriptor(name: &str) -> Extension {
    Extension {
        name: name.into(),
        version: ApiVersion::V1,
        params: json!({"type":"object","additionalProperties":false,
            "properties":{"checked":{"type":"boolean"}}}),
        result: json!({"type":"object","required":["original","checked","changed","visible","enabled"]}),
    }
}

pub fn parse(params: Value) -> DriverResult<Option<bool>> {
    if params == json!({}) {
        return Ok(None);
    }
    if let Some(value) = params.get("checked").and_then(Value::as_bool) {
        if params == json!({"checked":value}) {
            return Ok(Some(value));
        }
    }
    Err(DriverError::new(
        "invalid_params",
        "Expected an empty object or a boolean checked value",
    ))
}

#[derive(Clone, Copy, PartialEq)]
pub struct Checkbox {
    pub control: usize,
    pub listener: usize,
    pub checked: bool,
    pub visible: bool,
    pub enabled: bool,
}

pub fn request(
    wanted: Option<bool>,
    sample: impl Fn() -> Option<Checkbox>,
    set: impl FnOnce(usize, bool),
    notify: impl FnOnce(&Checkbox),
) -> DriverResult<Value> {
    let stale = || DriverError::new("stale_node", "Refresh the MaxCritical checkbox");
    let pending = || {
        DriverError::new(
            "outcome_unknown",
            "Read back MaxCritical before any further action",
        )
    };
    let mut current = sample().ok_or_else(stale)?;
    let original = current.checked;
    if let Some(value) = wanted.filter(|v| *v != original) {
        if !current.enabled || !current.visible || sample() != Some(current) {
            return Err(stale());
        }
        set(current.control, value);
        current.checked = value;
        if sample() != Some(current) {
            return Err(pending());
        }
        notify(&current);
        if sample() != Some(current) {
            return Err(pending());
        }
    }
    Ok(
        json!({"original":original,"checked":current.checked,"changed":original != current.checked,
        "visible":current.visible,"enabled":current.enabled}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const ITEM: Checkbox = Checkbox {
        control: 7,
        listener: 8,
        checked: false,
        visible: true,
        enabled: true,
    };

    #[test]
    fn training_critical_read_set_restore_and_idempotence() {
        assert!(parse(json!({"checked":1})).is_err());
        assert!(parse(json!({"checked":true,"extra":0})).is_err());
        let item = Cell::new(ITEM);
        let events = Cell::new(0);
        for (params, changed) in [
            (json!({}), false),
            (json!({"checked":true}), true),
            (json!({"checked":true}), false),
            (json!({"checked":false}), true),
        ] {
            let original = item.get().checked;
            let response = request(
                parse(params).unwrap(),
                || Some(item.get()),
                |_, checked| item.set(Checkbox { checked, ..ITEM }),
                |control| {
                    assert_eq!(control.checked, item.get().checked);
                    events.set(events.get() + 1);
                },
            )
            .unwrap();
            assert_eq!(response["original"], original);
            assert_eq!(response["changed"], changed);
            assert_eq!(response["checked"], item.get().checked);
        }
        assert_eq!(events.get(), 2);
        assert!(!item.get().checked);
    }

    #[test]
    fn training_critical_rejects_stale_identity_and_marks_post_write_loss_unknown() {
        let item = Cell::new(Checkbox {
            enabled: false,
            ..ITEM
        });
        assert_eq!(
            request(
                Some(true),
                || Some(item.get()),
                |_, _| unreachable!(),
                |_| unreachable!()
            )
            .unwrap_err()
            .code,
            "stale_node"
        );
        item.set(ITEM);
        let error = request(
            Some(true),
            || Some(item.get()),
            |_, checked| {
                item.set(Checkbox {
                    checked,
                    listener: 9,
                    ..ITEM
                })
            },
            |_| unreachable!(),
        )
        .unwrap_err();
        assert_eq!(error.code, "outcome_unknown");
        item.set(ITEM);
        let error = request(
            Some(true),
            || Some(item.get()),
            |_, checked| item.set(Checkbox { checked, ..ITEM }),
            |_| item.set(ITEM),
        )
        .unwrap_err();
        assert_eq!(error.code, "outcome_unknown");
    }
}
