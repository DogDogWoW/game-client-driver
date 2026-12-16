# game-client-driver

**Game Client Driver（游戏客户端自动化驱动）** 为脚本和 AI Agent 提供统一的客户端控制与状态查询接口，用于游戏服务端开发过程中的自动化回归测试。

[快速开始](docs/快速开始.md) · [文档导航](docs/文档导航.md) · [接口参考](docs/接口参考/公共接口.md) · [架构设计](docs/架构设计/整体架构.md) · [参与开发](docs/项目维护/贡献指南.md)

欢迎加入 [Discord 讨论群组](https://discord.gg/R3tbsfaBar)，交流使用经验、反馈问题和讨论开发。

## 项目背景

在游戏服务端的开发过程中，大量功能需要配合实际客户端进行验证。

修改背包、装备、技能或副本相关逻辑后，开发者通常需要重新进入游戏，准备测试环境，执行相应操作，再检查客户端表现是否符合预期。随着功能逐渐完善，需要重复验证的内容越来越多，仅靠手工测试很难持续覆盖已有功能。

我们在开发过程中一直缺少一套能把客户端操作、测试流程、状态检查和结果记录串起来的自动化框架。因此，我们开始将这些重复操作整理成可重跑的测试用例，同时让 AI Agent 能直接操作客户端、观察运行状态并验证代码修改的结果。

**Game Client Driver 是这套自动化框架的客户端驱动层，负责执行客户端操作并提供实际运行状态。**

## 主要功能

- **客户端控制**　发现、启动、连接和关闭指定实例，调用按键、鼠标、界面交互及游戏内操作接口。
- **游戏状态读取**　读取角色、地图场景、背包、装备、技能和界面控件等结构化数据。
- **自动化测试**　通过 JSON 描述测试步骤、参数、等待条件和断言，重复执行相同的验证流程。
- **事件与动作回执**　订阅事件、等待状态变化、查询动作结果，并在断线后恢复仍有效的会话。
- **AI Agent 接入**　具备本地工具调用能力的 Agent 可以通过命令行工具或 Agent API 操作客户端并读取执行结果。
- **多版本与多实例支持**　各版本独立适配，共用公共接口和运行时。每个实例分别维护会话、状态、事件和动作记录。

具体功能以目标实例公布的能力和当前场景为准。

## 使用场景

### 游戏服务端回归测试

以背包系统为例。修改服务端的物品数据下发逻辑后，可以用同一份测试数据和相同的初始条件重复执行以下检查。

| 步骤 | 验证内容 |
| --- | --- |
| 连接客户端 | 确认目标实例、客户端版本及可用能力 |
| 检查测试环境 | 核对当前角色、场景和背包加载状态 |
| 读取物品数据 | 获取指定栏位的占用状态、物品 ID 和所需属性 |
| 执行断言 | 将实际读数与预期结果比较，区分空栏位、物品不符和数据不可读 |
| 记录结果 | 保留失败步骤、预期值、实际读数和相关事件，供开发者排查 |

客户端读数用于验证游戏内的实际表现。涉及数据库持久化或服务端内部状态时，还需要在服务端单独核对。具体检查步骤见[服务端回归与 Agent 接入](docs/使用指南/服务端回归与智能体接入.md)。

### AI Agent 辅助开发

在具备本地命令执行能力的开发环境中，可以让 AI Agent 在完成代码修改后，调用 Driver 对修改结果进行验证。

> 检查本次背包数据同步逻辑的修改是否生效。连接指定的测试客户端，读取测试角色的背包数据，核对指定栏位的物品信息。如果验证失败，提供实际读数和失败原因。

Agent 可以根据当前实例提供的能力组织查询、操作和结果检查。下图展示从修改代码到回归验证的开发流程。开发者或部署工具负责更新测试环境，Driver 负责客户端侧的操作与读取。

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

验证过的流程可以保存为[固定测试用例](crates/game-driverctl/examples/mock-town.json)，供后续开发和回归测试复用。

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
| `game-automation-framework` | 自动化执行层 | 测试场景、任务规划、流程编排、模型接入及 Agent 工具 |
| `automation-knowledge-system` | 知识管理层 | 游戏知识、接口资料、知识检索、纠错与版本治理 |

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
| [S5A3](docs/版本适配/S5A3/接入指南.md) | 轻装上阵版本 | Windows x86 | 保留完整适配源码，本次未验证 |
| [Mock](docs/使用指南/模拟环境.md) | 模拟客户端 | Windows x64 | 用于接口调试及自动化测试 |
| [Signal Garden](docs/使用指南/信号花园.md) | 信号花园 | 本机 TCP | 独立游戏接入示例 |

雾神版本的实机验证覆盖客户端初始化、实例发现、版本匹配、能力声明及状态读取。本次未执行实机业务动作。轻装上阵版本保留现有适配实现及相关资料，本次未编译、测试或部署。

## 快速开始

### 开发环境

- Windows x64、Rust MSVC 工具链、Visual Studio C++ 构建工具和 Windows SDK
- PowerShell 7
- Python 3.11 及以上版本，用于开发检查和知识导出

### 编译

在仓库根目录执行以下命令，构建命令行工具和模拟客户端。

```powershell
cargo build --locked -p game-driverctl -p driver-mock
```

需要接入雾神版本时，再单独构建对应的 Driver。

```powershell
cargo build --locked -p driver-s9a5
```

### 运行模拟客户端

首次使用建议通过 Mock 熟悉接口，无需准备游戏客户端、游戏服务端或模型服务。

在第一个 PowerShell 窗口启动 Mock，并保持窗口打开。

```powershell
cargo run --locked -p driver-mock
```

在第二个 PowerShell 窗口进入同一仓库根目录。使用相同的构建目录，列出当前实例。

```powershell
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
$cli = (Resolve-Path (Join-Path $target 'debug/game-driverctl.exe')).Path
& $cli sessions
Get-Process -Name driver-mock | Select-Object Id, StartTime
```

根据启动时间和端点末尾的进程号选择刚启动的 Mock。以下命令先核对目标和初始场景，再运行[城镇用例](crates/game-driverctl/examples/mock-town.json)。

```powershell
$mockPid = [int](Read-Host '输入新启动的 Mock 进程 ID')
$info = (& $cli --pid $mockPid info | ConvertFrom-Json).result
if ($info.driver -ne 'mock') { throw '目标不是默认 Mock' }
$state = (& $cli --pid $mockPid state | ConvertFrom-Json).result
if ($state.snapshot.scene -ne 'character_select') { throw '请使用新启动的 Mock' }
& $cli --pid $mockPid run crates/game-driverctl/examples/mock-town.json
if ($LASTEXITCODE) { throw '用例执行失败' }
& $cli --pid $mockPid snapshot
```

最终快照应显示 `scene` 为 `town`、`position.x` 为 `10`。在第一个窗口按 Ctrl+C 结束本次 Mock。需要自动启动、验证和清理的单窗口脚本，见[快速开始](docs/快速开始.md)。

### 接入实际客户端

使用与 Driver 匹配的客户端及配套宿主，在独立测试环境中按对应版本的文档配置。

- [雾神版本接入指南](docs/版本适配/S9A5/接入指南.md)
- [轻装上阵版本接入指南（未验证）](docs/版本适配/S5A3/接入指南.md)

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

## 参与开发

欢迎提交问题、改进文档、补充测试用例及贡献新的客户端适配。提交代码前请阅读以下文档。

- [贡献指南](docs/项目维护/贡献指南.md)
- [开发约定](docs/项目维护/开发约定.md)
- [检查与知识导出](docs/测试与诊断/检查与知识导出.md)
- [安全报告](docs/项目维护/安全报告.md)

## 开源许可

本项目自有代码采用 [AGPL-3.0-only](LICENSE) 许可证。第三方依赖及相关材料遵循各自的许可协议，详见[第三方声明](docs/项目维护/第三方声明.md)。

本仓库不包含游戏客户端、宿主程序及游戏资源。请仅在有权使用的开发和测试环境中使用本项目。
