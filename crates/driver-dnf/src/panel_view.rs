use crate::{
    DriverError, DriverResult, PanelKind, PanelSlot, PanelSnapshot, PanelStatus, UiContent, UiNode,
};
use serde_json::{json, Value};

/// A logical panel backed by the active character's sampled slots.
pub struct PanelView<'a> {
    pub id: &'a str,
    pub page: Option<u32>,
    pub snapshot: &'a PanelSnapshot,
}

impl PanelView<'_> {
    pub fn root_node(id: &str, panel: PanelKind, slot_count: Option<usize>) -> UiNode {
        let (role, text) = match panel {
            PanelKind::Equipment => ("equipment", "角色装备"),
            PanelKind::Avatar => ("avatar", "角色装扮"),
            PanelKind::Inventory => ("inventory", "角色物品"),
            PanelKind::Skillbar => ("skillbar", "技能快捷栏"),
        };
        UiNode {
            id: id.to_owned(),
            role: role.into(),
            text: Some(text.into()),
            paged_children: slot_count.map(|count| count as u32),
            ..UiNode::default()
        }
    }

    pub fn root(&self) -> UiNode {
        Self::root_node(self.id, self.snapshot.panel, self.slot_count())
    }

    fn slot_count(&self) -> Option<usize> {
        (self.snapshot.status == PanelStatus::Loaded
            && self
                .snapshot
                .containers
                .values()
                .all(|state| *state == PanelStatus::Loaded))
        .then_some(self.snapshot.slots.len())
    }

    fn slot_node(&self, slot: &str) -> UiNode {
        UiNode {
            id: format!("{}/{slot}", self.id),
            role: match self.snapshot.panel {
                PanelKind::Skillbar => "skill_slot",
                PanelKind::Equipment => "equipment_slot",
                PanelKind::Avatar => "avatar_slot",
                PanelKind::Inventory => "inventory_slot",
            }
            .into(),
            ..UiNode::default()
        }
    }

    fn slot(&self, slot: &PanelSlot) -> UiContent {
        UiContent {
            node: self.slot_node(&slot.slot),
            panel: Some(self.snapshot.panel),
            slot: Some(slot.slot.clone()),
            value: Some(self.slot_value(slot)),
            ..UiContent::default()
        }
    }

    fn slot_value(&self, slot: &PanelSlot) -> Value {
        if self.snapshot.panel == PanelKind::Skillbar {
            return json!({"slot":slot.slot,"page":self.page,
                "occupancy":slot.occupancy,"skillId":slot.skill_id,"learnedLevel":slot.learned_level,
                "binding":slot.binding,
                "hasBinding":slot.has_binding,"ready":slot.ready,"cooldownReady":slot.cooldown_ready,
                "cooldownMs":slot.cooldown_ms});
        }
        json!({"slot":slot.slot,"occupancy":slot.occupancy,"part":slot.part,
            "container":slot.container,"category":slot.category,"itemId":slot.item_id,
            "instanceId":slot.instance_id,"count":slot.count,"equipped":slot.equipped,
            "locked":slot.locked,"sortLocked":slot.sort_locked,"bound":slot.bound,"sealed":slot.sealed,
            "durability":slot.durability,"maxDurability":slot.max_durability,
            "reinforcement":slot.reinforcement,"refinement":slot.refinement,
            "amplifyType":slot.amplify_type,"amplifyValue":slot.amplify_value,
            "hasBinding":slot.has_binding,"binding":slot.binding})
    }

    pub fn read(&self, node: &str) -> DriverResult<UiContent> {
        if node == self.id {
            return Ok(self.read_root(self.slot_count()));
        }
        node.strip_prefix(self.id)
            .and_then(|suffix| suffix.strip_prefix('/'))
            .and_then(|slot| {
                self.snapshot
                    .slots
                    .iter()
                    .find(|record| record.slot == slot)
            })
            .map(|slot| self.slot(slot))
            .ok_or_else(|| DriverError::new("stale_node", "Refresh the active character panel"))
    }

    fn read_root(&self, count: Option<usize>) -> UiContent {
        UiContent {
            node: Self::root_node(self.id, self.snapshot.panel, count),
            panel: Some(self.snapshot.panel),
            value: Some(if self.snapshot.panel == PanelKind::Skillbar {
                json!({"page":self.page,"itemCount":count})
            } else {
                json!({"status":self.snapshot.status,"character":self.snapshot.character,
                    "source":self.snapshot.source,"containers":self.snapshot.containers,"itemCount":count})
            }),
            ..UiContent::default()
        }
    }

    pub fn children(&self, parent: &str, offset: u32, limit: u32) -> DriverResult<Vec<UiContent>> {
        if parent != self.id {
            return self.read(parent).map(|_| Vec::new());
        }
        Ok(self
            .snapshot
            .slots
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|slot| self.slot(slot))
            .collect())
    }

    pub fn child_nodes(&self, parent: &str, offset: u32, limit: u32) -> DriverResult<Vec<UiNode>> {
        if parent != self.id {
            return self.read(parent).map(|_| Vec::new());
        }
        Ok(self
            .snapshot
            .slots
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|slot| self.slot_node(&slot.slot))
            .collect())
    }

    pub fn read_entries(&self, parent: &str, offset: u32, limit: u32) -> DriverResult<UiContent> {
        if parent != self.id {
            self.read(parent)?;
            return Err(DriverError::new(
                "unsupported",
                "A panel slot has no entries",
            ));
        }
        let slots = self
            .snapshot
            .slots
            .iter()
            .skip(offset as usize)
            .take(limit as usize);
        Ok(self.entries(offset, self.slot_count(), self.snapshot.slots.len(), slots))
    }

    /// Render a page whose rows were already restricted by the adapter.
    pub fn read_sampled_entries(&self, offset: u32, total: Option<usize>) -> UiContent {
        self.entries(
            offset,
            total,
            total.unwrap_or(0),
            self.snapshot.slots.iter(),
        )
    }

    fn entries<'a>(
        &self,
        offset: u32,
        total: Option<usize>,
        available: usize,
        slots: impl Iterator<Item = &'a PanelSlot>,
    ) -> UiContent {
        let mut content = self.read_root(total);
        let items: Vec<_> = slots
            .enumerate()
            .map(|(relative, slot)| {
                let mut item = self.slot_value(slot);
                item["nodeId"] = json!(self.slot_node(&slot.slot).id);
                item["index"] = json!(offset as usize + relative);
                item
            })
            .collect();
        let end = offset as usize + items.len();
        let value = content.value.as_mut().unwrap();
        value["offset"] = json!(offset);
        value["nextOffset"] = json!((end < available).then_some(end));
        value["items"] = json!(items);
        content
    }
}

pub const SKILLBAR_UI_READ_CAPABILITIES: [crate::UiReadCapability; 2] = [
    crate::UiReadCapability {
        role: "skillbar",
        fields: &[
            "panel",
            "node.pagedChildren",
            "value.page",
            "value.itemCount",
            "value.items",
            "value.nextOffset",
        ],
    },
    crate::UiReadCapability {
        role: "skill_slot",
        fields: &[
            "panel",
            "slot",
            "value.page",
            "value.skillId",
            "value.learnedLevel",
            "value.occupancy",
            "value.binding",
            "value.hasBinding",
            "value.ready",
            "value.cooldownReady",
            "value.cooldownMs",
        ],
    },
];

const ITEM_PANEL_FIELDS: &[&str] = &[
    "panel",
    "node.pagedChildren",
    "value.status",
    "value.character",
    "value.source",
    "value.containers",
    "value.itemCount",
    "value.items",
    "value.nextOffset",
];
const ITEM_SLOT_FIELDS: &[&str] = &[
    "panel",
    "slot",
    "value.occupancy",
    "value.part",
    "value.container",
    "value.category",
    "value.itemId",
    "value.instanceId",
    "value.count",
    "value.equipped",
    "value.locked",
    "value.sortLocked",
    "value.bound",
    "value.sealed",
    "value.durability",
    "value.maxDurability",
    "value.reinforcement",
    "value.refinement",
    "value.amplifyType",
    "value.amplifyValue",
    "value.hasBinding",
    "value.binding",
];
pub const ITEM_PANEL_UI_READ_CAPABILITIES: [crate::UiReadCapability; 6] = [
    crate::UiReadCapability {
        role: "equipment",
        fields: ITEM_PANEL_FIELDS,
    },
    crate::UiReadCapability {
        role: "equipment_slot",
        fields: ITEM_SLOT_FIELDS,
    },
    crate::UiReadCapability {
        role: "avatar",
        fields: ITEM_PANEL_FIELDS,
    },
    crate::UiReadCapability {
        role: "avatar_slot",
        fields: ITEM_SLOT_FIELDS,
    },
    crate::UiReadCapability {
        role: "inventory",
        fields: ITEM_PANEL_FIELDS,
    },
    crate::UiReadCapability {
        role: "inventory_slot",
        fields: ITEM_SLOT_FIELDS,
    },
];

#[cfg(test)]
#[test]
fn logical_inventory_page_keeps_absolute_offset_and_total() {
    let snapshot = PanelSnapshot {
        panel: PanelKind::Inventory,
        character: Some("QA".into()),
        source: Some("fixture".into()),
        status: PanelStatus::Loaded,
        slots: vec![PanelSlot {
            slot: "65".into(),
            sort_locked: Some(false),
            reinforcement: Some(10),
            refinement: Some(8),
            amplify_type: Some(2),
            amplify_value: Some(70),
            ..Default::default()
        }],
        containers: Default::default(),
    };
    let view = PanelView {
        id: "inventory:one",
        page: None,
        snapshot: &snapshot,
    };
    let content = view.read_sampled_entries(56, Some(352));
    assert_eq!(content.node.paged_children, Some(352));
    let value = content.value.unwrap();
    assert_eq!(value["itemCount"], 352);
    assert_eq!(value["nextOffset"], 57);
    assert_eq!(value["items"][0]["index"], 56);
    assert_eq!(value["items"][0]["slot"], "65");
    let item = view.read("inventory:one/65").unwrap().value.unwrap();
    for (field, expected) in [
        ("sortLocked", json!(false)),
        ("reinforcement", json!(10)),
        ("refinement", json!(8)),
        ("amplifyType", json!(2)),
        ("amplifyValue", json!(70)),
    ] {
        assert_eq!(item[field], expected);
        assert_eq!(value["items"][0][field], expected);
    }
}

#[cfg(test)]
#[test]
fn logical_item_panel_reports_unavailable_containers_without_inventing_slots() {
    use crate::Occupancy;

    let mut snapshot = PanelSnapshot {
        panel: PanelKind::Avatar,
        character: Some("QA".into()),
        source: Some("fixture".into()),
        status: PanelStatus::Loaded,
        slots: vec![PanelSlot {
            slot: "worn:hat".into(),
            occupancy: Occupancy::Empty,
            ..Default::default()
        }],
        containers: [
            ("worn".into(), PanelStatus::Loaded),
            ("bag".into(), PanelStatus::NotLoaded),
        ]
        .into(),
    };
    let view = PanelView {
        id: "avatar:one",
        page: None,
        snapshot: &snapshot,
    };
    let page = view.read_entries("avatar:one", 0, 16).unwrap();
    assert_eq!(page.node.paged_children, None);
    let value = page.value.unwrap();
    assert_eq!(value["itemCount"], Value::Null);
    assert_eq!(value["containers"]["bag"], "not_loaded");
    assert_eq!(value["items"][0]["occupancy"], "empty");
    assert_eq!(value["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        view.read("avatar:one/bag:0").unwrap_err().code,
        "stale_node"
    );
    snapshot.slots.clear();
    snapshot.status = PanelStatus::NotLoaded;
    let view = PanelView {
        id: "avatar:one",
        page: None,
        snapshot: &snapshot,
    };
    let page = view
        .read_entries("avatar:one", 0, 16)
        .unwrap()
        .value
        .unwrap();
    assert_eq!(page["status"], "not_loaded");
    assert_eq!(page["itemCount"], Value::Null);
    assert_eq!(page["items"], json!([]));
}
