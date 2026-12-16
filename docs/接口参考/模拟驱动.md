# Mock Driver 的专用测试扩展

只对 `info.driver` 返回 `mock` 或 `mock-alt` 的测试实例使用。调用格式为 `extension {"name":"…","args":{…}}`，先发现目标和实际声明。模拟状态及事件用于场景回归，验收真实客户端的结论需要对应版本证据。

| 扩展 | args 与用途 |
| --- | --- |
| `mock.identity` | `{}`，返回替身身份。 |
| `mock.return_to_characters` | `{}`，返回选角并清除旧角色状态。 |
| `mock.equip` | `{inventorySlot,equipmentSlot}`，模拟装备交换。 |
| `mock.duplicate_weapon_template` | `{}`，准备同模板的不同武器实例。 |
| `mock.consumable_operation` | `{operation:"use"/"pickup"}`，模拟消耗品操作。 |
| `mock.repair_weapon` | `{}`，模拟修理。 |
| `mock.set_sort_lock` | `{sortLocked}`，修改测试装备整理锁。 |
| `mock.set_stack_count` | `{slot,count}`，设置模拟堆叠数量。 |
| `mock.redistribute_stack` | `{from,to,count}`，测试固定格 `0/3` 的材料分配。 |
| `mock.relocate_bag_equipment` | `{from,to}`，测试固定格 `1/2` 的物品位移。 |
| `mock.pet_inventory` | `{slots}`，可用 `pet:0,pet:160,pet:216`。 |
| `mock.consume_pet_food` | `{}`，模拟消耗宠物用品。 |
| `mock.equip_avatar` | `{}`，模拟测试装扮交换。 |
| `mock.set_skill_slot` | `{slot,skillId}`，槽为 0–11，`null` 表示清空。 |
| `mock.set_skill_binding` | `{slot,binding}`，固定为槽 0 或 1，测试键 `A/S/Z` 或 `null`。 |
| `mock.set_skill_level` | `{skillId,learnedLevel}`，修改习得等级。 |
| `mock.learned_skills` | `{}` 或 `{skillId}`，读模拟已学技能。 |
| `mock.set_skill_points` | `{sp,tp}`，修改剩余点数。 |
| `mock.manual_cast` | `{skillId:511}`，模拟玩家手动触发。 |
| `mock.open_settings`、`mock.open_combo`、`mock.open_list`、`mock.open_edit`、`mock.open_modal` | `{}`，创建设置、下拉、列表、编辑框或模态窗口。 |
| `mock.navigation` | `{scene:"town"/"dungeon_select"/"dungeon"}`，准备对应模拟场景。 |
| `mock.clear_dungeon` | `{}`，设定当前模拟副本的通关状态。 |
| `mock.set_vital` | `{resource:"hp"/"mp",current}`，模拟生命或魔法变更。 |
| `mock.update_room_enemy` | `{enemyId}`，可加 `position,status:"dead",settlement:"confirmed"`，变更测试怪物。 |
| `mock.dungeon_map` | `{expectedRunId}`，模拟地图与当前位置。 |
| `mock.dungeon_room_enemies` | `{expectedRunId,expectedMapIndex,expectedVisitId}`，模拟同访房怪物名单。 |
| `mock_alt.storage_state` | `{}`，备用替身的库存窗口状态。 |
| `xui.snapshot/1` | `{layout}`，选择该替身声明的测试布局。 |

场景事件以 `info.eventKinds` 为准。除运行时事件外，替身提供 `scene.changed`、`scene.character_select_ready`、`scene.character_entered`、`scene.dungeon_selected`、`scene.room_ready`、`scene.dungeon_entered`、`scene.dungeon_cleared`、`scene.dungeon_exited`、`scene.dungeon_returned`、`scene.town_area_changed`、`scene.room_changed`、`scene.dungeon_map_changed`、`scene.dungeon_location_changed`、`scene.room_enemies_changed`、`scene.enemy_death_settled`。

其他替身事件为 `ui.changed`、`ui.selected`、`ui.panel_opened`、`ui.panel_closed`、`ui.panel_tab_changed`、`actor.moved`、`actor.movement_started`、`actor.movement_stopped`、`actor.vital_changed`、`actor.hp_depleted`、`actor.hp_restored`、`skill.started`、`equipment.changed`、`equipment.repair_confirmed`、`equipment.equipped`、`equipment.unequipped`、`inventory.slot_changed`、`inventory.move_confirmed`、`inventory.use_confirmed`、`inventory.pickup_confirmed`、`inventory.stack_redistributed`、`inventory.equipment_relocated`、`avatar.slot_changed`、`avatar.equipped`、`avatar.unequipped`、`skill.cast`、`skill.slot_changed`、`skill.binding_changed`、`skill.learned_level_changed`、`skill.points_changed`、`skill.cooldown_started`、`skill.cooldown_ended`。
