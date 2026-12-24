//! The CLI and plugin share a closed input vocabulary and typed result checks.
//! No catalog, game types, driver implementations or transport are linked.
use serde_json::Value;

pub mod effect;
pub mod scope;

/// Offline files describe a contract, never an instance or its permissions.
/// Keep discovery and registration on the same side of this boundary.
pub fn offline_definition(row: &Value) -> bool {
    matches!(row["type"].as_str(), Some("query" | "action" | "event"))
        && ["id", "module"].iter().all(|k| {
            row[*k]
                .as_str()
                .is_some_and(|s| !s.is_empty() && !s.contains(char::is_whitespace))
        })
        && row["contractVersion"].as_str().is_some_and(version)
        && row["params"].is_object()
        && row["result"].is_object()
        && row.get("options").is_none_or(Value::is_object)
        && [
            "binding",
            "implementation",
            "scopes",
            "scopeConflicts",
            "diagnostic",
            "scenes",
            "assembly",
            "reason",
            "evidence",
            "recovery",
            "agentApi",
        ]
        .iter()
        .all(|k| row.get(*k).is_none())
        && [
            "sourceIntervalMs",
            "scopePolicy",
            "deferred",
            "cancellable",
            "holdsInput",
        ]
        .iter()
        .all(|k| row["options"].get(*k).is_none())
}

fn version(s: &str) -> bool {
    s.split_once('.').is_some_and(|(major, minor)| {
        [major, minor]
            .iter()
            .all(|v| v.parse::<u32>().is_ok_and(|n| n.to_string() == *v))
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Invalid {
    Schema,
    Missing(String),
    Argument(String),
    Limit(String),
}

// Guard schema recursion independently of the JSON parser's own nesting limit.
const MAX_DEPTH: usize = 16;

// A nullable field has exactly one concrete type and null. Other unions would
// need an explicit discriminator before they could safely describe a write.
fn field_type(ty: &Value) -> Option<(&str, bool)> {
    if let Some(kind) = ty.as_str() {
        return Some((kind, kind == "null"));
    }
    let [a, b] = ty.as_array()?.as_slice() else {
        return None;
    };
    match (a.as_str()?, b.as_str()?) {
        ("null", kind) | (kind, "null") if kind != "null" => Some((kind, true)),
        _ => None,
    }
}

fn typed(kind: &str, value: &Value) -> bool {
    match kind {
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => false,
    }
}

// Preserve integer precision even when a bound crosses the signed range.
fn at_most(a: &Value, b: &Value) -> bool {
    let int = |v: &Value| {
        v.as_i64()
            .map(i128::from)
            .or_else(|| v.as_u64().map(i128::from))
    };
    match (int(a), int(b)) {
        (Some(x), Some(y)) => x <= y,
        (Some(x), None) => b.as_f64().is_some_and(|y| x <= y.floor() as i128),
        (None, Some(y)) => a.as_f64().is_some_and(|x| x.ceil() as i128 <= y),
        (None, None) => a.as_f64().zip(b.as_f64()).is_some_and(|(x, y)| x <= y),
    }
}

fn equivalent(a: &Value, b: &Value) -> bool {
    a == b || (a.is_number() && b.is_number() && at_most(a, b) && at_most(b, a))
}

// Inputs are closed at every object level. Output objects stay open by
// default so an additive result field does not invalidate an older reader.
// An instance limit refines a named parameter and may omit its type.
fn known_rule(rule: &Value, depth: usize, input: bool, base: Option<&Value>) -> bool {
    let Some(fields) = rule.as_object().filter(|_| depth <= MAX_DEPTH) else {
        return false;
    };
    let (kind, nullable) = match rule.get("type").or_else(|| base?.get("type")) {
        Some(ty) => match field_type(ty) {
            Some(parts) => parts,
            None => return false,
        },
        None if !input => ("object", false), // minimal result descriptors
        None => return false,
    };
    if !matches!(
        kind,
        "string" | "boolean" | "integer" | "number" | "object" | "array" | "null"
    ) {
        return false;
    }
    if base.is_some_and(|base| {
        field_type(&base["type"]).is_none_or(|(base_kind, accepts_null)| {
            (base_kind != kind && kind != "null") || (nullable && !accepts_null)
        })
    }) {
        return false;
    }
    let closed = rule["additionalProperties"] == false;
    if input && base.is_none() {
        match kind {
            "object" if !closed || !rule["properties"].is_object() => return false,
            "array" if !fields.contains_key("items") => return false,
            _ => {}
        }
    }
    let allowed = |v: &Value| (nullable && v.is_null()) || typed(kind, v);
    fields.iter().all(|(name, limit)| match name.as_str() {
        "type" => true,
        "description" => limit.is_string(),
        "enum" => limit
            .as_array()
            .is_some_and(|items| !items.is_empty() && items.iter().all(allowed)),
        "const" => allowed(limit),
        "minimum" | "maximum" => matches!(kind, "integer" | "number") && typed(kind, limit),
        "minLength" | "maxLength" => kind == "string" && limit.is_u64(),
        "minItems" | "maxItems" => kind == "array" && limit.is_u64(),
        "minProperties" | "maxProperties" => kind == "object" && limit.is_u64(),
        "items" => kind == "array" && known_rule(limit, depth + 1, input, None),
        "additionalProperties" => kind == "object" && limit.is_boolean(),
        "properties" => {
            kind == "object"
                && limit.as_object().is_some_and(|props| {
                    props
                        .values()
                        .all(|child| known_rule(child, depth + 1, input, None))
                })
        }
        "required" => {
            kind == "object"
                && limit.as_array().is_some_and(|keys| {
                    keys.iter().all(|key| {
                        key.as_str()
                            .is_some_and(|name| !closed || rule["properties"].get(name).is_some())
                    })
                })
        }
        _ => false,
    }) && [
        ("minimum", "maximum"),
        ("minLength", "maxLength"),
        ("minItems", "maxItems"),
        ("minProperties", "maxProperties"),
    ]
    .iter()
    .all(|&(lo, hi)| {
        rule.get(lo)
            .zip(rule.get(hi))
            .is_none_or(|(a, b)| at_most(a, b))
    })
}

fn matches_field(rule: &Value, value: &Value) -> bool {
    if let Some(ty) = rule.get("type") {
        if !field_type(ty)
            .is_some_and(|(kind, nullable)| (nullable && value.is_null()) || typed(kind, value))
        {
            return false;
        }
    }
    let Some(fields) = rule.as_object() else {
        return false;
    };
    fields.iter().all(|(name, limit)| match name.as_str() {
        "type" | "description" => true,
        "enum" => limit
            .as_array()
            .is_some_and(|items| items.iter().any(|item| equivalent(item, value))),
        "const" => equivalent(limit, value),
        _ if value.is_null() && rule.get("type").is_some() => true, // explicitly nullable
        "minimum" => at_most(limit, value),
        "maximum" => at_most(value, limit),
        "minLength" | "maxLength" => value
            .as_str()
            .is_some_and(|s| length(name, limit, s.chars().count())),
        "minItems" | "maxItems" => value
            .as_array()
            .is_some_and(|a| length(name, limit, a.len())),
        "minProperties" | "maxProperties" => value
            .as_object()
            .is_some_and(|o| length(name, limit, o.len())),
        "items" => value
            .as_array()
            .is_some_and(|a| a.iter().all(|v| matches_field(limit, v))),
        "required" => {
            value.is_object()
                && limit.as_array().is_some_and(|keys| {
                    keys.iter()
                        .all(|k| k.as_str().is_some_and(|k| value.get(k).is_some()))
                })
        }
        "properties" => {
            value.is_object()
                && limit.as_object().is_some_and(|props| {
                    props
                        .iter()
                        .all(|(k, child)| value.get(k).is_none_or(|v| matches_field(child, v)))
                })
        }
        "additionalProperties" => value.as_object().is_some_and(|obj| {
            limit == true || obj.keys().all(|k| rule["properties"].get(k).is_some())
        }),
        _ => false,
    })
}

fn length(name: &str, bound: &Value, actual: usize) -> bool {
    bound.as_u64().is_some_and(|n| {
        if name.starts_with("min") {
            actual as u64 >= n
        } else {
            actual as u64 <= n
        }
    })
}

/// Validate a single declared parameter (without an instance's extra limits).
pub fn valid_field(schema: &Value, value: &Value) -> bool {
    known_rule(schema, 0, true, None) && matches_field(schema, value)
}

pub fn supported(spec: &Value) -> bool {
    let schema = &spec["params"];
    schema["type"] == "object"
        && schema["required"].is_array()
        && known_rule(schema, 0, true, None)
        && spec["options"].get("limits").is_none_or(|limits| {
            limits.as_object().is_some_and(|map| {
                map.iter().all(|(key, rule)| {
                    schema["properties"]
                        .get(key)
                        .is_some_and(|base| known_rule(rule, 1, true, Some(base)))
                })
            })
        })
}

pub fn validate(spec: &Value, args: &Value) -> Result<(), Invalid> {
    if !supported(spec) {
        return Err(Invalid::Schema);
    }
    let schema = &spec["params"];
    let input = args
        .as_object()
        .ok_or_else(|| Invalid::Argument("args".into()))?;
    if !matches_field(schema, args) {
        for field in schema["required"].as_array().unwrap() {
            let field = field.as_str().unwrap();
            if !input.contains_key(field) {
                return Err(Invalid::Missing(field.to_owned()));
            }
        }
        for (name, value) in input {
            if !matches_field(&schema["properties"][name], value) {
                return Err(Invalid::Argument(name.to_owned()));
            }
        }
        return Err(Invalid::Argument("args".into()));
    }
    if let Some(limits) = spec["options"]["limits"].as_object() {
        for (name, rule) in limits {
            if input
                .get(name)
                .is_some_and(|value| !matches_field(rule, value))
            {
                return Err(Invalid::Limit(name.to_owned()));
            }
        }
    }
    Ok(())
}

/// Preflight the declared result of a query, action, or event source.
pub fn supported_result(spec: &Value) -> bool {
    known_rule(&spec["result"], 0, false, None)
}

/// Compare result descriptors, not samples or whole contract rows. The
/// consumer may ignore new optional properties of an open object. Existing
/// fields (including optional ones), constraints and required sets are fixed.
pub fn compatible_result(expected: &Value, actual: &Value) -> bool {
    known_rule(expected, 0, false, None)
        && known_rule(actual, 0, false, None)
        && compatible_rule(expected, actual, true)
}

/// Compare parameter descriptors, including sparse change-event filters.
/// No new input fields are implicit, even for open filters. Callers still
/// check the closed input schema for queries, actions and sampled events.
pub fn compatible_params(expected: &Value, actual: &Value) -> bool {
    known_rule(expected, 0, false, None)
        && known_rule(actual, 0, false, None)
        && compatible_rule(expected, actual, false)
}

fn compatible_rule(expected: &Value, actual: &Value, allow_new: bool) -> bool {
    let a = expected.as_object().unwrap();
    let b = actual.as_object().unwrap();
    for key in a.keys().chain(b.keys()) {
        let same = match key.as_str() {
            "properties" | "items" | "description" => continue,
            "additionalProperties" => {
                (a.get(key) == Some(&Value::Bool(false)))
                    == (b.get(key) == Some(&Value::Bool(false)))
            }
            "type" => field_type(&expected[key]) == field_type(&actual[key]),
            "required" | "enum" => {
                let left = expected[key].as_array().map_or(&[][..], Vec::as_slice);
                let right = actual[key].as_array().map_or(&[][..], Vec::as_slice);
                left.len() == right.len()
                    && left.iter().all(|v| right.contains(v))
                    && right.iter().all(|v| left.contains(v))
            }
            _ => a.get(key) == b.get(key),
        };
        if !same {
            return false;
        }
    }
    match (a.get("items"), b.get("items")) {
        (None, None) => (),
        (Some(left), Some(right)) if compatible_rule(left, right, allow_new) => (),
        _ => return false,
    }
    let old = expected["properties"].as_object();
    let new = actual["properties"].as_object();
    if let Some(fields) = old {
        for (name, rule) in fields {
            if !new
                .and_then(|m| m.get(name))
                .is_some_and(|v| compatible_rule(rule, v, allow_new))
            {
                return false;
            }
        }
    }
    let closed = !allow_new || expected["additionalProperties"] == false;
    new.is_none_or(|fields| {
        fields.keys().all(|name| {
            old.is_some_and(|m| m.contains_key(name))
                || (!closed
                    && !expected["required"]
                        .as_array()
                        .is_some_and(|keys| keys.iter().any(|k| k == name)))
        })
    })
}

pub fn valid_result(spec: &Value, result: &Value) -> bool {
    supported_result(spec) && matches_field(&spec["result"], result)
}

/// A module supplies these two fields. The runtime attaches the operation
/// identity later, so direct calls cannot validate or invent an actionId.
pub fn valid_action_outcome(spec: &Value, status: &Value, detail: &Value) -> bool {
    let rule = &spec["result"];
    supported_result(spec)
        && [("status", status), ("detail", detail)]
            .iter()
            .all(|(key, value)| {
                rule["properties"].get(*key).map_or_else(
                    || rule["additionalProperties"] != false,
                    |field| matches_field(field, value),
                )
            })
}

pub fn valid_sample(spec: &Value, result: &Value) -> bool {
    result["complete"].is_boolean()
        && result["scope"].is_object()
        && result["value"].is_object()
        && (spec.get("result").is_none() || valid_result(spec, result))
}

/// Dependencies are exact keys. An extra, unrecognized constraint must not be
/// silently dropped by either side while deciding that a route is safe.
pub fn dependencies_supported(spec: &Value) -> bool {
    spec.get("requires").is_none_or(|deps| {
        deps.as_array().is_some_and(|deps| {
            deps.iter().all(|dep| {
                dep.as_object().is_some_and(|m| m.len() == 3)
                    && matches!(dep["type"].as_str(), Some("query" | "event" | "action"))
                    && dep["id"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty() && !id.contains(char::is_whitespace))
                    && dep["contractVersion"].as_str().is_some_and(version)
            })
        })
    })
}

fn event_field<'a>(spec: &'a Value, k: &str) -> Option<&'a Value> {
    spec["params"]["properties"]
        .get(k)
        .or_else(|| spec["result"]["properties"].get(k))
}

/// Change events retain their existing sparse data filters. They cannot
/// enable source-rate options or turn an unscoped query into a sample.
pub fn supported_event_filter(spec: &Value) -> bool {
    spec["options"].get("limits").is_none_or(|v| {
        v.as_object().is_some_and(|limits| {
            limits.iter().all(|(k, rule)| {
                event_field(spec, k).is_some_and(|field| known_rule(rule, 1, true, Some(field)))
            })
        })
    })
}

pub fn event_filter(spec: &Value, data: &Value) -> Result<(), &'static str> {
    scope::check(spec, data)?;
    if !supported_event_filter(spec) {
        return Err("incompatible_contract");
    }
    for (k, v) in data.as_object().ok_or("invalid_params")? {
        if event_field(spec, k).is_some_and(|schema| !matches_field(schema, v)) {
            return Err("invalid_params");
        }
        if spec["options"]["limits"]
            .get(k)
            .is_some_and(|limit| !matches_field(limit, v))
        {
            return Err("missing_option");
        }
    }
    Ok(())
}

#[cfg(test)]
mod schema_tests;
