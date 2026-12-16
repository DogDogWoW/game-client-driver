# Signal Garden 本机 TCP Driver

从进程输出取得实际回环端点，通过该 TCP 流发送 Agent API 1.2 JSON Lines。支持运行时会话、动作、状态和事件生命周期。对该目标使用 `session.open`、`info`，然后使用 `state` 或 `state.read` 观察 `/scene`、`/details/lamps`、`/details/complete`。它直接提供游戏状态。

```json
{"requestId":"read-1","method":"state.read","params":{"paths":["/details/lamps","/details/complete"]}}
```

唯一游戏动作 `signal_garden.set_lamp` 接受 `lamp:"amber"/"blue"/"green"` 与布尔 `lit`。用 `act` 提交并携带有效 `actionId`，然后重新读灯组。三灯全亮时 `complete:true`。动作回执的 `detail.transport:"direct"` 描述游戏内投递，`identity.backendId:"loopback-tcp"` 表示调用传输。CLI 的 `--endpoint` 使用本机命名管道，TCP 端点可直接使用 JSON Lines 客户端或 Framework 配套 Backend。
