# game-client-driver

**Game Client Driver** 让脚本和 AI Agent 从指定测试客户端读取场景、面板和物品数据，执行实例支持的操作，并在操作后重新查询结果。适合排查服务端改动是否正确反映到了客户端。

[下载 Windows x64 发行包](https://github.com/DogDogWoW/game-client-driver/releases/latest) · [独立运行 Mock](docs/快速开始.md) · [雾神接入](docs/版本适配/S9A5/接入指南.md) · [Agent 用例](docs/使用指南/服务端回归与智能体接入.md)

[文档导航](docs/文档导航.md) · [接口参考](docs/接口参考/公共接口.md) · [架构设计](docs/架构设计/整体架构.md) · [参与开发](docs/项目维护/贡献指南.md)

欢迎加入 [Discord 讨论群组](https://discord.gg/R3tbsfaBar)，交流使用经验、反馈问题和讨论开发。

## 快速开始

如果你要在服务端项目里管理多个回归步骤，建议从 [Framework 的快速开始](https://github.com/DogDogWoW/game-automation-framework/blob/master/docs/快速开始.md) 进入。它按项目下载 Driver，接入真实客户端时还能备份和恢复配置。只想检查一次客户端读数，或已有自己的测试脚本，可以直接使用下面的原生工具。

在 Windows x64 上下载同一版本的 [工具包](https://github.com/DogDogWoW/game-client-driver/releases/download/v1.0.0/driver-tools-windows-x64.zip) 和 [Mock 包](https://github.com/DogDogWoW/game-client-driver/releases/download/v1.0.0/driver-mock-windows-x64.zip)，按[预编译组件](docs/使用指南/预编译组件.md)校验后分别解压。直接使用发行包无需安装 Rust 或 Python。

在 Mock 解压目录打开 PowerShell 并运行 `.\driver-mock.exe`。保留这个窗口，在工具包的解压目录打开第二个窗口。

```powershell
.\game-driverctl.exe sessions
$mockPid = [int](Read-Host '输入本轮 Mock 的进程号')
.\game-driverctl.exe --pid $mockPid info
```

确认 `driver` 是 `mock`，且这是刚启动的默认实例。再运行工具包内的城镇用例。

```powershell
.\game-driverctl.exe --pid $mockPid run .\examples\mock-town.json
.\game-driverctl.exe --pid $mockPid snapshot
```

用例通过后，最后一次独立查询应返回 `scene=town`、`position.x=10`。在第一个窗口按 Ctrl+C 关闭 Mock。需要一条脚本跑完并清理实例时，见[快速开始](docs/快速开始.md)。

## 接入实际客户端

[雾神版本（S9A5）](docs/版本适配/S9A5/接入指南.md)使用带 GameNative（SPV1）宿主的 Windows x64 客户端测试副本。可由 [Framework 安装插件](https://github.com/DogDogWoW/game-automation-framework/blob/master/docs/版本适配/S9A5/接入指南.md)，也可下载[雾神插件包](https://github.com/DogDogWoW/game-client-driver/releases/download/v1.0.0/driver-s9a5-windows-x64.zip)自行配置。一个副本选择一种管理方式。

启动测试副本后，先用 `sessions` 找到目标，核对进程路径，再依次调用 `ping`、`info`、`state`。[只读验证](docs/版本适配/S9A5/只读验证.md)给出了命令和判断条件。正式插件的[实机验收](https://github.com/DogDogWoW/game-automation-framework/actions/runs/49781684519)覆盖初始化、协议和状态读取。角色数据及服务端持久化需要在具体用例中另行验证。

## 接入 Agent

工具包中的 [Skill](skills/game-client-driver/SKILL.md) 说明怎样选择实例、调用原生 CLI 和核对结果。将 `skills/game-client-driver` 整个目录放入宿主的技能目录，告诉 Agent 工具包路径与本次允许访问的实例。也可以直接让有本地命令权限的 Agent 阅读该文件。

> 只检查我指定的雾神测试副本。核对进程路径和实例身份，列出当前场景与可读能力。如果角色尚未加载，说明哪些检查需要进城后重试。不要执行游戏动作。

要让 Agent 通过 MCP 编排多步回归，见 [Framework 的 Agent 接入](https://github.com/DogDogWoW/game-automation-framework/blob/master/docs/使用指南/智能体接入.md)。

## 服务端回归示例

改动物品数据下发逻辑后，可以让脚本读取一个预先指定的栏位。先确认角色和面板已经加载，再比较栏位占用情况、物品 ID 与测试数据。空格、读数不可用、物品不符应分别报告。详细用例见[服务端回归与 Agent 接入](docs/使用指南/服务端回归与智能体接入.md)。

```mermaid
flowchart LR
    A["修改服务端代码"] --> B["部署测试版本"]
    B --> C["连接测试客户端"]
    C --> D["执行验证用例"]
    D --> E{"结果符合预期？"}
    E -->|是| F["完成验证"]
    E -->|否或无法判定| G["分析状态与执行记录"]
    G -->|定位代码问题| A
    G -->|重新确认环境| C
```

## 整体架构

自动化框架由三个独立仓库组成，分别负责客户端驱动、自动化执行和知识管理。

```mermaid
flowchart TB
    User["开发者 / AI Agent"] -->|命令行| CLI["game-driverctl"]
    User -->|命令行 / MCP| Runtime
    subgraph Framework["游戏自动化框架"]
        Planner["任务规划"] --> Runtime["任务执行与恢复"]
        Scenario["游戏场景与测试用例"] --> Runtime
    end
    subgraph Knowledge["自动化知识系统"]
        Search["知识检索"] --> Docs["接口文档与游戏知识"]
        Governance["版本管理与知识治理"] --> Docs
    end
    subgraph Driver["游戏客户端驱动 · 本仓库"]
        API["Agent API"] --> Adapter["客户端适配"]
    end
    CLI --> API
    Runtime -->|Agent API| API
    Runtime -.->|按需查询| Search
    Adapter --> Client["游戏客户端"]
    Adapter --> Mock["模拟客户端"]
    Client <-->|游戏通信| Server["待测游戏服务端"]
```

| 仓库 | 定位 | 主要职责 |
| --- | --- | --- |
| `game-client-driver` | 客户端驱动层 | 客户端控制、状态采集、事件、动作执行及版本适配 |
| [`game-automation-framework`](https://github.com/DogDogWoW/game-automation-framework) | 自动化执行层 | 测试场景、任务规划、流程编排、模型接入及 Agent 工具 |
| [`automation-knowledge-system`](https://github.com/DogDogWoW/automation-knowledge-system) | 知识管理层 | 游戏知识、接口资料、知识检索、纠错与版本治理 |

三个仓库可以独立开发和部署。Driver 可以通过[命令行工具](docs/使用指南/命令行工具.md)直接使用，无需安装自动化框架、知识系统或配置模型服务。

复杂流程可以由自动化框架调用 Driver 执行。知识系统为开发者和 Agent 提供相应版本的接口说明、游戏知识及操作条件。驱动与框架还可以从各自的 Git 提交[导出技术知识包](docs/测试与诊断/检查与知识导出.md)。

## Driver 内部架构

Driver 使用 Rust 实现，通过 Cargo Workspace 管理公共组件、版本适配器及开发工具。公共运行时负责通信、会话、事件和动作管理，各版本负责实现客户端的数据读取与操作逻辑。

```mermaid
flowchart TB
    CLI["game-driverctl<br/>命令行工具"] -->|Agent API| Runtime
    External["自动化框架 / 外部调用方"] -->|Agent API| Runtime
    subgraph Common["公共驱动层"]
        Runtime["automation-runtime<br/>通信、会话、动作与事件"] --> API["driver-api<br/>DriverV1 公共接口"]
        API -.-> Core["automation-core<br/>公共类型与协议模型"]
    end
    subgraph Game["游戏公共适配层"]
        Model["driver-dnf<br/>公共数据模型与动作定义"]
    end
    API --> Model
    subgraph Versions["客户端版本与模拟实现"]
        S9["driver-s9a5<br/>雾神版本"]
        S5["driver-s5a3<br/>轻装上阵版本"]
        Mock["driver-mock<br/>模拟客户端"]
    end
    Model --> S9
    Model --> S5
    Model --> Mock
    API --> Garden["driver-signal-garden<br/>信号花园"]
    subgraph Support["辅助组件"]
        Launch["quiet-launch<br/>进程与窗口管理"]
        Audio["quiet-audio<br/>音频会话管理"]
    end
    S9 -.-> Launch
    S9 -.-> Audio
    S5 -.-> Launch
    S5 -.-> Audio
    CLI -.-> Launch
```

实线表示运行时调用，虚线表示公共类型或辅助组件的使用关系。每个实例只调用自身装配的适配器。具体编译依赖及平台条件见[模块职责与依赖](docs/架构设计/模块职责.md)。

| 层级 | 模块 | 职责 |
| --- | --- | --- |
| 基础层 | `automation-core` | 公共数据类型、协议、事件及错误定义 |
| 接口层 | `driver-api` | DriverV1、能力声明及公共接口 |
| 运行时 | `automation-runtime` | 通信、会话、动作调度、事件订阅及恢复 |
| 游戏公共层 | `driver-dnf` | 不同客户端版本共享的数据结构与操作语义 |
| 版本适配层 | `driver-s9a5`、`driver-s5a3` | 对应版本的客户端实现 |
| 模拟与示例 | `driver-mock`、`driver-signal-garden` | 接口调试、自动化测试及其他游戏接入示例 |
| 命令行工具 | `game-driverctl` | 实例管理、接口调用及测试用例执行 |
| 辅助组件 | `quiet-launch`、`quiet-audio` | 进程启动、窗口和音频管理 |

详细设计见[整体架构](docs/架构设计/整体架构.md)、[分层规范](docs/架构设计/分层规范.md)、[请求与动作时序](docs/架构设计/请求与动作时序.md)和[多实例与版本隔离](docs/架构设计/多实例与版本隔离.md)。

## 当前支持版本

| 版本 | 名称 | 目标平台或接入方式 | 当前状态 |
| --- | --- | --- | --- |
| [S9A5](docs/版本适配/S9A5/接入指南.md) | 雾神版本 | Windows x64 | 主要维护版本，已完成[实机只读验证](docs/版本适配/S9A5/只读验证.md) |
| [S5A3](docs/版本适配/S5A3/接入指南.md) | 轻装上阵版本 | Windows x86 | 纳入 Release 构建，仅检查插件产物，未实机验证 |
| [Mock](docs/使用指南/模拟环境.md) | 模拟客户端 | Windows x64 | 用于接口调试及自动化测试 |
| [Signal Garden](docs/使用指南/信号花园.md) | 信号花园 | 本机 TCP | 独立游戏接入示例 |

## 多版本扩展与后续计划

不同版本在数据结构、界面布局和操作方式上存在差异，但大量基础能力可以复用。每个版本独立维护自己的实现、配置、接口清单和测试用例，共享公共运行时及游戏数据模型。

我们希望熟悉不同版本的开发者能在同一个仓库中持续补充各自维护的客户端版本。后续计划包括以下几项。

- 持续完善雾神版本的客户端接口及自动化测试覆盖。
- 支持更多客户端版本独立接入，完善公共能力复用和差异管理。
- 增加可重复执行的服务端回归测试用例。
- 改进 AI Agent 在开发、调试和验证过程中的使用体验。
- 逐步补充不同版本的接口支持及验证情况对照表。

开发者可以独立贡献一个版本、一组接口或一项测试用例，无需同时完成其他两个仓库的适配工作。

[横向扩展路线](docs/扩展开发/横向扩展路线.md) · [新版本接入](docs/扩展开发/新版本接入.md) · [不同版本实现对照](docs/扩展开发/不同版本实现对照.md) · [新游戏接入](docs/扩展开发/新游戏接入.md)

只维护某个版本时，按[编译与运行](docs/使用指南/编译与运行.md)选择对应模块。轻装上阵版本使用独立的 `driver-s5a3-windows-x86.zip`，请先确认所选 [Release](https://github.com/DogDogWoW/game-client-driver/releases) 包含该文件。首版 `v1.0.0` 不含此插件。

## 参与开发

欢迎提交问题、改进文档、补充测试用例及贡献新的客户端适配。提交代码前请阅读以下文档。

- [贡献指南](docs/项目维护/贡献指南.md)
- [开发约定](docs/项目维护/开发约定.md)
- [检查与知识导出](docs/测试与诊断/检查与知识导出.md)
- [安全报告](docs/项目维护/安全报告.md)

## 开源许可

本项目自有代码采用 [AGPL-3.0-only](LICENSE) 许可证。第三方依赖及相关材料遵循各自的许可协议，详见[第三方声明](docs/项目维护/第三方声明.md)。

本仓库不包含游戏客户端、宿主程序及游戏资源。请仅在有权使用的开发和测试环境中使用本项目。
