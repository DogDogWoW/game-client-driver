# Agent API 连接与协商

Windows 实例通过本机命名管道连接，Signal Garden 通过本机 TCP 连接。线上消息使用 UTF-8 JSON Lines，一行一条。客户端请求含 `requestId`、`method`、`params`；响应按相同 `requestId` 关联，有 `ok` 和 `result` 或 `error`。带 `eventSeq` 的事件可穿插在响应之间。连接前确认目标身份，调用时使用已协商并公布的能力和场景。

| 方法 | 主要入参与响应 |
| --- | --- |
| `session.open` | `apiVersions:[{"major":1,"minor":2}]`，可附可接受的旧版本。读取协商版本、`sessionId`、`resumeToken`、`instanceId`、游标及能力。 |
| `session.resume` | `sessionId,instanceId,resumeToken,cursor`，命名订阅可附 `subscriptionCursors`。恢复须访问原实例，返回新的可读游标及保留信息。 |
| `ping` | `{}`，返回 `instanceId`，用于核对响应来自哪个实例。 |
| `info` | `{}`，核对 `driver,build,identity,capabilities,actionCapabilities,uiReadCapabilities,eventCapabilities,panels,extensions`。扩展声明带 `name,version,params,result`。 |
| `extension` | `{"name":"已声明名称","args":{}}`，参数和结果按该扩展声明解释。写型扩展单独做后置读回。 |
| `logging.get` | `{}`，返回操作日志的 `enabled`。 |
| `logging.set` | `{"enabled":false}` 修改该实例的操作日志开关。实时事件继续独立提供。 |

Agent API 线上版本可协商 1.0、1.1、1.2，Rust `DriverV1` 的 API 版本是 1.1。区分游戏版本、Driver 版本、客户端构建和后端版本。1.2 的 `identity` 可包含 `gameId,gameVersion,driverId,driverVersion,backendId,backendVersion`。老实例可能缺少部分身份。

```jsonl
{"requestId":"open-1","method":"session.open","params":{"apiVersions":[{"major":1,"minor":2}]}}
{"requestId":"info-1","method":"info","params":{}}
```

业务状态绑定原实例。重新启动或收到 `INSTANCE_CHANGED` 后，重新发现、握手并取得新的节点、事件游标和观察基线。恢复凭据仅在调用方本地保管。
