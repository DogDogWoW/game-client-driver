# 事件订阅、有限等待与恢复

| 入口 | 用法 |
| --- | --- |
| `events` | 传快照游标作 `cursor`，加 `kinds`、`categories`、`data`；返回筛选后的 `events,cursor`。 |
| `events.recent` | 1.2 读取近期有限事件，用作最后状态诊断。 |
| `events.subscribe` | 直接连接上创建订阅。1.2 用 `subscriptionId` 给订阅命名，并保存每条推送的 `eventSeq`。 |
| `events.unsubscribe` | 取消相应订阅，1.2 可选同一 `subscriptionId`。 |
| `wait` | `kind` 或 `kinds/categories` 加 `data,cursor,timeoutMs` 等有限时等待。1.2 可传至多八项的 `sequence`，按顺序匹配并读 `matched,events,cursor`。 |
| `watch` | CLI 长连接输出逐行事件。支持 `kinds,categories,data,cursor,limit`；保留自身的筛选条件和消费游标。 |

类型与分类取并集，`data` 在其上继续筛选。序号是实例范围的全局序号，筛选后的连续两条可相隔多号。手动操作会产生游戏事件，只有确知相关时才附 `actionId`。先记同实例基线和游标，提交动作后，用可用的 `actionId`、角色、轮次、访房或 `changeId` 核对结果。

运行时提供 `state.changed`、`action.accepted`、`action.started`、`action.dispatched`、`action.observed`、`action.rejected`、`action.failed`、`events.gap`、`ui.modal_opened` 和 `ui.modal_closed`。业务事件由匹配的适配器声明。

断线后保持原实例和命名订阅的最后消费游标，使用 `session.resume` 继续。缓存最多保留 1024 条、120 秒。遇到 `CURSOR_EXPIRED` 或旧实例更换，重新读取当前状态建立基线，并把丢失区间的瞬时事实记为未知。CLI 自动恢复仍以原动作和等待截止时间为准，超期可返回 `WAIT_INTERRUPTED`。操作日志开关不影响事件。

```powershell
game-driverctl --pid 1234 wait '{"kind":"scene.room_ready","cursor":105,"data":{"runId":7},"timeoutMs":5000}'
game-driverctl --pid 1234 watch '{"categories":["inventory"],"kinds":["skill.cast"],"limit":8}'
```
