use crate::{endpoint, invalid, session, Failure};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Launch {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<String>,
    timeout_ms: Option<u64>,
    client_exe: Option<PathBuf>,
    #[serde(default)]
    mode: quiet_launch::Mode,
    #[serde(default)]
    close_on_failure: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assertion {
    path: String,
    equals: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    method: String,
    params: Option<Value>,
    save: Option<String>,
    #[serde(default)]
    capture: HashMap<String, String>,
    #[serde(default)]
    assert: Vec<Assertion>,
    #[serde(alias = "expectError")]
    expect_error: Option<String>,
    select: Option<Assertion>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ScenarioStep {
    Call(Step),
    Include(Include),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Include {
    include: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    endpoint: Option<String>,
    instance: Option<String>,
    pid: Option<u32>,
    launch: Option<Launch>,
    #[serde(default)]
    verbose: bool,
    #[serde(default)]
    inputs: HashMap<String, Value>,
    #[serde(default)]
    steps: Vec<ScenarioStep>,
}

fn read_scenario(file: &Path) -> Result<Scenario, Failure> {
    let bytes = std::fs::read(file)
        .map_err(|error| invalid(format!("cannot read scenario {}: {error}", file.display())))?;
    serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes)).map_err(
        |error| {
            invalid(format!(
                "invalid scenario JSON in {}: {error}",
                file.display()
            ))
        },
    )
}

// Only explicit relative paths follow the declaring file, including nested scenarios.
fn resolve_contract_path(file: &Path, params: &mut Option<Value>) {
    let Some(Value::Array(args)) = params else {
        return;
    };
    let Some(i) = args.iter().position(|arg| arg == "--contracts") else {
        return;
    };
    if let Some(Value::String(dir)) = args.get_mut(i + 1) {
        if dir.starts_with("./") || dir.starts_with("../") {
            *dir = file.with_file_name(&*dir).to_string_lossy().into_owned();
        }
    }
}

#[test]
fn nested_contract_path_follows_its_scenario() {
    let mut args = Some(json!([
        "act",
        "fixture.select_character",
        {},
        "--contracts",
        "../mock-contracts"
    ]));
    resolve_contract_path(Path::new("tools/examples/mock-town.json"), &mut args);
    assert_eq!(
        Path::new(args.as_ref().unwrap()[4].as_str().unwrap()),
        Path::new("tools/examples/../mock-contracts")
    );
}

struct ScenarioPlan {
    steps: Vec<(Step, Option<PathBuf>)>,
    defaults: HashMap<String, Value>,
    stack: Vec<PathBuf>,
}

impl ScenarioPlan {
    fn expand(
        &mut self,
        file: &Path,
        steps: Vec<ScenarioStep>,
        inputs: &HashMap<String, Value>,
    ) -> Result<(), Failure> {
        for step in steps {
            match step {
                ScenarioStep::Call(mut step) => {
                    if step.method == "biz" {
                        resolve_contract_path(file, &mut step.params);
                    }
                    let included_from = if self.stack.len() > 1 {
                        self.stack.last().cloned()
                    } else {
                        None
                    };
                    self.steps.push((step, included_from));
                }
                ScenarioStep::Include(include) => {
                    let child_path = file
                        .parent()
                        .unwrap_or_else(|| Path::new(""))
                        .join(include.include);
                    let canonical = child_path.canonicalize().map_err(|error| {
                        invalid(format!(
                            "cannot locate included scenario {}: {error}",
                            child_path.display()
                        ))
                    })?;
                    if self.stack.contains(&canonical) {
                        return Err(invalid(format!(
                            "recursive scenario include: {}",
                            child_path.display()
                        )));
                    }
                    let child = read_scenario(&canonical)?;
                    if child.launch.is_some()
                        || child.endpoint.is_some()
                        || child.instance.is_some()
                        || child.pid.is_some()
                    {
                        return Err(invalid(format!(
                            "included scenario {} specifies a launch or target",
                            child_path.display()
                        )));
                    }
                    for (name, value) in child.inputs {
                        if inputs.contains_key(&name) {
                            continue;
                        }
                        if self
                            .defaults
                            .get(&name)
                            .is_some_and(|previous| previous != &value)
                        {
                            return Err(invalid(format!("conflicting defaults for input {name} in {}; set the input in the top-level scenario", child_path.display())));
                        }
                        self.defaults.insert(name, value);
                    }
                    self.stack.push(canonical.clone());
                    self.expand(&canonical, child.steps, inputs)?;
                    self.stack.pop();
                }
            }
        }
        Ok(())
    }
}

pub fn target_or_discover(target: Option<String>) -> Result<String, Failure> {
    if let Some(target) = target {
        return Ok(target);
    }
    match session::sessions()?.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(invalid("no driver session discovered")),
        _ => Err(invalid(
            "multiple driver sessions discovered; specify --pid, --endpoint or --instance",
        )),
    }
}

fn resolve(value: Value, values: &HashMap<String, Value>) -> Result<Value, Failure> {
    Ok(match value {
        Value::Object(mut object) if object.len() == 1 && object.contains_key("$ref") => {
            let reference = object.remove("$ref").unwrap();
            let reference = reference
                .as_str()
                .ok_or_else(|| invalid("$ref must be a string"))?;
            let (name, path) = reference.split_once(':').unwrap_or((reference, ""));
            values
                .get(name)
                .and_then(|value| value.pointer(path))
                .cloned()
                .ok_or_else(|| invalid(format!("unknown reference {reference}")))?
        }
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| Ok((key, resolve(value, values)?)))
                .collect::<Result<_, Failure>>()?,
        ),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|value| resolve(value, values))
                .collect::<Result<_, _>>()?,
        ),
        value => value,
    })
}

fn assertion_expected(
    value: Value,
    result: &Value,
    values: &HashMap<String, Value>,
) -> Result<Value, Failure> {
    if let Some(path) = value
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("$response"))
    {
        let path = path
            .as_str()
            .ok_or_else(|| invalid("$response must be a JSON pointer"))?;
        return result
            .pointer(path)
            .cloned()
            .ok_or_else(|| invalid(format!("missing response path {path}")));
    }
    resolve(value, values)
}

#[test]
fn response_assertions_use_the_current_reading_and_reject_a_missing_path() {
    let result = json!({"events":[{"data":{"changeId":"new"}},{"data":{"changeId":"other"}}]});
    let captures = HashMap::from([("changeId".to_owned(), json!("old"))]);
    let expected = assertion_expected(
        json!({"$response":"/events/0/data/changeId"}),
        &result,
        &captures,
    )
    .unwrap();
    assert_eq!(expected, "new");
    assert_ne!(result.pointer("/events/1/data/changeId"), Some(&expected));
    assert!(assertion_expected(
        json!({"$response":"/events/2/data/changeId"}),
        &result,
        &captures
    )
    .is_err());
    assert_eq!(
        assertion_expected(json!({"$ref":"changeId"}), &result, &captures).unwrap(),
        "old"
    );
}

#[derive(Default)]
struct Cleanup {
    pending: Option<Value>,
    close_attempted: bool,
}

impl Cleanup {
    fn observe(&mut self, report: &Value) {
        let op = &report["operation"];
        if !op.is_object() || report["dispatch"] == "not_sent" {
            return;
        }
        self.close_attempted |= op["closeRequest"] == true;
        if matches!(
            report["phase"].as_str(),
            Some("accepted" | "running" | "unknown")
        ) || report["code"] == "OUTCOME_UNKNOWN"
        {
            self.pending = Some(op.clone());
        } else if self.pending.as_ref() == Some(op) {
            self.pending = None;
        }
    }
}

#[test]
fn s9a5_cleanup_preserves_original_op_and_does_not_repeat_negotiated_close() {
    let mut state = Cleanup::default();
    let op = json!({"actionId":"first"});
    state.observe(&json!({"operation":op,"phase":"accepted"}));
    state.observe(&json!({"operation":{"actionId":"other"},"phase":"rejected"}));
    assert_eq!(state.pending.as_ref(), Some(&op));
    state.observe(&json!({"operation":op,"phase":"observed"}));
    assert!(state.pending.is_none());
    let close = json!({"actionId":"end","closeRequest":true});
    state.observe(&json!({"operation":close,"dispatch":"not_sent"}));
    assert!(!state.close_attempted);
    state.observe(&json!({"operation":close,"code":"OUTCOME_UNKNOWN"}));
    assert!(state.close_attempted);
}

// A pending business operation belongs to its original resident session. Do
// not try a second session if the original can no longer prove ownership.
async fn close_target(
    endpoint: &str,
    params: Value,
    instance: Option<&str>,
    pending: Option<&Value>,
) -> Result<(Result<Value, Failure>, u64, Option<String>), Failure> {
    if let Some(op) = pending {
        let owner = op["owner"]
            .as_str()
            .ok_or_else(|| invalid("missing operation owner"))?;
        let original = op["sessionId"]
            .as_str()
            .ok_or_else(|| invalid("missing original session"))?;
        if op["endpoint"] != endpoint || instance.is_none() || instance != op["instanceId"].as_str()
        {
            return Err(Failure::Remote(json!({"code":"INSTANCE_CHANGED"})));
        }
        let client =
            session::Business::bind(endpoint.into(), owner.into(), instance, Some(original))
                .await?;
        let result = client.call("__biz_close", params, Some(op)).await;
        return Ok((result, 0, instance.map(str::to_owned)));
    }
    session::invoke_with_instance(endpoint, "close", params, instance).await
}

async fn step(
    endpoint: &str,
    mut step: Step,
    values: &mut HashMap<String, Value>,
    calls: &mut u64,
    response_bytes: &mut u64,
    instance: &mut Option<String>,
    cleanup: &mut Cleanup,
) -> Result<Value, Failure> {
    let params = resolve(step.params.take().unwrap_or_else(|| json!({})), values)?;
    let result = if step.method == "wait.state" {
        let path = params["path"]
            .as_str()
            .ok_or_else(|| invalid("wait.state requires path"))?;
        let expected = params
            .get("equals")
            .ok_or_else(|| invalid("wait.state requires equals"))?;
        let timeout = params
            .get("timeoutMs")
            .map_or(Some(30_000), Value::as_u64)
            .filter(|ms| (1..=300_000).contains(ms))
            .ok_or_else(|| invalid("wait.state timeoutMs must be 1..300000"))?;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout);
        let mut last_transport = None;
        let mut last_actual = None;
        let mut cursor: Option<u64> = None;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(Failure::Remote(
                    json!({"code":"WAIT_TIMEOUT","path":path,"expected":expected,"actual":last_actual,
                        "present":last_actual.is_some(),"lastTransportError":last_transport}),
                ));
            }
            let (method, wire_params) = match cursor {
                Some(cursor) => (
                    "__wait_state_event",
                    json!({
                        "cursor":cursor,"kind":"state.changed",
                        "timeoutMs":remaining.as_millis().max(1)
                    }),
                ),
                None => ("__wait_state", json!({})),
            };
            *calls += 1;
            let reply = tokio::time::timeout_at(
                deadline,
                session::invoke_with_instance(endpoint, method, wire_params, instance.as_deref()),
            )
            .await;
            let Ok(reply) = reply else { continue };
            let state = reply.and_then(|(state, bytes, attached)| {
                *response_bytes += bytes;
                if instance.is_none() {
                    *instance = attached;
                }
                state
            });
            match state {
                Ok(reply) => {
                    let state = if let Some(previous) = cursor {
                        let event = &reply["event"];
                        if event.is_null() {
                            continue;
                        }
                        let sequence = event["eventSeq"]
                            .as_u64()
                            .filter(|sequence| *sequence > previous)
                            .ok_or_else(|| invalid("invalid state event cursor"))?;
                        if event["kind"] != "state.changed" || !event["data"].is_object() {
                            return Err(invalid("invalid state event"));
                        }
                        json!({"snapshot":event["data"],"cursor":sequence})
                    } else {
                        reply
                    };
                    let sequence = state["cursor"]
                        .as_u64()
                        .ok_or_else(|| invalid("state response missing cursor"))?;
                    if state.pointer(path) == Some(expected) {
                        break Ok(state);
                    }
                    last_actual = state.pointer(path).cloned();
                    cursor = Some(sequence);
                    last_transport = None;
                }
                Err(error) if error.is_temporary_transport() => {
                    last_transport = Some(error.json());
                    cursor = None;
                    tokio::time::sleep_until(
                        (tokio::time::Instant::now() + Duration::from_millis(150)).min(deadline),
                    )
                    .await;
                }
                Err(Failure::Remote(error))
                    if cursor.is_some() && error["code"] == "CURSOR_EXPIRED" =>
                {
                    cursor = None
                }
                Err(error) => return Err(error),
            }
        }
    } else {
        *calls += 1;
        let (result, bytes, attached) = if step.method == "biz" {
            let reply = crate::biz::scenario(endpoint, &params, instance).await;
            // A failed first bind cannot authorize a subsequent write to a replacement.
            if instance.is_none() {
                return reply;
            }
            if let Ok(report) | Err(Failure::Remote(report)) = &reply {
                cleanup.observe(report);
            }
            let bytes = reply.as_ref().map_or(0, |v| v.to_string().len() as u64);
            (reply, bytes, None)
        } else if step.method == "close" {
            close_target(
                endpoint,
                params.clone(),
                instance.as_deref(),
                cleanup.pending.as_ref(),
            )
            .await?
        } else {
            session::invoke_with_instance(
                endpoint,
                &step.method,
                params.clone(),
                instance.as_deref(),
            )
            .await?
        };
        if instance.is_none() {
            *instance = attached;
        }
        *response_bytes += bytes;
        result
    };
    finish_step(step, params, result, values)
}

fn finish_step(
    step: Step,
    params: Value,
    reply: Result<Value, Failure>,
    values: &mut HashMap<String, Value>,
) -> Result<Value, Failure> {
    // A local assertion or capture failure cannot undo an already submitted action.
    let operation = match &reply {
        Ok(value) | Err(Failure::Remote(value)) if step.method == "biz" => {
            value.get("operation").filter(|v| v.is_object()).cloned()
        }
        _ => None,
    };
    let mut result = check_step(step, params, reply, values);
    if let (Some(op), Err(Failure::Remote(error))) = (operation, &mut result) {
        error["operation"] = op;
    }
    result
}

#[test]
fn s9a5_lifecycle_requires_confirmed_release_and_no_foreground_window() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/s9a5-lifecycle.json");
    let validate = |reply| {
        let scenario = read_scenario(&file).unwrap();
        assert!(matches!(
            scenario.launch.unwrap().mode,
            quiet_launch::Mode::VisibleNoActivate
        ));
        let step = scenario.steps.into_iter().find_map(|step| match step {
            ScenarioStep::Call(step) if step.method == "state" => Some(step),
            _ => None,
        });
        finish_step(step.unwrap(), json!({}), Ok(reply), &mut HashMap::new())
    };
    let ready = json!({"snapshot":{"scene":"character_select","details":{
        "character_roster_ready":true,"audio":{"status":"muted"},
        "client_window":{"ready":true,"responding":true,"visible":true,"onScreen":true,
            "foreground":false,"foregroundProcess":false,
            "quietStartupState":"released","quietStartupActive":false}
    }}});
    validate(ready.clone()).unwrap();
    for (field, value) in [
        ("quietStartupState", json!("disabled")),
        ("quietStartupState", json!("unknown")),
        ("quietStartupActive", Value::Null),
        ("quietStartupActive", json!(true)),
        ("foregroundProcess", json!(true)),
        ("foreground", json!(true)),
        ("onScreen", json!(false)),
        ("responding", json!(false)),
    ] {
        let mut changed = ready.clone();
        changed["snapshot"]["details"]["client_window"][field] = value;
        let error = validate(changed).unwrap_err().json();
        assert_eq!(error["code"], "ASSERTION_FAILED");
        assert_eq!(
            error["path"],
            format!("/snapshot/details/client_window/{field}")
        );
    }
}

#[test]
fn biz_postprocessing_keeps_the_original_operation_for_status() {
    let op = json!({"actionId":"original","instanceId":"i","sessionId":"s"});
    let reply = json!({"operation":op,"phase":"dispatched"});
    for mut spec in [
        json!({"capture":{"bad":"/missing"}}),
        json!({"select":{"path":"/id","equals":1}}),
        json!({"select":{"path":"/id","equals":{"$ref":"missing"}}}),
        json!({"assert":[{"path":"/phase","equals":"observed"}]}),
        json!({"assert":[{"path":"/phase","equals":{"$response":"/missing"}}]}),
        json!({"expectError":"ACTION_REJECTED"}),
    ] {
        spec["method"] = json!("biz");
        let step = serde_json::from_value(spec).unwrap();
        let error = finish_step(step, json!([]), Ok(reply.clone()), &mut HashMap::new())
            .unwrap_err()
            .json();
        assert_eq!(error["operation"], op);
    }
}

#[test]
fn biz_validation_error_without_operation_still_checks_its_specific_reason() {
    let check = |message| {
        let step = serde_json::from_value(json!({
            "method":"biz", "expect_error":"CLI_ERROR",
            "assert":[{"path":"/expectedError/message","equals":"invalid argument id"}]
        }))
        .unwrap();
        check_step(step, json!([]), Err(invalid(message)), &mut HashMap::new())
    };
    assert!(check("invalid argument id")
        .unwrap()
        .get("operation")
        .is_none());
    assert_eq!(
        check("wrong option").unwrap_err().json()["code"],
        "ASSERTION_FAILED"
    );
}

#[test]
fn biz_expected_error_can_save_the_operation_and_preserves_it_on_mismatch() {
    let op = json!({"actionId":"original","instanceId":"i","sessionId":"s"});
    let err = || {
        Err(Failure::Remote(
            json!({"code":"OUTCOME_UNKNOWN","operation":op}),
        ))
    };
    let mut values = HashMap::new();
    let step = |expected| {
        serde_json::from_value(json!({
            "method":"biz","expectError":expected,"capture":{"saved":"/operation"}
        }))
        .unwrap()
    };
    let matched = finish_step(step("OUTCOME_UNKNOWN"), json!([]), err(), &mut values).unwrap();
    assert_eq!(matched["expectedError"]["code"], "OUTCOME_UNKNOWN");
    assert_eq!(matched["operation"], op);
    assert_eq!(values["saved"], op);
    let error = finish_step(step("ACTION_REJECTED"), json!([]), err(), &mut values)
        .unwrap_err()
        .json();
    assert_eq!(error["code"], "EXPECTED_ERROR_MISMATCH");
    assert_eq!(error["operation"], op);
}

fn check_step(
    step: Step,
    params: Value,
    result: Result<Value, Failure>,
    values: &mut HashMap<String, Value>,
) -> Result<Value, Failure> {
    let mut result = if step.method == "wait.state" {
        result?
    } else {
        let result = result.and_then(|result| {
            if matches!(step.method.as_str(), "act" | "action") && result["status"] == "rejected" {
                Err(Failure::Remote(
                    json!({"code":"ACTION_REJECTED","outcome":result}),
                ))
            } else {
                Ok(result)
            }
        });
        let result = if let Some(expected) = &step.expect_error {
            match result {
                Err(Failure::Remote(error)) if error["code"] == *expected => {
                    if step.method != "biz" {
                        return Ok(json!({"expectedError":error}));
                    }
                    // Local contract validation can fail before an operation exists.
                    // Its diagnostic must still pass the scenario's assertions.
                    let mut result = json!({"expectedError":error});
                    if error["operation"].is_object() {
                        result["operation"] = error["operation"].clone();
                    }
                    Ok(result)
                }
                actual => {
                    return Err(Failure::Remote(
                        json!({"code":"EXPECTED_ERROR_MISMATCH","expected":expected,"actual":actual.map_err(Failure::json)}),
                    ))
                }
            }
        } else {
            result
        };
        match result {
            Err(Failure::Remote(mut error))
                if matches!(step.method.as_str(), "wait" | "events")
                    && matches!(
                        error["code"].as_str(),
                        Some(
                            "CURSOR_EXPIRED"
                                | "INSTANCE_CHANGED"
                                | "SESSION_EXPIRED"
                                | "WAIT_INTERRUPTED"
                        )
                    ) =>
            {
                error["assertionStatus"] = json!("indeterminate");
                error["filter"] = params;
                return Err(Failure::Remote(error));
            }
            Err(Failure::Remote(mut error)) => {
                add_read_context(&mut error, &step.method, &params, &Value::Null, "");
                return Err(Failure::Remote(error));
            }
            result => result?,
        }
    };
    if let Some(selection) = step.select {
        let expected = resolve(selection.equals, values)?;
        let items = result.as_array();
        result = items
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item.pointer(&selection.path) == Some(&expected))
            })
            .cloned()
            .ok_or_else(|| {
                let candidates = items.map(|items| {
                    items
                        .iter()
                        .take(8)
                        .map(|item| item.pointer(&selection.path))
                        .collect::<Vec<_>>()
                });
                let mut error = json!({"code":"NO_MATCH","path":selection.path,"expected":expected,
                    "actual":candidates,"candidateCount":items.map(Vec::len)});
                add_read_context(&mut error, &step.method, &params, &result, &selection.path);
                Failure::Remote(error)
            })?;
    }
    if step.method == "wait" && params.get("sequence").is_some() && result["matched"] != true {
        return Err(Failure::Remote(json!({"code":"WAIT_TIMEOUT",
            "message":"the event sequence did not complete before the deadline",
            "expected":params,"actual":result})));
    }
    if step.method == "wait" && params.get("sequence").is_none() && result["event"].is_null() {
        return Err(Failure::Remote(
            json!({"code":"WAIT_TIMEOUT","message":"no matching event before the deadline",
                "expected":params,"actual":null}),
        ));
    }
    for assertion in step.assert {
        let expected = assertion_expected(assertion.equals, &result, values)?;
        let actual = result.pointer(&assertion.path);
        if Some(&expected) != actual {
            let mut error = json!({
                "code":"ASSERTION_FAILED","path":assertion.path,"expected":expected,
                "actual":actual,"present":actual.is_some(),"actionId":result["actionId"],
            });
            add_read_context(&mut error, &step.method, &params, &result, &assertion.path);
            if matches!(step.method.as_str(), "act" | "action")
                || (step.method == "biz" && result["operation"].is_object())
            {
                error["outcome"] = result;
            }
            return Err(Failure::Remote(error));
        }
    }
    for (name, path) in step.capture {
        let value = result.pointer(&path).ok_or_else(|| {
            let mut error = json!({"code":"CLI_ERROR","message":format!("missing capture path {path}"),
                "capture":name,"path":path,"expected":"present","actual":null,"present":false});
            add_read_context(&mut error, &step.method, &params, &result, &path);
            Failure::Remote(error)
        })?;
        values.insert(name, value.clone());
    }
    if let Some(name) = step.save {
        values.insert(name, result.clone());
    }
    Ok(result)
}

fn add_read_context(error: &mut Value, method: &str, params: &Value, result: &Value, path: &str) {
    match method {
        "wait" if params.get("sequence").is_some() => {
            error["filter"] = params.clone();
            if let Some(events) = result.get("events") {
                error["matchedEvents"] = events.clone();
            }
        }
        "state.read" => error["paths"] = params["paths"].clone(),
        "state.wait" => {
            error["match"] = params["match"].clone();
            error["lastObserved"] = result["values"].clone();
        }
        "ui.read" => {
            error["nodeId"] = params["nodeId"].clone();
            if let Some(paths) = params.get("paths") {
                error["paths"] = paths.clone();
            }
        }
        "ui.wait_change" => {
            error["nodeId"] = params["nodeId"].clone();
            error["controlPath"] = params["path"].clone();
            error["before"] = params["before"].clone();
            error["lastObserved"] = result["after"].clone();
        }
        "ui.read.batch" => {
            if let Some(index) = path
                .strip_prefix("/nodes/")
                .and_then(|path| path.split('/').next())
                .and_then(|index| index.parse::<usize>().ok())
            {
                error["nodeId"] = params["nodes"][index]["nodeId"].clone();
                if let Some(entries) = params["nodes"][index].get("entries") {
                    error["entries"] = entries.clone();
                }
                if let Some(paths) = params["nodes"][index].get("paths") {
                    error["paths"] = paths.clone();
                }
            } else {
                error["nodes"] = params["nodes"].clone();
            }
        }
        "ui.tree" => error["parent"] = params["parent"].clone(),
        "ui.find" | "ui.wait" => error["query"] = params.clone(),
        "panels.read" => {
            if let Some((index, suffix)) = path
                .strip_prefix("/panels/")
                .and_then(|path| path.split_once('/'))
                .and_then(|(index, suffix)| {
                    index.parse::<usize>().ok().map(|index| (index, suffix))
                })
            {
                add_read_context(
                    error,
                    "panel.wait",
                    &params["panels"][index],
                    &result["panels"][index],
                    &format!("/{suffix}"),
                );
            } else {
                error["panels"] = params["panels"].clone();
            }
        }
        "panel.read" | "panel.wait" => {
            error["panel"] = params["panel"].clone();
            error["requestedSlots"] = params["slots"].clone();
            if let Some(selection) = params.get("match") {
                error["match"] = selection.clone();
            }
            if let Some(page) = params.get("page") {
                error["page"] = page.clone();
            }
            let (panel_path, panel_result) = if method == "panel.wait" {
                (
                    path.strip_prefix("/snapshot").unwrap_or(path),
                    &result["snapshot"],
                )
            } else {
                (path, result)
            };
            if let Some(conditions) = params.get("matchSlots") {
                error["matchSlots"] = conditions.clone();
                error["lastObservedSlots"] = panel_result["slots"].clone();
            }
            let actual_slot = panel_path
                .strip_prefix("/slots/")
                .and_then(|path| path.split('/').next())
                .and_then(|index| index.parse::<usize>().ok())
                .and_then(|index| panel_result["slots"].get(index))
                .and_then(|slot| slot.get("slot"));
            let only_requested = params["slots"]
                .as_array()
                .filter(|slots| slots.len() == 1)
                .map(|slots| &slots[0]);
            error["slot"] = actual_slot
                .or(only_requested)
                .cloned()
                .unwrap_or(Value::Null);
        }
        _ => {}
    }
}

pub async fn run(
    file: &str,
    target: Option<String>,
    require_launch: bool,
) -> Result<Value, Failure> {
    let started = Instant::now();
    let file = Path::new(file);
    let scenario = read_scenario(file)?;
    let mut plan = ScenarioPlan {
        steps: Vec::new(),
        defaults: HashMap::new(),
        stack: vec![file.canonicalize()?],
    };
    plan.expand(file, scenario.steps, &scenario.inputs)?;
    let mut selection = json!({});
    for (key, value) in [
        ("endpoint", json!(scenario.endpoint)),
        ("instance", json!(scenario.instance)),
        ("pid", json!(scenario.pid)),
    ] {
        if !value.is_null() {
            selection[key] = value;
        }
    }
    let target = target.or(endpoint(&selection)?);
    let has_business = plan.steps.iter().any(|(s, _)| s.method == "biz");
    if has_business && target.is_none() && scenario.launch.is_none() {
        return Err(invalid("biz scenario requires an explicit target"));
    }
    let close_on_failure = scenario
        .launch
        .as_ref()
        .is_some_and(|launch| launch.close_on_failure);
    let (target, launched_pid, launched) = if let Some(launch) = scenario.launch {
        let expected = launch
            .client_exe
            .map(|path| {
                if path.is_relative() {
                    if let Some(cwd) = launch.cwd.as_ref() {
                        return PathBuf::from(cwd).join(path).canonicalize();
                    }
                }
                path.canonicalize()
            })
            .transpose()?;
        let is_wrapper = std::path::Path::new(&launch.command)
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| {
                value.eq_ignore_ascii_case("cmd") || value.eq_ignore_ascii_case("bat")
            });
        if is_wrapper && target.is_none() && expected.is_none() {
            return Err(invalid(
                "a launch script requires launch.clientExe or an explicit endpoint",
            ));
        }
        let started = crate::launch::now();
        let launched = quiet_launch::spawn(
            &launch.command,
            &launch.args,
            launch.cwd.as_deref(),
            launch.mode,
        )?;
        let timeout = Duration::from_millis(launch.timeout_ms.unwrap_or(30_000));
        let (target, pid) = if let Some(target) = target {
            let pid = crate::launch::ready(&target, timeout, &launched).await?;
            (target, pid)
        } else if let Some(expected) = expected {
            crate::launch::find(&expected, started, timeout, &launched).await?
        } else {
            let target = session::driver_endpoint(&launched.pid().to_string());
            let pid = crate::launch::ready(&target, timeout, &launched).await?;
            (target, pid)
        };
        (target, Some(pid), Some(launched))
    } else {
        if require_launch {
            return Err(invalid("start requires a launch configuration"));
        }
        (target_or_discover(target)?, None, None)
    };
    // An explicit endpoint or a script wrapper can resolve to a different process.
    // Monitor the retained process handle only when its PID matches the endpoint owner.
    let child = launched
        .as_ref()
        .filter(|child| Some(child.pid()) == launched_pid);
    let initial_metrics = if has_business {
        None
    } else {
        session::invoke(&target, "__metrics", json!({})).await.ok()
    };
    let mut values = plan.defaults;
    values.extend(scenario.inputs);
    let mut results = Vec::new();
    let (mut calls, mut response_bytes) = (0, 0);
    let mut instance = None;
    let mut failure = None;
    let mut cleanup = Cleanup::default();
    for (index, (spec, file)) in plan.steps.into_iter().enumerate() {
        let method = spec.method.clone();
        cleanup.close_attempted |= method == "close";
        let step_started = Instant::now();
        let operation = step(
            &target,
            spec,
            &mut values,
            &mut calls,
            &mut response_bytes,
            &mut instance,
            &mut cleanup,
        );
        let result = match child.filter(|_| method != "close") {
            Some(child) => tokio::select! {
                biased;
                error = crate::launch::wait_for_exit(child) => Err(error),
                result = operation => result,
            },
            None => operation.await,
        };
        let mut entry = json!({"method":method,"elapsedMs":step_started.elapsed().as_millis()});
        match result {
            Ok(result) => {
                entry["status"] = json!("ok");
                if scenario.verbose {
                    entry["result"] = result;
                } else if method == "biz" && result["operation"].is_object() {
                    entry["operation"] = result["operation"].clone();
                }
                results.push(entry);
            }
            Err(error) => {
                entry["status"] = json!("failed");
                let mut error = error.json();
                if !error.is_object() {
                    error = json!({"detail":error});
                }
                if method == "biz" && error["operation"].is_object() {
                    entry["operation"] = error["operation"].clone();
                }
                results.push(entry);
                error["step"] = json!(index + 1);
                error["method"] = json!(method);
                if let Some(file) = file {
                    error["scenarioFile"] = json!(file);
                }
                failure = Some(error);
                break;
            }
        }
    }
    let mut summary = json!({"endpoint":target,"steps":results,"elapsedMs":started.elapsed().as_millis(),"calls":calls,"responseBytes":response_bytes});
    if scenario.verbose {
        summary["captures"] = json!(values);
    }
    if let Some(pid) = launched_pid {
        summary["launchedPid"] = json!(pid);
    }
    let exited = failure
        .as_ref()
        .is_some_and(|error| error["code"] == "LAUNCH_EXITED");
    if let Some(initial) = initial_metrics.filter(|_| !exited) {
        if let Ok(final_metrics) = session::invoke(&target, "__metrics", json!({})).await {
            for key in ["handshakes", "pushBytes"] {
                if let (Some(from), Some(to)) = (initial[key].as_u64(), final_metrics[key].as_u64())
                {
                    summary[key] = json!(to.saturating_sub(from));
                }
            }
        }
    }
    summary["summaryBytes"] = json!(0);
    let (mut response, summary_path) = if let Some(mut error) = failure {
        if !exited && error["method"] != "biz" {
            error["diagnostics"] = match session::invoke_with_instance(
                &target,
                "__diagnostics",
                json!({}),
                instance.as_deref(),
            )
            .await
            .and_then(|(value, _, _)| value)
            {
                Ok(details) => details,
                Err(error) => json!({"error":error.json()}),
            };
        }
        if let Some(pid) = launched_pid.filter(|_| close_on_failure && !exited) {
            summary["cleanup"] = if cleanup.close_attempted {
                json!({"status":"skipped","reason":"close_already_requested"})
            } else if let Some(instance) = instance.as_deref() {
                let closed = close_target(
                    &target,
                    json!({"expectedPid":pid}),
                    Some(instance),
                    cleanup.pending.as_ref(),
                )
                .await
                .and_then(|(result, _, _)| result);
                match closed {
                    Ok(result) => result,
                    Err(error) => json!({"status":"failed","error":error.json()}),
                }
            } else {
                json!({"status":"skipped","reason":"instance_unknown"})
            };
        }
        error["summary"] = summary;
        (
            json!({"ok":false,"error":error}),
            "/error/summary/summaryBytes",
        )
    } else {
        (json!({"ok":true,"result":summary}), "/result/summaryBytes")
    };
    loop {
        let bytes = serde_json::to_vec(&response)
            .map_err(|error| invalid(error.to_string()))?
            .len() as u64;
        let total = response.pointer_mut(summary_path).unwrap();
        if *total == bytes {
            break;
        }
        *total = json!(bytes);
    }
    if response["ok"] == true {
        Ok(response["result"].take())
    } else {
        Err(Failure::Remote(response["error"].take()))
    }
}

#[test]
fn s9a5_examples_use_exact_contracts_and_verified_receipt_fields() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut writes = 0;
    let mut closes = 0;
    for name in [
        "lifecycle",
        "training-entry",
        "training-skills",
        "tutorial-entry",
        "tutorial-opening",
    ] {
        let scenario = read_scenario(&root.join(format!("examples/s9a5-{name}.json"))).unwrap();
        let mut values = scenario.inputs;
        for spec in scenario.steps {
            let ScenarioStep::Call(mut step) = spec else {
                panic!("unexpected include")
            };
            match step.method.as_str() {
                "biz" => {
                    let params = resolve(step.params.take().unwrap(), &values).unwrap();
                    assert_eq!(params[0], "act");
                    assert_eq!(params[3], "--contract-version");
                    let module = params[1].as_str().unwrap().split_once('.').unwrap().0;
                    let file = root.join(format!("../../contracts/{module}.json"));
                    let catalog: Value =
                        serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
                    let row = catalog["contracts"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|c| {
                            c["type"] == "action"
                                && c["id"] == params[1]
                                && c["contractVersion"] == params[4]
                        })
                        .unwrap();
                    driver_contract::validate(row, &params[2]).unwrap();
                    let reply = json!({"phase":"dispatched","receipt":{"status":"dispatched","detail":{
                        "released":true,"releaseInterrupted":false,"binding":{"actionId":params[2]["bindingId"]},
                        "keyPublished":true}}});
                    finish_step(step, params, Ok(reply), &mut values).unwrap();
                    writes += 1;
                }
                "close" => {
                    assert!(scenario.launch.as_ref().unwrap().close_on_failure);
                    closes += 1;
                }
                "info" | "state" | "wait.state" | "wait" | "events" => (),
                other => panic!("unexpected S9A5 entry {other}"),
            }
        }
    }
    assert_eq!((writes, closes), (13, 1));
}
