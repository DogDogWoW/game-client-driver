//! Fixture control reads, guarded interaction and business bindings.
use super::*;
use crate::modules::{bind, parse, TOWN, WORLD};
use driver_dnf_core::{sample, Gap, Kind, Registry};

const RADIO_OPTIONS: [&str; 2] = ["模式一", "模式二"];
pub(super) const TABS: [&str; 3] = ["装备", "消耗品", "材料"];
const ALT_TABS: [&str; 3] = ["Bag", "Wardrobe", "Companions"];
const INVENTORY_LAYOUT: &str = "ui/inventory/iteminventorywindow_2021.xui";
const ALT_LAYOUT: &str = "fixture-alt/inventory/storage.xui";

pub(super) fn logical_panel(node: &str) -> Option<(&'static str, PanelKind)> {
    LOGICAL_PANELS
        .into_iter()
        .find(|(prefix, _)| node.starts_with(prefix))
}

pub(super) fn register(r: &mut Registry<MockDriver>, layout: &'static str) {
    r.query("ui.panel_state", TOWN, MockDriver::panel_state);
    r.query("ui.xui_snapshot", &[], MockDriver::xui_snapshot);
    r.limits(
        Kind::Query,
        "ui.xui_snapshot",
        "1.0",
        json!({"layout":{"enum":[layout]}}),
    );
    r.gap(
        Kind::Query,
        "ui.window_roots",
        "1.0",
        Gap::NotImplemented,
        "The generic tree lists roots without a window-identity projection",
    );
    r.gap(
        Kind::Query,
        "ui.menu_entries",
        "1.0",
        Gap::Unsupported,
        "The fixture has no game menu",
    );
    for id in ["ui.panel_opened", "ui.panel_closed", "ui.panel_tab_changed"] {
        r.event(id, TOWN);
        r.options(
            Kind::Event,
            id,
            "1.0",
            json!({"panels":["inventory"],"limits":{"panel":{"enum":["inventory"]}}}),
        );
    }
    for (kind, id) in [
        (Kind::Query, "ui.panel_state"),
        (Kind::Action, "ui.set_panel_open"),
    ] {
        r.options(
            kind,
            id,
            "1.0",
            json!({"panels":["inventory"],"limits":{"panel":{"enum":["inventory"]}}}),
        );
    }
    use ActionEvidence::{ConditionalObservation, Observed};
    bind(
        r,
        "dnf.ui.set_panel_open",
        TOWN,
        Observed,
        MockDriver::set_panel_open,
    );
    bind(
        r,
        "dnf.ui.click",
        WORLD,
        ConditionalObservation,
        MockDriver::click,
    );
    bind(r, "dnf.ui.set_text", TOWN, Observed, MockDriver::set_text);
    bind(
        r,
        "dnf.ui.select_entry",
        TOWN,
        Observed,
        MockDriver::select_entry,
    );
    bind(
        r,
        "dnf.ui.select_entry_text",
        TOWN,
        Observed,
        MockDriver::select_entry_text,
    );
    bind(
        r,
        "dnf.ui.set_entry_selected",
        TOWN,
        Observed,
        MockDriver::set_entry_selected,
    );
    bind(
        r,
        "dnf.ui.set_checked",
        TOWN,
        Observed,
        MockDriver::set_checked,
    );
    bind(r, "dnf.ui.set_value", TOWN, Observed, MockDriver::set_value);
}

impl MockDriver {
    pub(super) fn inventory_layout(&self) -> &'static str {
        if self.alternate {
            ALT_LAYOUT
        } else {
            INVENTORY_LAYOUT
        }
    }

    fn inventory_label(&self, index: usize) -> &'static str {
        if self.alternate {
            ALT_TABS[index]
        } else {
            TABS[index]
        }
    }

    pub(super) fn panel_id(&self, prefix: &str) -> String {
        format!("{prefix}{}/{}", self.instance, self.panel_generation)
    }

    pub(super) fn with_panel_view<T>(
        &mut self,
        (prefix, panel): (&str, PanelKind),
        read: impl FnOnce(PanelView<'_>) -> DriverResult<T>,
    ) -> DriverResult<T> {
        let now = Instant::now();
        self.advance_cooldowns(now);
        let snapshot = self.panel_snapshot(panel, now);
        if snapshot.status != PanelStatus::Loaded {
            return Err(DriverError::new(
                "stale_node",
                "Refresh the active character panel",
            ));
        }
        read(PanelView {
            id: &self.panel_id(prefix),
            page: (panel == PanelKind::Skillbar).then_some(0),
            snapshot: &snapshot,
        })
    }

    pub(super) fn setting_node(&self, suffix: &str) -> Option<UiNode> {
        let settings = self.settings.as_ref()?;
        let (role, text, action, selected) = match suffix {
            "check" => ("button", "启用选项", "set_checked", Some(settings.checked)),
            "slider" => ("slider", "数值", "set_value", None),
            "spin" => ("spin_button", "数量", "set_value", None),
            _ => return None,
        };
        Some(UiNode {
            id: format!("{}/{suffix}", settings.root),
            role: role.into(),
            text: Some(text.into()),
            visible: Some(true),
            enabled: Some(true),
            selected,
            actions: vec![action.into()],
            ..Default::default()
        })
    }

    pub(super) fn radio_node(&self, index: usize) -> Option<UiNode> {
        let settings = self.settings.as_ref()?;
        Some(UiNode {
            id: format!("{}/radio/{index}", settings.root),
            role: "button".into(),
            text: Some(RADIO_OPTIONS[index].into()),
            visible: Some(true),
            enabled: Some(true),
            selected: Some(settings.radio_choice == index),
            actions: vec!["click".into()],
            ..Default::default()
        })
    }

    pub(super) fn combo_node(&self) -> Option<UiNode> {
        let (id, selected) = self.combo.as_ref()?;
        Some(UiNode {
            id: id.clone(),
            role: "combo_box".into(),
            text: Some(TABS[*selected].into()),
            visible: Some(true),
            enabled: Some(true),
            actions: vec!["select_entry".into(), "select_entry_text".into()],
            ..Default::default()
        })
    }

    pub(super) fn list_node(&self) -> Option<UiNode> {
        let (id, _) = self.list.as_ref()?;
        Some(UiNode {
            id: id.clone(),
            role: "list".into(),
            text: Some("测试多选列表".into()),
            visible: Some(true),
            enabled: Some(true),
            actions: vec!["set_entry_selected".into()],
            ..Default::default()
        })
    }

    pub(super) fn edit_node(&self) -> Option<UiNode> {
        let (id, value) = self.edit.as_ref()?;
        Some(UiNode {
            id: id.clone(),
            role: "input".into(),
            text: Some(value.clone()),
            visible: Some(true),
            enabled: Some(true),
            actions: vec!["set_text".into()],
            ..Default::default()
        })
    }

    pub(super) fn modal_node(&self, button: bool) -> Option<UiNode> {
        let root = self.modal.as_ref()?;
        Some(UiNode {
            id: if button {
                format!("{root}/confirm")
            } else {
                root.clone()
            },
            role: if button { "button" } else { "window" }.into(),
            text: Some(if button { "确定" } else { "测试确认" }.into()),
            visible: Some(true),
            enabled: Some(true),
            has_children: !button,
            actions: if button {
                vec!["click".into()]
            } else {
                Vec::new()
            },
            ..Default::default()
        })
    }

    pub(super) fn root(&self) -> String {
        if self.alternate {
            return format!("storage/{}/{}", self.instance, self.generation);
        }
        format!("{}/inventory/{}", self.instance, self.generation)
    }

    pub(super) fn node(&self, index: Option<usize>) -> UiNode {
        let root = self.root();
        match index {
            Some(i) => UiNode {
                id: format!("{root}/tab/{i}"),
                role: "tab".into(),
                text: Some(self.inventory_label(i).into()),
                selected: Some(i == self.selected),
                enabled: Some(true),
                visible: Some(true),
                actions: vec!["click".into()],
                ..Default::default()
            },
            None => UiNode {
                id: root,
                role: "window".into(),
                text: Some(if self.alternate { "Storage" } else { "背包" }.into()),
                visible: Some(true),
                enabled: Some(true),
                has_children: true,
                ..Default::default()
            },
        }
    }

    pub(super) fn set_inventory_open(&mut self, open: bool) -> ActionOutcome {
        let data = json!({"panel":"inventory","open":open,"inventory":open});
        if self.inventory != open {
            let previous = (self.root(), self.selected);
            self.generation += 1;
            self.inventory = open;
            self.selected = 0;
            let (node, tab) = if open {
                (self.root(), self.selected)
            } else {
                previous
            };
            self.events.push(DriverEvent {
                kind: if open {
                    "ui.panel_opened"
                } else {
                    "ui.panel_closed"
                }
                .into(),
                data: json!({"panel":"inventory","character":self.character,
                    "nodeId":node,"selectedIndex":tab}),
            });
            return self.record("ui.changed", data);
        }
        ActionOutcome {
            status: ActionPhase::Observed,
            detail: data,
        }
    }

    fn panel_state(&mut self, _: Value) -> DriverResult<Value> {
        let character = self.require_town()?;
        Ok(sample(
            json!({"open":self.inventory,"windowRef":self.inventory.then(||self.root())}),
            json!({"scene":"town","character":character}),
            true,
        ))
    }

    fn set_panel_open(&mut self, args: Value) -> DriverResult<ActionOutcome> {
        let character = self.require_town()?;
        if args["character"] != character || args["expectedOpen"] != self.inventory {
            return Err(DriverError::new(
                "stale_target",
                "Character or panel state changed",
            ));
        }
        self.require_unblocked()?;
        Ok(self.set_inventory_open(args["open"] == true))
    }

    fn xui_snapshot(&mut self, _: Value) -> DriverResult<Value> {
        let layout = self.inventory_layout();
        let scope =
            json!({"scene":self.scene(),"character":self.character,"generation":self.generation});
        if !self.inventory {
            return Ok(sample(
                json!({"layout":layout,"nodes":[],"consistency":"atomic","complete":false,
                "reason":"inventory_unavailable"}),
                scope,
                false,
            ));
        }
        let (order, labels, keys) = if self.alternate {
            ([2, 0, 1], ALT_TABS, ["bag", "wardrobe", "companions"])
        } else {
            (
                [0, 1, 2],
                ["物品", "装扮", "宠物"],
                [
                    "inventory_main_tab01",
                    "inventory_main_tab02",
                    "inventory_main_tab03",
                ],
            )
        };
        let tabs = order.into_iter().enumerate().map(|(position, index)| {
            let mut tab = self.node(Some(index));
            tab.text = Some(labels[index].into());
            (position, tab, keys[index].into())
        });

        let value = xui_tab_snapshot(
            layout,
            self.node(None),
            tabs,
            self.generation,
            true,
            "atomic",
        );
        Ok(sample(value, scope, true))
    }

    pub(super) fn content(&mut self, node_id: &str) -> DriverResult<UiContent> {
        if let Some(panel) = logical_panel(node_id) {
            return self.with_panel_view(panel, |view| view.read(node_id));
        }
        if let Some(node) = self.list_node().filter(|node| node.id == node_id) {
            let (_, selected) = self.list.as_ref().unwrap();
            let count = selected.iter().filter(|selected| **selected).count();
            return Ok(UiContent {
                node,
                value: Some(
                    json!({"itemCount":TABS.len(),"selectedIndex":null,"selectedCount":count}),
                ),
                ..Default::default()
            });
        }
        if let Some(node) = [
            self.setting_node("check"),
            self.radio_node(0),
            self.radio_node(1),
        ]
        .into_iter()
        .flatten()
        .find(|node| node.id == node_id)
        {
            return Ok(UiContent {
                checked: node.selected,
                node,
                ..Default::default()
            });
        }
        if let Some(settings) = &self.settings {
            for (suffix, value, range) in [
                ("slider", settings.slider, 0..=100),
                ("spin", settings.spin, -80_000..=80_000),
            ] {
                if let Some(node) = self.setting_node(suffix).filter(|node| node.id == node_id) {
                    return Ok(UiContent {
                        value: Some(json!(value)),
                        range: Some(UiRange {
                            min: f64::from(*range.start()),
                            max: f64::from(*range.end()),
                        }),
                        node,
                        ..Default::default()
                    });
                }
            }
        }
        if let Some(node) = self.combo_node().filter(|node| node.id == node_id) {
            return Ok(UiContent {
                node,
                value: Some(
                    json!({"itemCount":TABS.len(),"selectedIndex":self.combo.as_ref().map(|(_, selected)| *selected)}),
                ),
                ..Default::default()
            });
        }
        if let Some(node) = self.edit_node().filter(|node| node.id == node_id) {
            return Ok(UiContent {
                value: Some(json!(node.text)),
                node,
                ..Default::default()
            });
        }
        if let Some(node) = [self.modal_node(false), self.modal_node(true)]
            .into_iter()
            .flatten()
            .find(|node| node.id == node_id)
        {
            return Ok(UiContent {
                node,
                ..Default::default()
            });
        }
        if !self.inventory {
            return Err(DriverError::new("stale_node", "Inventory is closed"));
        }
        if node_id == self.root() {
            return Ok(UiContent {
                node: self.node(None),
                value: Some(json!(self.inventory_label(self.selected))),
                panel: Some(PanelKind::Inventory),
                ..Default::default()
            });
        }
        let node = (0..TABS.len())
            .map(|i| self.node(Some(i)))
            .find(|node| node.id == node_id)
            .ok_or_else(|| DriverError::new("stale_node", "Tab no longer exists"))?;
        Ok(UiContent {
            node,
            panel: Some(PanelKind::Inventory),
            ..Default::default()
        })
    }

    pub(super) fn content_entries(
        &mut self,
        node_id: &str,
        offset: u32,
        limit: u32,
    ) -> DriverResult<UiContent> {
        if let Some(panel) = logical_panel(node_id) {
            return self.with_panel_view(panel, |view| view.read_entries(node_id, offset, limit));
        }
        let mut result = self.content(node_id)?;
        if !matches!(result.node.role.as_str(), "combo_box" | "list") {
            return Err(DriverError::new(
                "unsupported",
                "This control has no readable entries",
            ));
        }
        let items: Vec<_> = TABS
            .iter()
            .enumerate()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|(index, text)| {
                let mut item = json!({"index":index,"text":text});
                if result.node.role == "list" {
                    item["selected"] = json!(self.list.as_ref().unwrap().1[index]);
                }
                item
            })
            .collect();
        let value = result.value.as_mut().unwrap();
        value["offset"] = json!(offset);
        value["items"] = json!(items);
        Ok(result)
    }

    fn click(&mut self, mut args: Value) -> DriverResult<ActionOutcome> {
        self.world_character()?;
        let node: String = parse(args["node"].take())?;
        let guarded = args["guardInventoryGeneration"] == true;
        let tab = (0..TABS.len()).find(|&i| self.inventory && self.node(Some(i)).id == node);
        if guarded && (self.modal.is_some() || tab.is_none()) {
            return Err(DriverError::new(
                "stale_node",
                "Guarded inventory tab changed",
            ));
        }
        if self
            .modal_node(true)
            .is_some_and(|button| button.id == node)
        {
            self.modal = None;
            return Ok(ActionOutcome {
                status: ActionPhase::Observed,
                detail: json!({"nodeId":node}),
            });
        }

        self.require_town()?;
        self.require_unblocked()?;
        if let Some(index) = (0..RADIO_OPTIONS.len()).find(|&index| {
            self.radio_node(index)
                .is_some_and(|option| option.id == node)
        }) {
            self.settings.as_mut().unwrap().radio_choice = index;
            return Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: json!({"transport":"direct","message":"BN_CLICKED","selectionObserved":true}),
            });
        }

        let index = tab.ok_or_else(|| DriverError::new("stale_node", "Tab no longer exists"))?;
        if self.selected != index {
            self.events.push(DriverEvent {
                        kind: "ui.panel_tab_changed".into(),
                        data: json!({"panel":"inventory","character":self.character,
                            "nodeId":self.root(),"before":{"index":self.selected},"after":{"index":index}}),
                    });
        }
        self.selected = index;
        Ok(self.record("ui.selected", json!({"node":node,"selected":true})))
    }

    fn set_text(&mut self, mut args: Value) -> DriverResult<ActionOutcome> {
        self.require_town()?;
        self.require_unblocked()?;
        let node: String = parse(args["node"].take())?;
        let text: String = parse(args["text"].take())?;
        let (_, value) = self
            .edit
            .as_mut()
            .filter(|(id, _)| id == &node)
            .ok_or_else(|| {
                DriverError::new("stale_node", "The fixture edit control is unavailable")
            })?;
        if text.encode_utf16().take(4097).count() > 4096 || text.contains('\0') {
            return Err(DriverError::new(
                "invalid_input",
                "Text must contain at most 4096 UTF-16 units and no NUL",
            ));
        }
        *value = text;
        Ok(ActionOutcome {
            status: ActionPhase::Observed,
            detail: json!({"nodeId":node,"readbackMatched":true,"transport":"mock"}),
        })
    }

    fn select_entry(&mut self, mut args: Value) -> DriverResult<ActionOutcome> {
        let node: String = parse(args["node"].take())?;
        self.choose_entry(node, parse(args["index"].take())?)
    }

    fn select_entry_text(&mut self, mut args: Value) -> DriverResult<ActionOutcome> {
        let node: String = parse(args["node"].take())?;
        let text: String = parse(args["text"].take())?;
        if text.encode_utf16().take(4097).count() > 4096 || text.contains('\0') {
            return Err(DriverError::new(
                "invalid_input",
                "Entry text must contain at most 4096 UTF-16 units and no NUL",
            ));
        }

        let mut matches = TABS
            .iter()
            .enumerate()
            .filter(|(_, label)| label.eq_ignore_ascii_case(&text));
        let (index, _) = matches
            .next()
            .ok_or_else(|| DriverError::new("entry_not_found", "No entry matches the text"))?;
        if matches.next().is_some() {
            return Err(DriverError::new(
                "ambiguous_entry",
                "Multiple entries match the text",
            ));
        }
        self.choose_entry(node, index as u32)
    }

    fn choose_entry(&mut self, node: String, index: u32) -> DriverResult<ActionOutcome> {
        self.require_town()?;
        self.require_unblocked()?;
        let (_, selected) = self
            .combo
            .as_mut()
            .filter(|(id, _)| id == &node)
            .ok_or_else(|| {
                DriverError::new("stale_node", "The fixture combo box is unavailable")
            })?;
        if index as usize >= TABS.len() {
            return Err(DriverError::new(
                "invalid_input",
                "The entry index is outside the current control",
            ));
        }
        *selected = index as usize;
        Ok(ActionOutcome {
            status: ActionPhase::Observed,
            detail: json!({"nodeId":node,"selectedIndex":index,"transport":"mock"}),
        })
    }

    fn set_entry_selected(&mut self, mut args: Value) -> DriverResult<ActionOutcome> {
        self.require_town()?;
        self.require_unblocked()?;
        let node: String = parse(args["node"].take())?;
        let index: u32 = parse(args["index"].take())?;
        let selected: bool = parse(args["selected"].take())?;
        let (_, entries) = self
            .list
            .as_mut()
            .filter(|(id, _)| *id == node)
            .ok_or_else(|| DriverError::new("stale_node", "The fixture list is unavailable"))?;
        let entry = entries.get_mut(index as usize).ok_or_else(|| {
            DriverError::new(
                "invalid_input",
                "The entry index is outside the current control",
            )
        })?;
        *entry = selected;
        Ok(ActionOutcome {
            status: ActionPhase::Observed,
            detail: json!({"nodeId":node,"index":index,"selected":selected,"transport":"mock"}),
        })
    }

    fn set_checked(&mut self, mut args: Value) -> DriverResult<ActionOutcome> {
        self.require_town()?;
        self.require_unblocked()?;
        let node: String = parse(args["node"].take())?;
        let checked: bool = parse(args["checked"].take())?;
        let settings = self
            .settings
            .as_mut()
            .filter(|settings| node == format!("{}/check", settings.root))
            .ok_or_else(|| {
                DriverError::new("stale_node", "The fixture check box is unavailable")
            })?;
        settings.checked = checked;
        Ok(ActionOutcome {
            status: ActionPhase::Observed,
            detail: json!({"nodeId":node,"checked":checked,"readbackMatched":true,"transport":"mock"}),
        })
    }

    fn set_value(&mut self, mut args: Value) -> DriverResult<ActionOutcome> {
        self.require_town()?;
        self.require_unblocked()?;
        let node: String = parse(args["node"].take())?;
        let value: i32 = parse(args["value"].take())?;
        let settings = self.settings.as_mut().ok_or_else(|| {
            DriverError::new("stale_node", "The fixture numeric control is unavailable")
        })?;
        let (level, range) = if node == format!("{}/slider", settings.root) {
            (&mut settings.slider, 0..=100)
        } else if node == format!("{}/spin", settings.root) {
            (&mut settings.spin, -80_000..=80_000)
        } else {
            return Err(DriverError::new(
                "stale_node",
                "The fixture numeric control is unavailable",
            ));
        };
        if !range.contains(&value) {
            return Err(DriverError::new(
                "invalid_input",
                "The value is outside the current control range",
            ));
        }
        *level = value;
        Ok(ActionOutcome {
            status: ActionPhase::Observed,
            detail: json!({"nodeId":node,"value":value,"readbackMatched":true,"transport":"mock"}),
        })
    }
}
