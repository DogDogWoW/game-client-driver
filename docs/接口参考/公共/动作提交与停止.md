# 动作提交、幂等、停止与独立验收

| 方法 | 用法 |
| --- | --- |
| `act`、`action` | `action:{kind,...}`；直连请求带 `actionId`，CLI 可以生成。1.2 支持 `waitFor:"accepted"` 先取受理回执，具备能力时用外层 `supersedesActionId` 指向可替换的先前动作。 |
| `action.status` | `{"actionId":"原动作 ID"}`；用原实例和原动作查状态。 |

动作 ID 格式为 `<Unix 毫秒>:<UUID>`。每个新意图使用新 ID；只用原 ID 与相同载荷恢复同一意图。同 ID 异载荷报 `ACTION_CONFLICT`。丢失回执先恢复并查原 ID，无法确认原实例或历史时保留 `OUTCOME_UNKNOWN`，先读实际状态再决定新意图。按受理回执记录 `cursor`，`accepted` 是接收，`dispatched` 是投递，`observed` 是适配器观察到结果。业务完成另用同实例独立读回。

`stop_action` 的动作参数是 `targetActionId`，目标须可由同会话操作且适配器能安全结束在途动作。运行时可停止未开始的动作；执行中需适配器确认结束，持有输入时检查松键。写操作按目标串行，Framework Runtime 进行中的同目标写入需先完成。

示例先检查绑定与面板基线。使用 `biz act --save-operation operation.json` 保存已发起的操作后，可用末行查原单。操作记录含原会话恢复信息，留在本地。

```powershell
game-driverctl --pid 1234 biz describe action ui.set_panel_open --contract-version 1.0
game-driverctl --pid 1234 biz query ui.panel_state '{"panel":"inventory"}' --contract-version 1.0
game-driverctl --pid 1234 biz status @operation.json
```
