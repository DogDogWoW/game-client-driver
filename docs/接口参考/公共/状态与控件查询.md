# 状态、控件与面板查询

| 方法 | 参数和读回 |
| --- | --- |
| `snapshot` | `{}`，直接返回快照。 |
| `state` | `{}`，返回 `snapshot,cursor`，游标与该观察相关。 |
| `state.read` | `paths:[JSON Pointer]`，返回 `values,cursor`。协商了 `state.read.sample_age` 时可用 `includeSampleAge` 及 `requireFreshSample` 请求采样依据。 |
| `state.wait` | `match:{JSON Pointer:值}`，可加 `paths,timeoutMs`。所有条件在同份状态满足时返回 `matched:true`，超时时返回末次读数。 |
| `tree`、`ui.tree` | 省略 `parent` 枚举根，传已读节点 ID 枚举子控件。具备分页能力时使用 `entries:{offset,limit}`。 |
| `find`、`ui.find` | 用 `name,role,id,parent,visible,enabled,selected` 查询，可按已公布能力增加 `match,paths,entries`。按实际返回的节点 ID 执行下一步。 |
| `ui.wait` | 用同类选择器和 `timeoutMs` 等首个匹配节点；超时的 `node` 为 `null`。 |
| `ui.read` | `nodeId`，可加 `entries:{offset,limit}`、`paths`。读取当前控件、值、勾选、数值范围、面板/槽位引用或条目。 |
| `ui.read.batch` | `nodes:[单节点查询对象]`，各项独立返回结果或错误。 |
| `ui.wait_change` | `nodeId,path,before,timeoutMs`，检查 `changed,after`。路径针对该节点的查询结果。 |
| `panel.read` | `panel` 加可选 `slots,fields,match,page:{offset,limit}`，返回 `status,character,source,slots,cursor`；分页使用 `page.nextOffset`。 |
| `panels.read` | `panels:[面板查询]` 按请求顺序返回各项。若支持 `sameFrame:true`，要求同次兼容读取且角色归属一致。 |
| `panel.wait` | 使用查询条件加 `timeoutMs`，以 `match` 或 `matchSlots` 检查读数，检查 `matched` 和 `snapshot.cursor`。 |

```powershell
game-driverctl --pid 1234 state.read '{"paths":["/scene","/character"]}'
game-driverctl --pid 1234 panel.read '{"panel":"equipment","slots":["weapon"],"fields":["itemId","locked"]}'
game-driverctl --pid 1234 ui.read.batch '{"nodes":[{"nodeId":"NODE_FROM_TREE","entries":{"offset":0,"limit":4}}]}'
```

`not_loaded` 表示面板当前不可用。槽位以 `occupied`、`empty`、`unknown` 区分。字段的 `null` 表示当前读不到或不适用。原生控件关闭、切角、重建或重新连接到不同实例后，重新发现控件 ID。
