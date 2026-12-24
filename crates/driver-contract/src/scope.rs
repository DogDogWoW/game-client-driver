//! Implementation claims for precise subsets of one business contract.
use crate::equivalent;
use serde_json::{Map, Value};

fn status(value: &Value) -> Option<&'static str> {
    match value.as_str()? {
        "implemented" => Some("implemented"),
        "not_implemented" => Some("not_implemented"),
        "unsupported" => Some("unsupported"),
        "unknown" => Some("unknown"),
        _ => None,
    }
}

/// A negative claim may describe values outside the instance's limits but
/// still needs to describe a possible input under the public schema.
fn records(spec: &Value) -> Option<&[Value]> {
    if !spec.is_object()
        || spec.get("options").is_some_and(|options| {
            !options.is_object() || options.get("scopePolicy").is_some_and(|v| v != "explicit")
        })
    {
        return None;
    }
    let Some(scopes) = spec.get("scopes") else {
        return Some(&[]);
    };
    let rows = scopes.as_array()?;
    for row in rows {
        let selector = row["match"].as_object()?;
        status(&row["implementation"])?;
        if row.as_object()?.len() != 3
            || row["evidence"].as_str()?.trim().is_empty()
            || selector.is_empty()
            || !selector.iter().all(|(field, value)| {
                !field.trim().is_empty()
                    && (value.is_boolean()
                        || value.is_number()
                        || value.as_str().is_some_and(|s| !s.trim().is_empty()))
                    && if spec["type"] == "event" && spec["delivery"] != "sample" {
                        // Sparse change filters may name typed result fields
                        // even when the event has no input parameters.
                        crate::event_field(spec, field)
                            .is_some_and(|rule| crate::valid_field(rule, value))
                    } else {
                        crate::valid_field(&spec["params"]["properties"][field], value)
                    }
            })
        {
            return None;
        }
    }
    Some(rows)
}

pub fn supported(spec: &Value) -> bool {
    records(spec).is_some()
}

fn matches(selector: &Map<String, Value>, args: &Value) -> bool {
    selector
        .iter()
        .all(|(k, v)| args.get(k).is_some_and(|arg| equivalent(v, arg)))
}

// More matched fields take precedence. A tie only matters at the winning
// specificity, independent of registration order.
fn select(rows: &[Value], args: &Value) -> Option<&'static str> {
    let mut best = 0;
    let mut chosen = None;
    for row in rows {
        let selector = row["match"].as_object()?;
        if selector.len() < best || !matches(selector, args) {
            continue;
        }
        let state = status(&row["implementation"]);
        chosen = if selector.len() == best && chosen != state {
            Some("conflicting_scope")
        } else {
            state
        };
        best = selector.len();
    }
    chosen
}

/// Check only implementation claims. Callers must also require a negotiated
/// route and validate the complete argument object, including instance limits.
pub fn check(spec: &Value, args: &Value) -> Result<(), &'static str> {
    let rows = records(spec).ok_or("incompatible_contract")?;
    if let Some(base) = spec.get("implementation") {
        let state = status(base).ok_or("incompatible_contract")?;
        if state != "implemented" {
            return Err(state);
        }
    }
    match select(rows, args) {
        Some("implemented") => Ok(()),
        Some(reason) => Err(reason),
        None if spec["options"]["scopePolicy"] == "explicit" => Err("unknown"),
        None => Ok(()),
    }
}

/// Identify intersections where evidence disagrees. A more specific claim
/// covering the entire intersection resolves that conflict.
pub fn conflicts(spec: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let Some(rows) = records(spec) else {
        return out;
    };
    for (i, left) in rows.iter().enumerate() {
        let a = left["match"].as_object().unwrap();
        for right in &rows[i + 1..] {
            let b = right["match"].as_object().unwrap();
            if a.len() != b.len()
                || left["implementation"] == right["implementation"]
                || a.iter()
                    .any(|(k, v)| b.get(k).is_some_and(|other| !equivalent(v, other)))
            {
                continue;
            }
            let mut overlap = a.clone();
            overlap.extend(b.clone());
            if out.iter().any(|reported: &Value| {
                reported
                    .as_object()
                    .is_some_and(|r| r.len() == overlap.len())
                    && matches(&overlap, reported)
            }) {
                continue;
            }
            let overlap = Value::Object(overlap);
            if select(rows, &overlap) == Some("conflicting_scope") {
                out.push(overlap);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec() -> Value {
        json!({
            "implementation":"implemented",
            "params":{"type":"object", "required":["number"], "additionalProperties":false,
                "properties":{"number":{"type":"integer", "minimum":1}, "owner":{"type":"string"},
                    "locked":{"type":"boolean"}}},
            "scopes":[
                {"match":{"number":1}, "implementation":"implemented", "evidence":"reader"},
                {"match":{"number":2}, "implementation":"not_implemented", "evidence":"no reader"},
                {"match":{"owner":"account"}, "implementation":"unsupported", "evidence":"absent"}
            ]
        })
    }

    #[test]
    fn explicit_scopes_and_base_guarantees_are_independent() {
        assert_eq!(check(&json!({}), &json!({})), Ok(()));
        let mut row = spec();
        let second = json!({"number":2});
        let third = json!({"number":3});
        row["options"] = json!({"limits":{"number":{"maximum":1}}});
        assert_eq!(check(&row, &second), Err("not_implemented"));
        assert_eq!(check(&row, &third), Ok(()));
        assert!(matches!(
            crate::validate(&row, &third),
            Err(crate::Invalid::Limit(_))
        ));
        row["options"]["scopePolicy"] = json!("explicit");
        assert_eq!(check(&row, &third), Err("unknown"));
        let first = json!({"number":1});
        assert_eq!(check(&row, &first), Ok(()));
        row["implementation"] = json!("unsupported");
        assert_eq!(check(&row, &first), Err("unsupported"));
    }

    #[test]
    fn equal_specificity_conflicts_only_block_the_intersection() {
        let mut row = spec();
        let account = json!({"number":1,"owner":"account"});
        assert_eq!(check(&row, &account), Err("conflicting_scope"));
        assert_eq!(check(&row, &json!({"number":1})), Ok(()));
        assert_eq!(
            check(&row, &json!({"owner":"account","number":3})),
            Err("unsupported")
        );
        assert!(conflicts(&row).contains(&account));
        row["scopes"].as_array_mut().unwrap().push(json!({
            "match": account, "implementation":"unknown", "evidence":"not surveyed"
        }));
        for _ in 0..2 {
            assert_eq!(check(&row, &account), Err("unknown"));
            assert_eq!(conflicts(&row), [json!({"owner":"account","number":2})]);
            row["scopes"].as_array_mut().unwrap().reverse();
        }
    }

    #[test]
    fn identical_selectors_agree_by_status_and_preserve_false() {
        let mut row = spec();
        let data = json!({"locked":false});
        row["scopes"] = json!([
            {"match":data,"implementation":"unknown","evidence":"no evidence yet"},
            {"match":data,"implementation":"unknown","evidence":"no example yet"}
        ]);
        assert!(conflicts(&row).is_empty());
        assert_eq!(check(&row, &data), Err("unknown"));
        assert_eq!(check(&row, &json!({})), Ok(()));
        row["scopes"][1]["implementation"] = json!("implemented");
        assert_eq!(check(&row, &data), Err("conflicting_scope"));
        assert_eq!(conflicts(&row), [data]);
    }

    #[test]
    fn numeric_claims_match_equivalent_literals_without_rounding_integers() {
        let mut row = spec();
        row["params"]["properties"]["number"]["type"] = json!("number");
        assert_eq!(check(&row, &json!({"number":2.0})), Err("not_implemented"));
        row["scopes"][1]["match"]["number"] = json!(9007199254740993u64);
        assert_eq!(check(&row, &json!({"number":9007199254740992.0})), Ok(()));
        row["scopes"][1]["match"]["number"] = json!(1.0);
        assert_eq!(check(&row, &json!({"number":1})), Err("conflicting_scope"));
        assert!(conflicts(&row)
            .iter()
            .any(|s| s["number"] == 1.0 && s.get("owner").is_none()));
    }

    #[test]
    fn malformed_scope_cannot_silently_fall_back_to_the_base() {
        for selector in [
            json!({}),
            json!({"missing":true}),
            json!({"locked":0}),
            json!({"owner":" "}),
            json!({"number":0}),
            json!({"number":null}),
            json!({"owner":[]}),
            json!({"number":{}}),
        ] {
            let mut row = spec();
            row["scopes"][0]["match"] = selector;
            assert!(!supported(&row));
            assert_eq!(
                check(&row, &json!({"number":1})),
                Err("incompatible_contract")
            );
        }
        for field in ["evidence", "implementation", "unexpected"] {
            let mut row = spec();
            row["scopes"][0][field] = json!(" ");
            assert!(!supported(&row));
        }
        assert!(!supported(&json!({"scopes":null})));
        assert!(!supported(&json!({"options":{"scopePolicy":"other"}})));
    }
}
