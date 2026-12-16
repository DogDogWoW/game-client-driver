# 客户端动作与参数

回归验证游戏服务端的改动时，可通过配套客户端发起下列动作，再读取客户端状态核对结果。

动作放进 `act` 的 `params.action`。各版本只开放 `info.actionCapabilities` 中公布的子集，控件动作还须存在于当前节点的 `actions`。下表的参数名采用实际 JSON 形式。

| 动作 `kind` | 参数 | 后置确认 |
| --- | --- | --- |
| `close` | 无 | 用 CLI `close` 可确认原进程退出。 |
| `set_panel_open` | `panel:"inventory",open` | 版本背包状态或独立控件读数。 |
| `click` | `node` | 用当前查询返回的可操作引用，读取相关状态或事件。 |
| `set_text` | `node,text` | 读回文本。 |
| `select_entry` | `node,index` | 回读列表选中。 |
| `select_entry_text` | `node,text` | 通过当前文本对应条目并回读索引。 |
| `set_entry_selected` | `node,index,selected` | 列表多选状态。 |
| `select_tree_entry` | `node,index,expectedText,expectedPath` | 同次条目读回选中，索引、文本和树路径须匹配。 |
| `set_tree_entry_expanded` | `node,index,expectedText,expectedPath,expanded` | 核对展开状态、子项。 |
| `set_checked` | `node,checked` | 读回 `checked`。 |
| `set_value` | `node,value` | 以读回范围和实际值确认。 |
| `move` | `direction,durationMs`，可选 `gait:"walk"/"run"` | 方向为 `left/right/up/down`。对角方向 `up_left/up_right/down_left/down_right` 和跑步按能力启用。检查位移与停稳。 |
| `stop_move` | `targetActionId` | 查原移动回执、松键和停稳。 |
| `stop_action` | `targetActionId` | 查原动作及实际完成/取消状态。 |
| `cast` | `slot`，零基 | 先读该技能槽；查施放事件和冷却变化。 |
| `cast_skill` | `skillId` | 核对当前绑定可唯一定位，按实际技能回读。 |
| `use_item_shortcut` | `slot,expectedItemId` | 快捷格身份及消耗、使用回执。 |
| `equip_inventory_item` | `slot,expectedItemId,expectedReinforcement,expectedRefinement`，可加 `expectedWornSlot` | 匹配来源格及目标装备位，同帧观察背包和穿戴。 |
| `unequip_weapon` | `expectedItemId,expectedReinforcement,expectedRefinement` | 读回武器位与主背包实际落格。 |
| `wear_inventory_item` | Agent API 1.2，`characterId,container,bagSlot,bagItemId,wornSlot,wornItemId` | 仅在声明该动作的实例使用。两端物品字段均必填，空格显式传 `null`。用状态查询独立确认结果。 |
| `abandon_dungeon` | `expectedRunId` | 同轮确认窗就绪。 |
| `confirm_abandon_dungeon` | `expectedRunId` | 同轮离场、回城和最终快照。 |
| `select_clear_card` | `expectedRunId,cardIndex`，牌号零基 | 用结算控件当前可选牌号，验证 ACK、确认牌号和资产。 |
| `return_to_town` | `expectedRunId` | 读同轮离场和回城。 |
| `retry_dungeon` | `expectedRunId` | 旧轮离场与同副本新轮就绪。 |
| `return_to_dungeon_selection` | `expectedRunId` | 旧轮离场和新选图场景。 |
| `select_dungeon` | `dungeonId,difficultyIndex` | 从当前候选选图并读回选择。 |
| `enter_selected_dungeon` | `dungeonId,difficultyIndex` | 读入场、新 `runId` 和房间就绪。 |
| `key` | `key` | 窗口消息路径，按实际游戏效果查验。 |
| `press_key` | `engineKeyIndex,durationMs` | 客户端输入投递和释放，核对游戏变化。 |
| `press_binding_chord` | `bindingIds` 两项、`durationMs`，可选 `leadFrames`（默认 0）和 `gait`（默认 `walk`，可选 `run`） | 依据当前绑定，分别核对前导帧和跑步能力。 |
| `press_binding` | `bindingId,durationMs` | 按执行时真实绑定投递，读按键效果。 |
| `select_character` | `name` | 实读名册，等同实例角色进城，再读状态。 |
| `return_to_character_selection` | `expectedCharacter` | 等选角就绪，旧角色面板失效。 |
| `set_hud_window_open` | `window,open` | 读实际窗口和开放状态。 |
| `close_xui_window` | `windowRef` | 使用实际存活引用，关闭后重新发现。 |
| `select_channel_tab` | `tabIndex` | 等当前频道页及行就绪。 |
| `select_channel_row` | `channelId` | 核对当前行的实际选择。 |
| `confirm_channel_switch` | `expectedChannelId` | 同实例确认目标频道与最终场景。 |
