//! Business commands use only the public Agent API and contract documents.
mod action;
mod catalog;

use crate::{invalid, session::Business, Failure};
use serde_json::{json, Value};
use std::{io::Write, path::PathBuf, time::Duration};
use tokio::time::{timeout, Instant};

type Reply = Result<Value, Failure>;

fn problem(reason: &str) -> Failure {
    Failure::Remote(json!({"code":"BIZ_ERROR","reason":reason}))
}

fn read_json(s: &str) -> Reply {
    let file;
    let text = if let Some(path) = s.strip_prefix('@') {
        file = std::fs::read_to_string(path)?;
        file.trim_start_matches('\u{feff}')
    } else {
        s
    };
    serde_json::from_str(text).map_err(|e| invalid(format!("invalid JSON: {e}")))
}

fn contracts_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let dir = parent.join("contracts");
            if dir.is_dir() {
                return dir;
            }
        }
    }
    #[cfg(any(test, debug_assertions))]
    {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contracts");
        if dir.is_dir() {
            return dir;
        }
    }
    "contracts".into()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Options {
    owner: Option<String>,
    expect_instance: Option<String>,
    contracts: Option<PathBuf>,
    contract_version: Option<String>,
    require: Option<Value>,
    scope: Option<Value>,
    #[serde(default)]
    summary: bool,
    source_interval_ms: Option<u64>,
    wait: Option<String>,
    timeout_ms: Option<u64>,
    save_operation: Option<PathBuf>,
}

impl Options {
    fn parse(args: &[String]) -> Result<(Self, Vec<&str>), Failure> {
        let mut options = json!({});
        let mut positionals = vec![];
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            if let Some(key) = arg.strip_prefix("--") {
                if options.get(key).is_some() {
                    return Err(invalid(format!("duplicate option {arg}")));
                }
                if key == "summary" {
                    options[key] = json!(true);
                    continue;
                }
                let value = it
                    .next()
                    .ok_or_else(|| invalid(format!("missing value after {arg}")))?;
                options[key] = match key {
                    "require" | "scope" | "timeout-ms" | "source-interval-ms" => {
                        let parsed = read_json(value)?;
                        if parsed.is_null() {
                            return Err(invalid(format!("missing value after {arg}")));
                        }
                        parsed
                    }
                    _ => json!(value),
                };
            } else {
                positionals.push(arg.as_str());
            }
        }
        let opts: Self = serde_json::from_value(options).map_err(|e| invalid(e.to_string()))?;
        if opts
            .owner
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.len() > 128)
            || opts.expect_instance.as_ref().is_some_and(|s| s.is_empty())
            || opts.require.as_ref().is_some_and(|v| !v.is_object())
            || opts.scope.as_ref().is_some_and(|v| !v.is_object())
            || opts
                .timeout_ms
                .is_some_and(|ms| !(1..=300_000).contains(&ms))
        {
            return Err(invalid(
                "invalid owner, instance, required options or timeout (1..300000 ms)",
            ));
        }
        let command = positionals.first().copied().unwrap_or_default();
        if (opts.save_operation.is_some() && command != "act")
            || (opts.source_interval_ms.is_some()
                && command != "watch"
                && !(command == "describe" && positionals.get(1) == Some(&"event")))
            || ((opts.summary || opts.scope.is_some()) && command != "describe")
            || (opts.wait.is_some()
                && command != "act"
                && !(command == "describe" && positionals.get(1) == Some(&"action")))
            || (opts.timeout_ms.is_some()
                && opts.wait.as_deref() != Some("effect")
                && command != "watch")
            || (opts.require.is_some()
                && !matches!(command, "act" | "query" | "watch" | "describe"))
            || (opts.contract_version.is_some()
                && !matches!(command, "act" | "query" | "watch" | "describe"))
        {
            return Err(invalid("option does not apply to this biz command"));
        }
        Ok((opts, positionals))
    }
}

pub async fn scenario(endpoint: &str, params: &Value, pinned: &mut Option<String>) -> Reply {
    let args = params
        .as_array()
        .ok_or_else(|| invalid("biz step expects an argument array"))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| v.to_string())
        })
        .collect::<Vec<_>>();
    let (mut opts, pos) = Options::parse(&args)?;
    if matches!(
        pos.first(),
        Some(&"watch") | Some(&"catalog") | Some(&"compare")
    ) {
        return Err(invalid("biz step requires a single online result"));
    }
    if let Some(instance) = pinned.as_deref() {
        if opts.expect_instance.as_ref().is_some_and(|v| v != instance) {
            return Err(problem("stale_target"));
        }
        opts.expect_instance = Some(instance.into());
    }
    run(Some(endpoint.into()), opts, &pos, pinned)
        .await?
        .ok_or_else(|| invalid("missing biz result"))
}

pub async fn execute(target: Option<String>, args: &[String]) -> Result<Option<Value>, Failure> {
    let (opts, pos) = Options::parse(args)?;
    run(target, opts, &pos, &mut None).await
}

async fn run(
    target: Option<String>,
    mut opts: Options,
    pos: &[&str],
    pinned: &mut Option<String>,
) -> Result<Option<Value>, Failure> {
    let dir = opts.contracts.clone().unwrap_or_else(contracts_dir);
    let (cmd, rest) = pos.split_first().ok_or_else(|| {
        invalid(
            "biz catalog|compare|capabilities|describe|gaps|query|act|status|stop|watch|session",
        )
    })?;
    if *cmd == "compare" {
        if !(2..=3).contains(&rest.len()) {
            return Err(invalid("biz compare @A.json @B.json [module]"));
        }
        let report = catalog::compare(
            &read_json(rest[0])?,
            &read_json(rest[1])?,
            rest.get(2).copied(),
        )
        .map_err(invalid)?;
        return Ok(Some(report));
    }
    let (module, key) = match (*cmd, rest) {
        ("catalog" | "capabilities" | "gaps", []) | ("session", []) | ("status" | "stop", [_]) => {
            (None, None)
        }
        ("catalog" | "capabilities" | "gaps", [name]) => (Some(*name), None),
        ("describe", [ty @ ("query" | "action" | "event"), id, ..]) if rest.len() <= 3 => {
            (None, Some((*ty, *id)))
        }
        ("query" | "act" | "watch", [id] | [id, _]) => {
            let ty = match *cmd {
                "act" => "action",
                "watch" => "event",
                _ => "query",
            };
            (None, Some((ty, *id)))
        }
        _ => return Err(invalid("invalid biz command or arguments")),
    };
    let catalog_error = |e: String| Failure::Remote(json!({"code":"CATALOG_ERROR","message":e}));
    let local = |scope: Option<&str>| catalog::load(&dir, scope).map_err(catalog_error);
    if *cmd == "catalog" {
        return Ok(Some(json!({"schemaVersion":1,"contracts":local(module)?})));
    }
    let endpoint = target.ok_or_else(|| invalid("biz requires --endpoint, --pid or --instance"))?;
    let owner = opts.owner.clone().unwrap_or_else(|| "default".into());
    let expected = opts.expect_instance.as_deref();
    if matches!(*cmd, "status" | "stop") {
        return action::resume(
            endpoint,
            owner,
            expected,
            read_json(rest[0])?,
            pinned,
            &dir,
            *cmd == "stop",
        )
        .await
        .map(Some);
    }
    let client = Business::bind(endpoint, owner, expected, None).await?;
    *pinned = client.info["instanceId"].as_str().map(str::to_owned);
    if *cmd == "session" {
        return Ok(Some(client.info));
    }
    let (definitions, scope) = if let Some((ty, id)) = key {
        catalog::for_key(&dir, ty, id, opts.contract_version.as_deref()).map_err(catalog_error)?
    } else if *cmd == "capabilities" {
        (Vec::new(), module.map(str::to_owned))
    } else {
        (local(module)?, module.map(str::to_owned))
    };
    let (online, diagnostics) = discover(&client, scope.as_deref()).await?;
    let mut report = json!({"instanceId":client.info["instanceId"],"sessionId":client.info["sessionId"],
        "driver":client.info["driver"],"build":client.info["build"],"identity":client.info["identity"],"apiVersion":client.info["apiVersion"],"driverApiVersion":client.info["api"]});
    if diagnostics.is_array() {
        report["diagnostics"] = diagnostics;
    }
    if *cmd == "capabilities" {
        report["schemaVersion"] = json!(1);
        report["contracts"] = json!(online);
        return Ok(Some(report));
    }
    let mut contracts = Contracts {
        client: &client,
        online,
        local: definitions,
    };
    if let Some(scope) = scope.as_deref() {
        contracts
            .dependencies(&dir, scope, key, opts.contract_version.as_deref())
            .await?;
    }
    if *cmd == "gaps" {
        report["gaps"] = catalog::gaps(&contracts.local, &contracts.online, &client.info);
        if let Some(module) = module {
            for group in report["gaps"].as_object_mut().unwrap().values_mut() {
                if let Some(rows) = group.as_array_mut() {
                    rows.retain(|row| row["module"] == module);
                }
            }
        }
        return Ok(Some(report));
    }
    let (ty, id) = key.ok_or_else(|| invalid("expected contract id"))?;
    let args = if *cmd == "describe" {
        if let Some(scope) = rest.get(2) {
            if opts.scope.is_some() {
                return Err(invalid("duplicate scope"));
            }
            let value = read_json(scope)?;
            if !value.is_object() {
                return Err(invalid("scope must be an object"));
            }
            opts.scope = Some(value);
        }
        None
    } else {
        let mut input = rest
            .get(1)
            .map(|s| read_json(s))
            .transpose()?
            .unwrap_or_else(|| json!({}));
        if !input.is_object() {
            return Err(invalid("biz arguments must be an object"));
        }
        if let Some(ms) = opts.source_interval_ms {
            if input.get("sourceIntervalMs").is_some() {
                return Err(invalid("duplicate sourceIntervalMs"));
            }
            input["sourceIntervalMs"] = json!(ms);
        }
        Some(input)
    };
    let mut rejected = None;
    let resolved = catalog::select(
        &contracts.local,
        &contracts.online,
        &client.info,
        ty,
        id,
        opts.contract_version.as_deref(),
        |row| {
            contracts.check(row, args.as_ref(), &opts).map_err(|err| {
                rejected.get_or_insert(err);
                "invalid_request".to_owned()
            })
        },
    );
    let version = match &resolved {
        Ok(row) => row["contractVersion"].as_str(),
        Err((ver, _)) => ver.as_deref(),
    };
    let matches = |r: &&Value| {
        r["type"] == ty && r["id"] == id && version.is_none_or(|v| r["contractVersion"] == v)
    };
    let error = |reason: &str| {
        if reason == "invalid_request" {
            return rejected.unwrap_or_else(|| problem(reason));
        }
        let cause = contracts
            .online
            .iter()
            .find(matches)
            .and_then(|r| r.get("reason").or_else(|| r.get("diagnostic")));
        Failure::Remote(json!({"code":"BIZ_ERROR","reason":reason,"type":ty,
            "id":id,"contractVersion":version,"cause":cause}))
    };
    if *cmd == "describe" {
        let items = contracts.online.iter().filter(matches).collect::<Vec<_>>();
        if opts.summary {
            report["type"] = json!(ty);
            report["id"] = json!(id);
            if let Ok(row) = &resolved {
                summarize(&mut report, row, &client.info);
            }
        } else {
            report["definition"] = json!(contracts.local.iter().find(matches));
            report["contracts"] = json!(items);
        }
        report["scopes"] = json!(items
            .iter()
            .filter_map(|r| r["scopes"].as_array())
            .flatten()
            .collect::<Vec<_>>());
        report["scopeConflicts"] = json!(items
            .iter()
            .flat_map(|r| driver_contract::scope::conflicts(r))
            .collect::<Vec<_>>());
        report["contractVersion"] = json!(version);
        report["scope"] = json!(opts.scope);
        report["callable"] = json!(resolved.is_ok());
        if let Ok(row) = &resolved {
            if row["delivery"] == "sample" && row["options"]["sourceIntervalMs"] == true {
                if let Some((lo, hi)) = crate::session::source_interval_range(
                    &client.info,
                    row["binding"]["kind"].as_str().unwrap(),
                ) {
                    report["sourceIntervalMs"] = json!({"minimum":lo,"maximum":hi});
                }
            }
        }
        if let Err((_, reason)) = &resolved {
            report["error"] = error(reason).json();
        }
        return Ok(Some(report));
    }
    let args = args.unwrap();
    let row = match &resolved {
        Ok(row) => *row,
        Err((_, reason)) => return Err(error(reason)),
    };
    match *cmd {
        "act" => action::submit(&contracts, row, args, &opts, &dir)
            .await
            .map(Some),
        "watch" => {
            if args.get("cursor").is_some() && expected.is_none() {
                return Err(invalid("resume a cursor with --expect-instance"));
            }
            watch(&client, row, args, opts.timeout_ms).await?;
            Ok(None)
        }
        _ => {
            let mut result = query(&client, row, args).await?;
            result["instanceId"] = client.info["instanceId"].clone();
            result["id"] = json!(id);
            result["contractVersion"] = row["contractVersion"].clone();
            Ok(Some(result))
        }
    }
}

// Project the negotiated row only. No queries, subscriptions or action preflight.
fn summarize(report: &mut Value, row: &Value, info: &Value) {
    let (baseline, required): (Vec<_>, Vec<_>) = row["params"]["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .partition(|name| action::from_baseline(&row["effect"], name));
    report["scenes"] = row["scenes"].clone();
    report["options"] = row["options"].clone();
    if row["type"] == "event" {
        // Change events accept partial filters. Only sampled data is validated as a request.
        report["dataRequired"] = if row["delivery"] == "sample" {
            json!(required)
        } else {
            json!([])
        };
        report["intervalRequired"] = json!(requires_interval(row));
    } else {
        report["required"] = json!(required);
    }
    if row["type"] == "action" {
        report["fromBaseline"] = json!(baseline);
        let modes = ["receipt", "accepted", "effect"]
            .into_iter()
            .filter(|mode| action::supports_wait(row, info, mode))
            .collect::<Vec<_>>();
        report["options"]["waitFor"] = json!(modes);
    }
}

fn extension(info: &Value, name: &str) -> bool {
    let Some(items) = info["extensions"].as_array() else {
        return false;
    };
    let mut found = items.iter().filter(|item| item["name"] == name);
    found
        .next()
        .is_some_and(|item| item["version"] == json!({"major":1,"minor":0}))
        && found.next().is_none()
}

async fn discover(client: &Business, module: Option<&str>) -> Result<(Vec<Value>, Value), Failure> {
    if !extension(&client.info, "dnf.contracts") {
        return Err(problem("incompatible_contract"));
    }
    let args = module.map_or_else(|| json!({}), |module| json!({"module":module}));
    let value = client
        .call(
            "extension",
            json!({"name":"dnf.contracts","version":{"major":1,"minor":0},"args":args}),
            None,
        )
        .await?;
    let rows = catalog::parse(&value, module).map_err(|reason| problem(&reason))?;
    Ok((rows, value["diagnostics"].clone()))
}

struct Contracts<'a> {
    client: &'a Business,
    local: Vec<Value>,
    online: Vec<Value>,
}

impl Contracts<'_> {
    // Only an implemented candidate can pull in another module. Resolve
    // ownership from the catalog, including dependencies whose id has a different prefix.
    async fn dependencies(
        &mut self,
        dir: &std::path::Path,
        module: &str,
        key: Option<(&str, &str)>,
        fixed: Option<&str>,
    ) -> Result<(), Failure> {
        let mut loaded = self
            .local
            .iter()
            .filter_map(|r| r["module"].as_str().map(str::to_owned))
            .collect::<std::collections::HashSet<_>>();
        loaded.insert(module.to_owned());
        let mut pending = self
            .local
            .iter()
            .filter(|r| {
                key.is_none_or(|(ty, id)| r["type"] == ty && r["id"] == id)
                    && fixed.is_none_or(|v| r["contractVersion"] == v)
            })
            .map(|r| json!({"type":r["type"],"id":r["id"],"contractVersion":r["contractVersion"]}))
            .collect::<Vec<_>>();
        let mut visited = std::collections::HashSet::new();
        while let Some(dep) = pending.pop() {
            if !visited.insert(dep.to_string()) {
                continue;
            }
            let matches = |r: &&Value| {
                ["type", "id", "contractVersion"]
                    .iter()
                    .all(|k| r[*k] == dep[*k])
            };
            if !self.local.iter().any(|r| matches(&r)) {
                let (Some(ty), Some(id), Some(version)) = (
                    dep["type"].as_str(),
                    dep["id"].as_str(),
                    dep["contractVersion"].as_str(),
                ) else {
                    continue;
                };
                // An unreadable dependency invalidates this candidate, not
                // other versions which don't need it. bound() fails closed.
                let Ok((rows, Some(owner))) = catalog::for_key(dir, ty, id, Some(version)) else {
                    continue;
                };
                if loaded.insert(owner.clone()) {
                    self.local.extend(rows);
                    self.online
                        .extend(discover(self.client, Some(&owner)).await?.0);
                }
            }
            if self
                .online
                .iter()
                .find(matches)
                .is_some_and(|r| r["implementation"] == "implemented" && r["assembly"] == "bound")
            {
                if let Some(row) = self.local.iter().find(matches) {
                    if let Some(deps) = row["requires"].as_array() {
                        pending.extend(deps.iter().cloned());
                    }
                }
            }
        }
        Ok(())
    }

    // Optional wake-ups are discovered only after the baseline picked a
    // concrete event. Never replace the negotiated write or read bindings.
    async fn observer(&self, dir: &std::path::Path, wake: &Value) -> Reply {
        let id = wake["id"]
            .as_str()
            .ok_or_else(|| problem("incompatible_contract"))?;
        let version = wake["contractVersion"]
            .as_str()
            .ok_or_else(|| problem("incompatible_contract"))?;
        if let Ok(row) = self.resolve("event", id, version) {
            return Ok(row.clone());
        }
        let (local, owner) = catalog::for_key(dir, "event", id, Some(version)).map_err(invalid)?;
        let module = owner.ok_or_else(|| problem("missing_event"))?;
        let mut contracts = Contracts {
            client: self.client,
            local: self.local.clone(),
            online: self.online.clone(),
        };
        if !self.local.iter().any(|r| r["module"] == module) {
            contracts.local.extend(local);
            contracts
                .online
                .extend(discover(self.client, Some(&module)).await?.0);
        }
        contracts
            .dependencies(dir, &module, Some(("event", id)), Some(version))
            .await?;
        contracts.resolve("event", id, version).cloned()
    }

    fn check(&self, row: &Value, args: Option<&Value>, opts: &Options) -> Result<(), Failure> {
        if opts
            .require
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|required| {
                required.iter().any(|(k, v)| {
                    row["options"].get(k).is_none_or(|entry| {
                        entry != v && !entry.as_array().is_some_and(|list| list.contains(v))
                    })
                })
            })
        {
            return Err(problem("missing_option"));
        }
        if let Some(scope) = &opts.scope {
            if row["type"] == "event" && !driver_contract::supported(row) {
                check_event_data(row, scope)?;
            } else {
                let mut partial = row.clone();
                partial["params"]["required"] = json!([]);
                validate(&partial, scope)?;
            }
        }
        match (row["type"].as_str(), args) {
            (Some("action"), _) => action::check(self, row, args, opts),
            (Some("query"), Some(args)) => validate(row, args),
            (Some("event"), input) => {
                let ms = match input {
                    Some(args) => watch_filter(row, args.clone())?.source_interval_ms,
                    None => opts.source_interval_ms,
                };
                if let Some(ms) = ms {
                    let kind = row["binding"]["kind"].as_str().unwrap_or_default();
                    if row["delivery"] != "sample"
                        || row["options"]["sourceIntervalMs"] != true
                        || !crate::session::source_interval_range(&self.client.info, kind)
                            .is_some_and(|(lo, hi)| (lo..=hi).contains(&ms))
                    {
                        return Err(problem("missing_option"));
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn resolve(&self, ty: &str, id: &str, version: &str) -> Result<&Value, Failure> {
        catalog::bound(
            &self.local,
            &self.online,
            &self.client.info,
            ty,
            id,
            version,
        )
        .map_err(|e| problem(&e))
    }
}

fn validate(row: &Value, args: &Value) -> Result<(), Failure> {
    use driver_contract::Invalid;
    driver_contract::scope::check(row, args).map_err(problem)?;
    driver_contract::validate(row, args).map_err(|error| match error {
        Invalid::Schema => problem("incompatible_contract"),
        Invalid::Missing(key) => invalid(format!("missing argument {key}")),
        Invalid::Argument(key) => invalid(format!("invalid argument {key}")),
        Invalid::Limit(key) => {
            Failure::Remote(json!({"code":"BIZ_ERROR","reason":"missing_option",
            "field":key,"limit":row["options"]["limits"][&key]}))
        }
    })
}

async fn query(client: &Business, row: &Value, args: Value) -> Reply {
    validate(row, &args)?;
    let result = client
        .call(
            "extension",
            json!({"name":"dnf.query","version":{"major":1,"minor":0},
        "args":{"id":row["id"],"contractVersion":row["contractVersion"],"args":args}}),
            None,
        )
        .await?;
    if !driver_contract::valid_sample(row, &result) {
        return Err(problem("invalid_query_result"));
    }
    Ok(result)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Filter {
    data: Option<Value>,
    limit: Option<u64>,
    cursor: Option<u64>,
    interval_ms: Option<u64>,
    source_interval_ms: Option<u64>,
}

fn requires_interval(row: &Value) -> bool {
    row["delivery"] == "sample" || row["options"]["highFrequency"] == true
}

fn watch_filter(row: &Value, args: Value) -> Result<Filter, Failure> {
    let filter: Filter = serde_json::from_value(args).map_err(|e| invalid(e.to_string()))?;
    if filter.limit == Some(0)
        || filter.data.as_ref().is_some_and(|v| !v.is_object())
        || [filter.interval_ms, filter.source_interval_ms]
            .into_iter()
            .flatten()
            .any(|ms| !(1..=60_000).contains(&ms))
    {
        return Err(invalid(
            "watch needs object data, positive limit and intervals in 1..60000 ms",
        ));
    }
    let sample = row["delivery"] == "sample";
    if filter.source_interval_ms.is_some()
        && (!sample || row["options"]["sourceIntervalMs"] != true)
    {
        return Err(problem("missing_option"));
    }
    if requires_interval(row)
        && (filter
            .data
            .as_ref()
            .and_then(Value::as_object)
            .is_none_or(|v| v.is_empty())
            || filter.interval_ms.is_none())
    {
        return Err(problem("missing_option"));
    }
    let empty = json!({});
    let data = filter.data.as_ref().unwrap_or(&empty);
    check_event_data(row, data)?;
    Ok(filter)
}

fn check_event_data(row: &Value, data: &Value) -> Result<(), Failure> {
    if row["delivery"] == "sample" {
        validate(row, data)
    } else {
        driver_contract::event_filter(row, data).map_err(problem)
    }
}

fn checked_event(row: &Value, mut event: Value, ack: &Value) -> Reply {
    if event["kind"] != row["binding"]["kind"]
        || !driver_contract::valid_result(row, &event["data"])
        || driver_contract::event_filter(row, &event["data"]).is_err()
    {
        return Err(problem("invalid_event_result"));
    }
    if row["delivery"] == "sample" {
        event["samplingReady"] = json!(ack["samplingAfter"]
            .as_u64()
            .zip(event["eventSeq"].as_u64())
            .map(|(boundary, seq)| seq > boundary));
    }
    Ok(event)
}

fn data_matches(target: &Value, data: &Value) -> bool {
    match target.as_object() {
        Some(fields) => data.as_object().is_some_and(|values| {
            fields.iter().all(|(key, value)| {
                values
                    .get(key)
                    .is_some_and(|actual| data_matches(value, actual))
            })
        }),
        None => target == data,
    }
}

fn checked_watch_event(row: &Value, event: Value, ack: &Value, filter: &Filter) -> Reply {
    if filter
        .data
        .as_ref()
        .is_some_and(|target| !data_matches(target, &event["data"]))
    {
        return Err(problem("invalid_event_result"));
    }
    checked_event(row, event, ack)
}

const WATCH_BACKLOG: usize = 128;

enum WatchFrame {
    Event(Value),
    Resumed(Value),
}

async fn deliver_watch(
    filter: &Filter,
    delivered: &mut Option<u64>,
    out: &mut impl Write,
    mut read: impl std::ops::AsyncFnMut() -> Result<WatchFrame, Failure>,
) -> Result<(), Failure> {
    let mut pending = std::collections::VecDeque::<Value>::new();
    let mut count = 0u64;
    let interval = Duration::from_millis(filter.interval_ms.unwrap_or(0));
    let mut next = Instant::now();
    loop {
        // A timer may fire partway through a frame. Keep polling that same read.
        let mut frame = std::pin::pin!(read());
        loop {
            let need_more = filter
                .limit
                .is_none_or(|limit| count + (pending.len() as u64) < limit);
            let received = tokio::select! {
                biased;
                result = &mut frame, if need_more => {
                    let event = match result? {
                        WatchFrame::Event(event) => event,
                        WatchFrame::Resumed(mut ack) => {
                            // Buffered samples predate the new subscription.
                            // Its wire cursor may be ahead of stdout.
                            for sample in &mut pending {
                                sample["samplingReady"] = json!(false);
                            }
                            ack["cursor"] = json!(*delivered);
                            writeln!(out, "{ack}")?;
                            out.flush()?;
                            break;
                        }
                    };
                    if pending.len() == WATCH_BACKLOG {
                        return Err(problem("watch_overflow"));
                    }
                    pending.push_back(event);
                    true
                }
                _ = tokio::time::sleep_until(next), if !pending.is_empty() => false,
            };
            if Instant::now() >= next {
                let event = pending.pop_front().unwrap();
                writeln!(out, "{event}")?;
                out.flush()?;
                *delivered = event["eventSeq"].as_u64();
                count += 1;
                if filter.limit == Some(count) {
                    return Ok(());
                }
                next = Instant::now() + interval;
            }
            if received {
                break;
            }
        }
    }
}

fn watch_failure(error: Failure, delivered: Option<u64>) -> Failure {
    let Some(cursor) = delivered else {
        return error;
    };
    // The wire cursor may include queued events not yet delivered to stdout.
    let mut detail = error.json();
    if detail.is_object() {
        detail["cursor"] = json!(cursor);
    }
    Failure::Remote(detail)
}

async fn watch(
    client: &Business,
    row: &Value,
    args: Value,
    timeout_ms: Option<u64>,
) -> Result<(), Failure> {
    let filter = watch_filter(row, args)?;
    let mut params = json!({"kinds":[row["binding"]["kind"]]});
    if let Some(ms) = filter.source_interval_ms {
        params["sourceIntervalMs"] = json!(ms);
    }
    if let Some(data) = &filter.data {
        params["data"] = data.clone();
    }
    if let Some(cursor) = filter.cursor {
        params["cursor"] = json!(cursor);
    }
    let mut delivered = filter.cursor;
    let listen = async {
        let mut stream = client.subscribe(params).await?;
        delivered = Some(stream.cursor);
        let mut out = std::io::stdout().lock();
        writeln!(
            out,
            "{}",
            json!({"ok":true,"id":row["id"],"contractVersion":row["contractVersion"],
                "subscription":stream.ack,"samplingReady":stream.ack["samplingReady"]})
        )?;
        out.flush()?;
        deliver_watch(&filter, &mut delivered, &mut out, async || {
            match stream.next_watch(client).await? {
                Some(event) => {
                    checked_watch_event(row, event, &stream.ack, &filter).map(WatchFrame::Event)
                }
                None => Ok(WatchFrame::Resumed(json!({"ok":true,"resumed":true,
                    "id":row["id"],"contractVersion":row["contractVersion"],
                    "subscription":stream.ack,"samplingReady":false}))),
            }
        })
        .await
    };
    match timeout_ms {
        Some(ms) => timeout(Duration::from_millis(ms), listen)
            .await
            .unwrap_or_else(|_| Err(problem("watch_timeout"))),
        None => listen.await,
    }
    .map_err(|error| watch_failure(error, delivered))
}

#[test]
fn describe_summary_preserves_reader_keys_and_session_limits() {
    for args in [["act", "--summary"], ["--summary", "--summary"]] {
        assert!(Options::parse(&args.map(String::from)).is_err());
    }
    let mut report = json!({});
    let row = json!({"type":"action","params":{"required":["skillId","character","targetLevel"]},
        "effect":{"args":{"id":"skillId"},"identity":{"skillId":"/value/id","character":"/scope/character"}},
        "options":{"waitFor":["accepted","effect"],"limits":{"skillId":{"maximum":511}}}});
    summarize(&mut report, &row, &json!({}));
    assert_eq!(report["required"], json!(["skillId", "targetLevel"]));
    assert_eq!(report["fromBaseline"], json!(["character"]));
    assert_eq!(report["options"]["limits"], row["options"]["limits"]);
    assert_eq!(report["options"]["waitFor"], json!(["receipt", "effect"]));
    let mut event = json!({});
    summarize(
        &mut event,
        &json!({"type":"event","delivery":"sample",
        "params":{"required":["character"]}}),
        &json!({}),
    );
    assert_eq!(event["dataRequired"], json!(["character"]));
    assert_eq!(event["intervalRequired"], true);
    let change = json!({"type":"event","delivery":"change","params":{"required":["panel"]}});
    summarize(&mut event, &change, &json!({}));
    assert_eq!(event["dataRequired"], json!([]));
    assert_eq!(event["intervalRequired"], false);
}

#[test]
fn sampled_watch_requires_interval_and_valid_explicit_target() {
    let rows = catalog::load(&contracts_dir(), Some("town")).unwrap();
    let row = rows
        .iter()
        .find(|r| r["id"] == "town.position_sampled")
        .unwrap();
    for data in [
        json!({}),
        json!({"character":""}),
        json!({"character":2}),
        json!({"other":"First"}),
        json!({"character":"First","other":1}),
    ] {
        assert!(watch_filter(row, json!({"data":data,"intervalMs":200})).is_err());
    }
    assert!(watch_filter(row, json!({"data":{"character":"First"}})).is_err());
    assert!(watch_filter(row, json!({"data":{"character":"First"},"intervalMs":200})).is_ok());
    let mut row = row.clone();
    row["binding"] = json!({"kind":"town.position_sampled"});
    let mut filter = json!({"data":{"character":"First"},"intervalMs":200,"sourceIntervalMs":100});
    assert!(watch_filter(&row, filter.clone()).is_err());
    row["options"]["sourceIntervalMs"] = json!(true);
    assert!(watch_filter(&row, filter.clone()).is_ok());
    for ms in [0, 60001] {
        filter["sourceIntervalMs"] = json!(ms);
        assert!(watch_filter(&row, filter.clone()).is_err());
    }
    let ack = json!({"samplingReady":false,"samplingAfter":13});
    let mut event = json!({"kind":"town.position_sampled","eventSeq":13,"data":{"character":"First","position":{"x":1,"y":2},"sampleAgeMs":0}});
    assert_eq!(
        checked_event(&row, event.clone(), &ack).unwrap()["samplingReady"],
        false
    );
    event["eventSeq"] = json!(14);
    let target = watch_filter(&row, json!({"data":{"character":"First"},"intervalMs":20})).unwrap();
    assert_eq!(
        checked_watch_event(&row, event.clone(), &ack, &target).unwrap()["samplingReady"],
        true
    );
    assert!(checked_event(&row, event.clone(), &json!({})).unwrap()["samplingReady"].is_null());
    event["data"]["character"] = json!("Other");
    assert!(checked_watch_event(&row, event.clone(), &ack, &target).is_err());
    event["data"] = json!({"character":"First"});
    assert!(checked_event(&row, event, &ack).is_err());
}

#[test]
fn delivered_events_must_match_instance_limits_and_supported_scopes() {
    let mut row = catalog::load(&contracts_dir(), Some("ui"))
        .unwrap()
        .into_iter()
        .find(|r| r["id"] == "ui.panel_opened")
        .unwrap();
    row["binding"] = json!({"kind":"ui.panel_opened"});
    row["options"] = json!({"limits":{"panel":{"enum":["inventory"]}}});
    row["scopes"] = json!([{"match":{"character":"Other"},"implementation":"unsupported","evidence":"fixture"}]);
    let receive = |panel: &str, character: &str| {
        let event = json!({"kind":"ui.panel_opened","data":{"panel":panel,"character":character}});
        assert!(driver_contract::valid_result(&row, &event["data"]));
        checked_event(&row, event, &json!({}))
    };
    assert!(receive("inventory", "First").is_ok());
    for result in [receive("game_menu", "First"), receive("inventory", "Other")] {
        assert_eq!(result.unwrap_err().json()["reason"], "invalid_event_result");
    }
}

#[tokio::test]
async fn watch_gap_preempts_throttle_and_keeps_last_delivered_cursor() {
    let filter = serde_json::from_value(json!({"intervalMs":60000})).unwrap();
    let mut frames = [
        Ok(WatchFrame::Event(json!({"eventSeq":11}))),
        Ok(WatchFrame::Event(json!({"eventSeq":12}))),
        Err(Failure::Remote(
            json!({"code":"EVENT_SOURCE_LOST","cursor":12}),
        )),
    ]
    .into_iter();
    let mut cursor = Some(10);
    let mut out = Vec::new();
    let listen = deliver_watch(&filter, &mut cursor, &mut out, async || {
        frames.next().unwrap()
    });
    let failure = timeout(Duration::from_secs(1), listen)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(
        watch_failure(failure, cursor).json(),
        json!({"code":"EVENT_SOURCE_LOST","cursor":11})
    );
    assert_eq!(out, b"{\"eventSeq\":11}\n");
    assert_eq!(
        watch_failure(problem("watch_timeout"), cursor).json()["cursor"],
        11
    );
}

#[tokio::test]
async fn watch_recovery_announces_new_boundary_before_queued_replay() {
    let filter = serde_json::from_value(json!({"intervalMs":20,"limit":3})).unwrap();
    let mut frames = [
        WatchFrame::Event(json!({"eventSeq":11,"samplingReady":true})),
        WatchFrame::Event(json!({"eventSeq":12,"samplingReady":true})),
        WatchFrame::Resumed(json!({"resumed":true,"subscription":{"samplingAfter":13,"cursor":12},"samplingReady":false})),
        WatchFrame::Event(json!({"eventSeq":14,"samplingReady":true})),
    ].into_iter();
    let mut cursor = Some(10);
    let mut out = Vec::new();
    deliver_watch(&filter, &mut cursor, &mut out, async || {
        Ok(frames.next().unwrap())
    })
    .await
    .unwrap();
    let rows = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1]["subscription"]["samplingAfter"], 13);
    assert_eq!(rows[1]["cursor"], 11);
    assert_eq!(rows[2], json!({"eventSeq":12,"samplingReady":false}));
    assert_eq!(rows[3], json!({"eventSeq":14,"samplingReady":true}));
    assert_eq!(cursor, Some(14));
}

#[tokio::test]
async fn watch_stops_reading_at_limit_and_reports_overflow_without_merging() {
    let mut cursor = Some(0);
    let mut seq = 0;
    let mut out = Vec::new();
    let filter = serde_json::from_value(json!({"intervalMs":5,"limit":2})).unwrap();
    deliver_watch(&filter, &mut cursor, &mut out, async || {
        seq += 1;
        assert!(seq <= 2);
        Ok(WatchFrame::Event(json!({"eventSeq":seq})))
    })
    .await
    .unwrap();
    assert_eq!(out, b"{\"eventSeq\":1}\n{\"eventSeq\":2}\n");
    assert_eq!(cursor, Some(2));

    let filter = serde_json::from_value(json!({"intervalMs":60000})).unwrap();
    let error = deliver_watch(&filter, &mut cursor, &mut out, async || {
        seq += 1;
        assert!(seq <= WATCH_BACKLOG + 4);
        Ok(WatchFrame::Event(json!({"eventSeq":seq})))
    })
    .await
    .unwrap_err();
    assert_eq!(error.json()["reason"], "watch_overflow");
    assert_eq!(cursor, Some(3));
}
