//! Roster, character creation and the native town interactions.
use super::*;
use quest_panel::Decision;

const SELECT: &[&str] = &["character_select"];

fn ui(kind: &'static str, scenes: &'static [&'static str]) -> ActionCapability {
    ActionCapability {
        kind,
        scenes,
        evidence: ActionEvidence::DispatchOnly,
        transport: "native_ui",
    }
}

fn session(d: &mut S9a5Driver) -> DriverResult<(roster::Binding, u64)> {
    d.client_log.refresh();
    let binding = d
        .roster
        .filter(|_| d.client_log.character_select_entered() == Some(true))
        .ok_or_else(|| DriverError::new("not_loaded", "No active character session"))?;
    Ok((binding, d.client_log.control_epoch()))
}

pub(super) fn register(r: &mut Registry<S9a5Driver>, d: &S9a5Driver) {
    let session_ready =
        super::native_available(d, || d.roster.is_some() && d.client_log.available());
    if session_ready {
        r.query_version("character.roster", "1.1", SELECT, |d, _| {
            let binding = d.ready_roster()?;
            let value = window_thread::call(move || binding.list())?;
            Ok(sample(
                value,
                json!({"scene":"character_select","occupiedSlotsOnly":true}),
                true,
            ))
        });
        r.action_version(
            "character.select",
            "1.2",
            ui("dnf.character.select", SELECT),
            |d, p| {
                let name = parse::<String>(p["name"].clone())?;
                let expected = p.get("slot").cloned().map(parse::<u16>).transpose()?;
                let binding = d.ready_roster()?;
                let slot = window_thread::call(move || binding.select(&name, expected))?;
                Ok(dispatched(
                    json!({"slot":slot,"dispatched":true,"transport":"native_ui"}),
                ))
            },
        );
    } else {
        r.disabled(Kind::Query, "character.roster", "1.1", "roster_unavailable");
        r.disabled(
            Kind::Action,
            "character.select",
            "1.2",
            "roster_unavailable",
        );
    }
    if session_ready && super::native_available(d, inventory::supported) {
        r.query(
            "character.current",
            &["character_select", "town"],
            |d, _| {
                let (binding, epoch) = session(d)?;
                let value = window_thread::call(move || {
                    if binding.scene() == Some("character_select") && binding.ready() {
                        return Ok(json!({"scene":"character_select","name":null}));
                    }
                    let base = inventory::binding().ok_or_else(inventory::unavailable)?;
                    let actor =
                        inventory::town_actor(binding, base).ok_or_else(inventory::unavailable)?;
                    let name =
                        inventory::character_name(actor.0).ok_or_else(inventory::unavailable)?;
                    let id = inventory::word(actor.0 + 0x1fc)
                        .filter(|id| *id > 0)
                        .ok_or_else(inventory::unavailable)?;
                    if inventory::town_actor(binding, base) != Some(actor) {
                        return Err(inventory::unavailable());
                    }
                    Ok(json!({"scene":"town","name":name,"characterId":id}))
                })?;
                Ok(sample(value, json!({"controlEpoch":epoch}), true))
            },
        );
    } else {
        r.disabled(
            Kind::Query,
            "character.current",
            "1.0",
            "character_model_unavailable",
        );
    }
    creation(
        r,
        session_ready && super::native_available(d, character_create::supported),
    );
    npc(
        r,
        session_ready && super::native_available(d, npc_menu::supported),
    );
    quests(
        r,
        session_ready && super::native_available(d, quest_panel::supported),
    );
}

fn target(p: &Value) -> DriverResult<character_create::Target> {
    Ok(character_create::Target {
        window_ref: parse(p["windowRef"].clone())?,
        job: parse(p["job"].clone())?,
        name: parse(p["name"].clone())?,
    })
}

fn creation(r: &mut Registry<S9a5Driver>, enabled: bool) {
    let actions = [
        ("character.prepare_name", "1.0"),
        ("character.open_confirmation", "1.0"),
        ("character.submit_creation", "1.1"),
    ];
    if !enabled {
        r.disabled(
            Kind::Query,
            "character.creation",
            "1.1",
            "creation_form_unavailable",
        );
        for (id, version) in actions {
            r.disabled(Kind::Action, id, version, "creation_form_unavailable");
        }
        return;
    }
    r.query_version("character.creation", "1.1", SELECT, |d, _| {
        let binding = d.ready_roster()?;
        let value = character_create::inspect(binding, d.client_log.control_epoch())?;
        let complete = value
            .as_object()
            .is_some_and(|fields| fields.values().all(|field| !field.is_null()));
        Ok(sample(value, json!({"scene":"character_select"}), complete))
    });
    r.action("dnf.character.prepare_name", SELECT, |d, p| {
        let binding = d.ready_roster()?;
        character_create::prepare(binding, d.client_log.control_epoch(), target(&p)?)
            .map(dispatched)
    });
    r.action_with_evidence(
        "dnf.character.open_confirmation",
        SELECT,
        ActionEvidence::Observed,
        |d, p| {
            let binding = d.ready_roster()?;
            character_create::open_confirmation(binding, d.client_log.control_epoch(), target(&p)?)
                .map(observed)
        },
    );
    r.action_version(
        "character.submit_creation",
        "1.1",
        ui("dnf.character.submit_creation", SELECT),
        |d, p| {
            let binding = d.ready_roster()?;
            character_create::submit(
                binding,
                d.client_log.control_epoch(),
                target(&p)?,
                parse(p["grow"].clone())?,
            )
            .map(dispatched)
        },
    );
    for (id, version) in actions {
        r.limits(
            Kind::Action,
            id,
            version,
            json!({"name":{"minLength":4,"maxLength":12},"job":{"const":16}}),
        );
        r.options(
            Kind::Action,
            id,
            version,
            json!({"nameAlphabet":"ascii_alphanumeric"}),
        );
        r.check_action_args(id, version, |p| {
            target(p).is_ok_and(|arg| character_create::valid_name(&arg.name, arg.job))
        });
    }
    r.limits(
        Kind::Action,
        "character.submit_creation",
        "1.1",
        json!({"grow":{"const":0}}),
    );
}

fn npc(r: &mut Registry<S9a5Driver>, enabled: bool) {
    if !enabled {
        for (kind, id, version) in [
            (Kind::Query, "npc.town", "1.0"),
            (Kind::Query, "npc.menu", "1.0"),
            (Kind::Action, "npc.open_menu", "1.1"),
            (Kind::Action, "npc.select_menu_option", "1.0"),
        ] {
            r.disabled(kind, id, version, "npc_menu_unavailable");
        }
        return;
    }
    r.query("npc.town", TOWN, |d, _| {
        let (binding, epoch) = session(d)?;
        let (value, complete) = dnf_views::town_npcs(npc_menu::list(binding, epoch)?)
            .ok_or_else(|| DriverError::new("not_loaded", "Town NPCs unavailable"))?;
        Ok(sample(
            value,
            json!({"scene":"town","controlEpoch":epoch}),
            complete,
        ))
    });
    r.action_version(
        "npc.open_menu",
        "1.1",
        ui("dnf.npc.open_menu", TOWN),
        |d, p| {
            let (binding, epoch) = session(d)?;
            npc_menu::open(
                binding,
                epoch,
                parse(p["npcId"].clone())?,
                parse(p["npcRef"].clone())?,
            )
            .map(dispatched)
        },
    );
    r.query("npc.menu", TOWN, |d, p| {
        let (binding, epoch) = session(d)?;
        let npc_id = parse::<u32>(p["npcId"].clone())?;
        let menu = npc_menu::menu(binding, epoch, npc_id)?;
        Ok(sample(
            menu,
            json!({"npcId":npc_id,"controlEpoch":epoch}),
            true,
        ))
    });
    r.action("dnf.npc.select_menu_option", TOWN, |d, p| {
        let (binding, epoch) = session(d)?;
        npc_menu::select(
            binding,
            epoch,
            parse(p["npcId"].clone())?,
            parse(p["menuRef"].clone())?,
            parse(p["optionId"].clone())?,
        )
        .map(dispatched)
    });
}

fn quests(r: &mut Registry<S9a5Driver>, enabled: bool) {
    if !enabled {
        for id in ["quest.book", "quest.dialogue"] {
            r.disabled(Kind::Query, id, "1.0", "quest_panel_unavailable");
        }
        for id in [
            "quest.select_page",
            "quest.select",
            "quest.accept_from_book",
            "quest.complete_from_book",
            "quest.accept_from_dialogue",
            "quest.complete_from_dialogue",
        ] {
            r.disabled(Kind::Action, id, "1.0", "quest_panel_unavailable");
        }
        r.disabled(
            Kind::Action,
            "quest.open_book",
            "1.1",
            "quest_panel_unavailable",
        );
        return;
    }
    r.query("quest.book", TOWN, |d, _| {
        let (binding, epoch) = session(d)?;
        let value = quest_panel::book(binding, epoch)?;
        let complete = value["open"] == false
            || (value["page"].is_number()
                && value["questIds"].is_array()
                && value["visibleTabs"].is_array());
        Ok(sample(
            value,
            json!({"scene":"town","controlEpoch":epoch}),
            complete,
        ))
    });
    r.options(
        Kind::Query,
        "quest.book",
        "1.0",
        json!({"visibleTabs":true,"pageBase":0}),
    );
    r.options(
        Kind::Query,
        "quest.dialogue",
        "1.0",
        json!({"dialogues":true,"coverage":"visible_controls"}),
    );
    r.query("quest.dialogue", PLAY, |d, _| {
        let (binding, epoch) = session(d)?;
        let value = quest_panel::dialogue(binding, epoch)?;
        // Visible controls expose neither line progress nor quest completion.
        Ok(sample(
            value,
            json!({"controlEpoch":epoch,"coverage":"visible_controls"}),
            false,
        ))
    });
    r.action_version(
        "quest.open_book",
        "1.1",
        ActionCapability {
            evidence: ActionEvidence::Observed,
            ..ui("dnf.quest.open_book", TOWN)
        },
        |d, _| {
            let (binding, _) = session(d)?;
            quest_panel::open(binding).map(observed)
        },
    );
    r.action_with_evidence(
        "dnf.quest.select_page",
        TOWN,
        ActionEvidence::Observed,
        |d, p| {
            let (binding, epoch) = session(d)?;
            quest_panel::select_page(
                binding,
                epoch,
                parse(p["windowRef"].clone())?,
                parse(p["page"].clone())?,
                parse(p["targetPage"].clone())?,
            )
            .map(observed)
        },
    );
    r.limits(
        Kind::Action,
        "quest.select_page",
        "1.0",
        json!({"page":{"maximum":5},"targetPage":{"maximum":5}}),
    );
    r.action_with_evidence(
        "dnf.quest.select",
        TOWN,
        ActionEvidence::Observed,
        |d, p| {
            let (binding, epoch) = session(d)?;
            quest_panel::select(
                binding,
                epoch,
                parse(p["windowRef"].clone())?,
                parse(p["page"].clone())?,
                parse(p["questId"].clone())?,
            )
            .map(observed)
        },
    );
    r.limits(
        Kind::Action,
        "quest.select",
        "1.0",
        json!({"page":{"maximum":5},"questId":{"maximum":65535}}),
    );
    r.action("dnf.quest.accept_from_book", TOWN, |d, p| {
        book_decision(d, p, Decision::Accept)
    });
    r.action("dnf.quest.complete_from_book", TOWN, |d, p| {
        book_decision(d, p, Decision::Complete)
    });
    r.action("dnf.quest.accept_from_dialogue", PLAY, |d, p| {
        dialogue_decision(d, p, Decision::Accept)
    });
    r.action("dnf.quest.complete_from_dialogue", PLAY, |d, p| {
        dialogue_decision(d, p, Decision::Complete)
    });
}

fn book_decision(d: &mut S9a5Driver, p: Value, decision: Decision) -> DriverResult<ActionOutcome> {
    let (binding, epoch) = session(d)?;
    quest_panel::submit_book(
        binding,
        epoch,
        parse(p["windowRef"].clone())?,
        parse(p["questId"].clone())?,
        decision,
    )
    .map(dispatched)
}

fn dialogue_decision(
    d: &mut S9a5Driver,
    p: Value,
    decision: Decision,
) -> DriverResult<ActionOutcome> {
    let (binding, epoch) = session(d)?;
    quest_panel::submit_dialogue(
        binding,
        epoch,
        parse(p["windowRef"].clone())?,
        parse(p["questId"].clone())?,
        decision,
    )
    .map(dispatched)
}

#[cfg(test)]
mod tests {
    use super::*;
    const API: ApiVersion = ApiVersion { major: 1, minor: 2 };

    fn fixture(enabled: bool) -> ModuleDriver<S9a5Driver> {
        let mut d = S9a5Driver::new(client_log::ClientLog::open(), None);
        d.native_override = Some(enabled);
        let mut registry = Registry::new();
        for file in [
            include_str!("../../../../contracts/character.json"),
            include_str!("../../../../contracts/npc.json"),
            include_str!("../../../../contracts/quest.json"),
            include_str!("../../../../contracts/warehouse.json"),
            include_str!("../../../../contracts/inventory.json"),
            include_str!("../../../../contracts/equipment.json"),
        ] {
            registry.catalog(file);
        }
        register(&mut registry, &d);
        items::register(&mut registry, &d);
        let driver = ModuleDriver::new(d, registry);
        assert!(
            driver.diagnostics().is_empty(),
            "{:?}",
            driver.diagnostics()
        );
        driver
    }

    #[test]
    fn s9a5_role_and_items_validate_the_exact_contract_before_touching_native_state() {
        let d = fixture(true);
        let valid = |id: &str, version: &str, args: Value| {
            d.validate_action(
                &json!({"kind":format!("dnf.{id}"),"contractVersion":version,"args":args}),
                API,
            )
            .is_ok()
        };
        let cases = [
            (
                "character.select",
                "1.2",
                json!({"name":"Example","slot":0}),
            ),
            (
                "character.prepare_name",
                "1.0",
                json!({"windowRef":"creation","job":16,"name":"Name4"}),
            ),
            (
                "character.open_confirmation",
                "1.0",
                json!({"windowRef":"creation","job":16,"name":"Name4"}),
            ),
            (
                "character.submit_creation",
                "1.1",
                json!({"windowRef":"creation","job":16,"grow":0,"name":"Name4"}),
            ),
            (
                "npc.open_menu",
                "1.1",
                json!({"npcRef":"current","npcId":1}),
            ),
            (
                "npc.select_menu_option",
                "1.0",
                json!({"menuRef":"menu","npcId":1,"optionId":0}),
            ),
            ("quest.open_book", "1.1", json!({})),
            (
                "quest.select_page",
                "1.0",
                json!({"windowRef":"book","page":0,"targetPage":5}),
            ),
            (
                "quest.select",
                "1.0",
                json!({"windowRef":"book","page":2,"questId":4}),
            ),
            (
                "quest.accept_from_book",
                "1.0",
                json!({"windowRef":"book","questId":4}),
            ),
            (
                "quest.complete_from_book",
                "1.0",
                json!({"windowRef":"book","questId":4}),
            ),
            (
                "quest.accept_from_dialogue",
                "1.0",
                json!({"windowRef":"dialogue","questId":4}),
            ),
            (
                "quest.complete_from_dialogue",
                "1.0",
                json!({"windowRef":"dialogue","questId":4}),
            ),
            (
                "equipment.change_worn_item",
                "1.1",
                json!({"characterId":7,"container":"main","bagSlot":9,
                "bagItemId":11,"wornSlot":"top","wornItemId":null}),
            ),
        ];
        for (id, version, mut args) in cases {
            assert!(valid(id, version, args.clone()), "{id} {version}");
            assert!(!valid(id, "1.9", args.clone()), "{id} version");
            args["unexpected"] = json!(true);
            assert!(!valid(id, version, args), "{id} additional fields");
        }
        assert!(valid("character.select", "1.2", json!({"name":"Example"})));
        assert!(!valid("character.select", "1.1", json!({"name":"Example"})));
        assert!(!valid(
            "character.prepare_name",
            "1.0",
            json!({"windowRef":"current","name":"Other","job":1})
        ));
        assert!(!valid(
            "character.prepare_name",
            "1.0",
            json!({"windowRef":"current","name":"N me","job":16})
        ));
        assert!(!valid(
            "character.submit_creation",
            "1.1",
            json!({"windowRef":"current","name":"Example","job":16,"grow":4})
        ));
        assert!(!valid(
            "quest.select_page",
            "1.0",
            json!({"windowRef":"book","page":0,"targetPage":6})
        ));
        assert!(!valid(
            "quest.select",
            "1.0",
            json!({"windowRef":"book","page":0,"questId":65536})
        ));
    }

    #[test]
    fn s9a5_query_arguments_cannot_switch_to_writes_and_native_profiles_are_isolated() {
        let mut d = fixture(true);
        let mut disabled = fixture(false);
        for (id, version, args) in [
            ("character.roster", "1.1", json!({})),
            ("character.creation", "1.1", json!({})),
            ("character.current", "1.0", json!({})),
            ("npc.town", "1.0", json!({})),
            ("npc.menu", "1.0", json!({"npcId":3})),
            ("quest.book", "1.0", json!({})),
            ("quest.dialogue", "1.0", json!({})),
            (
                "inventory.wearable_slots",
                "1.1",
                json!({"container":"jade"}),
            ),
            ("warehouse.list", "1.0", json!({})),
            (
                "warehouse.slots",
                "1.0",
                json!({"ownerRef":"owner","warehouseRef":"warehouse"}),
            ),
        ] {
            let mut query = json!({"id":id,"contractVersion":version,"args":args});
            assert_eq!(
                disabled
                    .extension_for_api("dnf.query", query.clone(), API)
                    .unwrap_err()
                    .code,
                "unavailable",
                "{id}"
            );
            assert_eq!(
                d.extension_for_api("dnf.query", query.clone(), API)
                    .unwrap_err()
                    .code,
                "not_loaded",
                "{id}"
            );
            query["args"]["open"] = json!(true);
            assert_eq!(
                d.extension_for_api("dnf.query", query, API)
                    .unwrap_err()
                    .code,
                "INVALID_PARAMS",
                "{id}"
            );
        }
    }
}
