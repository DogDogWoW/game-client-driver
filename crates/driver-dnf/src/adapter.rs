use super::*;
use driver_api as api;
use serde_json::json;

/// Preserves the DNF wire payload and validates DNF-specific action guards.
pub struct DnfAdapter<D>(pub D);

fn parse_action(action: Value) -> DriverResult<Action> {
    serde_json::from_value(action)
        .map_err(|failure| DriverError::new("INVALID_PARAMS", &failure.to_string()))
}

fn parse_panel(panel: &str) -> DriverResult<PanelKind> {
    serde_json::from_value(json!(panel))
        .map_err(|_| DriverError::new("INVALID_PARAMS", "Expected a supported panel name"))
}

fn panel_value<T: serde::Serialize>(panel: T) -> String {
    json!(panel)
        .as_str()
        .expect("DNF panel names are strings")
        .to_owned()
}

fn ui_content(content: UiContent) -> api::UiContent {
    let mut value = json!(content);
    let mut fields = std::mem::take(value.as_object_mut().expect("DNF UI content is an object"));
    fields.remove("node");
    api::UiContent {
        node: content.node,
        fields,
    }
}

fn panel_snapshot(value: PanelSnapshot) -> api::PanelSnapshot {
    serde_json::from_value(json!(value)).expect("DNF panel snapshots use the public panel envelope")
}

impl<D: DnfDriver> api::DriverV1 for DnfAdapter<D> {
    fn state(&mut self) -> DriverResult<Value> {
        self.0.state().map(|snapshot| json!(snapshot))
    }

    fn state_with_sample_times(
        &mut self,
        fresh_after: Option<Instant>,
    ) -> DriverResult<(Value, api::StateSampleTimes)> {
        self.0
            .state_with_sample_times(fresh_after)
            .map(|(snapshot, times)| {
                let paths = [
                    "/position",
                    "/position/x",
                    "/position/y",
                    "/details/actor_motion/moving",
                    "/details/actor_motion/town_walk_active",
                    "/scene",
                    "/details/character_roster_ready",
                ];
                let origins = paths
                    .into_iter()
                    .chain(crate::CLIENT_WINDOW_FIELDS)
                    .filter_map(|path| times.at(path).map(|origin| (path.to_owned(), origin)))
                    .collect();
                (json!(snapshot), origins)
            })
    }

    fn ui_read_children_page(
        &mut self,
        parent: &str,
        offset: u32,
        limit: u32,
    ) -> Option<DriverResult<Vec<api::UiContent>>> {
        self.0
            .ui_read_children_page(parent, offset, limit)
            .map(|result| result.map(|rows| rows.into_iter().map(ui_content).collect()))
    }

    fn ui_read(&mut self, node: &str) -> DriverResult<api::UiContent> {
        self.0.ui_read(node).map(ui_content)
    }

    fn ui_read_entries(
        &mut self,
        node: &str,
        offset: u32,
        limit: u32,
    ) -> DriverResult<api::UiContent> {
        self.0.ui_read_entries(node, offset, limit).map(ui_content)
    }

    fn panels(&self) -> Vec<api::PanelCapability> {
        self.0
            .panels()
            .into_iter()
            .map(|panel| api::PanelCapability {
                panel: panel_value(panel.panel),
                fields: panel.fields,
                scenes: panel.scenes,
            })
            .collect()
    }

    fn panel_known(&self, panel: &str) -> bool {
        parse_panel(panel).is_ok()
    }

    fn panel_field_known(&self, _panel: &str, field: &str) -> bool {
        PanelSlot::FIELDS.contains(&field)
    }

    fn panel_field_scenes(&self, panel: &str, field: &str) -> Option<&'static [&'static str]> {
        self.0.panel_field_scenes(parse_panel(panel).ok()?, field)
    }

    fn panel_read(&mut self, panel: &str) -> DriverResult<api::PanelSnapshot> {
        self.0.panel_read(parse_panel(panel)?).map(panel_snapshot)
    }

    fn panel_read_slots(
        &mut self,
        panel: &str,
        slots: &[String],
    ) -> DriverResult<api::PanelSnapshot> {
        self.0
            .panel_read_slots(parse_panel(panel)?, slots)
            .map(panel_snapshot)
    }

    fn panel_sample(
        &mut self,
        queries: &[(String, Vec<String>)],
    ) -> DriverResult<Vec<api::PanelSnapshot>> {
        let queries = queries
            .iter()
            .map(|(panel, slots)| Ok((parse_panel(panel)?, slots.clone())))
            .collect::<DriverResult<Vec<_>>>()?;
        self.0
            .panel_sample(&queries)
            .map(|samples| samples.into_iter().map(panel_snapshot).collect())
    }

    fn act(&mut self, action: Value) -> DriverResult<ActionOutcome> {
        self.0.act(parse_action(action)?)
    }

    fn defer_action(&mut self, action: &Value) -> Option<DriverResult<()>> {
        match parse_action(action.clone()) {
            Ok(action) => self.0.defer_action(&action),
            Err(failure) => Some(Err(failure)),
        }
    }

    fn request_action_stop(&mut self, action: &Value) -> bool {
        parse_action(action.clone()).is_ok_and(|action| self.0.request_action_stop(&action))
    }

    fn event_category<'a>(&self, kind: &'a str) -> Option<&'a str> {
        event_category(kind)
    }

    fn targeted_control(&self, kind: &str) -> Option<(&'static str, &'static str)> {
        (kind == "stop_move").then_some(("move", "MOVE_NOT_PENDING"))
    }

    fn capability_supported(&self, capability: &str, api: ApiVersion) -> bool {
        api.minor >= 2
            || !matches!(
                capability,
                "panel.read.inventoryShortcuts"
                    | "panels.read.equipmentInventory"
                    | "act.press_binding_chord.lead_frames"
                    | "act.wear_inventory_item"
            )
    }

    fn validate_action(&self, body: &Value, api: ApiVersion) -> DriverResult<()> {
        let defer = api.minor >= 2;
        if let Some(kind) = body["kind"].as_str().filter(|kind| {
            !defer
                && matches!(
                    *kind,
                    "press_key"
                        | "press_binding_chord"
                        | "press_binding"
                        | "set_text"
                        | "select_entry"
                        | "select_entry_text"
                        | "set_entry_selected"
                        | "select_tree_entry"
                        | "set_tree_entry_expanded"
                        | "set_checked"
                        | "set_value"
                        | "cast_skill"
                        | "use_item_shortcut"
                        | "equip_inventory_item"
                        | "unequip_weapon"
                        | "wear_inventory_item"
                        | "abandon_dungeon"
                        | "confirm_abandon_dungeon"
                        | "select_clear_card"
                        | "return_to_town"
                        | "retry_dungeon"
                        | "return_to_dungeon_selection"
                        | "select_dungeon"
                        | "enter_selected_dungeon"
                        | "return_to_character_selection"
                        | "stop_move"
                        | "stop_action"
                )
        }) {
            return Err(DriverError::new(
                "INCOMPATIBLE_API",
                &format!("{kind} requires Agent API 1.2"),
            ));
        }
        let action = parse_action(body.clone())?;
        if !defer
            && matches!(&action, Action::Move { direction, gait, .. } if {
                let (x, y) = direction.axes();
                (x != 0 && y != 0) || *gait == MovementGait::Run
            })
        {
            return Err(DriverError::new(
                "INCOMPATIBLE_API",
                "Diagonal movement and running require Agent API 1.2",
            ));
        }
        Ok(())
    }

    fn action_log_target(&self, action: &Value) -> Option<(&'static str, Value)> {
        Some(match serde_json::from_value::<Action>(action.clone()) {
            Ok(Action::Click { node }) => ("click", json!(node)),
            Ok(Action::SetText { node, .. }) => ("set_text", json!(node)),
            Ok(Action::SelectEntry { node, .. }) => ("select_entry", json!(node)),
            Ok(Action::SelectEntryText { node, .. }) => ("select_entry_text", json!(node)),
            Ok(Action::SetEntrySelected { node, .. }) => ("set_entry_selected", json!(node)),
            Ok(Action::SelectTreeEntry { node, .. }) => ("select_tree_entry", json!(node)),
            Ok(Action::SetTreeEntryExpanded { node, .. }) => {
                ("set_tree_entry_expanded", json!(node))
            }
            Ok(Action::SetChecked { node, .. }) => ("set_checked", json!(node)),
            Ok(Action::SetValue { node, .. }) => ("set_value", json!(node)),
            Ok(Action::SelectCharacter { name }) => ("select_character", json!(name)),
            Ok(Action::ReturnToCharacterSelection { expected_character }) => {
                ("return_to_character_selection", json!(expected_character))
            }
            Ok(Action::Move { .. }) => ("move", action["direction"].clone()),
            Ok(Action::StopMove { .. }) => ("stop_move", Value::Null),
            Ok(Action::Cast { slot }) => ("cast", json!(slot)),
            Ok(Action::CastSkill { skill_id }) => ("cast_skill", json!(skill_id)),
            Ok(Action::UseItemShortcut { slot, .. }) => ("use_item_shortcut", json!(slot)),
            Ok(Action::EquipInventoryItem { slot, .. }) => ("equip_inventory_item", json!(slot)),
            Ok(Action::UnequipWeapon {
                expected_item_id, ..
            }) => ("unequip_weapon", json!(expected_item_id)),
            Ok(Action::WearInventoryItem {
                character_id,
                container,
                bag_slot,
                worn_slot,
                ..
            }) => (
                "wear_inventory_item",
                json!([character_id, container, bag_slot, worn_slot]),
            ),
            Ok(Action::AbandonDungeon { expected_run_id }) => {
                ("abandon_dungeon", json!(expected_run_id))
            }
            Ok(Action::ConfirmAbandonDungeon { expected_run_id }) => {
                ("confirm_abandon_dungeon", json!(expected_run_id))
            }
            Ok(Action::SelectClearCard {
                expected_run_id,
                card_index,
            }) => (
                "select_clear_card",
                json!({"runId":expected_run_id,"cardIndex":card_index}),
            ),
            Ok(Action::ReturnToTown { expected_run_id }) => {
                ("return_to_town", json!(expected_run_id))
            }
            Ok(Action::RetryDungeon { expected_run_id }) => {
                ("retry_dungeon", json!(expected_run_id))
            }
            Ok(Action::ReturnToDungeonSelection { expected_run_id }) => {
                ("return_to_dungeon_selection", json!(expected_run_id))
            }
            Ok(Action::SelectDungeon { dungeon_id, .. }) => ("select_dungeon", json!(dungeon_id)),
            Ok(Action::EnterSelectedDungeon { dungeon_id, .. }) => {
                ("enter_selected_dungeon", json!(dungeon_id))
            }
            Ok(Action::Key { key }) => ("key", json!(key)),
            Ok(Action::PressKey {
                engine_key_index, ..
            }) => ("press_key", json!(engine_key_index)),
            Ok(Action::PressBindingChord { binding_ids, .. }) => {
                ("press_binding_chord", json!(binding_ids))
            }
            Ok(Action::PressBinding { binding_id, .. }) => ("press_binding", json!(binding_id)),
            Ok(Action::StopAction { target_action_id }) => ("stop_action", json!(target_action_id)),
            Ok(Action::SetPanelOpen { .. }) => ("set_panel_open", action["panel"].clone()),
            Ok(Action::Close) => ("close", Value::Null),
            _ => return None,
        })
    }

    fn action_holds_input(&self, action: &Value) -> bool {
        let Ok(action) = parse_action(action.clone()) else {
            return false;
        };
        matches!(
            action,
            Action::Move { .. }
                | Action::Cast { .. }
                | Action::CastSkill { .. }
                | Action::Key { .. }
                | Action::PressKey { .. }
                | Action::PressBinding { .. }
                | Action::PressBindingChord { .. }
                | Action::UseItemShortcut { .. }
                | Action::ConfirmAbandonDungeon { .. }
                | Action::ReturnToTown { .. }
                | Action::RetryDungeon { .. }
                | Action::ReturnToDungeonSelection { .. }
        )
    }

    fn control_scope(&self, s: &Value) -> Value {
        let details = &s["details"];
        json!([
            s["scene"],
            s["character"],
            s["modal"],
            details["town_id"],
            details["town_area_id"],
            details["dungeon_id"],
            details["dungeon_run_id"],
            details["map_index"],
            details["dungeon_cinematic_id"]
        ])
    }

    fn info(&self) -> DriverInfo {
        self.0.info()
    }

    fn identity(&self) -> Option<DriverIdentity> {
        self.0.identity()
    }

    fn action_capabilities(&self) -> &'static [ActionCapability] {
        self.0.action_capabilities()
    }

    fn ui_read_capabilities(&self) -> &'static [UiReadCapability] {
        self.0.ui_read_capabilities()
    }

    fn event_kinds(&self) -> &'static [&'static str] {
        self.0.event_kinds()
    }

    fn event_scenes(&self, kind: &str) -> &'static [&'static str] {
        self.0.event_scenes(kind)
    }

    fn supports_state_sample_times(&self) -> bool {
        self.0.supports_state_sample_times()
    }

    fn tree(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        self.0.tree(parent)
    }

    fn tree_with_control_roles(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        self.0.tree_with_control_roles(parent)
    }

    fn tree_page(&mut self, parent: &str, offset: u32, limit: u32) -> DriverResult<Vec<UiNode>> {
        self.0.tree_page(parent, offset, limit)
    }

    fn set_action_waker(&mut self, wake: ActionWaker) {
        self.0.set_action_waker(wake)
    }

    fn take_action_events(&mut self) -> Vec<DriverEvent> {
        self.0.take_action_events()
    }

    fn take_native_events(&mut self) -> Vec<DriverEvent> {
        self.0.take_native_events()
    }

    fn take_completed_action_events(&mut self) -> Vec<DriverEvent> {
        self.0.take_completed_action_events()
    }

    fn poll_action(&mut self) -> Option<DriverResult<ActionOutcome>> {
        self.0.poll_action()
    }

    fn poll(&mut self) -> Vec<DriverEvent> {
        self.0.poll()
    }

    fn action_completed(&mut self, id: &str, outcome: &ActionOutcome) {
        self.0.action_completed(id, outcome)
    }

    fn operation_log(&mut self, record: &Value) {
        self.0.operation_log(record)
    }

    fn extension(&mut self, name: &str, params: Value) -> DriverResult<Value> {
        self.0.extension(name, params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use driver_api::DriverV1;

    struct NoClient;

    impl DnfDriver for NoClient {
        fn info(&self) -> DriverInfo {
            unreachable!()
        }
        fn state(&mut self) -> DriverResult<Snapshot> {
            unreachable!()
        }
        fn tree(&mut self, _: Option<&str>) -> DriverResult<Vec<UiNode>> {
            unreachable!()
        }
        fn act(&mut self, _: Action) -> DriverResult<ActionOutcome> {
            unreachable!()
        }
    }

    #[test]
    fn wear_inventory_item_requires_api_12_and_both_endpoints() {
        let adapter = DnfAdapter(NoClient);
        let old = ApiVersion { major: 1, minor: 1 };
        let current = ApiVersion { major: 1, minor: 2 };
        let body = json!({
            "kind":"wear_inventory_item", "characterId":7, "container":"main",
            "bagSlot":9, "bagItemId":12345, "wornSlot":"weapon", "wornItemId":null
        });
        assert!(!adapter.capability_supported("act.wear_inventory_item", old));
        assert!(adapter.capability_supported("act.wear_inventory_item", current));
        assert_eq!(
            adapter.validate_action(&body, old).unwrap_err().code,
            "INCOMPATIBLE_API"
        );
        adapter.validate_action(&body, current).unwrap();
        assert_eq!(
            adapter.action_log_target(&body),
            Some(("wear_inventory_item", json!([7, "main", 9, "weapon"])))
        );
        let mut reverse = body.clone();
        reverse["bagItemId"] = Value::Null;
        reverse["wornItemId"] = json!(12345);
        adapter.validate_action(&reverse, current).unwrap();
        for field in ["bagItemId", "wornItemId"] {
            let mut missing = body.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert_eq!(
                adapter.validate_action(&missing, current).unwrap_err().code,
                "INVALID_PARAMS"
            );
        }
    }
}
