use crate::session::{event_capability, sample_source, source_interval_range};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
};

fn key(row: &Value) -> (&str, &str, &str) {
    (
        row["type"].as_str().unwrap_or_default(),
        row["id"].as_str().unwrap_or_default(),
        row["contractVersion"].as_str().unwrap_or_default(),
    )
}

pub(super) fn parse(value: &Value, module: Option<&str>) -> Result<Vec<Value>, String> {
    if value["schemaVersion"].as_u64() != Some(1) {
        return Err("incompatible_schema".into());
    }
    let rows = value["contracts"].as_array().ok_or("invalid_contracts")?;
    let mut contracts = Vec::new();
    for row in rows {
        let (ty, id, version) = key(row);
        let name = row["module"].as_str().unwrap_or_default();
        if !matches!(ty, "query" | "action" | "event")
            || id.trim().is_empty()
            || version.trim().is_empty()
            || name.trim().is_empty()
        {
            return Err("invalid_contract_key".into());
        }
        if module.is_none_or(|m| m == name) {
            contracts.push(row.clone());
        }
    }
    Ok(contracts)
}

pub(super) fn compare(a: &Value, b: &Value, module: Option<&str>) -> Result<Value, String> {
    fn snapshot(input: &Value) -> &Value {
        if input["ok"] == true {
            &input["result"]
        } else {
            input
        }
    }
    fn index(rows: &[Value]) -> Result<BTreeMap<(&str, &str, &str), &Value>, String> {
        let mut map = BTreeMap::new();
        for row in rows {
            if map.insert(key(row), row).is_some() {
                return Err(format!("duplicate contract {:?}", key(row)));
            }
        }
        Ok(map)
    }
    fn summary(row: Option<&&Value>) -> Value {
        let Some(row) = row else {
            return json!({"listed":false,"status":"not_listed"});
        };
        let mut summary =
            json!({"listed":true,"status":row["implementation"].as_str().unwrap_or("unknown")});
        for k in [
            "module",
            "assembly",
            "reason",
            "diagnostic",
            "options",
            "binding",
            "params",
            "result",
            "requires",
            "effect",
            "scopes",
            "scopeConflicts",
            "category",
            "delivery",
            "scenes",
            "evidence",
        ] {
            if let Some(v) = row.get(k) {
                summary[k] = v.clone();
            }
        }
        if row.get("scopes").is_some() && row.get("scopeConflicts").is_none() {
            let conflicts = driver_contract::scope::conflicts(row);
            if !conflicts.is_empty() {
                summary["scopeConflicts"] = json!(conflicts);
            }
        }
        summary
    }
    let a = snapshot(a);
    let b = snapshot(b);
    let left = parse(a, module)?;
    let right = parse(b, module)?;
    let left = index(&left)?;
    let right = index(&right)?;
    let keys = left
        .keys()
        .chain(right.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    let mut differences = Vec::new();
    for &(ty, id, version) in &keys {
        let before = summary(left.get(&(ty, id, version)));
        let after = summary(right.get(&(ty, id, version)));
        if before != after {
            let changed = before
                .as_object()
                .unwrap()
                .keys()
                .chain(after.as_object().unwrap().keys())
                .filter(|k| before.get(k.as_str()) != after.get(k.as_str()))
                .collect::<BTreeSet<_>>();
            differences.push(json!({"type":ty,"id":id,"contractVersion":version,
                "changedFields":changed,"left":before,"right":after}));
        }
    }
    Ok(
        json!({"module":module,"left":{"driver":a["driver"],"build":a["build"],"count":left.len()},
        "right":{"driver":b["driver"],"build":b["build"],"count":right.len()},
        "compared":keys.len(),"differences":differences}),
    )
}

fn files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    // Select a file from the directory, never treat a module name as a path.
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && entry.file_type().map_err(|e| e.to_string())?.is_file()
        {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn read(path: &Path, module: Option<&str>) -> Result<Vec<Value>, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let value = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(&value, module).map_err(|e| format!("{}: {e}", path.display()))
}

fn offline(contracts: Vec<Value>) -> Result<Vec<Value>, String> {
    let mut seen = HashSet::new();
    for row in &contracts {
        if !driver_contract::offline_definition(row) {
            return Err(format!("invalid offline contract {:?}", key(row)));
        }
        if !seen.insert(key(row)) {
            return Err(format!("duplicate offline contract {:?}", key(row)));
        }
    }
    Ok(contracts)
}

pub(super) fn load(dir: &Path, module: Option<&str>) -> Result<Vec<Value>, String> {
    let paths = files(dir)?;
    if let Some(path) = paths
        .iter()
        .find(|p| module.is_some_and(|m| p.file_stem().is_some_and(|s| s == m)))
    {
        return offline(read(path, module)?);
    }
    let mut contracts = Vec::new();
    for path in paths {
        match read(&path, module) {
            Ok(rows) => contracts.extend(rows),
            // No dedicated file. A broken unrelated file must not hide a
            // module packaged with another one. Full catalog checks stay strict.
            Err(_) if module.is_some() => continue,
            Err(error) => return Err(error),
        }
    }
    offline(contracts)
}

pub(super) fn for_key(
    dir: &Path,
    ty: &str,
    id: &str,
    fixed: Option<&str>,
) -> Result<(Vec<Value>, Option<String>), String> {
    let hint = id.split_once('.').map(|(prefix, _)| prefix);
    let mut paths = files(dir)?;
    let hinted = |path: &Path| hint.is_some_and(|h| path.file_stem().is_some_and(|s| s == h));
    paths.sort_by_key(|p| !hinted(p));
    let mut owner = None;
    let mut hint_error = None;
    for path in paths {
        let mut rows = match read(&path, None) {
            Ok(rows) => rows,
            Err(error) => {
                if hinted(&path) {
                    hint_error = Some(error);
                }
                continue;
            }
        };
        for row in &rows {
            if row["type"] == ty
                && row["id"] == id
                && fixed.is_none_or(|v| row["contractVersion"] == v)
            {
                let module = row["module"].as_str().unwrap();
                if owner.as_deref().is_some_and(|m| m != module) {
                    return Err("conflicting_contract".into());
                }
                owner = Some(module.to_owned());
            }
        }
        if hinted(&path) && owner.as_deref() == hint {
            rows.retain(|row| row["module"] == hint.unwrap());
            return Ok((offline(rows)?, owner));
        }
    }
    match owner {
        Some(name) => Ok((load(dir, Some(&name))?, Some(name))),
        None if hint_error.is_some() => Err(hint_error.unwrap()),
        None => Ok((Vec::new(), None)),
    }
}

// Only an explicitly narrowed revision may differ from its wire capability.
// Return the underlying scenes for the same strict comparison as ordinary rows.
fn wire_scenes<'a>(row: &'a Value, capability: &'a Value) -> Result<&'a Value, &'static str> {
    let Some(subset) = row["binding"].get("sceneSubset") else {
        return Ok(&row["scenes"]);
    };
    let valid = |names: &[Value]| {
        names.iter().enumerate().all(|(i, name)| {
            name.as_str()
                .is_some_and(|s| !s.is_empty() && !s.contains(char::is_whitespace))
                && !names[..i].contains(name)
        })
    };
    let scenes = row["scenes"].as_array().ok_or("invalid_binding")?;
    let wire = capability["scenes"].as_array().ok_or("invalid_binding")?;
    if subset != true
        || row["evidence"] != capability["evidence"]
        || scenes.is_empty()
        || scenes.len() >= wire.len()
        || !valid(wire)
        || !valid(scenes)
        || !scenes.iter().all(|scene| wire.contains(scene))
    {
        return Err("invalid_binding");
    }
    Ok(&capability["scenes"])
}

fn resolve<'a>(
    online: &'a [Value],
    info: &Value,
    ty: &str,
    id: &str,
    version: &str,
) -> Result<&'a Value, String> {
    let mut matches = online.iter().filter(|row| key(row) == (ty, id, version));
    let Some(row) = matches.next() else {
        if online
            .iter()
            .any(|row| row["type"] == ty && row["id"] == id)
        {
            return Err("incompatible_contract".into());
        }
        return Err("unknown".into());
    };
    if matches.next().is_some() {
        return Err("conflicting_contract".into());
    }
    if row["assembly"] == "failed" {
        return Err("assembly_failed".into());
    }
    match row["implementation"].as_str() {
        Some("implemented") => {}
        Some(status @ ("not_implemented" | "unsupported")) => return Err(status.into()),
        _ => return Err("unknown".into()),
    }
    if row["assembly"] != "bound" {
        return Err("unavailable".into());
    }
    if row.get("agentApi").is_some_and(|v| {
        v.as_array()
            .is_none_or(|apis| !apis.iter().any(|api| api == "1.2"))
    }) {
        return Err("incompatible_contract".into());
    }
    if !row["params"].is_object()
        || !row["result"].is_object()
        || row.get("options").is_some_and(|v| !v.is_object())
    {
        return Err("incompatible_contract".into());
    }
    let binding = &row["binding"];
    let kind = binding["kind"].as_str().unwrap_or_default();
    let valid = match (ty, binding["method"].as_str()) {
        ("query", Some("extension")) => binding["name"] == "dnf.query",
        ("action", Some("act")) => kind.starts_with("dnf.") && kind.len() > 4,
        ("event", Some("events.subscribe")) => !kind.is_empty(),
        _ => false,
    };
    if !valid || kind.contains(char::is_whitespace) {
        return Err("invalid_binding".into());
    }
    let capability = if ty == "action" {
        let mut matches = info["actionCapabilities"]
            .as_array()
            .ok_or("invalid_binding")?
            .iter()
            .filter(|item| item["kind"] == kind);
        let cap = matches.next().ok_or("invalid_binding")?;
        if matches.next().is_some() {
            return Err("invalid_binding".into());
        }
        cap
    } else {
        &Value::Null
    };
    // Events have no version discriminator. Actions can share a kind only
    // between minor revisions of the same advertised action capability.
    let scenes = wire_scenes(row, capability)?;
    if ty != "query"
        && online.iter().any(|other| {
            let (other_ty, other_id, other_version) = key(other);
            other_ty == ty
                && (other_id, other_version) != (id, version)
                && other["implementation"] == "implemented"
                && other["assembly"] == "bound"
                && other["binding"]["kind"] == kind
                && (ty == "event"
                    || other_id != id
                    || other_version.split('.').next() != version.split('.').next()
                    || other["evidence"] != row["evidence"]
                    || wire_scenes(other, capability) != Ok(scenes))
        })
    {
        return Err("conflicting_contract".into());
    }
    Ok(row)
}

pub(super) fn select<'a>(
    local: &[Value],
    online: &'a [Value],
    info: &Value,
    ty: &str,
    id: &str,
    fixed: Option<&str>,
    mut check: impl FnMut(&Value) -> Result<(), String>,
) -> Result<&'a Value, (Option<String>, String)> {
    let mut candidates = BTreeSet::new();
    if let Some(version) = fixed {
        candidates.insert((0, version));
    } else {
        let mut listed = false;
        for row in online {
            let (kind, name, version) = key(row);
            if (kind, name) != (ty, id) {
                continue;
            }
            listed = true;
            let Some(minor) = version
                .strip_prefix("1.")
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            if version == format!("1.{minor}") && local.iter().any(|r| key(r) == key(row)) {
                candidates.insert((minor, version));
            }
        }
        if !listed {
            return Err((None, "unknown".into()));
        }
    }
    let mut first = None;
    for (_, version) in candidates.into_iter().rev() {
        match bound(local, online, info, ty, id, version).and_then(|row| check(row).map(|()| row)) {
            Ok(row) => return Ok(row),
            Err(reason) => {
                first.get_or_insert_with(|| (Some(version.to_owned()), reason));
            }
        }
    }
    Err(first.unwrap_or_else(|| (None, "incompatible_contract".into())))
}

pub(super) fn bound<'a>(
    local: &[Value],
    online: &'a [Value],
    info: &Value,
    ty: &str,
    id: &str,
    version: &str,
) -> Result<&'a Value, String> {
    let root = binding(local, online, info, (ty, id, version))?;
    if root.get("requires").is_none() {
        return Ok(root);
    }
    // The keys in requires are exact. A dependency never negotiates a different minor.
    let mut ready = BTreeMap::new();
    let mut stack = vec![(root, false)];
    while let Some((row, exiting)) = stack.pop() {
        if exiting {
            ready.insert(key(row), true);
            continue;
        }
        match ready.get(&key(row)) {
            Some(true) => continue,
            Some(false) => return Err("missing_or_cyclic_dependency".into()),
            None => {}
        }
        ready.insert(key(row), false);
        stack.push((row, true));
        if let Some(requires) = row.get("requires") {
            for dep in requires.as_array().ok_or("incompatible_contract")? {
                let required = binding(local, online, info, key(dep))
                    .map_err(|_| "missing_or_cyclic_dependency")?;
                if dep["type"] == "query"
                    && dep["id"] == row["effect"]["query"]
                    && dep["contractVersion"] == row["effect"]["contractVersion"]
                    && !driver_contract::effect::compatible_reader(row, required)
                {
                    return Err("incompatible_contract".into());
                }
                stack.push((required, false));
            }
        }
    }
    Ok(root)
}

fn binding<'a>(
    local: &[Value],
    online: &'a [Value],
    info: &Value,
    (ty, id, version): (&str, &str, &str),
) -> Result<&'a Value, String> {
    let mut definitions = local.iter().filter(|r| key(r) == (ty, id, version));
    let definition = definitions.next().ok_or("incompatible_contract")?;
    if definitions.next().is_some() {
        return Err("conflicting_contract".into());
    }
    let row = resolve(online, info, ty, id, version)?;
    let sample = ty == "event" && row["delivery"] == "sample";
    if ["module", "requires", "effect", "category", "delivery"]
        .iter()
        .any(|field| definition.get(*field) != row.get(*field))
        || !driver_contract::compatible_params(&definition["params"], &row["params"])
        || !driver_contract::compatible_result(&definition["result"], &row["result"])
        || ((ty != "event" || sample) && !driver_contract::supported(row))
        || (sample
            && row["params"]["required"]
                .as_array()
                .is_none_or(Vec::is_empty))
        || row["options"]
            .get("sourceIntervalMs")
            .is_some_and(|v| !sample || !v.is_boolean())
        || (ty == "event"
            && !sample
            && (row.get("delivery").is_some_and(|v| v != "change")
                || row["options"]["highFrequency"] == true))
        || !driver_contract::supported_result(row)
        || !driver_contract::dependencies_supported(row)
        || (ty == "event" && !driver_contract::supported_event_filter(row))
        || !driver_contract::effect::supported(row)
        || !driver_contract::scope::supported(row)
    {
        return Err("incompatible_contract".into());
    }
    let kind = row["binding"]["kind"].as_str().unwrap_or_default();
    let advertised = match ty {
        "query" => super::extension(info, "dnf.query"),
        "action" => {
            let capability = format!("act.{kind}");
            info["capabilities"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item == &capability))
        }
        "event" => {
            let capability = if sample {
                sample_source(info, kind)
            } else {
                event_capability(info, kind)
                    .filter(|cap| cap.get("delivery").is_none_or(|v| v == "change"))
            };
            info["namedEvents"] == true
                && info["eventKinds"]
                    .as_array()
                    .is_some_and(|items| items.iter().filter(|item| *item == kind).count() == 1)
                && capability.is_some_and(|cap| {
                    row["category"]
                        .as_str()
                        .is_some_and(|category| !category.is_empty() && cap["category"] == category)
                })
                && (row["options"]["sourceIntervalMs"] != true
                    || source_interval_range(info, kind).is_some())
        }
        _ => false,
    };
    if !advertised {
        return Err("invalid_binding".into());
    }
    Ok(row)
}

pub(super) fn gaps(local: &[Value], online: &[Value], info: &Value) -> Value {
    let mut report = json!({"not_implemented":[], "unsupported":[], "unknown":[], "unavailable":[], "assembly_failed":[], "incompatible":[]});
    let mut scopes = Vec::new();
    for row in online {
        let policy = &row["options"]["scopePolicy"];
        if policy == "explicit"
            || row["scopes"]
                .as_array()
                .is_some_and(|entries| !entries.is_empty())
        {
            let (ty, id, version) = key(row);
            scopes.push(
                json!({"module":row["module"], "type":ty, "id":id, "contractVersion":version,
                "scopePolicy":policy, "scopes":row["scopes"].as_array().map(Vec::as_slice).unwrap_or_default(),
                "scopeConflicts":driver_contract::scope::conflicts(row)}),
            );
        }
    }
    report["scopes"] = Value::Array(scopes);
    for definition in local {
        let (ty, id, version) = key(definition);
        let Err(reason) = bound(local, online, info, ty, id, version) else {
            continue;
        };
        let group = match reason.as_str() {
            "unknown" | "unsupported" | "not_implemented" | "unavailable" | "assembly_failed" => {
                &reason
            }
            _ => "incompatible",
        };
        let mut item = online
            .iter()
            .find(|row| key(row) == (ty, id, version) && reason != "conflicting_contract")
            .cloned()
            .unwrap_or_else(|| {
                json!({
                    "type":ty, "id":id, "contractVersion":version,
                    "module":definition["module"], "implementation":"unknown"
                })
            });
        item["gapReason"] = json!(reason);
        report[group].as_array_mut().unwrap().push(item);
    }
    let known: HashSet<_> = local.iter().map(key).collect();
    report["onlineOnly"] = Value::Array(
        online
            .iter()
            .filter(|row| !known.contains(&key(row)))
            .cloned()
            .collect(),
    );
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an offline profile exported by a Driver assembly test"]
    fn exported_instance_matches_every_cli_binding() {
        let file = std::env::var_os("DRIVER_TEST_MANIFEST").expect("DRIVER_TEST_MANIFEST");
        let profile: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts");
        let mut local = load(&root, None).unwrap();
        if let Some(extra) = std::env::var_os("DRIVER_TEST_ADDITIONAL_CONTRACTS") {
            local.extend(load(Path::new(&extra), None).unwrap());
            local = offline(local).unwrap();
        }
        let online = parse(&profile, None).unwrap();
        let mut checked = 0;
        for row in online.iter().filter(|r| r["assembly"] == "bound") {
            let (ty, id, version) = key(row);
            let resolved = bound(&local, &online, &profile["discovery"], ty, id, version)
                .unwrap_or_else(|reason| panic!("{ty} {id} {version}: {reason}"));
            assert_eq!(resolved, row);
            if ty == "action" {
                // A status read while work is queued or running has no terminal evidence.
                for (status, stage) in [("accepted", "queued"), ("running", "executing")] {
                    let reply = json!({"actionId":"test", "status":status,
                        "detail":{"stage":stage}});
                    assert!(
                        driver_contract::valid_result(row, &reply),
                        "{id} {version} rejected {status} receipt"
                    );
                }
            }
            checked += 1;
        }
        assert!(checked > 0);
        println!("Verified {checked} bound contracts");
    }

    fn definition(id: &str) -> Value {
        json!({"module":"ui","type":"query","id":id,"contractVersion":"1.0",
        "params":{"type":"object","additionalProperties":false,"required":[],"properties":{}},"result":{}})
    }

    fn query_info() -> Value {
        json!({"extensions":[{"name":"dnf.query","version":{"major":1,"minor":0}}]})
    }

    fn query_row(local: &Value) -> Value {
        let mut row = local.clone();
        row["implementation"] = json!("implemented");
        row["assembly"] = json!("bound");
        row["binding"] = json!({"method":"extension","name":"dnf.query"});
        row
    }

    #[test]
    fn scoped_load_skips_other_files_and_rejects_online_claims() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let local = definition("ui.panel_state");
        let mut other = definition("character.roster");
        other["module"] = json!("character");
        let mut data = json!({"schemaVersion":1, "contracts":[local,other]});
        let ui = dir.join("ui.json");
        let bad = dir.join("bad.json");
        fs::write(&ui, data.to_string()).unwrap();
        fs::write(&bad, "invalid").unwrap();
        assert_eq!(load(&dir, Some("ui")).unwrap(), [local]);
        assert!(load(&dir, None).is_err());
        assert!(load(&dir, Some("bad")).is_err());
        for id in ["bad.roster", "character.roster", "alias"] {
            data["contracts"][1]["id"] = json!(id);
            fs::write(&ui, data.to_string()).unwrap();
            let (found, owner) = for_key(&dir, "query", id, Some("1.0")).unwrap();
            assert_eq!(owner.as_deref(), Some("character"));
            assert_eq!(found, [data["contracts"][1].clone()]);
        }
        data["contracts"][1] = other.clone();
        fs::write(&ui, data.to_string()).unwrap();
        fs::remove_file(bad).unwrap();
        assert_eq!(load(&dir, Some("character")).unwrap(), [other]);
        assert!(load(&dir, Some("../ui")).unwrap().is_empty());
        data["contracts"][0]["implementation"] = json!("implemented");
        fs::write(&ui, data.to_string()).unwrap();
        assert!(load(&dir, None).is_err());
        data["contracts"][0] = definition("ui.panel_state");
        data["contracts"][0]["scopes"] = json!([]);
        fs::write(&ui, data.to_string()).unwrap();
        assert!(load(&dir, None).is_err());
        for claim in [
            "scopePolicy",
            "deferred",
            "sourceIntervalMs",
            "cancellable",
            "holdsInput",
        ] {
            data["contracts"][0] = definition("ui.panel_state");
            data["contracts"][0]["options"][claim] = json!(true);
            fs::write(&ui, data.to_string()).unwrap();
            assert!(for_key(&dir, "query", "ui.panel_state", None).is_err());
        }
        fs::remove_file(ui).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn conflicts_and_bad_bindings_block_only_affected_keys() {
        let query = query_row(&definition("ui.panel_state"));
        let info = json!({"actionCapabilities":[{"kind":"dnf.ui.set_panel_open"}]});
        let mut action = query.clone();
        action["type"] = json!("action");
        action["binding"] = json!({"method":"act","kind":"dnf.ui.set_panel_open"});
        let mut rows = vec![query.clone(), query, action.clone()];
        assert_eq!(
            resolve(&rows, &info, "query", "ui.panel_state", "1.0").unwrap_err(),
            "conflicting_contract"
        );
        assert_eq!(
            resolve(&rows, &info, "action", "ui.panel_state", "1.0").unwrap(),
            &action
        );
        action["id"] = json!("ui.duplicate");
        rows.push(action);
        assert_eq!(
            resolve(&rows, &info, "action", "ui.panel_state", "1.0").unwrap_err(),
            "conflicting_contract"
        );
        rows.remove(0);
        rows[0]["binding"]["name"] = json!("other.write");
        assert_eq!(
            resolve(&rows, &info, "query", "ui.panel_state", "1.0").unwrap_err(),
            "invalid_binding"
        );
    }

    #[test]
    fn only_compatible_minors_of_one_action_can_share_a_wire_kind() {
        let mut first = query_row(&definition("ui.open"));
        let info = json!({"actionCapabilities":[{"kind":"dnf.ui.open"}]});
        first["type"] = json!("action");
        first["binding"] = json!({"method":"act","kind":"dnf.ui.open"});
        let mut rows = [first.clone(), first];
        rows[1]["contractVersion"] = json!("1.1");
        assert!(resolve(&rows, &info, "action", "ui.open", "1.0").is_ok());
        for (field, value) in [
            ("contractVersion", json!("2.0")),
            ("scenes", json!(["town"])),
            ("evidence", json!("observed")),
        ] {
            let mut changed = rows.clone();
            changed[1][field] = value;
            assert_eq!(
                resolve(&changed, &info, "action", "ui.open", "1.0").unwrap_err(),
                "conflicting_contract"
            );
        }
        for row in &mut rows {
            row["type"] = json!("event");
            row["binding"] = json!({"method":"events.subscribe","kind":"ui.open"});
        }
        assert_eq!(
            resolve(&rows, &info, "event", "ui.open", "1.1").unwrap_err(),
            "conflicting_contract"
        );
        rows[0]["assembly"] = json!("disabled");
        assert!(resolve(&rows, &info, "event", "ui.open", "1.1").is_ok());
    }

    #[test]
    fn action_scene_subsets_validate_every_revision_against_the_unique_wire() {
        let mut local = [definition("ui.open"), definition("ui.open")];
        local[1]["contractVersion"] = json!("1.1");
        for row in &mut local {
            row["type"] = json!("action");
        }
        let mut rows = local.each_ref().map(query_row);
        let info = json!({"capabilities":["act.dnf.ui.open"],"actionCapabilities":[{
            "kind":"dnf.ui.open","evidence":"observed","scenes":["town","dungeon","loading"]
        }]});
        for row in &mut rows {
            row["binding"] = json!({"method":"act","kind":"dnf.ui.open"});
            row["evidence"] = json!("observed");
        }
        rows[0]["binding"]["sceneSubset"] = json!(true);
        rows[0]["scenes"] = json!(["town"]);
        rows[1]["scenes"] = info["actionCapabilities"][0]["scenes"].clone();
        let check = |online: &[Value], info: &Value, ok: bool| {
            for version in ["1.0", "1.1"] {
                let result = bound(&local, online, info, "action", "ui.open", version);
                assert_eq!(result.is_ok(), ok, "{version} {result:?}");
            }
        };
        check(&rows, &info, true);
        assert_eq!(
            select(&local, &rows, &info, "action", "ui.open", None, |_| Ok(())).unwrap()
                ["contractVersion"],
            "1.1"
        );
        for scenes in [
            json!([]),
            json!(["town", "town"]),
            json!(["unknown"]),
            rows[1]["scenes"].clone(),
        ] {
            let mut bad = rows.clone();
            bad[0]["scenes"] = scenes;
            check(&bad, &info, false);
        }
        let mut bad = rows.clone();
        bad[0]["binding"]
            .as_object_mut()
            .unwrap()
            .remove("sceneSubset");
        check(&bad, &info, false);
        bad[0]["binding"]["sceneSubset"] = json!("true");
        check(&bad, &info, false);
        let mut bad = rows.clone();
        bad[1]["scenes"] = json!(["town"]);
        check(&bad, &info, false);
        let mut drift = info.clone();
        for scenes in [
            json!([]),
            json!(["town", "town"]),
            json!(["town", "dungeon"]),
        ] {
            drift["actionCapabilities"][0]["scenes"] = scenes;
            check(&rows, &drift, false);
        }
        let cap = &info["actionCapabilities"][0];
        drift["actionCapabilities"] = json!([cap, cap]);
        check(&rows, &drift, false);
    }

    #[test]
    fn events_need_one_matching_category_delivery_and_negotiable_sample_range() {
        let mut local = definition("ui.sample");
        local["type"] = json!("event");
        local["delivery"] = json!("change");
        local["category"] = json!("ui");
        let mut info = json!({"namedEvents":true, "eventKinds":["ui.sample"],
            "eventCapabilities":[{"kind":"ui.sample","category":"ui"}]});
        let usable = |local: &Value, info: &Value, options: Value| {
            let mut row = query_row(local);
            row["binding"] = json!({"method":"events.subscribe","kind":"ui.sample"});
            row["options"] = options;
            bound(
                std::slice::from_ref(local),
                &[row],
                info,
                "event",
                "ui.sample",
                "1.0",
            )
            .is_ok()
        };
        assert!(usable(&local, &info, json!({})));
        assert!(!usable(&local, &info, json!({"highFrequency":true})));
        assert!(!usable(&local, &info, json!({"sourceIntervalMs":true})));
        info["eventCapabilities"][0]["category"] = json!("other");
        assert!(!usable(&local, &info, json!({})));
        let sample = json!({"kind":"ui.sample","category":"ui","delivery":"sample",
            "sourceIntervalMs":{"minimum":50,"maximum":500}});
        info["eventCapabilities"] = json!([sample]);
        assert!(!usable(&local, &info, json!({})));
        local["delivery"] = json!("sample");
        let rate = json!({"sourceIntervalMs":true});
        assert!(!usable(&local, &info, rate.clone()));
        local["params"]["required"] = json!(["character"]);
        local["params"]["properties"]["character"] = json!({"type":"string"});
        assert!(usable(&local, &info, rate.clone()));
        for bounds in [
            json!({}),
            json!({"minimum":500,"maximum":50}),
            json!({"minimum":60001,"maximum":70000}),
        ] {
            info["eventCapabilities"][0]["sourceIntervalMs"] = bounds;
            assert!(!usable(&local, &info, rate.clone()));
        }
        info["eventCapabilities"] = json!([sample, sample]);
        assert!(!usable(&local, &info, rate));
    }

    #[test]
    fn event_requires_explicit_subscription_and_online_implementation() {
        let mut row = definition("ui.panel_opened");
        row["type"] = json!("event");
        let mut data = json!({"schemaVersion":2, "contracts":[row]});
        assert!(parse(&data, None).is_err());
        data["schemaVersion"] = json!(1);
        let mut rows = parse(&data, Some("ui")).unwrap();
        let event = |rows: &[Value]| {
            resolve(rows, &Value::Null, "event", "ui.panel_opened", "1.0").map(|_| ())
        };
        rows[0]["binding"] = json!({"method":"events.subscribe","kind":"ui.panel_opened"});
        assert_eq!(event(&rows).unwrap_err(), "unknown");
        rows[0]["implementation"] = json!("implemented");
        assert_eq!(event(&rows).unwrap_err(), "unavailable");
        rows[0]["assembly"] = json!("bound");
        assert!(event(&rows).is_ok());
        rows[0]["binding"]["kind"] = json!("");
        assert_eq!(event(&rows).unwrap_err(), "invalid_binding");
    }

    #[test]
    fn compatible_output_extensions_pass_the_same_binding_and_gaps_checks() {
        let mut local = definition("ui.panel_state");
        local["result"] =
            json!({"type":"object","required":["open"],"properties":{"open":{"type":"boolean"}}});
        let local = [local];
        let info = query_info();
        let mut rows = [query_row(&local[0])];
        rows[0]["result"]["properties"]["extra"] = json!({"type":"string"});
        rows[0]["result"]["properties"]["open"]["description"] = json!("current");
        rows[0]["params"]["description"] = json!("input");
        let matches =
            |rows: &[Value]| bound(&local, rows, &info, "query", "ui.panel_state", "1.0").is_ok();
        assert!(matches(&rows));
        assert_eq!(gaps(&local, &rows, &info)["incompatible"], json!([]));
        rows[0]["result"]["required"] = json!(["open", "extra"]);
        assert!(!matches(&rows));
        assert_eq!(
            gaps(&local, &rows, &info)["incompatible"][0]["id"],
            "ui.panel_state"
        );
    }

    #[test]
    fn common_minor_is_numeric_and_all_views_reject_drift_or_missing_transport() {
        let local = ["1.2", "1.10", "1.11", "2.0"].map(|v| {
            let mut row = definition("ui.panel_state");
            row["contractVersion"] = json!(v);
            row
        });
        let online = local
            .iter()
            .filter(|r| r["contractVersion"] != "1.11")
            .map(query_row)
            .collect::<Vec<_>>();
        let info = query_info();
        assert_eq!(
            select(
                &local,
                &online,
                &info,
                "query",
                "ui.panel_state",
                None,
                |_| Ok(())
            )
            .unwrap()["contractVersion"],
            "1.10"
        );
        let resolve = |info: &Value, rows: &[Value], v: &str| {
            bound(&local, rows, info, "query", "ui.panel_state", v).map(|_| ())
        };
        assert!(resolve(&info, &online, "1.2").is_ok());
        assert!(resolve(&info, &online, "1.11").is_err());
        assert!(resolve(&info, &online, "2.0").is_ok());
        assert!(resolve(&json!({}), &online, "1.2").is_err());
        for field in ["params", "result", "requires", "effect", "module"] {
            let mut drift = online.clone();
            drift[0][field] = json!({"changed":true});
            assert_eq!(
                resolve(&info, &drift, "1.2").unwrap_err(),
                "incompatible_contract"
            );
            assert_eq!(
                gaps(&local, &drift, &info)["incompatible"][0]["contractVersion"],
                "1.2"
            );
        }
    }

    #[test]
    fn automatic_selection_checks_usable_versions_in_order_and_keeps_first_error() {
        let local = ["1.4", "1.10", "1.9", "2.0"].map(|version| {
            let mut row = definition("ui.read");
            row["contractVersion"] = json!(version);
            row
        });
        let mut rows = local.each_ref().map(query_row);
        rows[1]["assembly"] = json!("disabled");
        let info = query_info();
        let mut tried = Vec::new();
        let selected = select(&local, &rows, &info, "query", "ui.read", None, |row| {
            tried.push(row["contractVersion"].clone());
            if row["contractVersion"] == "1.9" {
                Err("missing_option".into())
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(selected["contractVersion"], "1.4");
        assert_eq!(tried, [json!("1.9"), json!("1.4")]);
        let fail = |rows: &[Value], fixed: Option<&str>| {
            select(&local, rows, &info, "query", "ui.read", fixed, |_| {
                Err("missing_option".into())
            })
            .unwrap_err()
        };
        assert_eq!(
            fail(&rows, None),
            (Some("1.10".into()), "unavailable".into())
        );
        assert_eq!(
            fail(&rows, Some("1.9")),
            (Some("1.9".into()), "missing_option".into())
        );
        assert_eq!(
            fail(&rows[3..], None),
            (None, "incompatible_contract".into())
        );
        assert_eq!(fail(&[], None), (None, "unknown".into()));
        rows[3] = rows[1].clone();
        assert_eq!(
            fail(&rows, None),
            (Some("1.10".into()), "conflicting_contract".into())
        );
        assert_eq!(
            select(
                &local,
                &rows,
                &info,
                "query",
                "ui.read",
                Some("1.10"),
                |_| panic!()
            )
            .unwrap_err(),
            (Some("1.10".into()), "conflicting_contract".into())
        );
    }

    #[test]
    fn action_needs_permission_unique_route_and_exact_transitive_queries() {
        let mut local = ["ui.open", "ui.target", "town.scene"].map(definition);
        local[0]["type"] = json!("action");
        local[0]["requires"] = json!([{"type":"query","id":"ui.target","contractVersion":"1.0"}]);
        local[1]["requires"] = json!([{"type":"query","id":"town.scene","contractVersion":"1.0"}]);
        local[2]["module"] = json!("town");
        let mut rows = local.each_ref().map(query_row);
        rows[0]["binding"] = json!({"method":"act","kind":"dnf.ui.open"});
        let mut info = query_info();
        info["actionCapabilities"] = json!([{"kind":"dnf.ui.open"}]);
        let verify = |local: &[Value], online: &[Value], info: &Value| {
            bound(local, online, info, "action", "ui.open", "1.0").map(|_| ())
        };
        assert_eq!(verify(&local, &rows, &info).unwrap_err(), "invalid_binding");
        info["capabilities"] = json!(["act.dnf.ui.open"]);
        assert!(verify(&local, &rows, &info).is_ok());
        let mut restricted = local.clone();
        restricted[0]["requires"][0]["omittedConstraint"] = json!(true);
        let mut advertised = rows.clone();
        advertised[0]["requires"] = restricted[0]["requires"].clone();
        assert_eq!(
            verify(&restricted, &advertised, &info).unwrap_err(),
            "incompatible_contract"
        );
        rows[0]["options"]["waitFor"] = json!(["effect"]);
        assert_eq!(
            verify(&local, &rows, &info).unwrap_err(),
            "incompatible_contract"
        );
        rows[0]["options"] = json!({});
        assert_eq!(
            verify(&local, &rows[..2], &info).unwrap_err(),
            "missing_or_cyclic_dependency"
        );
        rows[2]["assembly"] = json!("failed");
        assert_eq!(
            verify(&local, &rows, &info).unwrap_err(),
            "missing_or_cyclic_dependency"
        );
        local[2]["requires"] = local[0]["requires"].clone();
        rows[2] = query_row(&local[2]);
        assert_eq!(
            verify(&local, &rows, &info).unwrap_err(),
            "missing_or_cyclic_dependency"
        );
        info["actionCapabilities"] = json!([{"kind":"dnf.ui.open"},{"kind":"dnf.ui.open"}]);
        assert_eq!(verify(&local, &rows, &info).unwrap_err(), "invalid_binding");
    }

    #[test]
    fn scope_conflicts_do_not_count_as_missing_contracts() {
        let mut local = definition("ui.read");
        local["params"]["properties"]["part"] = json!({"type":"string"});
        let mut row = query_row(&local);
        row["scopes"] = json!([
            {"match":{"part":"ring"},"implementation":"not_implemented","evidence":"source-a"},
            {"match":{"part":"ring"},"implementation":"unsupported","evidence":"source-b"}
        ]);
        let report = gaps(&[local], &[row], &query_info());
        assert_eq!(report["not_implemented"], json!([]));
        assert_eq!(report["unsupported"], json!([]));
        assert_eq!(report["incompatible"], json!([]));
        assert_eq!(
            report["scopes"][0]["scopeConflicts"],
            json!([{"part":"ring"}])
        );
        assert_eq!(report["scopes"][0]["scopes"][1]["evidence"], "source-b");
    }

    #[test]
    fn compare_distinguishes_omitted_unknown_disabled_and_changed_limits() {
        let mut rows = vec![];
        for (i, status) in [
            "unknown",
            "implemented",
            "unsupported",
            "not_implemented",
            "implemented",
        ]
        .iter()
        .enumerate()
        {
            let mut row = definition(&format!("ui.q{i}"));
            row["implementation"] = json!(status);
            rows.push(row);
        }
        let left = json!({"ok":true,"result":{"schemaVersion":1,"contracts":rows}});
        rows[1]["assembly"] = json!("disabled");
        rows[1]["reason"] = json!("profile_disabled");
        rows[2]["implementation"] = json!("not_implemented");
        rows[3]["contractVersion"] = json!("1.1");
        rows[4]["options"] = json!({"limits":{"slot":{"maximum":40}}});
        rows[4]["effect"] = json!({"query":"ui.read"});
        rows[4]["scopes"] = json!([]);
        rows.remove(0);
        let right = json!({"schemaVersion":1,"contracts":rows});
        let report = compare(&left, &right, Some("ui")).unwrap();
        let changes = &report["differences"];
        assert_eq!(report["compared"], 6);
        assert_eq!(changes[0]["left"]["status"], "unknown");
        assert_eq!(changes[0]["right"]["status"], "not_listed");
        assert_eq!(changes[1]["right"]["status"], "implemented");
        assert_eq!(changes[1]["right"]["assembly"], "disabled");
        assert_eq!(changes[2]["left"]["status"], "unsupported");
        assert_eq!(changes[2]["right"]["status"], "not_implemented");
        assert_eq!(changes[3]["right"]["listed"], false);
        assert_eq!(changes[4]["left"]["listed"], false);
        assert_eq!(
            changes[5]["changedFields"],
            json!(["effect", "options", "scopes"])
        );
        assert_eq!(
            compare(&left, &right, Some("character")).unwrap()["compared"],
            0
        );
        assert_eq!(
            compare(&left, &left, None).unwrap()["differences"],
            json!([])
        );
    }

    #[test]
    fn disabled_profile_is_still_implemented_and_cannot_be_called() {
        let mut action = definition("ui.set_panel_open");
        action["type"] = json!("action");
        let mut row = action.clone();
        row["implementation"] = json!("implemented");
        row["assembly"] = json!("disabled");
        row["reason"] = json!("profile_disabled");
        let online = [row];
        assert_eq!(
            resolve(&online, &Value::Null, "action", "ui.set_panel_open", "1.0").unwrap_err(),
            "unavailable"
        );
        let report = gaps(&[action], &online, &json!({}));
        assert_eq!(report["unavailable"][0]["reason"], "profile_disabled");
        assert_eq!(report["unavailable"][0]["implementation"], "implemented");
        assert_eq!(report["not_implemented"], json!([]));
    }

    #[test]
    fn gaps_keep_unknown_missing_and_version_mismatch_out_of_development_count() {
        let local = ["a", "b", "c", "d", "e", "f", "g"].map(definition);
        let mut online = local[..6].to_vec();
        for (i, status) in [
            "not_implemented",
            "unsupported",
            "unknown",
            "implemented",
            "implemented",
            "implemented",
        ]
        .iter()
        .enumerate()
        {
            online[i]["implementation"] = json!(status);
            online[i]["assembly"] = json!("bound");
        }
        online[3]["contractVersion"] = json!("2.0");
        online[4]["binding"] = json!({"method":"extension","name":"dnf.query"});
        let report = gaps(&local, &online, &query_info());
        assert_eq!(report["not_implemented"].as_array().unwrap().len(), 1);
        assert_eq!(report["unsupported"][0]["id"], "b");
        assert_eq!(report["unknown"][0]["id"], "c");
        assert_eq!(report["unknown"][1]["id"], "g");
        assert_eq!(
            report["incompatible"][0]["gapReason"],
            "incompatible_contract"
        );
        assert_eq!(report["incompatible"][1]["gapReason"], "invalid_binding");
        assert_eq!(report["onlineOnly"][0]["contractVersion"], "2.0");
    }
}
