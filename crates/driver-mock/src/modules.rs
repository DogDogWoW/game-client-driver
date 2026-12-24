//! Assemble public business contracts and the local test catalog on the same instance.
use super::*;
use driver_dnf_core::{sample, Kind, ModuleDriver, Registry};
use serde::de::DeserializeOwned;

pub(super) const TOWN: &[&str] = &["town"];
pub(super) const DUNGEON: &[&str] = &["dungeon"];
pub(super) const WORLD: &[&str] = &["town", "dungeon"];
pub(super) const ROSTER: &[&str] = &["character_select"];
pub(super) const SELECT: &[&str] = &["dungeon_select"];

pub(super) fn bind(
    registry: &mut Registry<MockDriver>,
    kind: &'static str,
    scenes: &'static [&'static str],
    evidence: ActionEvidence,
    write: fn(&mut MockDriver, Value) -> DriverResult<ActionOutcome>,
) {
    let id = kind.strip_prefix("dnf.").expect("module wire kind");
    registry.action_version(
        id,
        "1.0",
        ActionCapability {
            kind,
            scenes,
            evidence,
            transport: "mock",
        },
        write,
    );
}

pub(super) fn parse<T: DeserializeOwned>(value: Value) -> DriverResult<T> {
    serde_json::from_value(value).map_err(|err| DriverError::new("INVALID_PARAMS", err.to_string()))
}

pub(super) fn observed(detail: Value) -> DriverResult<ActionOutcome> {
    Ok(ActionOutcome {
        status: ActionPhase::Observed,
        detail,
    })
}

pub(super) fn dispatched(detail: Value) -> DriverResult<ActionOutcome> {
    Ok(ActionOutcome {
        status: ActionPhase::Dispatched,
        detail,
    })
}

impl MockDriver {
    pub fn with_modules(self) -> ModuleDriver<Self> {
        let mut r = Registry::new();
        for source in [
            include_str!("../../../contracts/ui.json"),
            include_str!("../../../contracts/character.json"),
            include_str!("../../../contracts/town.json"),
            include_str!("../../../contracts/input.json"),
            include_str!("../../../contracts/combat.json"),
            include_str!("../../../contracts/skill.json"),
            include_str!("../../../contracts/inventory.json"),
            include_str!("../../../contracts/dungeon.json"),
            include_str!("../../../contracts/settlement.json"),
            include_str!("../contracts/fixture.json"),
        ] {
            r.catalog(source);
        }
        r.query("character.roster", ROSTER, Self::roster);
        bind(
            &mut r,
            "dnf.character.select",
            ROSTER,
            ActionEvidence::Observed,
            Self::select_known,
        );
        r.limits(
            Kind::Action,
            "character.select",
            "1.0",
            json!({"page":{"const":0},"index":{"const":0},"key":{"const":0}}),
        );
        r.event("scene.changed", &["town", "character_select"]);
        r.event("scene.character_select_ready", ROSTER);
        r.event("scene.character_entered", TOWN);
        r.source("town.position_sampled", "town", TOWN, |d, targets| {
            // An empty target list releases a subscription. Do not take a snapshot on release.
            let Some(name) = d.character.as_deref() else {
                return Vec::new();
            };
            if d.scene() != "town" || !targets.iter().any(|target| target["character"] == name) {
                return Vec::new();
            }
            match d.position(Instant::now()) {
                Some(position) => {
                    vec![json!({"character":name,"position":position,"sampleAgeMs":0})]
                }
                None => Vec::new(),
            }
        });
        r.options(
            Kind::Event,
            "town.position_sampled",
            "1.0",
            json!({"sourceIntervalMs":true}),
        );
        bind(
            &mut r,
            "dnf.ui.close_client",
            &[],
            ActionEvidence::DispatchOnly,
            Self::close_client,
        );
        bind(
            &mut r,
            "dnf.character.return_to_selection",
            TOWN,
            ActionEvidence::DispatchOnly,
            Self::return_to_selection,
        );
        r.check_action_args("ui.close_client", "1.0", |args| {
            args["pid"] == std::process::id() && args["confirm"] == true
        });
        ui::register(&mut r, self.inventory_layout());
        input::register(&mut r);
        world::register(&mut r);
        fixtures::register(&mut r);
        ModuleDriver::new(self, r)
    }

    fn roster(&mut self, _: Value) -> DriverResult<Value> {
        if self.scene() != "character_select" {
            return Err(DriverError::new(
                "wrong_scene",
                "Expected character selection",
            ));
        }
        // The mock can create any test name. Only the last one is known.
        let entries: Vec<_> = self
            .previous_character
            .iter()
            .map(|name| json!({"index":0,"key":0,"name":name}))
            .collect();
        Ok(sample(
            json!({"page":0,"entries":entries}),
            json!({"scene":"character_select"}),
            false,
        ))
    }

    fn select_known(&mut self, args: Value) -> DriverResult<ActionOutcome> {
        if self.scene() != "character_select" {
            return Err(DriverError::new(
                "wrong_scene",
                "Expected character selection",
            ));
        }
        self.require_unblocked()?;
        if self.previous_character.as_deref() != args["name"].as_str() {
            return Err(DriverError::new(
                "stale_target",
                "That roster entry is not known",
            ));
        }
        let mut outcome = self.load_character(parse(args["name"].clone())?)?;
        outcome.detail["page"] = json!(0);
        outcome.detail["index"] = json!(0);
        Ok(outcome)
    }

    pub(super) fn load_character(&mut self, name: String) -> DriverResult<ActionOutcome> {
        if name.trim().is_empty() {
            return Err(DriverError::new(
                "invalid_params",
                "Character name is empty",
            ));
        }
        self.reset_character_state();
        self.character = Some(name.clone());
        let previous = self.previous_character.take();
        let outcome = self.record("scene.changed", json!({"scene":"town","character":name}));
        self.record(
            "scene.character_entered",
            json!({"scene":"town","character":name,
            "previousCharacter":previous,"slot":null,"characterId":null}),
        );
        Ok(outcome)
    }

    fn return_to_selection(&mut self, args: Value) -> DriverResult<ActionOutcome> {
        let character = self.require_town()?;
        if args["expectedCharacter"] != character {
            return Err(DriverError::new(
                "character_mismatch",
                "The current character has changed",
            ));
        }
        self.require_unblocked()?;
        self.return_to_characters()?;
        dispatched(
            json!({"transport":"mock","character":args["expectedCharacter"],"target":"character_select"}),
        )
    }

    pub(super) fn return_to_characters(&mut self) -> DriverResult<ActionOutcome> {
        let previous = self
            .character
            .take()
            .ok_or_else(|| DriverError::new("not_ready", "Select a character first"))?;
        self.reset_character_state();
        self.previous_character = Some(previous);
        self.record(
            "scene.changed",
            json!({"scene":"character_select","character":null}),
        );
        Ok(self.record(
            "scene.character_select_ready",
            json!({"scene":"character_select","previousCharacter":self.previous_character}),
        ))
    }

    fn close_client(&mut self, args: Value) -> DriverResult<ActionOutcome> {
        let pid = std::process::id();
        if args["pid"] != pid || args["confirm"] != true {
            return Err(DriverError::new(
                "invalid_params",
                "Only a confirmed close of this process is allowed",
            ));
        }
        // Allow the runtime to publish its receipt before the standalone fixture exits.
        std::thread::Builder::new()
            .name("mock-close".into())
            .spawn(|| {
                std::thread::sleep(Duration::from_millis(150));
                std::process::exit(0);
            })
            .map_err(|e| DriverError::new("not_dispatched", e.to_string()))?;
        self.closing = true;
        dispatched(json!({"closing":true,"pid":pid,"dispatched":true}))
    }
}

// Operation logs keep only an allowlisted target. Never copy typed text or the full request.
pub(super) fn log_target(action: &Value) -> Option<(&'static str, Value)> {
    const TARGETS: &[(&str, &str)] = &[
        ("dnf.ui.click", "node"),
        ("dnf.ui.set_text", "node"),
        ("dnf.ui.select_entry", "node"),
        ("dnf.ui.select_entry_text", "node"),
        ("dnf.ui.set_entry_selected", "node"),
        ("dnf.ui.set_checked", "node"),
        ("dnf.ui.set_value", "node"),
        ("dnf.ui.set_panel_open", "panel"),
        ("dnf.ui.close_client", "pid"),
        ("dnf.character.select", "name"),
        ("dnf.fixture.select_character", "name"),
        ("dnf.character.return_to_selection", "expectedCharacter"),
        ("dnf.input.move", "direction"),
        ("dnf.fixture.move", "direction"),
        ("dnf.input.press_key", "engineKeyIndex"),
        ("dnf.input.press_binding", "bindingId"),
        ("dnf.input.tap_key", "key"),
        ("dnf.combat.cast_slot", "slot"),
        ("dnf.combat.cast_skill", "skillId"),
        ("dnf.inventory.use_shortcut", "slot"),
        ("dnf.settlement.return_for_run", "expectedRunId"),
        ("dnf.settlement.retry", "expectedRunId"),
        ("dnf.settlement.reselect", "expectedRunId"),
        ("dnf.dungeon.select_by_id", "dungeonId"),
        ("dnf.dungeon.enter_selected", "dungeonId"),
    ];
    let &(kind, field) = TARGETS.iter().find(|(kind, _)| action["kind"] == *kind)?;
    let target = action["args"].get(field)?;
    (target.is_string() || target.is_u64()).then(|| (kind, target.clone()))
}
