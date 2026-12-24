---
name: game-client-driver
description: 用 game-driverctl 发现客户端或 Mock 实例，核对协议、能力和状态，独立复验单个动作。适用于原生 Driver 接入和实例诊断。
---

# 核对客户端读回

把工具包中的 `skills/game-client-driver` 整个目录复制到宿主的技能目录。模拟验证需要将同版 `driver-tools-windows-x64.zip` 和 `driver-mock-windows-x64.zip` 分别解压，保留工具包中 `contracts/`、`mock-contracts/` 和 `examples/` 的相对位置。

在工具解压目录执行 `.\game-driverctl.exe doctor --json` 和 `.\game-driverctl.exe sessions`。用 `version --json` 核对软件版本、API 和 `dnf_contracts` 代次。需要模拟验证时在独立窗口启动同一发行的 `driver-mock.exe`，记录新进程的 PID。信号花园走独立的 TCP 示例。

从用户指定的测试实例或本次启动的 Mock 取得进程号，写入 `$clientPid`。从 JSON 的 `result` 读取结果。用 `.\game-driverctl.exe --pid $clientPid ping` 记录 `instanceId`，用 `.\game-driverctl.exe --pid $clientPid info` 核对身份、构建和能力，再调用 `.\game-driverctl.exe --pid $clientPid snapshot`。有多个目标时逐一核对，连接或进程变更后重新发现。

对 DNF 实例，用 `biz capabilities <module>` 核对所需契约的当前绑定、维持的版本和适用范围。用 `biz query` 和 `biz act` 显式选择 `--contract-version`。独立目录只能作为静态参考。

仅对新启动的默认 Mock，可执行 `.\game-driverctl.exe --pid $clientPid run examples/mock-town.json`，再单独读取快照，确认 `scene` 为 `town` 且 `position.x` 为 10。明确区分模拟与实机结果。

实机操作以已获授权的目标和范围为准。对写入保留动作 ID 和 `operation`。超时用 `biz status` 查原单与最新状态。请求停止后查终态和输入释放，再继续相关写入。与 Runtime 或手动操作串行使用同一目标。报告使用的实例、能力、回执、独立读数和未覆盖项，省略账户与本地路径。
