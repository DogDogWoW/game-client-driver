//! A completion condition compares values on one independent, complete snapshot.
//! It can fill missing identity and expected-value guards, never the user's goal.
use crate::equivalent;
use serde_json::{json, Map, Value};

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "incompatible_contract";
const INCOMPLETE: &str = "incomplete_baseline";
const STALE: &str = "stale_target";

fn fields(v: &Value) -> Result<&Map<String, Value>> {
    v.as_object().ok_or(INVALID)
}

fn name(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| !s.is_empty() && !s.contains(char::is_whitespace))
}

fn path(v: &Value) -> bool {
    v.as_str().is_some_and(|p| {
        (p.starts_with("/value/") || p.starts_with("/scope/")) && !p.ends_with('/')
    })
}

fn check_definition(spec: &Value, effect: &Value) -> Result<()> {
    let params = fields(&spec["params"]["properties"])?;
    let required = spec["params"]["required"].as_array().ok_or(INVALID)?;
    let dependencies = spec["requires"].as_array().ok_or(INVALID)?;
    if spec["type"] != "action"
        || !name(&effect["query"])
        || !name(&effect["contractVersion"])
        || !dependencies.iter().any(|dep| {
            dep["type"] == "query"
                && dep["id"] == effect["query"]
                && dep["contractVersion"] == effect["contractVersion"]
        })
        || fields(effect)?.keys().any(|k| {
            !matches!(
                k.as_str(),
                "query"
                    | "contractVersion"
                    | "args"
                    | "identity"
                    | "expected"
                    | "target"
                    | "scope"
                    | "presence"
                    | "events"
            )
        })
    {
        return Err(INVALID);
    }
    let mapping = |map: &Value| -> Result<()> {
        for (key, source) in fields(map)? {
            if key.is_empty() || !source.as_str().is_some_and(|s| params.contains_key(s)) {
                return Err(INVALID);
            }
        }
        Ok(())
    };
    mapping(&effect["args"])?;
    let mut used = std::collections::HashSet::new();
    for kind in ["target", "identity", "expected"] {
        let pairs = fields(&effect[kind])?;
        if kind == "target" && pairs.is_empty() {
            return Err(INVALID);
        }
        for (arg, pointer) in pairs {
            if !used.insert(arg)
                || !params.contains_key(arg)
                || !required.iter().any(|s| s == arg.as_str())
                || !path(pointer)
            {
                return Err(INVALID);
            }
        }
    }
    // An identity may be a caller-supplied read key too. In that case it
    // must already exist before the read, and both samples verify it.
    for source in fields(&effect["args"])?.values() {
        let key = source.as_str().ok_or(INVALID)?;
        if effect["expected"].get(key).is_some() {
            return Err(INVALID);
        }
    }
    if fields(&effect["identity"])?.values().any(|p| {
        effect["target"]
            .as_object()
            .unwrap()
            .values()
            .any(|t| p == t)
    }) {
        return Err(INVALID);
    }
    if let Some(scope) = effect.get("scope") {
        if fields(scope)?
            .iter()
            .any(|(k, v)| k.is_empty() || v.is_null() || v.is_object() || v.is_array())
        {
            return Err(INVALID);
        }
    }
    if let Some(pairs) = effect.get("presence") {
        for (flag, reference) in fields(pairs)? {
            if !path(&json!(flag)) || !path(reference) {
                return Err(INVALID);
            }
        }
    }
    if let Some(events) = effect.get("events") {
        let events = events.as_array().ok_or(INVALID)?;
        for (i, event) in events.iter().enumerate() {
            if !name(&event["id"]) || !name(&event["contractVersion"]) || fields(event)?.len() != 4
            {
                return Err(INVALID);
            }
            mapping(&event["data"])?;
            let when = fields(&event["when"])?;
            if when.iter().any(|(k, v)| {
                !params
                    .get(k)
                    .is_some_and(|rule| crate::valid_field(rule, v))
            }) || events[..i].iter().any(|prior| {
                when.iter()
                    .all(|(k, v)| prior["when"].get(k).is_none_or(|old| equivalent(old, v)))
            }) {
                return Err(INVALID);
            }
        }
    }
    Ok(())
}

/// Verify the mapping before advertising or resolving an action.
pub fn supported(spec: &Value) -> bool {
    let advertised = match spec["options"].get("waitFor") {
        None => false,
        Some(Value::Array(list)) if spec["type"] == "action" => {
            if list.iter().enumerate().any(|(i, value)| {
                !matches!(value.as_str(), Some("receipt" | "accepted" | "effect"))
                    || list[..i].contains(value)
            }) {
                return false;
            }
            list.iter().any(|value| value == "effect")
        }
        _ => return false,
    };
    match spec.get("effect") {
        Some(effect) => check_definition(spec, effect).is_ok(),
        None => !advertised,
    }
}

fn kind(rule: &Value) -> Option<&str> {
    crate::field_type(&rule["type"]).map(|(name, _)| name)
}

// A nullable read is usable when complete, and action bounds may narrow
// a reader's range. Reject disjoint declarations without assuming every
// sample will be usable. Actual guards and parameters are still checked.
fn overlap(left: &Value, right: &Value) -> bool {
    if kind(left).is_none_or(|ty| ty == "null" || Some(ty) != kind(right)) {
        return false;
    }
    let allowed =
        |v: &Value| !v.is_null() && crate::matches_field(left, v) && crate::matches_field(right, v);
    for rule in [left, right] {
        if let Some(value) = rule.get("const") {
            return allowed(value);
        }
        if let Some(values) = rule["enum"].as_array() {
            return values.iter().any(allowed);
        }
    }
    for (lo, hi) in [
        ("minimum", "maximum"),
        ("minLength", "maxLength"),
        ("minItems", "maxItems"),
        ("minProperties", "maxProperties"),
    ] {
        if [(left, right), (right, left)].iter().any(|(a, b)| {
            a.get(lo)
                .zip(b.get(hi))
                .is_some_and(|(min, max)| !crate::at_most(min, max))
        }) {
            return false;
        }
    }
    true
}

// Scope has historically been an open dictionary in some readers. Only
// those undeclared keys require runtime verification. Value paths must be
// traceable through the declared fields (including array items).
fn output<'a>(result: &'a Value, pointer: &str) -> Result<Option<&'a Value>> {
    let mut rule = result;
    for (depth, token) in pointer.split('/').skip(1).enumerate() {
        if token
            .split('~')
            .skip(1)
            .any(|tail| !tail.starts_with(['0', '1']))
        {
            return Err(INVALID);
        }
        let key = token.replace("~1", "/").replace("~0", "~");
        rule = match kind(rule) {
            Some("array") => {
                let index = key.parse::<u64>().map_err(|_| INVALID)?;
                if index.to_string() != key || rule["maxItems"].as_u64().is_some_and(|n| index >= n)
                {
                    return Err(INVALID);
                }
                rule.get("items").ok_or(INVALID)?
            }
            Some("object") | None => {
                if depth == 1
                    && pointer
                        .strip_prefix("/scope/")
                        .is_some_and(|field| !field.contains('/'))
                    && rule["additionalProperties"] != false
                    && rule["properties"].get(&key).is_none()
                {
                    return Ok(None);
                }
                rule["properties"].get(&key).ok_or(INVALID)?
            }
            _ => return Err(INVALID),
        };
    }
    Ok(Some(rule))
}

/// Check a complete action row against its exact independent query row.
/// This never executes a reader or makes optional event mappings mandatory.
pub fn compatible_reader(action: &Value, query: &Value) -> bool {
    supported(action)
        && crate::supported(action)
        && crate::supported(query)
        && crate::supported_result(query)
        && check_reader(action, query).is_ok()
}

fn check_reader(action: &Value, query: &Value) -> Result<()> {
    let effect = action.get("effect").ok_or(INVALID)?;
    let params = &action["params"]["properties"];
    let read = &query["params"];
    let result = &query["result"];
    let keys = fields(&effect["args"])?;
    let count = keys.len() as u64;
    if query["type"] != "query"
        || query["id"] != effect["query"]
        || query["contractVersion"] != effect["contractVersion"]
        || read["minProperties"].as_u64().is_some_and(|n| count < n)
        || read["maxProperties"].as_u64().is_some_and(|n| count > n)
        || read["required"]
            .as_array()
            .ok_or(INVALID)?
            .iter()
            .any(|key| key.as_str().is_none_or(|k| !keys.contains_key(k)))
        || kind(result).is_some_and(|ty| ty != "object")
        || ["value", "scope"]
            .iter()
            .any(|key| kind(&result["properties"][key]).is_some_and(|ty| ty != "object"))
        || result["properties"]
            .get("complete")
            .is_some_and(|v| !crate::matches_field(v, &Value::Bool(true)))
        || (result["additionalProperties"] == false
            && ["complete", "value", "scope"]
                .iter()
                .any(|key| result["properties"].get(*key).is_none()))
    {
        return Err(INVALID);
    }
    for (key, source) in keys {
        let arg = source.as_str().ok_or(INVALID)?;
        if !action["params"]["required"]
            .as_array()
            .ok_or(INVALID)?
            .contains(source)
            || !overlap(&params[arg], &read["properties"][key])
        {
            return Err(INVALID);
        }
    }
    for group in ["identity", "expected", "target"] {
        for (arg, path) in fields(&effect[group])? {
            let input = &params[arg];
            if group == "identity" && !matches!(kind(input), Some("string" | "integer" | "number"))
                || output(result, path.as_str().ok_or(INVALID)?)?
                    .is_some_and(|rule| !overlap(input, rule))
            {
                return Err(INVALID);
            }
        }
    }
    if let Some(scope) = effect.get("scope") {
        for (key, value) in fields(scope)? {
            let pointer = format!("/scope/{}", key.replace('~', "~0").replace('/', "~1"));
            if output(result, &pointer)?.is_some_and(|rule| !crate::matches_field(rule, value)) {
                return Err(INVALID);
            }
        }
    }
    if let Some(pairs) = effect.get("presence") {
        for (flag, reference) in fields(pairs)? {
            let flag = output(result, flag)?.ok_or(INVALID)?;
            let reference = output(result, reference.as_str().ok_or(INVALID)?)?.ok_or(INVALID)?;
            if kind(flag) != Some("boolean")
                || kind(reference) != Some("string")
                || !crate::matches_field(reference, &Value::Null)
            {
                return Err(INVALID);
            }
        }
    }
    Ok(())
}

fn project(mapping: &Value, args: &Value) -> Result<Value> {
    let mut out = Map::new();
    for (k, source) in fields(mapping)? {
        let arg = args
            .get(source.as_str().ok_or(INVALID)?)
            .ok_or("invalid_params")?;
        out.insert(k.clone(), arg.clone());
    }
    Ok(Value::Object(out))
}

pub fn query_args(effect: &Value, args: &Value) -> Result<Value> {
    project(&effect["args"], args)
}

pub fn observation(effect: &Value, args: &Value) -> Result<Option<Value>> {
    let Some(events) = effect.get("events") else {
        return Ok(None);
    };
    let mut result = None;
    for event in events.as_array().ok_or(INVALID)? {
        if fields(&event["when"])?
            .iter()
            .all(|(k, v)| args.get(k).is_some_and(|arg| equivalent(arg, v)))
        {
            if result.is_some() {
                return Err(INVALID);
            }
            result = Some(
                json!({"id":event["id"],"contractVersion":event["contractVersion"],
                               "data":project(&event["data"],args)?}),
            );
        }
    }
    Ok(result)
}

fn valid_snapshot(effect: &Value, sample: &Value) -> Result<()> {
    if sample["complete"] != true || !sample["scope"].is_object() || !sample["value"].is_object() {
        return Err(INCOMPLETE);
    }
    if let Some(scope) = effect.get("scope") {
        for (k, v) in fields(scope)? {
            if sample["scope"].get(k) != Some(v) {
                return Err(INCOMPLETE);
            }
        }
    }
    if let Some(pairs) = effect.get("presence") {
        for (flag, reference) in fields(pairs)? {
            let present = sample
                .pointer(flag)
                .and_then(Value::as_bool)
                .ok_or(INCOMPLETE)?;
            let value = sample
                .pointer(reference.as_str().ok_or(INVALID)?)
                .ok_or(INCOMPLETE)?;
            if (present && value.as_str().is_none_or(str::is_empty))
                || (!present && !value.is_null())
            {
                return Err(INCOMPLETE);
            }
        }
    }
    Ok(())
}

fn at<'a>(sample: &'a Value, path: &Value) -> Result<&'a Value> {
    sample
        .pointer(path.as_str().ok_or(INVALID)?)
        .filter(|v| !v.is_null())
        .ok_or(INCOMPLETE)
}

fn target(effect: &Value, args: &Value, sample: &Value) -> Result<bool> {
    let fields = fields(&effect["target"])?;
    if fields.is_empty() {
        return Err(INVALID);
    }
    let mut matches = true;
    for (arg, path) in fields {
        let requested = args.get(arg).ok_or("invalid_params")?;
        let actual = at(sample, path)?;
        if std::mem::discriminant(requested) != std::mem::discriminant(actual) {
            return Err(INCOMPLETE);
        }
        matches &= equivalent(requested, actual);
    }
    Ok(matches)
}

/// Fill all guards atomically. Supplied guards stay authoritative, even on a no-op.
pub fn guard(effect: &Value, args: &mut Value, baseline: &Value) -> Result<bool> {
    valid_snapshot(effect, baseline)?;
    let reached = target(effect, args, baseline)?;
    let mut next = fields(args)?.clone();
    for kind in ["identity", "expected"] {
        for (key, pointer) in fields(&effect[kind])? {
            let actual = at(baseline, pointer)?;
            if kind == "identity" && !valid_identity(actual) {
                return Err(INCOMPLETE);
            }
            if next
                .get(key)
                .is_some_and(|prior| !equivalent(prior, actual))
            {
                return Err(STALE);
            }
            next.insert(key.clone(), actual.clone());
        }
    }
    *args = Value::Object(next);
    Ok(reached)
}

fn valid_identity(value: &Value) -> bool {
    value.is_number() || value.as_str().is_some_and(|s| !s.is_empty())
}

/// Never require the old expected value on a post-write snapshot.
pub fn observed(effect: &Value, args: &Value, sample: &Value) -> Result<bool> {
    valid_snapshot(effect, sample)?;
    for (key, pointer) in fields(&effect["identity"])? {
        let actual = at(sample, pointer)?;
        if !valid_identity(actual) {
            return Err(INCOMPLETE);
        }
        if !args.get(key).is_some_and(|arg| equivalent(arg, actual)) {
            return Err(STALE);
        }
    }
    target(effect, args, sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A non-UI fixture deliberately uses different field names in all three
    // places: the public intent, the read request, and the snapshot.
    fn fixture() -> Value {
        json!({
            "type":"action","params":{"required":["object","actor","from","to"],
                "properties":{"object":{"type":"integer"},"actor":{"type":"string"},
                    "from":{"type":"integer"},"to":{"type":"integer"}}},
            "requires":[{"type":"query","id":"example.inspect","contractVersion":"1.1"}],
            "options":{"waitFor":["effect"]},
            "effect":{"query":"example.inspect","contractVersion":"1.1",
                "args":{"key":"object"},"identity":{"actor":"/scope/id","object":"/scope/object"},
                "expected":{"from":"/value/level"},"target":{"to":"/value/level"}}
        })
    }

    #[test]
    fn compatible_reader_resolves_typed_nested_paths_and_declared_scope() {
        let mut action = fixture();
        action["params"]["type"] = "object".into();
        action["params"]["additionalProperties"] = false.into();
        action["effect"]["scope"] = json!({"scene":"test"});
        action["effect"]["target"]["to"] = json!("/value/a~1b/0/~0n");
        let reader = json!({"type":"query","id":"example.inspect","contractVersion":"1.1",
            "params":{"type":"object","additionalProperties":false,"required":["key"],
                "properties":{"key":{"type":"integer"}}},
            "result":{"type":"object","properties":{
                "value":{"type":"object","properties":{
                    "level":{"type":"integer"},"a/b":{"type":"array","maxItems":1,"items":{
                        "type":"object","properties":{"~n":{"type":"integer"}}}}
                }},
                "scope":{"type":"object","additionalProperties":false,"properties":{
                    "scene":{"type":"string","const":"test"},"id":{"type":"string"},
                    "object":{"type":"integer"}
                }},"complete":{"type":"boolean"}
            }}
        });
        assert!(compatible_reader(&action, &reader));
        let mut open = reader.clone();
        let scope = &mut open["result"]["properties"]["scope"];
        *scope = json!({"type":"object","properties":{"optional":{"type":"boolean"}}});
        assert!(compatible_reader(&action, &open));
        open["result"]["properties"]["scope"]["properties"]["id"] = json!({"type":"integer"});
        assert!(!compatible_reader(&action, &open));
        for (path, value) in [
            ("/effect/target/to", json!("/value/a~1b/1/~0n")),
            ("/effect/target/to", json!("/value/a~1b/00/~0n")),
            ("/effect/target/to", json!("/value/a~1b/0/~n")),
            ("/effect/identity/actor", json!("/scope/object")),
            ("/effect/identity/actor", json!("/scope/typo")),
            ("/effect/scope/scene", json!("other")),
            ("/params/required", json!(["actor", "from", "to"])),
        ] {
            let mut invalid = action.clone();
            *invalid.pointer_mut(path).unwrap() = value;
            assert!(!compatible_reader(&invalid, &reader), "{path}");
        }
        let mut wrong = reader.clone();
        wrong["contractVersion"] = json!("1.2");
        assert!(!compatible_reader(&action, &wrong));
        let mut impossible = reader;
        impossible["params"]["maxProperties"] = json!(0);
        assert!(!compatible_reader(&action, &impossible));
    }

    #[test]
    fn query_only_evidence_can_confirm_a_non_ui_goal_without_mutating_the_goal() {
        let spec = fixture();
        assert!(supported(&spec));
        let effect = &spec["effect"];
        let mut args = json!({"object":19,"to":4});
        let mut sample =
            json!({"scope":{"id":"A","object":19},"value":{"level":5},"complete":true});
        assert_eq!(query_args(effect, &args).unwrap(), json!({"key":19}));
        assert_eq!(observation(effect, &args), Ok(None));
        assert_eq!(guard(effect, &mut args, &sample), Ok(false));
        assert_eq!(args, json!({"actor":"A","object":19,"from":5,"to":4}));
        assert_eq!(observed(effect, &args, &sample), Ok(false));
        sample["value"]["level"] = json!(4);
        assert_eq!(observed(effect, &args, &sample), Ok(true));
        // An explicit old-value mismatch rejects even if the goal was reached.
        assert_eq!(guard(effect, &mut args, &sample), Err(STALE));
        sample["scope"]["object"] = json!(20);
        assert_eq!(observed(effect, &args, &sample), Err(STALE));
        sample["scope"]["object"] = json!(19);
        sample["scope"]["id"] = json!("B");
        assert_eq!(observed(effect, &args, &sample), Err(STALE));
    }

    #[test]
    fn failed_baseline_never_partially_fills_guards_or_grants_authority() {
        let spec = fixture();
        let mapping = &spec["effect"];
        let mut args = json!({"object":19,"to":4,"from":3});
        let prior = args.clone();
        let mut sample =
            json!({"scope":{"id":"A","object":19},"value":{"level":5},"complete":true});
        assert_eq!(guard(mapping, &mut args, &sample), Err(STALE));
        assert_eq!(args, prior);
        assert_eq!(
            guard(mapping, &mut json!({"object":19}), &sample),
            Err("invalid_params")
        );
        sample["complete"] = false.into();
        assert_eq!(guard(mapping, &mut args, &sample), Err(INCOMPLETE));
        sample["complete"] = true.into();
        sample["value"]["level"] = "4".into();
        assert_eq!(
            observed(mapping, &json!({"object":19,"actor":"A","to":4}), &sample),
            Err(INCOMPLETE)
        );
    }

    #[test]
    fn event_mapping_is_optional_unambiguous_and_filtered_by_exact_target() {
        let mut spec = fixture();
        let event = json!({"id":"example.changed","contractVersion":"1.0","when":{"to":7},
                          "data":{"item":"object","user":"actor"}});
        spec["effect"]["events"] = json!([event]);
        let args = json!({"object":7,"actor":"A","to":7});
        assert!(supported(&spec));
        assert_eq!(
            observation(&spec["effect"], &args).unwrap(),
            Some(json!({
             "id":"example.changed","contractVersion":"1.0","data":{"item":7,"user":"A"}}))
        );
        spec["effect"]["events"][0]["when"]["to"] = json!(8);
        assert_eq!(observation(&spec["effect"], &args), Ok(None));
        spec["effect"]["events"] = json!([event, event]);
        assert!(!supported(&spec));
        assert_eq!(observation(&spec["effect"], &args), Err(INVALID));
    }

    #[test]
    fn unknown_rules_or_unbound_readers_never_enable_effect_waits() {
        for (path, bad) in [
            ("/effect/target", json!({})),
            ("/effect/expected", json!({"to":"/value/level"})),
            ("/effect/query", json!("example.other")),
            ("/effect/identity", json!({"actor":"bad"})),
            ("/effect/args", json!({"key":"missing"})),
            ("/effect/target", json!({"to":"/scope"})),
            ("/requires", json!([])),
        ] {
            let mut spec = fixture();
            *spec.pointer_mut(path).unwrap() = bad;
            assert!(!supported(&spec), "{path}");
        }
        let mut spec = fixture();
        spec["effect"]["autocommit"] = true.into();
        assert!(!supported(&spec));
        spec.as_object_mut().unwrap().remove("effect");
        assert!(!supported(&spec));
    }
}
