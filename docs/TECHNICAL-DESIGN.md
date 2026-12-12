# deamon-watch 技术设计方案

实现说明（dw 1.0.0）：DeploymentLease 使用固定 `/tmp` 系统域锁（Linux 按 PID namespace 区分容器），不随 `--root`、`DW_ROOT` 或用户改变；RootLease 为选定目录内的 `manager.lock`，ProjectLease 为项目的 `project.lock`。客户端先通过固定只读发现套接字核验内核对端 PID／UID，取得实际部署目录；域锁文件内容不作为可信路由。前台 exec 交接继承三把锁，普通业务与工具均不继承。必要声明清理失败写入 `pending_cleanups` 和安全阻塞，只有显式 `recovery retry-cleanup` 成功才解除；执行器消失不能替代清理成功。逐项验收见 [PRD-ACCEPTANCE.md](PRD-ACCEPTANCE.md)。

文档版本：0.8<br>
状态：Rust 实现语言已确认；技术设计草案，供评审<br>
日期：2026-12-09<br>
需求基线：[PRD 1.6](PRD.md)

本方案覆盖首版全部 14 个功能域与 A01—A78 验收要求。已确认使用 Rust 实现，采用单二进制、每台机器或每个独立容器一个驻留管理器；该管理器管理一个项目，项目可包含多个服务、分组和合并后的 YAML。CLI/TUI 可以多个，前后台两种服务适配器、任务和工具终端均独立于客户端连接。`dw start` 后台启动，`dw run` 前台常驻，两者共用唯一管理权和业务控制规则。业务方可继续提供 Python、shell 或其他可执行程序，通过声明命令接入。本文维护设计契约，实现进度与验证记录见 [IMPLEMENTATION.md](IMPLEMENTATION.md)。

dw 保持通用，不引入 NRC 的服务名称、日志格式或业务判据；这些差异由 YAML、已有管理脚本和声明检查承接。建议新建 dw 控制核心，按组件借鉴 PC，而非直接扩展其 ProjectRunner 来承载不同的持久控制和后台接管语义。

## 1. 设计结论

| 决策 | 首版方案 | 选择依据 |
|---|---|---|
| 语言与交付 | Rust，单个 `dw` 可执行文件；目标平台 Linux/macOS，amd64/arm64 | 已确认的语言选择；用类型与所有权表达控制状态及资源归属，CPU 架构组合在发布验收中确认 |
| 实例范围 | 每台机器或每个独立容器最多一个驻留管理器；当前管理一个项目 | 固定部署域锁阻止通过用户、项目、配置或状态目录绕过；项目锁另保护本地状态 |
| 启动方式 | `dw start` 脱离终端；`dw run` 本进程前台常驻 | 共用启动核心，适配交互使用、容器主进程及系统服务托管；多客户端不持有管理权 |
| 变更协调 | 项目协调器是领域状态唯一写入者；业务执行异步 | 将并发 start、stop、restart、恢复和维护放入同一套准入规则 |
| 本地通信 | HTTP/JSON over Unix domain socket；读取与控制入口分开 | 同一客户端 SDK 服务 TUI/CLI，不默认开放 TCP；输出流不占用控制连接 |
| 持久状态 | 本地 `state.json` 完整快照，单写入者、临时文件同步后原子替换 | 不使用 SQLite 或其他数据库；关键控制记录一次保存，日志与输出独立限额 |
| 业务管理 | `foreground` 与 `daemon` 两种适配器 | 前台直接托管；后台通过声明脚本操作并独立确认真实业务实例 |
| 脚本契约 | 推荐 `dw-script-v2` 三字段响应；兼容 v1 及传统动作退出码模式 | 明确实例身份、动作结果、实际后置状态与清理；不自动猜测协议或仅凭退出码认定启停完成 |
| 命令与进程 | Tokio 进程执行；明确解释器/可执行文件、argv、目录、环境；有限命令与长期实例分别执行 | Python/shell 均作为外部进程；不将启动脚本 PID 当作后台业务 PID，不把长期命令作为有限任务等待结束 |
| 交互 | 管理器拥有工具 PTY、终端解析状态和有界回滚 | 无前端时仍排空输出，多客户端不会各自向工具重复回复终端查询 |
| 界面 | clap CLI；Ratatui/crossterm TUI；共用协议客户端 | 借鉴 PC 的列表、内容区、键盘与终端交互；业务决策留在管理器 |
| 配置 | 保留字段存在性的 YAML 节点合并，生成不可变运行快照 | 显式 false、0、空列表可正确覆盖；不复制 PC 的零值合并语义 |

使用 Rust stable 工具链，在进入实现时固定工具链与 Cargo.lock，不自动跟随最新依赖。核心选型为 Tokio、[clap](https://docs.rs/clap/latest/clap/)、Ratatui/crossterm、portable-pty、[Serde](https://docs.rs/serde/latest/serde/) 与 serde_json；YAML 解析候选为 [yaml-rust2](https://docs.rs/yaml-rust2/latest/yaml_rust2/)，必须验证节点存在性、重复键拒绝及来源位置，不以直接反序列化覆盖第 5 节契约。终端解释器单独选型，不能用 TUI 控件代替。

状态文件 IO 放在专用写入线程，客户端读取协调器快照；只有完整快照持久提交确认后，才放行业务副作用。不引入 WAL 或依赖事件日志回放的自制存储引擎。完整写入、原子替换、同步失败与损坏接续规则见第 6 节。

v0.4 已改用本地文件存储并补齐 [业务脚本接入协议](SCRIPT-PROTOCOL.md)。v0.5 按 PRD 1.3 将唯一管理权提升为机器/容器级，补齐双启动入口、重复启动、发现权限及保留启动模式的配置交接。历史保留 [v0.5](archive/TECHNICAL-DESIGN-v0.5.md)、[v0.1](archive/TECHNICAL-DESIGN-v0.1.md)、[v0.2](archive/TECHNICAL-DESIGN-v0.2.md)、[v0.3](archive/TECHNICAL-DESIGN-v0.3.md)、[v0.4](archive/TECHNICAL-DESIGN-v0.4.md)，此前审阅见 [v0.2 整体审阅记录](TECHNICAL-REVIEW-v0.2.md)。

重点模块在 [详细设计索引 v0.3](design/README.md) 中展开为七份文档，补充资源所有权、状态转换、接口契约、失败处理与验收场景；以本 v0.7 为架构基线。

v0.6 精简业务脚本响应为 `ret_code/message/pid`，由 dw 补齐 OS 身份和内部调用关联，新增每秒主进程 CPU、RSS 与运行时长观测；v1 请求/响应与成员管理继续兼容。

v0.9 按脚本接入的实际需要承接两项契约：依赖的第三种耦合 `after`（§8.2.1，只排先后、不传递失败、不要求范围外前置存活、不阻塞独立恢复）；分组阶段与启动并发上限（§8.2.2，`groups.<g>.after` 使组间串行、组内并行，`limits.max_parallel_starts` 约束同一调度批次的并发命令数）。追踪矩阵扩展到 A78。

v0.8 按 PRD 1.6 承接六项新契约：启动动作结果与实例存活的裁决（§7.1.1，`alive_overrides_command` 三取值与核验顺序）；卡死检查的任务占用互斥与处置职责边界（§9.1、§9.1.1）；维护命令运行时目标来源与逐目标执行（§8.1、§8.1.1，`targets_from` 与 `continue_on_failure`）；前后置步骤下沉到命令级并废弃服务级集合（§5.2.1，`CommandSpec` 四字段、只读命令禁止声明、单层展开）；目标展开保留声明与传入顺序（§8.1）。追踪矩阵与验收分组扩展到 A76。

v0.7 按 PRD 1.5 承接四项新契约：实例定位引入可选附加身份证据（§7.3 PID 文件判定表与跨启动代际处理）；恢复时间语义引入 `stable_reset` 与可选 `backoff`，明确生效时点与持久提交位置（§6.4、§9.2）；前置与清理动作注入操作来源与已用恢复次数（§5.2，协议见 SCRIPT-PROTOCOL 0.4）；管理器诊断日志有界轮转（§13.4）。退出范围支持分组与“全部后台服务”表达并冻结展开结果（§10.3、§11.2），追踪矩阵与故障窗口扩展到 A70。

## 2. PC 实现依据与采用边界

源码基线固定为本地 PC 提交 `190d0262d156e3727206cbacce38c03adf409450`。此前 [发布审阅](PC-RELEASE-AUDIT.md) 覆盖截至 2026-12-03 的 73 条公开 Release、79 个 tag；其中旧 PRD 映射只作历史依据，需求以 1.5 为准。PC 引用为源码静态对照，不把未执行的测试或源码风险推断写成已复现问题。

| PC 入口与证据 | dw 可借鉴 | dw 的独立设计 |
|---|---|---|
| [后台启动与等待入口](/Users/zhouyuan/Develop/github/process-compose/src/cmd/project_runner_unix.go:14) | 脱离终端、启动父命令有界等待 | 握手还需核对项目、运行标识、启动 nonce 和初始状态 |
| [UDS 服务端](/Users/zhouyuan/Develop/github/process-compose/src/api/server.go:17)、[UDS 客户端](/Users/zhouyuan/Develop/github/process-compose/src/client/client.go:50) | 同一 HTTP 客户端使用本地 socket | 不因连接失败就删除入口；增加项目锁、归属检查与真正的服务端只读能力 |
| [停止请求记录](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:508)、[启动前停止检查](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:1096) | 停止优先、取消后不迟到启动 | 所有变更走统一协调器，并绑定持久意图版本 |
| [普通启动入口](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:699)、[旧实例移除保护](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:687) | 实例代际检查 | 将检查与目标占用作为一次准入，不依赖各方法分别加锁 |
| [daemon launched 判断](/Users/zhouyuan/Develop/github/process-compose/src/app/daemon.go:27)、[自定义停止](/Users/zhouyuan/Develop/github/process-compose/src/app/process.go:616) | 管理命令与长驻业务区别 | 不用脚本成功码代替业务存活或已停止，重新设计实例识别协议 |
| [重启调度](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:1016)、[分组重启](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:937) | 去重与依赖遍历的组织方式 | 停止未确认时不启动；普通顺序与强依赖失败组分别处理 |
| [内存实例状态传递](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:449) | 实例替换时携带必要记录 | 意图、预算、操作抑制必须跨管理器运行持久化 |
| [Unix 命令进程组](/Users/zhouyuan/Develop/github/process-compose/src/command/stopper_unix.go:15)、[PTY 包装](/Users/zhouyuan/Develop/github/process-compose/src/command/command_wrapper_pty.go:22) | 进程组与 PTY 基础机制 | 身份核查、任务清理、进程退出与输出排空分别确认 |
| [探针生命周期](/Users/zhouyuan/Develop/github/process-compose/src/health/health_checks.go:62)、[结果回调](/Users/zhouyuan/Develop/github/process-compose/src/health/health_checks.go:93) | 延迟启动取消与检查代际保护 | 自行实现存活/卡死/未知及成功、失败阈值；无业务 ready 状态 |
| [配置加载](/Users/zhouyuan/Develop/github/process-compose/src/loader/loader.go:24)、[合并](/Users/zhouyuan/Develop/github/process-compose/src/loader/merger.go:155) | 加载、变换、校验分阶段 | 不采用列表追加和零值忽略；环境插值不在整段 YAML 文本上执行 |
| [PTY 持续排空](/Users/zhouyuan/Develop/github/process-compose/src/tui/terminal-view.go:271)、[终端查询回复](/Users/zhouyuan/Develop/github/process-compose/src/tui/ansi_terminal.go:1069) | 终端状态、转义与键盘处理 | 读取和终端模型移到驻留管理器，不由 TUI 生命周期拥有 |
| [日志历史与订阅衔接](/Users/zhouyuan/Develop/github/process-compose/src/pclog/process_log_buffer.go:158)、[日志流](/Users/zhouyuan/Develop/github/process-compose/src/api/ws_api.go:61) | 原子取得历史与订阅、历史/实时队列分离 | 增加字节限额、独立订阅标识和客户端可见的缺口 |
| [PC read-only 使用处](/Users/zhouyuan/Develop/github/process-compose/src/tui/view.go:599)、[Token 中间件](/Users/zhouyuan/Develop/github/process-compose/src/api/routes.go:16) | 本地设置与认证入口的组织 | 偏好不可写不等于控制只读；每个请求都执行能力检查 |
| [Rust client 的协议生成](/Users/zhouyuan/Develop/github/process-compose/crates/client/src/lib.rs:42)、[外部命令封装](/Users/zhouyuan/Develop/github/process-compose/crates/client/src/cli/exec.rs:13) | 协议类型与客户端封装分层 | 该组件调用 Go 服务/二进制，生成器排除 101 升级端点；不能直接承担 dw 控制核心、PTY 或重连协议 |

PC 的 [`is_foreground`](/Users/zhouyuan/Develop/github/process-compose/www/docs/launcher.md:317) 用于手动占用终端的程序，其含义不能直接映射到 dw 的长期前台业务托管。dw 的 `foreground` 是业务实例的启动模式，交互程序进入独立 `ToolTask`。PC 的 Go 代码提供行为、算法和回归场景参考，不作为 Rust 的直接依赖；如将其算法或代码翻译为 Rust，应记录来源提交、保留许可证及归属信息，不引入 PC 的项目控制对象。

## 3. 总体结构

```mermaid
flowchart TB
  CLI[CLI] --> SDK[共用本地客户端]
  TUI[TUI 与工具视图] --> SDK
  SDK --> API[UDS 读取入口与控制入口]
  API --> AUTH[身份与能力校验]
  AUTH --> COORD[项目协调器]
  AUTH --> VIEW[只读状态快照]
  COORD --> STORE[持久状态写入器]
  STORE --> STATE[(本地 state.json 快照)]
  COORD --> PLAN[操作与依赖计划]
  PLAN --> EXEC[有界异步执行器]
  EXEC --> FG[前台适配器]
  EXEC --> BG[后台脚本适配器]
  EXEC --> TOOL[工具任务与 PTY]
  FG --> BIZ[业务实例]
  BG --> BIZ
  PROBE[只读检查调度器] --> BIZ
  PROBE --> COORD
  FG --> COORD
  BG --> COORD
  TOOL --> TERM[终端状态与有界输出]
  BIZ --> LOG[日志读取与有界缓存]
  COORD --> VIEW
  LOG --> API
  TERM --> API
```

### 3.1 模块职责

首版采用一个 Cargo package、一个公开 dw 二进制和内部模块，不为每个职责立即建立独立 crate。以下边界只定义设计，不创建目录。PC 的控制、配置、协议、客户端和展示分离可参考；其 ProjectRunner 的共享映射及局部锁不迁成一个巨大的 `Arc<Mutex<ProjectRunner>>`。

| 模块 | 职责 | 不承担的职责 |
|---|---|---|
| `domain` | ID 新类型、状态/原因枚举、准入判定、依赖计划、恢复预算和状态归约 | 不依赖 Tokio、文件格式、HTTP、PTY 或 TUI，不执行 IO |
| `config` | 原始 YAML、来源与覆盖、严格校验，生成领域配置 | 不启动业务，不修改全局环境 |
| `application` | coordinator、操作推进、检查调度、会话策略、接续与退出交接 | 不持有 UI 对象，不直接调用平台系统调用 |
| `ports` | 存储、平台身份/信号、执行、时钟等窄边界契约与结果类型 | 不建设任意插件或通用工作流框架 |
| `adapters::store` | 完整状态文件提交、版本校验、迁移、备份及结果回执 | 不执行脚本，不存无界原始输出，不从事件日志重放业务 |
| `adapters::process` | Unix 进程、gate runner、foreground/daemon、等待与清理 | 不自行决定重试预算或越过执行许可 |
| `adapters::check` | 有界 exec/HTTP 检查，将原始结果转换为观测 | 不直接停止或重启服务 |
| `adapters::output/terminal` | 日志读取、唯一终端所有者、屏幕与输入、订阅限额 | 不把客户端存在作为读取和解析条件 |
| `protocol` | 分开的本地 API、脚本协议及流帧 DTO，带版本并显式映射领域对象 | 不暴露内部持久格式，不持有服务端执行句柄 |
| `api` | UDS、身份与能力、请求校验和流传输 | 不在 HTTP handler 内运行业务生命周期 |
| `client` | 协议、传输、能力隔离、结果查询、两类等待 | 不引用服务端 coordinator/store/process 实现 |
| `cli/tui` | 参数或用户输入、选择、展示和确认，共用 client | 不本地执行服务动作，不持有权威业务状态 |
| `bootstrap/supervisor` | 装配具体适配器、唯一管理权、任务监督、启动/退出顺序 | 不把普通请求错误升级为整体退出 |

依赖由外向内：bootstrap 装配全部模块；api、config、adapter 依赖 application/ports/domain；application 仅依赖 domain 与边界契约；cli/tui 仅通过 client/protocol 访问管理器。API DTO、脚本协议 DTO 与状态文件记录分别转换为领域对象，新增 HTTP 字段不能直接改变持久状态结构。目录名称不能代替依赖约束，进入实现后通过可见性与模块接口检查该边界。

| Rust 表达方式 | 在 dw 中的用途 |
|---|---|
| newtype 与私有构造 | 区分 ServiceId、ServiceUid、InstanceId、OperationId、RunId；StartPermit 只能由 coordinator 产生，不能用可互换字符串当执行凭据 |
| enum 与穷尽匹配 | Driver 固定 Foreground/Daemon；区分 liveness、操作阶段、取消原因与清理状态，避免互相矛盾的 bool 组合 |
| 小 trait/明确句柄 | 只用于 OS、存储、时钟和执行等可替换边界；固定的两种 driver 优先 enum 分派，不为每个对象添加 dyn trait |
| 纯领域决策＋外部执行 | 决策产生下一状态及待执行效果描述，adapter 完成效果后回传事实；检查本身不能直接处置业务 |
| Result 与分类错误 | 领域拒绝、IO 故障、业务失败和结果未知分别建模，边界保留错误链；用户/业务错误不用 panic 表达 |

类型只能约束对象构造与进程内调用，不能证明 PID 未复用、外部动作已经结束或许可仍有效；执行许可依然检查 run、版本、目标与截止时间。避免复杂泛型状态组合覆盖整个项目，把跨运行的不确定性保留为显式运行时状态。

### 3.2 并发原则

一个项目协调器串行接受领域事件，统一修改服务控制状态、目标占用与操作进度。文件系统持久化交给单独写入器，外部执行交给有界工作池；待持久提交完成后才准许产生业务副作用。提交期间目标保持占用，不能让后续 start 看到暂时空缺。

管理器对查询发布不可变快照。UI 刷新不持有执行锁，慢脚本、检查与日志发送均不占用协调器线程。存储提交过慢时可明确拒绝新变更或返回结果待查询；不能先返回受理成功再丢弃未保存的请求。健康负载下的受理目标仍为 1 秒，异常磁盘或不可用状态必须报告原因。

待提交领域变更先作为带版本的候选记录保留占用，提交成功再发布为已受理状态并执行副作用；确认未提交时撤销候选，提交未知时保持受限，不能留下“内存成功、文件未保存”的已受理操作。高频只读观测在内存更新，按策略汇总保存；会驱动变更的观测依据随操作准入保存。重启后所有旧观测均重新核实，不用降低持久控制可靠性的方式换取刷新速度。

停止与取消使用独立控制消息额度，不排在大量日志或普通启动任务之后。进程执行资源、检查资源、控制请求和输出发送分别设限，不使用一个全局容量把所有功能一起堵住。

### 3.3 Rust 执行边界

协调器以单个 Tokio 任务持有可变领域状态，使用有界消息通道接收命令与结果；不能在处理一次事件时等待外部脚本或磁盘提交。独立执行任务发送带代际的结果，提交回执也作为事件返回。不可变查询快照可共享，避免把整个项目包进一个跨 await 持有的全局锁。

进程执行器拥有 Child、管道和唯一退出等待者，取消通过显式控制消息推进停止与清理；客户端 Future 结束不丢弃执行器，不把 abort 当作业务停止。枚举与专用 ID 类型表达状态和归属，但旧实例、持久化与外部副作用仍按运行时证据核实。

状态文件写入与长期阻塞 PTY IO 各使用专用线程及有界通道；短暂阻塞工作才考虑 spawn_blocking，且其开始后不能依赖 abort 终止。PTY 适配器需要验证在工具退出或强停后的读写唤醒/结束方式；不能关闭一个克隆句柄就假定其他阻塞调用已返回。若清理不能完成，保持受限及身份记录，不能无限扩充阻塞线程掩盖问题。[Tokio 阻塞任务说明](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html)

### 3.4 消息类别与任务监督

资源所有者独占可变句柄，通过消息交互，采用 Tokio 的专用任务管理资源模式。[Tokio 消息传递说明](https://tokio.rs/tokio/tutorial/channels)

| 消息 | 机制与满载规则 |
|---|---|
| 用户控制命令 | 有界 mpsc；受理前容量检查，停止/取消有预留额度，其他正常命令与回执仍获得公平调度 |
| 持久提交、步骤完成与异常退出 | 不可丢的完成通道；按已登记工作预留回执容量，未处理完成项占用原额度，不能忽略 try_send 失败 |
| 一次请求的等待者 | oneshot 只传通知，接收者消失不取消已受理工作；结果仍保存在操作记录中 |
| UI 当前状态 | `watch<Arc<Snapshot>>` 提供最新状态，允许合并中间绘制；历史变化另查事件，不用 watch 承载预算或终态事件 |
| 日志、屏幕增量 | 独立订阅与额度，允许丢弃的范围按第 12—13 节定义；不与控制回执共享队列 |

Tokio watch 只保留最新值；mpsc 的容量要与工作准入额度一起设计，不能用同一个通道承担全部可靠性语义。[Tokio 同步原语](https://docs.rs/tokio/latest/tokio/sync/index.html)

supervisor 持有任务注册表及 JoinHandle/JoinSet，持续收集返回值、JoinError、线程退出和通道关闭。coordinator 或写线程失效时，立即停止新的执行许可，保留诊断和已知执行者；无法安全维持时明确异常退出，交给下一运行核实，不能空状态重建后继续执行。执行器失效时相关目标保留 execution_unknown；输出/检查组件失效单独降级，不能伪报服务死亡。正常结束的 reader、任务和连接应注销并回收额度。

操作取消、客户端断线、工具结束与 manager 的最终运行时关闭使用不同取消域。先处理领域取消/清理，再 join 工作；正常退出失败时不取消根 supervisor/API。JoinSet 的析构会 abort 其任务，因此不能用 drop 集合表达“已清理”，有副作用的执行器不得无记录 detach。[JoinSet 文档](https://docs.rs/tokio/latest/tokio/task/struct.JoinSet.html)、[Tokio 退出流程](https://tokio.rs/tokio/topics/shutdown)

IO 任务持有增量解码器、完整帧缓冲及写入偏移。select! 或超时结束一个分支时，不重新创建会丢失部分读写进度的操作；取消请求必须返回执行器继续收尾。协调器处理每批消息有工作量上限，大配置解析/计划计算在固定快照上异步完成，再核对版本，不能让纯 CPU 工作阻塞停止消息。[Tokio 取消安全说明](https://docs.rs/tokio/latest/tokio/macro.select.html#cancellation-safety)

## 4. 核心对象与状态

| 对象 | 主要字段 | 持久性 |
|---|---|---|
| `ProjectConfig` | schema 版本、project_id、服务定义、环境来源、config_revision | 有效快照和来源清单持久化；敏感值受保护 |
| `DeploymentIdentity / DeploymentLease` | 固定 deployment_id、machine/container 范围、稳定 manager.lock 句柄 | 标识用于归属；唯一权来自持有 OS 排他锁，不能由文件内容授予 |
| `ManagerRun` | run_id、deployment_id、launch_mode、配置标识、OS 出生身份、启动 nonce、开始/结束原因、退出操作 | 每次真实激活建立新记录；受控 exec 可保持 PID，但必须更换 run_id |
| `ServiceControl` | service_id、service_uid、管理范围、期望运行/停止、当前配置引用、intent_revision | 跨运行保留；不从 YAML 默认值覆盖人工意图，移除后重用 ID 不继承旧实例状态 |
| `ServiceInstance` | instance_id、代际、模式、OS 身份、启动来源、预期结束原因 | 身份和历史持久化；当前存活必须重新观测 |
| `Suppression/SafetyBlock` | 唯一 ID、来源类型、root_operation_id、派生步骤、目标、原因、解除条件 | 控制抑制与未清理事实分开；按来源/目标解除，不用一个 pause 布尔量 |
| `RecoveryBudget` | budget_epoch、limit、used、reserved、next_allowed_ms | 计数与预留均持久化 |
| `Operation` | operation_id、request_id、固定目标、来源、配置快照、操作组、阶段与结果 | 受理前保存，重连按标识查询 |
| `Step/Executor` | step_id、argv 摘要、身份、执行时限、清理状态、结果是否确定 | 外部副作用的执行边界与不确定结果持久化 |
| `Observation` | 实例/检查代际、状态、原因、开始/结束时间、有效期 | 最新有效结果可保存；历史结果不证明重启后的当前状态 |
| `Connection` | 对端身份、入口能力、连接代际、订阅 | 仅当前运行有效 |
| `FrontendSession` | session_id、run_id、creator_principal、固定访问模式、选择上下文、空闲/最长截止时间 | 同一次管理器运行内可恢复；不承诺跨运行接回 |
| `ToolTask` | task_id、PTY 身份、任务目标、尺寸、输入租约、终端状态、时限 | 任务记录持久化；PTY 和输入连接不跨管理器重启复活 |
| `ConfigApplyOperation` | operation_id、旧/新配置摘要、不可变候选位置、交接 nonce、旧/新 run_id、launch_mode、handoff_kind、应用阶段 | detached 由有限交接执行器推进；foreground 受控 exec；均不由提交客户端持有 |

服务展示保持多个维度：`desired_state`、`observed_liveness`、`hang_assessment`、`operation_phase`、`recovery_state`、`observation_freshness`。不增加业务就绪维度。动作成功、实际存活和业务卡死检查分别呈现。

操作阶段建议为 `queued → waiting_dependencies → executing → confirming → cleaning → terminal`，可跳过不适用阶段。`outcome` 单独区分成功、失败、部分失败、取消、超时和结果未知；`cleanup_incomplete` 是未完成的事实，不可伪装成任务已经安全结束。请求的“取消已接受”也不是“取消已完成”。

### 4.1 必须保持的不变量

1. 同一目标同时最多一个有冲突的变更执行者；所有入口与恢复策略服从同一准入。
2. 不确定旧实例、旧启动器或旧清理动作仍可能产生影响时，不启动替代实例。
3. 每个结果绑定 `run_id + operation_id + step_id + service_id + instance_generation + intent_revision` 中的适用字段。旧结果可记录历史，不能污染新实例或触发新步骤。
4. 期望停止、禁用、仅观察、暂停、取消抑制、强组失败抑制、未清理任务和预算约束分别生效。
5. 强依赖组只属于一次固定目标的联合操作；不形成运行期级联处置域。
6. 前端关闭不取消已受理任务；工具停止和业务停止是不同控制请求。
7. 新一次管理器启动只放弃旧退出请求自身的抑制，不清空其他控制记录。
8. 变更必须在同一部署域唯一 DeploymentLease 和当前 ProjectLease 下执行；配置应用不得改变项目或启动模式，也不得产生并行驻留控制者。

## 5. 配置契约与生效流程

### 5.1 三层配置

加载顺序为：显式文件列表 → 原始 YAML 节点及位置 → 存在性感知合并 → 允许字段插值与路径解析 → 类型/引用/能力校验 → 默认化后的不可变快照。默认化只能填充未提供项，不能修正非法的显式值。

字段归属决定生效优先级：enabled、management、命令能力、检查和恢复策略等配置字段以显式应用后的快照为准；管理范围、人工运行/停服意图、暂停、抑制、预算使用记录等运行控制从持久状态保留。旧控制记录不能把新配置的 disabled 或 observe 覆盖回 managed；新配置的 enabled 或默认恢复开启也不能撤销人工停服和暂停。调整尝试上限只改变 limit，不清零 used 或未决 reserved，预览展示其对剩余额度的影响。

- 文件按显式顺序覆盖；映射逐键递归合并，列表整体替换，包括 `[]`。
- false、0、空字符串按出现与否处理；非法值报错。`max_attempts: 0` 不表示无限。
- 重复键、未知字段、未知枚举和禁用项中的非法结构同样报错。`null` 只允许出现在明确可空的字段。
- 每个有效值保留来源文件、字段路径和覆盖位置。运行配置查询只读管理器快照，不重新解释客户端当前目录下的文件。
- 根目录缺省为第一个基础配置文件所在目录，加载后固定为绝对路径；配置/环境文件相对路径以此为基准，动作可显式指定服务工作目录。
- 执行环境优先级：管理器启动时选定的环境快照 → 项目环境文件 → 项目 env → 服务环境文件 → 服务 env → 动作 env。每层独立构造，通过子进程 Command 的环境接口设置，不在运行期修改管理器全局环境。
- 仅指定字段支持 `${VAR}` 插值，缺失报错；`$$` 保留字面 `$`，结果不二次展开。`command` 参数保留空格与等号；不先插值整份 YAML 文本。
- 已声明 shell 的脚本文本通过 `literal_args` 标注对应的 `command` 下标后，原样交给明确 shell 执行，不做 dw 插值；需要 dw 提供的变量通过显式环境传入，避免 shell 与配置重复展开。

### 5.2 配置形态示例

dw 0.6.0 起采用配置 schema 2，命令字段统一为 `command` 非空数组，旧 `argv` 不再作为 YAML 别名接受。`daemon` 保留固定生命周期动作，`actions` 保留自定义维护动作；Shell 必须显式声明。所有命令入口与配置查询同步使用新字段，内部持久格式保持兼容，边界见[配置详细设计](design/05-CONFIGURATION.md#11-配置-schema-2-与命令字段)，迁移操作见[使用指南](USAGE.md#从-05-及更早版本升级配置)。

以下数值仅说明字段类型与关系，不是首版性能指标或业务默认参数。`daemon` 的脚本接口概要见第 7 节，完整请求、响应及兼容规则见 [脚本协议](SCRIPT-PROTOCOL.md)。

```yaml
schema_version: 2
project_id: example-local
root_dir: /opt/example
defaults:
  recovery:
    enabled: true
    max_attempts: 3
    interval: 5s
    stable_reset: 30s
    backoff: {fast_attempts: 3, fast_interval: 1s, slow_interval: 30s}
services:
  db:
    mode: daemon
    enabled: true
    management: managed
    resource_key: example-db
    daemon:
      inspect: {command: [./admin/db, inspect], response: dw-script-v2, timeout: 2s}
      start: {command: [./admin/db, start], response: dw-script-v2, timeout: 20s}
      stop: {command: [./admin/db, stop], response: dw-script-v2, timeout: 20s}
      force_stop: {command: [./admin/db, force-stop], response: dw-script-v2, timeout: 5s}
      confirmation: {interval: 250ms, timeout: 5s}
    logs:
      - {id: main, type: file, path: logs/db.log}
  api:
    mode: foreground
    enabled: true
    management: managed
    foreground:
      run: {command: [./bin/api, --config, conf/api.yaml]}
      stop_timeout: 15s
    depends_on:
      db: {coupling: order}
    checks:
      hang:
        exec: {command: [./admin/api-progress], response: dw-script-v2}
        interval: 5s
        timeout: 2s
        failure_threshold: 3
        success_threshold: 2
        startup_grace: 10s
    recovery:
      on_hang: observe
  worker:
    mode: foreground
    enabled: true
    management: managed
    foreground:
      run: {command: [./bin/worker]}
      stop_timeout: 15s
    depends_on:
      api: {coupling: strong}
frontend_sessions:
  idle_timeout: 30m
  max_lifetime: 8h
tools:
  diagnostics:
    command: [/bin/sh]
    cwd: /opt/example
    targets: []
    concurrency: none
    idle_timeout: 15m
    max_runtime: 2h
    retain_output: true
actions:
  cleartsm:
    targets_from: runtime
    pause_recovery: true
    continue_on_failure: false
    timeout: 30m
    steps:
      - command: [./admin/db, cleartsm]
        timeout: 2m
    cleanup:
      - command: [/bin/sh, ./admin/after-cleartsm.sh]
```

命令级前后置步骤与启动裁决的写法：

```yaml
daemon:
  start:
    command: [./admin/db, start]
    response: exit_code
    alive_overrides_command: lax        # strict（默认）/ lax / error
    before:
      - {command: [./admin/prepare-start.sh], timeout: 30s}
    after_success:
      - {command: [./admin/notify.sh, ok]}
    after_failure:
      - {command: [./admin/notify.sh, fail]}
    cleanup:
      - {command: [./admin/release-start.sh], timeout: 5s}
```

服务映射的键就是稳定 `service_id`，显示名称另设。首次纳入时另分配持久 service_uid 标识这次服务登记，所有实例、预算和暂停绑定此 UID。仅改显示名保留 UID；已完成解除管理后重用同名 ID 建立新登记，旧记录保留为历史而不自动继承。替换为不同业务应使用新 ID，不能以修改启动命令作为隐含身份迁移；同一业务的命令升级不自动清空控制记录。管理方式变化须先处置旧实例，再显式应用，相关影响展示给用户。

`depends_on` 的 `strong` 同时包含启动先后约束和当前操作的失败联动；`order` 只包含正常依赖条件，不自动形成强组。一个只读或只观察对象不能通过声明管理命令获得变更资格。

工具的 `targets`、`concurrency` 和暂停声明用于明确已知业务影响；如需要独占维护，声明目标列表与 `concurrency: exclusive`。通用 shell 的任意输入不可能被 dw 自动理解为业务事务；直接绕过受控入口的动作不在并发保证内，接入文档必须说明这一边界。默认工具不会仅因当前前端选中了某服务而占用它。

### 5.2.1 命令级前后置步骤

前后置步骤绑定到具体命令，不设服务级集合。`CommandSpec` 增加四个字段，均为命令对象列表，每项使用 `command` 数组，各自可声明执行截止时间：

| 字段 | 时机 | 失败影响 |
|---|---|---|
| `before` | 主命令执行前 | 主命令不执行，该目标判失败；`cleanup` 仍执行 |
| `after_success` | 主命令成功且后置条件满足后 | 记入动作结果，不改写主命令结论 |
| `after_failure` | 主命令失败、超时或取消后 | 同上 |
| `cleanup` | 无论成败，最后执行 | 标记收尾未完成，不掩盖原始失败 |

执行顺序固定为 `before` → 主命令 → `after_success` 或 `after_failure` → `cleanup`。空列表表示跳过该阶段，不视为失败。

**适用范围**：前台业务启动与停止、后台服务的 `start`/`stop`/`force_stop`/`restart`/`reload`、维护任务的 `steps` 与 `cleanup`。

**禁止范围**：`daemon.inspect`（含脚本式定位）与 `checks.*.exec` 只用于观测。解码器在 `CmdKind::Script` 与 `CmdKind::Check` 下拒绝这四个字段，按配置错误报出。服务告警通过独立的状态通知 hooks 分发，不依赖在检查脚本里执行告警动作。

**与操作的关系**：前后置步骤随命令展开，不随操作类型扩散。单目标且有专用 `daemon.restart` 时，只执行该命令的步骤，`stop` 与 `start` 的步骤不执行；无专用重启命令的联合重启，按 §8 的停止阶段与启动阶段分别执行各自命令的步骤。每个目标每次根操作对同一命令的步骤只展开一次。

**递归**：前后置步骤自身的 `CommandSpec` 不再含有步骤字段，只执行一层，避免无界展开。

**上下文**：步骤与主命令共用执行上下文，取得相同的 `DW_SERVICE_ID`、`DW_OPERATION_ID`、`DW_OPERATION_SOURCE`、`DW_ATTEMPT_USED`、`DW_ATTEMPT_LIMIT`，以及 v2 请求 `params` 中的同名字段。

**迁移**：旧服务级 `hooks.prepare/after_success/on_failure/cleanup` 已删除，仍按未知字段拒绝；原四相位按需迁移到各命令的同名字段。0.12.0 新增的服务级 `hooks` 仅用于 `on_down`、`on_up`、`on_hang`、`on_recovery_exhausted` 状态通知，与命令步骤不混用。

不用 YAML 表达任意循环、条件编程或自动补偿语言。参数按声明类型和允许值校验，作为独立参数或环境值传入，不拼接为未声明 shell 文本。

各命令的前后置步骤，以及已声明的实例检查命令，在执行时由 dw 注入本次操作的实际来源与本次已用恢复次数，供动作据此分支。注入只发生在受控命令的执行环境与结构化请求中，不写入业务日志、不写入业务进程环境，也不进入业务状态文件。

| 注入项 | 语义 | 未提供时 |
|---|---|---|
| 操作来源 | manual / recovery / resume / planned / hang / exit / task 之一，与 Operation.source 及 trigger 一致 | 不注入，动作必须显式区分而不是默认按 manual 处理 |
| 已用恢复次数 | 本次操作开始时该服务 budget.used 的持久值；恢复来源时为本次预留后的计次 | 不注入 |
| 恢复上限 | 该服务的 budget.limit | 不注入 |

同一份信息在 `dw-script-v2` 请求的 params 中同样可见，使结构化脚本不必解析环境变量；两种通道取自同一快照，不各自计算。来源与次数不改变准入、预算或抑制判定，只用于动作内部分支；执行前步骤失败时该目标不进入后续变更步骤，其他独立目标或组继续，与第 8 节的失败规则一致。

每个根 Operation 下，每个目标的每一声明步骤只展开一次，并分配唯一 step_id。拆分 restart 直接生成内部 stop/start 阶段，不递归提交两个完整公开操作而重复运行同一命令的前后置步骤；专用 restart 不再附加一次隐式 stop。失败/超时进入该命令声明的 `after_failure` 与 `cleanup`；人工取消跳过尚未开始的非清理动作，只保留必要收尾。执行结果未知的步骤不因管理器重启自动重放，恢复操作的全部步骤共用一次尝试编号。

### 5.3 应用配置

`validate` 和 `config show-effective` 只读。显式应用先生成候选快照并验证，再显示实际影响：管理器重启会中断全部受管前台服务，后台业务保留，新增配置项不因出现就进入管理范围。

首版通过管理器运行替换应用：旧运行按旧快照和旧管理范围完成前台清理；清理失败时不建立新运行，也不丢掉旧配置项的管理关系。新运行加载候选快照，保留同一服务的控制状态与原管理范围。移除的后台仅解除管理，移除的前台已经停止；管理方式或稳定身份变化须先完成旧实例处置。新运行加载失败时不把失败伪装成已回滚，不自动再次执行旧启动脚本；CLI 保留诊断与候选/旧配置标识。普通 config apply 不允许切换 project_id、状态归属、部署域或 launch_mode；切换项目必须显式结束旧管理并核实遗留资源后重新启动。

配置应用是持久 ConfigApplyOperation：受理前冻结候选有效快照、环境与来源摘要，以不可变内容标识绑定操作和确认范围，重启期间不能重读已被编辑的磁盘文件来替换候选。阶段为 staged → stopping_old → awaiting_handoff → starting_new → applied/failed；applied 表示新运行已加载同一快照且可查询，业务计划启动结果单独报告。

交接按现有启动模式选择，操作确认与持久状态包含该选择，不允许前台运行被悄悄转为后台：

| 当前模式 | 交接方式 | 完成与失败边界 |
|---|---|---|
| `detached`（start） | 旧 manager 创建并登记一个脱离终端的有限交接执行器；它验证成功 ExitReceipt、旧进程真正结束及旧管理权释放，再按冻结凭据启动后继 | helper 不管理业务、不继承三把管理锁或状态写句柄；后继重新按顺序取锁。其他合法启动先取得锁时报告冲突，不能抢占或多开 |
| `foreground`（run） | 旧运行完成清理、持久交接准备和任务/线程排空后，由原进程受控 exec 为同一可信 dw 后继；专用交接只转移 DeploymentLease、ProjectLease 与已验证凭据 | 保持 OS PID 和外部托管关系，生成新 run_id；独立交接准备回执不是进程退出回执。不得 fork 后让原 run 退出 |

exec 前必须冻结 argv/env、停止运行时及写线程、关闭旧入口和无关 FD，只有受控后继所需锁临时允许跨 exec。后继核对部署/项目/store、锁描述符与 nonce，再恢复非继承设置、加载原候选并自提交 applied。旧前端和 PTY 不跨 run 复活；PID 未变不能视作同一运行。平台最小替换端口避免额外 cwd/stdio/身份预处理；exec 返回失败且状态可恢复时恢复锁设置并重建受限诊断入口，保留已停结果和抑制，报告应用失败。若已不可恢复则明确异常中断，不能假报 applied。完整边界见 [管理器生命周期](design/04-MANAGER-LIFECYCLE.md)。

两条路径均独立于提交 CLI，使用有限截止时间、唯一 nonce 和可查询回执。旧清理失败不交接；异常消失或缺少所需准备/退出证据不盲目重放。detached helper 具有专用角色，不作为退出时必须终止的普通维护任务，也不成为第二个驻留管理器。后继失败或客户端断线时，原 operation_id 仍可查询；显式恢复复用原候选/操作身份并重新核实现场，不自动回滚已停业务。

上述 `config apply` 仍按用户明确请求重启。v0.4.0 新增 `config reload`，在当前 run 内校验、排空旧检查、持久化后切换配置，保留管理器与业务进程、会话和人工控制状态；活动操作／工具及不兼容的配置变化会被拒绝。完整字段边界、失败与并发语义见 [配置热加载设计](design/05-CONFIGURATION.md#74-当前-run-内热加载)。字段级差异审阅仍为后续增强。

### 5.4 Python 与 shell 脚本接入

Rust 管理器通过操作系统启动外部解释器或可执行文件，业务脚本不需要改写为 Rust，也不需要嵌入 Python 运行时或编写 FFI。Tokio 的 Command 支持程序路径、逐项参数、工作目录、子进程环境及标准流配置。[Tokio Command 文档](https://docs.rs/tokio/latest/tokio/process/struct.Command.html)

以下分别为 daemon.start 和 daemon.stop 的命令对象片段，不是完整服务配置；路径均为示意，应替换为部署环境的实际位置。普通维护/钩子同样可用这些解释器和 `command` 数组形式，但沿用任务参数与退出码执行契约，不要求输出脚本协议 JSON。

```yaml
# Python 管理动作：直接指定虚拟环境解释器，不依赖 activate。
command: [/opt/example/.venv/bin/python, -u, /opt/example/scripts/manage.py, start]
response: dw-script-v2
cwd: /opt/example
env:
  APP_ENV: production
timeout: 30s
```

```yaml
# shell 管理动作：脚本需要 bash 语法时，必须指定实际安装的 bash。
command: [/bin/bash, /opt/example/scripts/manage.sh, stop]
response: exit_code
success_exit_codes: [0]
cwd: /opt/example
timeout: 30s
```

- Python 解释器、第三方包和所需 shell 由业务运行环境提供；dw 不隐式安装依赖、激活虚拟环境或读取登录 shell 初始化。解释器缺失与脚本执行失败分别报告。
- 优先声明解释器绝对路径；使用程序名时只按已加载执行环境中的 PATH 解析。每个服务可以使用不同的 Python 虚拟环境，客户端目录或当前 shell 不改变该选择。
- 显式解释器方式要求解释器可执行、脚本可读；直接执行脚本则需有效 shebang 与执行权限。配置校验只检查声明和允许的文件元数据，不运行脚本来验证它。
- `command` 每项是一个参数，不自动做 shell 拆词、通配符展开、管道或重定向。需要这些语义时声明 shell 脚本或固定的 shell -c 动作；用户参数单独传递，不拼进 shell 源码。
- 普通有限动作关闭交互 stdin；本协议覆盖的单服务管理/检查动作通过 `DW_REQUEST_FILE` 读取不可变 JSON 请求。结构化模式 stdout 只输出一个协议 JSON、日志写 stderr；显式 `exit_code` 模式允许 stdout/stderr 均为日志。两者均持续有界读取并保留退出结果。Python 持续日志可声明 -u 或由脚本主动刷新；dw 无法读取仍留在解释器缓冲区的内容。需要输入的脚本声明为工具任务，使用 PTY。
- 长期前台运行的 Python/shell 程序按 foreground 托管，不套用上述有限动作 timeout；脚本自行后台化或调用已有管理器则按 daemon 接入。shell 包装长期程序时可使用 exec 简化实例归属；否则需保持等待并明确子进程范围。
- 脚本退出码只说明动作执行结果。后台脚本启动或停止后，仍要核实真正的业务实例；解释器 PID 不能替代业务 PID，取消脚本也不能直接报告业务已停止。
- 仅改变语言不放宽实例检查协议：已有 start/stop 脚本可显式使用退出码适配；若 inspect/check 缺少结构化结果，或 stop/force_stop 不能核对目标身份，业务方补一个 Python/shell 包装脚本，或采用明确支持该能力的内置适配器。兼容模式不豁免身份、范围、截止时间及清理要求。

Python 接入依据见 [虚拟环境使用说明](https://docs.python.org/3/library/venv.html#how-venvs-work) 与 [解释器命令行参数](https://docs.python.org/3/using/cmdline.html#cmdoption-u)。dw 的发布产物不因此内置业务解释器或其依赖。

## 6. 持久状态与执行边界

### 6.1 存储组织

存储分固定部署控制根和项目状态目录。前者包含安装级 `deployment.json` 与稳定 `manager.lock`，只表达部署身份与唯一权，不保存第二份业务控制状态；平台路径和权限见 §10.1。后者每项目独立，只有持有 DeploymentLease 的当前 manager 能取得 ProjectLease 并加载。`state.json` 是唯一控制状态权威，不把必须同时成立的字段拆成各自更新的服务文件；不使用数据库、追加提交日志或事件回放。数据目录和敏感文件默认仅管理器所属服务身份可访问。项目目录组织如下：

| 文件/目录 | 职责与权威性 |
|---|---|
| `project.lock` | 项目状态单写保护；与部署域 manager.lock 同时持有，不能单独授予管理权；inode 稳定，不锁定会被替换的 state.json |
| `project.json` | 初始化标记：固定 project_id、store_id、格式代际；初始化后不随每次提交重写，不存运行控制 |
| `state.json` | 当前完整控制快照，只有持锁的 manager 写入 |
| `backups/` | 有数量和容量上限的已校验旧快照，仅供诊断及显式修复，绝不自动提升为当前状态 |
| `configs/` | 按内容摘要命名的不可变有效配置和应用候选；敏感环境受私有权限保护 |
| `receipts/` | 脱敏退出/配置交接回执，绑定 run、operation 和已提交 revision，读取权限独立控制 |
| `invocations/` | 私有脚本请求文件；未确认执行和清理结束的请求不提前删除 |
| `output/`、`events/` | 操作输出与事件历史，分别轮转；不参与业务副作用重放，不作为当前控制状态来源 |

运行 socket 与可重建发现记录放在安装约定的独立运行目录，固定部署发现入口指向当前唯一管理器。发现记录不授予管理权，删除运行目录不允许重新建立另一把 系统域锁、manager.lock/project.lock 或清空持久状态。三把锁均不删除/替换来解锁，业务子进程不继承。状态与锁目录只部署在支持本地锁、同目录原子替换和所需同步语义的本地文件系统，不作为跨主机共享状态。容器需明确状态目录是否随重建保留，独立容器不得误共享部署锁根；存储被整体删除不属于可自动恢复的管理器重启。

state.json 外层包含 `format_version`、`project_id`、`store_id`、单调 `revision`、`previous_revision`、唯一 `commit_id`、`saved_at`、`payload_bytes`、`payload_sha256` 及完整 payload。payload 保存运行记录、service_uid 与人工意图、实例身份、各来源抑制和 SafetyBlock、预算 used/reserved、未决操作/步骤/执行器、请求去重及计划启动/配置应用票据。完整性摘要用于发现损坏，不充当访问认证。格式固定 payload 的序列化字节规则，保存时对该原始 UTF-8 字节片段计长/摘要；读取不能用另一次任意 JSON 序列化代替校验。重复键、越界大小、引用缺失、重复 ID 和关键不变量损坏均拒绝进入管理态。

一次逻辑变更的意图、预算、占用、操作和关联票据进入同一完整快照。来源抑制仍可按目标部分解除，不能因改存文件丢掉范围语义。高频只读观测保留内存，推动动作的必要证据随该次提交保存；原始日志、终端屏幕和持续输出不放入控制快照。有限完成历史可保留在快照中，完整输出单独存文件；历史淘汰不能删除人工控制、预算预留、未决步骤、有效票据或安全阻断。

专用单写入者每项目最多一个提交在途，按以下顺序发布新快照：

1. 核对 expected_revision，取得完整不可变候选和容量额度；序列化与校验不得阻塞 coordinator。
2. 在 state.json 同目录排他创建唯一临时文件，限制权限并拒绝不受信任的符号链接替换；写入全部字节。若使用用户态缓冲，先 flush，再对文件显式 `sync_all` 并检查结果。
3. 按保留策略保存并校验上一已确认快照的备份；需要新增备份时，其失败也发生在当前文件替换之前，不能破坏当前权威文件。
4. 同文件系统 rename 临时文件覆盖 state.json，不原地截断，不先删除旧文件。
5. 对父目录执行平台要求的持久发布同步；成功后才返回包含 revision/commit_id 的 CommitAck。超时或调用方取消等待不能假定磁盘工作已经停止。

文件关闭不能替代显式检查同步结果，rename 的原子可见性也不等同于断电持久性。Linux 文件同步后还需同步父目录；macOS 的文件/目录同步及必要的更强落盘方式由平台适配核验，不能忽略不支持或失败的返回值。[Rust File::sync_all](https://doc.rust-lang.org/std/fs/struct.File.html#method.sync_all)、[Rust rename](https://doc.rust-lang.org/std/fs/fn.rename.html)、[Linux fsync](https://man7.org/linux/man-pages/man2/fsync.2.html)

配置附属文件先完整持久发布，再由 state.json 引用其路径和摘要；崩溃遗留的未引用候选可以有界清理。结果回执只能来自已提交的操作状态，并独立原子写入；回执发布失败时退出/交接仍未完成。它们不与 state.json 竞争权威，不能单凭旧配置、备份、事件或某个回执文件存在就启动业务。

初始化在部署锁和项目锁下完成：先保存固定 project.json，再保存初始 state.json，两者均确认持久后才允许业务副作用。只在没有既有项目记录的新目录初始化；存在标记而快照缺失、存在其他旧记录但标记缺失、初始化中断或身份不匹配，均进入诊断受限状态，不自动认作新项目。迁移同样在唯一管理权下、业务启动前以完整快照完成，并保存旧版备份；未知较新版本拒绝写入。修复为显式、有影响说明的管理动作，不能自动回退旧快照导致人工停服和预算记录丢失。

完整快照成本随有效控制记录规模增长。容量上限须同时考虑旧快照、临时文件、保留备份、请求与附属文件；接收操作时为其必要终态/清理记录预留额度，停止/取消有独立控制预留。快照过大或空间不足时在受理前明确拒绝，不通过丢弃未决事实缩小文件；实际磁盘故障仍按 §6.5 受限处理，逻辑预留不承诺物理空间永不耗尽。受理延迟验收包括序列化、文件同步和目录同步，不能只测内存排队；首版不以引入另一套日志重放引擎来规避验证。

### 6.2 变更的受理与执行

1. API 校验身份、项目、配置版本、目标和能力；将请求送入协调器。
2. 协调器固定目标与操作计划，原子登记冲突占用、意图版本、必要抑制和预算预留。
3. 持久提交成功后返回 `operation_id`；同一请求标识和相同内容返回原操作，不重复执行。
4. 每个外部步骤发起前重新检查意图版本、取消、目标身份、抑制和截止时间。
5. 异步结果回到协调器，确认仍属于当前实例/操作后更新领域状态，持久记录步骤结果并发布新快照。

`request_id` 去重记录和请求摘要持久化，保留期与容量可配置。请求 ID 绑定服务端公布的接收世代；世代单调递增，新世代先持久提交再公布，已关闭水位压缩历史。同世代已受理记录不提前删除，关闭水位先持久保存，再允许清理相应已完成记录。未签发世代拒绝；旧世代且无保留记录的提交返回 expired，不重新受理；已有记录仍按原摘要去重，未决请求始终保留并可查询。客户端必须在未知结果时查询原请求，不自动换成新世代/新 ID 重试同一用户操作。去重保证的是操作受理，不宣称任意外部脚本副作用 exactly-once。

每次状态提交带 mutation_seq、expected_revision 和目标集合。一个完整快照提交在途时，后续持久变更有界排队；上一提交结果明确后，才从已确认的 revision 构造下一份完整快照。写线程核对版本，不能并发写入不同服务的旧全量候选。提交回执只确认对应记录，不能把整份旧候选重新覆盖到当前领域状态或解除更新的内存栅栏。排队不阻止只读查询、即时停止栅栏和已执行工作的结果接收。

通过授权、目标与容量检查的 stop/cancel 到达 coordinator 时，先递增内存 dispatch_epoch、阻止相关目标/组的旧步骤放行，再提交持续意图。任何迟到 CommitAck、依赖满足或恢复定时器，都需同时通过“已提交准入＋当前执行栅栏＋实例身份”才能发出 StartPermit；gate 放行前再检查一次。强组失败及 manager 退出也先建立相应范围栅栏。栅栏不撤销已经发出的 OS 动作，已放行者进入实际结果核实与清理。

stop/cancel 持久化失败时，不能因回滚候选就解开栅栏继续旧启动；返回保存失败并保留本次运行的安全阻断，重试持久化或明确处理。该内存阻断不冒充已跨运行保存，若此时 manager 崩溃，下一运行按旧未决步骤重新核实；未持久受理的请求不假报已经受理。

### 6.3 内部执行器与崩溃窗口

同一个二进制提供最小同步的内部 gate runner。它不初始化 Tokio、状态写入器或项目控制对象；先等待执行许可，manager 登记其身份并提交步骤准入，再放行已声明命令。许可丢失或父控制通道在放行前关闭时，不执行业务命令。

Unix 上 runner 获准后用 exec 替换自身为目标命令，不再 spawn 一层长期代理。manager 持有的 Tokio Child 或 PTY Child 继续对应该进程，保持唯一物理等待者；PID/出生身份在受控 exec 转换前后核实，可执行文件属性按阶段核验。独立握手/错误通道区分放行、开始尝试执行、exec 错误与未知，gate 打开不等于 exec 成功；确认首个动作调用已经开始按预算规则记次，无法确认则保留 reserved。[Rust Unix CommandExt](https://doc.rust-lang.org/std/os/unix/process/trait.CommandExt.html#tymethod.exec)

stdio、控制 FD、CLOEXEC、进程组/会话和信号状态在 exec 前明确设置；exec 成功不运行 Rust 析构，不能依赖 Drop 完成这些准备。spawn 的 pre_exec 只允许经审计的底层操作，禁止其中分配普通业务对象、获取锁或执行异步逻辑。manager 唯一锁、状态写入文件和监听 FD 不得泄漏给业务子进程。runner 与第 5.3 节的配置交接执行器职责不同，均不独立拥有业务管理权。

每个执行器保存已知 PID 出生身份、进程组、步骤、截止时间和执行凭据；脚本退出、输出排空、必要后续清理分别报告。管理器崩溃后，runner 或外部动作仍存在时，新运行先确认其结果，不派发冲突动作。未确认前保留 `execution_unknown/cleanup_incomplete`。

后台启动脚本允许把有意创建并经身份检查确认的 daemon 移交为 `ServiceInstance`，不能笼统要求所有子进程随脚本退出。有限脚本、检查和临时子任务不得遗留未登记的变更执行者；这是一项接入契约，不能宣称可阻止任意违规脚本逃离管理范围。

### 6.4 恢复预算

预算区分 `used`、`reserved` 与 `limit`，准入条件为 `used + reserved < limit`。每个恢复任务只有一个唯一 `attempt_id`。

| 时点 | 预算行为 |
|---|---|
| 排队、等待依赖、尚未发起动作 | 不记 used；尚未执行的取消可直接结束 |
| 准备发起首个恢复动作 | 持久预留一个名额，之后才允许跨越执行边界 |
| 确认首动作已经开始 | 该预留转为 used；同一次恢复的后续步骤不重复计数 |
| 能证明尚未执行即取消 | 释放预留，不消耗尝试 |
| 崩溃发生在执行边界，是否开始不确定 | 保留 reserved 并阻断该目标新执行，不能退款、重放或伪报确定的尝试次数 |
| 人工启动/重启、合规计划启动 | 不建立故障恢复计次，不补充或清空已有预算 |
| 显式重置预算 | 建立新的预算代际；不消除未知执行、任务清理或其他抑制 |

预算重置遇到未决预留时，必须继续计入未决占用，不能通过清零 reserved 打开重复执行窗口。 0.16.0 增加显式 `recovery reset --drain`：以持久操作安装独立准入屏障和自身暂停，等待所有目标旧操作持久终结且预留、执行器及必要清理均已结算，再在一次终态提交中重置全部目标；超时或取消不重置，释放自身暂停。普通 stop 保持优先。已提交的重置终态跨 manager 重启保留，未提交的排空记为 unknown，不重放。下一次重试时刻从上一次恢复任务结束计算，跨管理器运行保留；时间回拨时采用保守等待，不并发补发多次任务。

恢复时间语义由 `interval`、`stable_reset` 与可选 `backoff` 共同决定，三者都可按服务声明，缺省时保持单一固定间隔语义。

| 字段 | 作用 | 生效时点 |
|---|---|---|
| `stable_reset` | 服务持续存活达到该时长后视为已恢复稳定，清零 used 与 next_allowed_ms，进入新的预算代际，并记录一次来源为稳定窗口的重置事件 | 观察循环确认存活时，按当前实例真实存活起点计时 |
| `backoff.fast_attempts` | 前若干次尝试的计数边界，含第 1 次 | 排定下一次允许尝试时间时按 used 选择 |
| `backoff.fast_interval` | 未达边界时使用的较短间隔 | 同上 |
| `backoff.slow_interval` | 达到边界后使用的较长间隔 | 同上 |

稳定窗口的重置与显式重置采用同一套语义：两者都清零 used 与 next_allowed_ms 并推进 budget epoch，区别只在记录的来源不同，供查询区分；重置不解除任何抑制、不撤销人工停服、不清 reserved，也不改变计划启动资格。窗口起点取当前实例的真实存活起点，不取管理器运行起点、客户端连接时刻或检查轮次，因此管理器重启后接管一个已长期存活的实例会立即满足窗口。未达到窗口即再次退出的服务仍按 used 累计，崩溃循环不因重置获得新额度。

退避排定在同一次恢复任务的终态提交中完成，写入 next_allowed_ms；人工启动、人工重启与计划启动不改变已排定的时刻。次数上限优先于间隔：`used + reserved >= limit` 时无论间隔长短都不再自动尝试。时间回拨时 `next_allowed_ms` 早于当前时刻只表示可以尝试，不补发多次任务。

重置事件与退避排定都在协调器写入的同一持久提交中完成，不单独写旁路记录；重置失败时不报告已重置，按存储故障处理。

计划启动需要持久的来源记录：前台实例仅因管理器退出而确认停止、没有同时被明确要求持续停服，才生成一次计划恢复资格。该资格绑定服务、原实例代际与退出操作；任何替代启动（计划、人工或恢复）跨越执行边界时，均消费或废止该旧资格。确认服务已经出现新的合法实例时也使旧资格失效，不能在新实例以后发生故障时重新使用。计划启动失败后，后续重试转入故障恢复；执行边界未知则保留关联未决状态，不能重新领取资格。不能每次重启管理器都把同一失败重新包装为免费计划启动。

资格状态采用 available/reserved/consumed/superseded：派发前在准入快照中绑定唯一启动尝试并预留；确认执行后转 consumed；能证明未执行的取消可恢复 available；未知执行继续 reserved 并阻断新启动；新合法实例已替代原实例则 superseded。资格与恢复预算是不同记录，不能通过重置预算重新创建计划资格。

每个前台目标的退出停止确认结果与该目标的计划资格在同一完整快照中提交，不等待整个 ExitOperation 成功。其他目标失败导致整体退出失败时，已保存资格仍有效；这保证 A60 中已停止的 A 不会因 B 的停止失败丢失计划启动来源。

### 6.5 存储故障

| 故障窗口 | 处理 |
|---|---|
| 临时文件写入/同步或替换前失败 | 旧 state.json 仍为权威，不放行该候选动作；保留诊断，临时文件不自动提升 |
| rename 已成功，目录同步失败或 CommitAck 丢失 | 提交未知，不能报告已回滚；停止新派发，核对当前 revision/commit_id 并确认持久性后才继续 |
| 持久提交已完成，尚未确认外部步骤是否执行便崩溃 | 重新核实执行器和业务实例；不能仅因记录停在早期阶段就自动重放或退还预算 |
| 外部动作已发生，但结果保存失败 | 展示真实观测与保存失败，保留目标受限，不假报完整成功或继续下一步骤 |
| 已初始化项目的权威快照缺失、损坏、版本未知或项目不匹配 | 只读诊断；不自动读取旧备份继续管理，不初始化空控制状态 |

启动时只将校验成功的 state.json 作为控制来源，并核实所有已受理但无可靠终态的步骤；残留临时文件、事件日志和备份不能推导“动作一定没发生”。替换后结果未知的提交不允许同时提交另一候选去覆盖它。已有内存观察及诊断仍可查询，标明持久化异常；日志磁盘满和控制状态不可写分别报告，日志失败不能被当成业务退出。

## 7. 服务适配器与实例身份

### 7.1 共同契约

核心层依赖 `Inspect`、`Start`、`Stop`、`ForceStop` 及可选的 `Reload/Restart` 能力，不在 TUI、恢复和 CLI 中重复 mode 判断。适配器分别返回动作结果、实例观测和目标条件结果。

`InstanceIdentity` 至少包含服务标识、实例代际及可验证的进程出生身份。Linux 可由 boot ID、PID、启动时刻及 UID 组成；macOS 使用相应平台的启动标识与进程出生信息。可执行文件等属性作为额外归属检查，不把名称、端口或单独 PID 当成身份。

发信号前重新确认身份及管理范围；平台可提供稳定进程句柄时优先使用，其他平台在身份不确定时拒绝处置。PID 文件只是定位线索。僵尸进程不能用“信号发送成功”证明已清理；等待与停止结果必须明确它仍是僵尸或清理未完成。

主进程结束但已知成员残留时，保留原代次管理边界；仅允许针对逐项核实身份的旧成员执行停止/强停清理，不处置复用 PID 或同名替换实例。清理前不视为整个目标 absent，也不因主 PID 已消失放开新启动；具体协议见 [实例及管理范围](SCRIPT-PROTOCOL.md)。

### 7.1.1 启动动作结果与实例存活的裁决

后台启动包含两个独立事实：启动命令的结果，以及实例是否被确认存活。默认以命令结果为准。接入方声明 `start.alive_overrides_command` 时，按该取值决定二者冲突时的处理：

| 取值 | 命令失败、实例已核实存活 | 后续影响 |
|---|---|---|
| `strict`（默认） | 该目标判失败 | 依赖不下游启动，与既有失败规则一致 |
| `lax` | 该目标判成功 | 依赖继续；原始退出码与失败原因保留在动作结果中 |
| `error` | 该目标判失败 | 下游不被阻塞；事件标注“动作失败/实例存活”差异 |

判定顺序固定：先取命令结果，再以捕获的出生身份与 UID 核验实例。仅在核验结果为 alive 且非僵尸时适用裁决；实例为 zombie、未出现或身份不可核实时，三种取值均判失败，不放开依赖与恢复。

裁决只影响该次动作的结果归类与依赖传播，不改变：启动后仍需确认实例存活的规则、动作结果与真实存活的分别展示、恢复预算计次、以及 `before`/`after_*`/`cleanup` 的相对执行顺序。使用 `lax` 时，`after_failure` 不执行，`after_success` 执行。

`lax` 与 `error` 为逐服务声明，不提供项目级默认值；`error` 与 `lax` 都不改变“实例未出现即失败”的结论。

### 7.2 前台适配器

- manager 启动 `command` 明确声明的业务命令；默认 stdin 不连接用户终端，stdout/stderr 持续送入业务日志来源。
- 为受管实例建立独立进程组，注册身份与唯一退出等待者。业务命令必须长期前台运行，不自行 daemonize；需要后台化的命令改用 daemon 接入方式。
- 启动操作在确认实例存活且非僵尸后完成，不等待业务命令执行结束，不增加 ready 检查。
- 默认停止先正常终止，再按配置截止时间强制终止已确认的受管目标；可使用专用停止动作。信号或停止命令结束后重新确认实际状态。
- 进程退出通知采用持续可查询的完成状态，不能只发送一个可能被错过的瞬时事件。快速退出和输出最后一批数据均需处理。
- 已知进程组内的子进程纳入停止确认。自行逃离该范围的后台后代不默认为已清理；发现归属不明则报告受限，不能靠同名扫描扩大强杀范围。

普通进程的退出等待与输出处理需要有界收尾。Tokio 默认丢弃 Child 不会停止子进程，启用 kill_on_drop 也不能替代正常停止、完整进程组处置和实际状态确认；dw 不依赖句柄析构完成业务控制。执行器显式等待并回收其直接子进程，持续读取管道，按阶段截止时间处理清理，控制任务不因客户端断开被 abort。[Tokio 进程生命周期说明](https://docs.rs/tokio/latest/tokio/process/index.html#caveats)

持续输出采用 spawn 后并发读取 stdout/stderr 的有界流，不使用会收集全部输出后返回的 output() 承载长期业务或无界脚本。解释器退出、脚本后代结束和管道关闭分别确认，不能只给 wait Future 加超时就释放目标占用。

新管理器无法仅凭旧 PID 重建原父子等待关系、原 stdout 管道和完整前台控制。首版对旧前台 orphan 采用受限接续：识别为本项目旧实例，显示真实存活与限制，提供针对已验证身份的清理路径；不能可靠接续或确认结束时禁止新副本。不承诺 arbitrary PID attach 或跨管理器崩溃的无缝标准流接回。

### 7.3 后台适配器

提供两种无需 dw 插件的实例定位形式：声明的结构化 inspect，以及具有完整身份/不存在判定契约的 PID 文件内置适配器。受管能力不足时报配置/接入错误；只能由用户显式选择观察模式，不能静默降级。

PID 文件内置适配器接受两种内容形态：仅基础定位信息，或基础定位信息加可选附加身份证据。附加身份证据用于排除定位信息已被无关进程复用的情况，与 dw 自身的出生身份同源（Linux 取同一 `/proc/<pid>/stat` 启动时刻字段），不引入第二套时间基准，也不要求接入方实现额外脚本。

从 0.13.0 起，`daemon.pid_file.path` 支持 glob。配置解析区分精确文件与模式，保留旧精确文件的冻结表示；模式在每次 inspect 时有界展开，不把第一次匹配到的路径固化成配置。唯一匹配才进入同一套 PID/身份证据校验；零匹配沿用缺文件契约，多路径匹配、遍历或读取失败、非普通文件及扫描超限均为 unknown，不取第一项或任意合并多个进程。模式定位结果继续经过已知实例交叉核实，因此 PID 文件消失不等同已管理进程停止。具体写法见 [使用说明](USAGE.md#后台服务的最小托管能力)。

| 读到的内容 | 判定 |
|---|---|
| 基础定位信息，目标存在 | 按既有规则给出 alive 或 zombie |
| 基础定位信息，目标不存在 | 按 `missing_means_absent` 的既有语义给出 absent 或 unknown |
| 基础信息与证据齐全，证据与当前进程出生身份一致 | 按既有规则给出 alive 或 zombie |
| 基础信息与证据齐全，证据不一致 | confirmed absent，reason 标注定位信息已被其他进程复用；允许后续准入启动 |
| 证据字段不可解析，或进程出生身份不可读 | unknown，不判 absent，不放开新启动 |
| 部署状态记录的 OS 启动代际与当前不同 | 证据不具备可比性，按不可核实处理，不据此判 absent |

无法解析的内容整体判为配置或接入错误时不作为 absent；适配器不因该证据改变僵尸、成员或强停语义。未提供附加证据的接入方式行为不变。

新接入使用 [dw-script-v2 三字段业务脚本协议](SCRIPT-PROTOCOL.md)，该文档是请求/响应字段、动作前后条件及结果矩阵的定义；v1 完整响应继续兼容，协议版本由配置显式声明，不猜测格式。脚本仅获得本次不可变请求，不读写 dw 控制状态文件。

| 协议部分 | 必须遵守的规则 |
|---|---|
| 输入 | 配置固定 command/cwd/env；`DW_REQUEST_FILE` 指向 JSON 请求，包含调用/步骤/操作身份、action、截止时间、预期实例及参数；普通 stdin 关闭 |
| 输出 | 显式 `response: dw-script-v2` 时 stdout 仅一个 JSON，stderr 为日志；`response: exit_code` 时 stdout/stderr 为日志，按 success_exit_codes 判定动作结果，不自动探测或降级 |
| inspect | v2 返回 ret_code=0/1/2、message 和 pid；dw 补齐出生身份、UID、内部代次及僵尸状态，得到 alive/absent/zombie/unknown；多个候选、权限不足和冲突为 unknown |
| 动作 | 退出结果、协议动作结果（v2 ret_code / v1 action_result）、实际业务后置条件分别保存；脚本成功不等于业务启动/停止，收到 JSON 不等于执行器结束 |
| 目标 | stop/force_stop/restart/reload 绑定预期实例；脚本在改变状态前再次核查，不转而处理同名替换实例 |
| 清理 | 超时/取消后仍确认执行器及可能继续变更业务的后代；已移交 daemon 另行核实业务状态，不要求随启动执行器结束；清理未知保留占用，不重放旧动作 |

后台启动先只读 Inspect；已有正常实例直接接续，明确不存在且通过准入时才执行有限 start，再 Inspect 确认真正业务实例存活且非僵尸。不判断 ready。脚本失败但实例出现时，显示动作失败及真实运行状态，不再次创建副本；成功但未出现则等待有界确认后失败。原已知实例或未决启动器尚未确认结束时，不能凭 PID 文件丢失启动替代实例。

停止先绑定身份执行普通 stop；失败或超时且执行器已完成必要清理、原目标仍可确认时，执行 force_stop 并再次确认。正常停止失败、强停成功且实际停止，可记为“经强停完成”，保留原错误。若普通停止已报错但实际目标已消失，不为生成一个成功码再强杀：记录“已停止、动作失败”，本次重启不继续启动，按强组/独立目标规则处理。强停失败即使实际已停止，也保留失败；身份未知或替换不盲杀。全部组合详见协议结果矩阵。

检查声明、脚本本身和服务实例三者形成接入边界。dw 可保证准入与结果核查，不能从任意黑盒脚本推断所有内部副作用；专用 restart 必须通过“旧实例确认结束才启动”的接入验收，强依赖组联合重启只使用可拆分的 stop/start。前台长期业务和工具 PTY 的正常输出不使用单 JSON 响应协议。

## 8. 操作协调、依赖与取消

### 8.1 目标解析与准入

服务选择统一解析为稳定 ID 集合。多个分组取并集、去重；分组成员取自配置，不取自运行进程列表。未知 ID、未知组和空匹配明确拒绝变更，空集合不表示“全部”。列表筛选不改变管理范围，新增纳入必须由显式选择产生。

**展开顺序**：解析结果保留声明顺序与调用时传入顺序，重复项按首次出现去重并保留首次出现的位置。实现上以有序列表配合已见集合替代有序集合，不得在解析末尾重新按名称排序。该顺序用于状态输出、操作目标清单、影响预览与首次启动选择；依赖调度仍由 `depends_on` 决定，顺序不替代依赖，无先后关系的同级目标仍并行。需要跨组固定先后时按序传入多个分组。

**目标来源**：维护命令的 `targets_from` 取 `config`（默认，使用声明的静态目标）或 `runtime`（使用本次调用传入的目标）。`runtime` 时声明的静态目标必须为空，二者同时出现按配置错误拒绝；`runtime` 且未提供目标时由 CLI 在提交前拒绝，不退化为全部或空集合。展开结果在受理时与 `config_revision`、依赖图一并冻结进操作记录，执行期间不随运行状态变化。

### 8.1.1 维护命令的逐目标执行

维护命令（`actions`）的执行粒度为逐目标。协调器按冻结的目标顺序，对每个目标依次执行该命令的全部 `steps` 与 `cleanup`，每次执行以当前目标作为 `DW_SERVICE_ID` 并写入 `StepRecord.service_id`。目标之间不并行，步骤之间不跨目标交错。

| 阶段 | 行为 |
|---|---|
| 单目标内 | `steps` 按声明顺序执行；任一失败则进入该目标的 `cleanup`，不再执行剩余 `steps` |
| 跨目标 | 某目标失败后，后续目标标记为 `Skipped` 且不执行；声明 `continue_on_failure: true` 时继续处理其余目标 |
| 结果记录 | 每个目标分别写入 `TargetResult.outcome` 与 `cleanup`，不共用同一结论；`Skipped` 不等同成功 |
| 收尾 | 每个目标执行完自身步骤后立即执行其 `cleanup`，不等到全部目标结束 |

目标展开后的全体在受理时整体占用（`acquire_claims`），与启停操作遵循同一冲突规则；`pause_recovery` 为真时抑制覆盖展开后的全部目标。整体结果按逐目标结果归并，存在失败或未执行时不报告为成功。

受理时冻结 `targets + config_revision + dependency_graph + impact`。高影响操作先返回计划摘要与短期有效的 `plan_id`；确认必须引用同一项目、配置及目标摘要，状态变化导致影响改变时重新预览。非交互调用通过明确参数确认，不能等待终端输入。此预览只解释执行范围与必要中断，不是字段级配置差异系统。

协调器一次登记本次操作的目标占用，避免多目标任务逐个争抢死锁。相同 request_id 返回原操作；同目标的等价在途请求可返回 `merged_into`，不同或不兼容请求返回 `conflict` 及阻塞操作。需要排队的已受理请求进入有界队列，执行前重新校验条件。人工 stop/cancel 可优先改变意图、取消旧计划，但不得与仍未清理的旧执行器并行变更实例。

只观察服务拒绝变更；禁用服务允许明确人工操作，但不自动启用恢复。reload 只执行声明的业务重载能力，未声明时拒绝，不退化为 restart，也不重载 dw 配置。

### 8.2 普通依赖与强依赖组

配置校验完整依赖图的缺失引用与环。操作使用固定目标的诱导子图：目标间的强边按无向连通分量形成强依赖操作组，单点形成独立组；边的方向仍用于启动和停止排序。范围外边作为观测约束或影响提示，不能删除，也不能扩为实际动作。

| 阶段 | 普通依赖 | 强依赖操作组 |
|---|---|---|
| 启动 | 前置实例当前存活且非僵尸才放行；无边可并行 | 同样按依赖启动；任一成员失败，中止组内未执行步骤 |
| 停止 | 尝试按逆序；下游尝试失败不阻断其他独立目标 | 下游确认停止后才停止其依赖；失败中止组内后续步骤 |
| 重启 | 各独立目标可完成自己的 stop→start，仍满足启动依赖 | 全组本次需停目标均确认停止，才进入启动阶段 |
| 组失败 | 失败目标不继续自己的重启启动；其他目标仍按各自条件推进 | 相应未运行成员保留来源为本次组失败的恢复抑制；已运行成员不回滚 |

没有强边不表示忽略已有的启动先后关系。独立组可以继续调度，但其启动若依赖另一个失败组的未运行实例，仍显示依赖阻塞并遵守截止时间。范围外前置明确未运行则报告阻塞，不自动启动；未知时可在本次等待期限内继续只读检查，不能把未知当作死亡或成功。

强组内已在执行的并行步骤在失败发生后停止新增后续步骤，并报告真实结果；不宣称撤销已经发生的副作用。抑制只作用于本次组内相应未运行对象，不形成长期运行的故障传播规则。运行中依赖异常不会自动停止或重启下游。

正常停止失败/超时后进入强停，再独立确认实际结束。强停能力缺失、身份不明或强停后仍未结束，均使该目标失败。批量总截止时间覆盖等待、动作、确认和必要清理；剩余时间不足时报告未完成，不能为每个成员重新领取无限时限。失败不会关闭管理器。

时间预算区分依赖等待、正常停止、强停、确认与清理，正常停止阶段不得占满全部收尾预算。受理计划时校验总期限能容纳必要强停/确认，执行中仍以总截止时间为上限；外部超时或管理器被杀导致无法完成时如实保留未完成状态。

### 8.2.1 只排先后的耦合

`depends_on` 的第三种耦合 `after` 只表达“前置的本次尝试已结束”，不表达“前置成功”。三种取值的差别落在三处判定上：

| 判定点 | order（缺省） | after | strong |
|---|---|---|---|
| 启动方向的前置失败 | 跳过本目标 | 不跳过 | 跳过本目标 |
| 停止方向的下游失败 | 不中止 | 不中止 | 中止 |
| 范围外前置 | 必须存活 | 不查询 | 必须存活 |
| 自动恢复的前置存活门槛 | 要求 | 不要求 | 要求 |

`after` 的存在理由：脚本驱动的冷启动（按名单顺序拉起几十个服务）需要顺序而不是门禁——单个服务启动失败不能让其余服务不再启动，这与“强依赖失败即中止”是相反的业务要求。因此不能复用 `order`：`order` 在启动方向传递失败。相反方向也不复用 `strong`：`strong` 在停止方向同样传递失败，而脚本侧的全量停止要求尽力而为。

`after` 不引入第四条执行路径：它只在已有的等待循环里决定“是否把前置的失败当作本目标的阻塞原因”，以及在范围外检查与恢复门槛处跳过。因此它不能绕过依赖：`after` 边仍然参与环检测、仍然参与重启的连通分量划分（§8.2.2），重启的停止阶段仍然逆序。

### 8.2.2 分组阶段与启动并发上限

分组原本只用于选择与展示。新增的 `groups.<g>.after` 让分组表达**阶段**：本组每个成员都要等到 `after` 中每个分组的每个成员（且在本次操作目标范围内）结束本次尝试后才开始。组内成员之间没有额外约束，因此自然形成“组内并行、组间串行”。

阶段顺序与 `depends_on` 约束同一个启动顺序，两者冲突即环。环检测在加载时把两类边合并成一张图统一判定并报告声明位置，不使用“分组优先”或“依赖优先”的隐式裁决——PRD 要求“不得绕过依赖”，合并判定是唯一不会二选一的实现。

阶段与 `after` 同样只排先后：某组成员失败不阻止下一阶段，需要硬门禁时使用 `depends_on: {coupling: strong}`。阶段只在本次操作的目标范围内生效，不扩为跨操作约束，也不参与单目标恢复（单目标恢复没有阶段可比）。

`limits.max_parallel_starts` 是独立的过载保护：同一个调度批次内最多同时运行这么多条命令，超出的目标在获得名额后才进入执行阶段。限额只作用于启动方向（含重启的启动阶段），停止与强停永不排队，否则收尾会被自己的并发上限拖长。缺省不设上限，保持既有行为；名额在本次调度批次的进程内申请，跨批次不共享。

### 8.3 意图与取消规则

| 请求 | 持久控制变更 | 已发生动作与后续行为 |
|---|---|---|
| 人工 stop | 先记录持续停服与新 intent_revision | 取消旧启动/恢复后半段，清理执行器并确认业务；停止失败仍保留停服意图 |
| 人工 start/restart | 设置运行意图，解除与本次明确恢复相关的取消/组失败抑制 | 不隐式解除其他用户暂停、任务占用、未知清理或重置预算；预览显示本次解除项 |
| 取消人工 start/restart | 对未完成启动的目标记录取消抑制 | 不自动补启动；已运行实例不因取消被杀死 |
| 取消恢复操作 | 记录后续自动恢复暂停来源 | 已执行尝试仍计次；不通过下一轮巡检立即补做 |
| 暂停/恢复自动恢复 | 创建/解除明确来源的暂停 | 不改人工停服、不补预算；仍可检查 |
| 仅取消客户端等待 | 无服务控制变更 | 操作继续，以原 operation_id 查询 |

解除抑制必须点明来源 ID 或操作 ID，并限定明确选择的目标交集；返回仍生效的其他限制。同一来源覆盖 A/B 时，只启动 A 不得顺带解除 B 的抑制；存储可用逐目标记录或保留未解除的剩余集合实现。不能提供语义不明的“清空全部暂停”。对普通维护与工具任务，取消/超时依次停止新增步骤、终止受管执行器、运行必要 cleanup、核实结果；只有确认收尾后才释放该任务自己的占用与临时暂停。

| 限制 | 明确人工启停/重启 | 自动恢复与计划启动 |
|---|---|---|
| 调用者无控制权限 | 拒绝该调用者的人工变更 | 按 manager 已有授权及服务策略运行，不受只读客户端影响 |
| management=observe、所需能力未声明 | 拒绝相应变更 | 不执行对应自动动作 |
| enabled=false、恢复关闭、用户暂停恢复、预算耗尽 | 允许已支持的人工操作；不隐式改变这些设置或补预算 | 不执行 |
| 人工持续停服 | 明确 start/restart 可改为运行；stop 保持停服 | 不执行 |
| 取消/强组失败/退出留下的控制抑制 | 仅可通过明确操作解除本次选中目标的相应来源，预览仍生效项 | 解除前不执行 |
| 旧实例身份未知、冲突执行器、必要 cleanup 未完成 | 不绕过冲突，允许查询、核实及针对已验证目标的清理 | 不执行 |

暂停恢复不等于禁止人工操作。维护任务声明的冲突占用与其自动恢复暂停分别保存，前者即使由人工发起也必须协调。实际清理阻塞归为 SafetyBlock，不能通过“解除操作抑制”删除。

管理器提供“重新核实”“重试已声明清理”“查看执行器身份及诊断”的处理入口。`cleanup_incomplete` 不能通过简单确认按钮变成已清理；人工在外部完成处理后，仍需再次检查。无关目标继续可用。准备、完成、失败处理及清理步骤保留独立结果，失败处理不能吞掉原始失败，也不隐含自动业务回滚。

## 9. 观察与有限恢复

### 9.1 观测模型

实例存活使用 `alive / absent / zombie / unknown`；业务卡死使用 `not_configured / checking / pass / fail / unknown`，同时展示阈值确认结果、最近有效时间和过期状态。进程存在、退出码 0、无日志或单次 CPU 数值不能替代业务卡死判据。

提供 exec 和 HTTP 检查执行器。exec 卡死检查使用 `dw-script-v2` 的 `action: check`，以 `ret_code=0/1/2` 声明 pass/fail/unknown、message 和目标 pid；dw 在检查前后核对捕获的出生身份与 UID，仍兼容 v1 完整响应；字段与解析规则见 [脚本协议](SCRIPT-PROTOCOL.md)。HTTP 检查声明允许状态码、响应条件与实例关联依据，限制响应体大小。业务明确失败与检查自身执行错误分开：超时、权限、解析或连接错误默认是 unknown，不自动推断业务卡死。HTTP 成功不能替代后台实例身份确认。

检查结果绑定实例、配置与检查代际。单服务同类检查不重叠堆积；总检查并发、单次执行、清理和输出均有上限。检查轮次取消后增加代际，迟到回调只可记录历史；下次只读检查仍可运行。检查资源耗尽产生“检查延迟/未知”，不合成为服务死亡。

连续失败达到 failure_threshold 才确认业务异常，连续成功达到 success_threshold 才确认恢复正常；失败清零成功计数，成功清零失败计数，unknown 打断两者。未达成功阈值时不宣告正常；历史确认结果保留但标明当前证据是否过期。启动宽限抑制处置，仍展示真实结果。直接确认的前台退出是实例证据，无需伪装为探针错误。

卡死检查在派发前检查目标占用（`rt.claim`），与实例巡检一致。目标被进行中的操作占用时本轮不执行，结果置为 unknown 且不进入两条计数，不改变 `confirmed_hung`；理由记为"目标正被操作占用"。占用结束后的下一轮恢复正常检查。该规则避免手动停止或重启（停止超时可达数十秒）期间对正在退出的实例产生业务结论。

### 9.1.1 卡死处置的职责边界

判定、告警与诊断采集由检查命令完成；停止与重启由协调器执行。

- 检查命令在自身执行过程中不得停止目标进程。检查返回后 dw 需以捕获的出生身份与 UID 重新核验该实例；实例已退出或身份不可核实时本轮结果为 unknown，无法据以触发处置。
- 启动期是否跳过判定由检查命令自行决定。dw 不内置启动期豁免语义，`startup_grace` 保留为可选的协调器侧宽限，默认 0。
- 告警去重不在 dw 侧实现。恢复操作占用目标期间不会重复派发处置；重启后检查通过即清除 `confirmed_hung`。仅当重启无法消除卡死条件时才会重复处置，此时按 `max_attempts` 停止，保持异常可见。
- 不设"确认卡死之后、处置动作之前"的独立步骤相位；告警与诊断采集在检查命令内部完成，避免观测路径产生副作用。

### 9.1.2 主进程资源观测

dw 每秒独立采集已纳入且存活主进程的 CPU、RSS、运行时长、进程名和有效 UID。Linux 读取 /proc 计数，macOS 使用 PROC_PIDTASKINFO；采样在阻塞工作线程执行，API/CLI/TUI 读取内存投影，不启动业务脚本，不写入控制快照，不聚合子进程。

资源样本前后核对 OS 出生身份。CPU 使用同一实例两次采样的 CPU 时间差除以单调时间差，一个核满载为 100%；首次采样或实例变化时为 null。服务视图新增 process={instance_id,pid,name,uid,cpu_percent,rss_bytes,uptime_ms,sampled_at_ms}；采样失败、实例变化、不再存活或超过 3 秒时 process=null。CLI status 和 TUI 详情显示 CPU、RSS MiB、运行时长；资源指标不参与恢复决策。完整字段与异常规则见脚本协议 §9。

### 9.1.3 服务状态通知

配置可声明服务 `hooks` 或公共 `defaults.hooks`，包含 `on_down`、`on_up`、`on_hang`、`on_recovery_exhausted`。后台 inspect、前台启动确认/退出监听、卡死阈值与恢复预算变化统一进入通知判断；不解析诊断日志文本，也不在每轮检查后无条件执行脚本。

状态更新时同步捕获结构化通知事件，再由有界异步队列执行。同服务保持通知顺序且不并发，跨服务最多 8 个执行器；慢通知不会占用生命周期 Claim 或阻止恢复。下线/耗尽支持从上次执行结束起计算的 `repeat_interval`，状态解除后停止重复；Unknown 不生成虚假的离线或上线周期。耗尽要求实际 used 达到 limit、恢复仍必要且最后恢复操作已结束，不以 reserved 暂满或成功的最后一次尝试生成耗尽告警。

捕获和实际执行前均检查目标 UserPause/TaskPause、Stopped 意图与管理器退出等限制；预期停止/重启不发 down。解除维护暂停后重评估仍存在的异常，避免依赖下一次状态变化而漏报。通知不改意图或预算，执行失败/超时只记录结果。通知继承服务命令上下文，提供 hook 名称、重复标记、服务/实例、原因和恢复次数环境变量，输出写入 `svc:<service>:hooks`。

通知去重/队列仅保存在当前运行中，管理器重启后重新确认状态，不保证恰好一次。热加载和退出取消并等待执行器及进程组清理，不将旧配置通知转移到新配置。无 hooks 的旧冻结配置保持序列化与摘要兼容。完整配置及边界见 [使用说明](USAGE.md#服务状态通知-hooks)。

### 9.2 恢复决策

观察器只发事件，由协调器判断是否生成唯一恢复操作：已纳入、managed、enabled、运行意图有效、恢复开启、无有效暂停/抑制/冲突、预算可用、间隔满足，缺一不自动执行。所有拒绝原因可查询。

| 观测或来源 | 行为 | 本次成功条件 |
|---|---|---|
| 非预期 absent，包括前台自主退出码 0 | 在准入允许时启动 | 新实例确认存活且非僵尸 |
| 启动命令非成功码，实例已核实存活 | 按该服务声明的裁决方式处理：以命令为准判失败；或按存活判成功；或判失败但放行下游 | 新实例确认存活且非僵尸；裁决方式不改变存活确认本身 |
| zombie | 先处理和确认旧实例结束，再允许启动 | 不能仅发 SIGKILL 后立即启动；需确认新实例存活且非僵尸 |
| 业务卡死，on_hang=observe | 展示，不重启 | 继续检查，按成功阈值更新 |
| 业务卡死，显式启用重启 | 确认目标，stop→force（必要时）→start | 新实例存活且非僵尸，并按声明阈值确认原卡死条件消除 |
| unknown 或证据过期 | 继续有界观察并给出诊断 | 无证据不强杀、不创建副本 |
| 受控重启、人工停服或退出的预期结束 | 归属于原操作，不重复生成故障恢复 | 由原操作的目标条件决定 |

恢复确认期限是动作期限之外的显式参数；卡死处置不能只凭新 PID 宣告成功，也不会把该条件加入普通启动的门槛。一次恢复的任何步骤失败或确认超时只计一次，保留当前真实实例状态；下一次尝试按第 6.4 节排定的 next_allowed_ms 到期才调度。耗尽后停止自动尝试，持续观察和保留人工控制，管理器不退出。

稳定窗口在观察侧判定：观测到 alive 且当前实例的真实存活时长达到 `stable_reset` 时，协调器清零 used 与 next_allowed_ms 并记录来源为稳定窗口的重置；该判定不依赖检查轮次或客户端连接，管理器重启后接管一个已长期存活的实例会立即满足窗口。退避在恢复任务终态提交时排定，两者都不改变抑制与停服意图。稳定窗口关闭时行为与固定间隔语义一致。

## 10. 驻留管理器的启动、退出与接续

### 10.1 唯一管理权与实例发现

部署域是唯一权的边界：原生运行时为整台机器、跨用户共用；独立容器运行时为该容器。宿主与独立容器分别部署，不要求宿主加全部容器共用一个名额。首版每域只允许一个驻留管理器管理一个项目，不提供并发多项目 manager。多份 YAML 合并为当前项目配置，多客户端及内部 runner/有限 helper 不额外占名额，也无独立管理权。

| 部署配置 | 固定 `deployment_root` | 前置条件 |
|---|---|---|
| Linux 原生或独立容器 | `/var/lib/deamon-watch` | 安装或容器镜像/卷准备目录与服务身份；容器使用自己的可写锁根 |
| macOS 原生 | `/Library/Application Support/deamon-watch` | 系统级安装准备目录与服务身份；所有用户发现同一部署域 |

根目录中的 `deployment.json` 记录安装级 deployment_id 与 machine/container 范围，`manager.lock` 是稳定 OS 排他锁锚点。路径来自部署安装配置，不能由项目 YAML、CLI、UID、cwd 或 state_dir 改写；身份记录不生成第二把锁。普通启动不自动提权，目录缺失/权限不足时报告部署未就绪，不回退用户目录或临时目录。容器范围由部署配置明确，不靠 PID 数字猜测；目录及锁文件由可信服务身份管理，客户端只有所需发现和入口访问权。

取得顺序固定为 **DeploymentLease → RootLease → ProjectLease → 按稳定顺序的资源锁**。部署锁先于项目加载、迁移、写入和任何业务动作；project.lock 继续保护固定项目/store 的状态。锁持有到最终收尾或受控 exec 交接结束，禁止删除/替换锁 inode 来解锁，也不泄漏给业务、普通子任务或 detached helper。进程死亡由 OS 释放锁，但取得锁不等于旧业务执行器已清理。exec 后继接收三把锁的窄例外见 §5.3。

固定部署发现入口只发布当前 manager 的 deployment_id/scope、project_id、run_id、launch_mode、OS 出生身份、socket、版本、配置来源及诊断位置；状态目录不是发现域。客户端定位后仍握手核实。锁占用但不可连接、权限不足或记录过期分别诊断，均不能成为启动第二个 manager 的理由。清理残留入口须持有部署锁，并核实路径归属及旧实例失效；不能删除未知文件或活跃入口。项目/store 位置变更必须显式迁移，不能以换配置悄悄另建空状态。

resource_key 认领继续用于当前服务间重叠、历史遗留实例及切换项目时的冲突核实，不用于允许多个并行 manager。注册更新仅占短临界区，不在其中等待脚本；认领文件不代替 state.json。黑盒脚本未声明的目标重叠不承诺自动发现。接入前停用其他恢复执行者并核实遗留任务，取得 dw 部署锁不代表外部 watchdog 已停止。

### 10.2 start / run 与启动握手

两个入口共用 Bootstrap：核验固定部署根 → 取得三把锁 → 加载有效配置/状态 → 建立新 run_id → 接续旧实例 → 发布入口与真实初始快照。`launch_mode` 是 manager 的启动方式，与服务的 foreground/daemon 模式独立。

| 入口 | 进程与结果语义 |
|---|---|
| `dw start` | 派生脱离终端的 manager，标准流与原终端分离，使用独立诊断文件和握手通道；父命令有界核对部署、项目、run_id、nonce 与协议后返回 `started`。启动命令结束或其终端/SSH 断开不结束 manager |
| `dw run` | 当前进程成为 foreground manager，不 daemonize、不 fork 后退出；保持到真正关闭或致命错误，适合容器主进程、systemd/launchd 等托管。入口可用后仅报告启动状态，不以退出 0 表示启动完成 |

初始状态可以是“业务尚未启动”“正在核实旧实例”或“受限”，启动可连接不等于全部业务已存活。配置/持久状态不可用不能假报管理功能正常；受限诊断明确能力。启动等待超时先查询同一 nonce 与部署锁，不能直接再派生。并发启动由锁裁决，失败者只诊断/核实既有实例，不进行业务副作用。

| 已有部署域状态 | `dw start` | `dw run` |
|---|---|---|
| 无 manager 且可合法取得三把锁 | 创建 detached manager | 当前进程成为 foreground manager |
| 同项目、相同有效配置，显式服务范围未变化 | 返回 `existing` 及现有身份；不新建 run、不改变启动方式、范围、意图或预算 | 冲突并非零退出；外部托管必须持有它自己启动的真实 manager |
| 同项目但配置、状态归属或显式范围不同 | 冲突；配置使用 apply，服务范围使用显式管理操作，位置变更走迁移 | 冲突并非零退出 |
| 不同项目 | 返回部署域占用冲突，不抢占 | 冲突并非零退出 |
| 同项目同配置，退出未完成且入口可核实 | 返回 `existing` 和退出/失败状态，不放弃退出或重置抑制 | 冲突并非零退出 |
| 交接在途且入口尚不可核实 | 返回在途/诊断状态，不另起或抢占 | 非零诊断，不另起实例 |
| 锁占用但连接失败或身份/权限不明 | 诊断受限，不当作无人管理 | 非零诊断，不另开实例 |

`dw run` 收到 Ctrl-C/SIGTERM 发起正常退出；它的控制终端、托管环境或容器被结束可能影响 manager。CLI/TUI 的 Ctrl-C、关闭或 SSH 断线只结束相应客户端，不转译为 manager 退出。两者不能混为同一种“前端断开”。

空项目、全部停服、仅观察和预算耗尽均不结束 manager。管理器对外暴露控制循环进展时间、持久化健康及检查调度延迟；探活必须核实协调器有响应，不能只证明 HTTP 请求处理任务还活着。客户端断线标记快照过期，外部启动环境可通过探活命令和进程退出码发现异常。

### 10.3 正常退出

1. 创建持久 ExitOperation；展示全部受管前台、明确选中的后台、保留后台及依赖影响。要一并停止的后台服务可用稳定 ID、已配置分组或“全部后台服务”表达；受理时统一解析为稳定 ID 集合，解析失败（未知 ID、未知分组、空分组、与当前纳入范围不一致）直接拒绝该退出请求，不降级为全部后台，也不从运行进程反推成员。解析结果与展开后的逐服务清单冻结进 ExitOperation 快照，之后新增纳入不进入本次退出。明确停业务的目标记录持续停服；仅随 manager 退出的前台不写人工停服。
2. 建立来源为本次退出的恢复抑制，拒绝新的冲突变更；观察、结果查询、取消和必要处理入口继续可用。
3. 协调在途操作及任务。冲突任务须先停止推进并完成必要收尾，不能与退出停止并行抢同一实例。
4. 按第 8 节处理服务停止和强停、工具与必要任务清理，独立组继续推进。前端会话在退出收尾中结束；退出失败后可重新建立管理前端处理问题。
5. 各前台目标停止确认时已经逐项提交其计划资格；全部必要目标完成后再提交整体退出终态，关闭入口、按相反顺序释放资源/项目/部署锁并结束进程。总时限内未完成则记录 exit_failed，manager 保持可连接且继续持有三把管理锁，并保留相应退出抑制与已保存的逐目标资格。配置应用的 foreground exec 使用 §5.3 的替换回执并连续持锁，不伪造本步骤的进程退出。

退出失败时不会自动回滚已停止服务。用户可查看并处理具体失败，重试退出；明确恢复管理时只解除选定退出来源的限制，原任务清理、人工停服等继续有效。SIGTERM 等部署终止请求尽量进入同一退出流程；外部强制结束和不可恢复故障仍按异常退出处理，不伪造正常完成。

退出中为停止调度、强组中止或退出驱动取消建立的控制抑制，均记录 root_operation_id=本次 ExitOperation；并非另一个独立用户暂停。旧退出前已存在的取消/强组/用户抑制保留原根来源；工具和执行器未清理事实独立保存，不因退出根来源解除而消失。

关闭入口前先保存“必要清理完成、退出已提交”的终态和脱敏 ExitReceipt，原等待者有界排空；不无限等客户端确认。回执绑定 project_id、run_id、operation_id、提交序号、结果与 manager 出生身份，按状态保存要求原子发布。不能持久发布时保留可连接状态并报告退出未完成。实际进程退出与回执提交分开确认，详情见第 11.3 节。

### 10.4 新一次运行放弃旧退出

只有取得或受控继承唯一管理权并真正建立新 ManagerRun 才执行以下流程。新进程启动和成功配置 exec 都建立新 run_id；后者可能保持 PID 和出生身份。重复 start 返回 existing 或重开 TUI 不执行，exec 失败还停留在旧运行时也不执行。

```mermaid
flowchart TD
  N[取得唯一管理权并建立新运行] --> A[旧未完成退出标记 Abandoned]
  A --> S[解除以该退出为根的控制抑制并废止未派发步骤]
  S --> R[核实旧实例 执行器及必要清理]
  R --> D[已确认后台存活实例接续]
  R --> F[已确认因退出停止的前台]
  R --> U[仍存活旧前台或执行结果未知]
  F --> C{保存的控制条件是否允许}
  C -->|允许| P[消费一次计划启动资格]
  C -->|不允许| B[保留停服 暂停等限制]
  U --> X[受限并阻止重复或冲突执行]
  P --> E{计划启动结果}
  E -->|失败| Q[后续尝试按故障恢复预算]
  E -->|成功| O[持续观察]
```

例如 A 因退出已停、B 强停失败，随后旧 manager 被结束：新运行放弃旧退出，A 在无其他限制时按计划启动且不扣故障预算；B 先核实旧进程及旧强停执行器，不能直接启动副本。旧停止动作若已发出，不可能被“放弃”倒转，需报告其实际结果；只有尚未派发的步骤保证不再开始。后台存活实例确认后直接接续。

若崩溃发生在“实例已停”与“停止结果提交”之间，接续须结合已记录退出步骤、原实例身份、退出证据确认来源后补记计划资格；无法确定则显示受限，不把任何缺失实例都当作免费计划启动。用户/任务暂停、取消/强组抑制、持续停服、禁用、恢复关闭、耗尽预算和未知清理始终独立保留。

“只解除该退出的抑制”按根来源判断，包含本次退出内部派生的组失败控制抑制；不包含此前其他根操作的强组抑制，也不包含任何未完成清理事实。放弃动作与派生抑制解除作为同一提交，未派发旧步骤的许可同时失效。补验退出本身含强依赖组的 A60 场景，避免一个派生 group_failure 永久阻止因该退出停止的前台重新计划启动。

### 10.5 运行环境

交互使用采用 `dw start` 后连接任意数量的授权 CLI/TUI；外部托管采用 `dw run`，不在 systemd/launchd 或容器主进程中再套一层后台 start。开机自启及安装器不作为本次新增功能；部署必须预先准备固定系统级目录、服务身份和权限。launchd 要求被托管进程保持前台运行；systemd 的服务类型、信号和清理范围须与 dw 行为匹配。[launchd 托管说明](https://developer.apple.com/library/archive/documentation/MacOSX/Conceptual/BPSystemStartup/Chapters/CreatingLaunchdJobs.html)、[systemd.service](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html)

单容器支持 `dw run` 作为主进程或由明确的 init/入口进程托管，必须在实际部署中验证信号转发、孤儿回收和退出时限。PID 1 结束可能终止整个 PID 命名空间，容器生命周期结束也可能清理全部进程；因此配置应用保持原进程的托管关系。“保留 daemon”指 dw 正常退出不主动停止它，不保证业务跨容器销毁或宿主托管器的进程组清理存活。systemd 默认 control-group 清理也可能结束 daemon，部署须明确验证保留边界。[Docker 多进程说明](https://docs.docker.com/engine/containers/multi-service_container/)、[Linux PID namespace](https://man7.org/linux/man-pages/man7/pid_namespaces.7.html)、[systemd.kill](https://www.freedesktop.org/software/systemd/man/latest/systemd.kill.html)

Linux 与 macOS 分别实现进程身份和本地对端凭据适配，不能假定 `/proc` 在两者都可用。固定锁根与权限是部署前提；跨用户“不能另启”不自动赋予其他用户管理权限。

## 11. 本地协议与 CLI

### 11.1 接口与兼容

使用版本化 HTTP/JSON over UDS，初版 `/v1`；控制、日志/终端输出分别使用连接与额度。没有默认 TCP 监听。协议握手返回 `deployment_id、deployment_scope、project_id、manager_run_id、launch_mode、manager_process_identity、protocol_range、build_version、config_revision、capabilities、request_generation`，最后一项是已持久公布的请求接收世代。PID 与逻辑 run 分开，部署发现不取代项目/运行校验。不兼容时拒绝无法解释的操作，有限诊断仍须采用已协商格式。

普通请求和快照使用 JSON；日志跟随使用独立 HTTP 流中的带类型 NDJSON 帧（record/gap/end/error）；工具终端使用同一 UDS 上升级的 WebSocket，承载 screen snapshot/delta、输入、租约和 resize。输出通道也必须经过能力校验与版本握手，不能借升级绕过读取/控制入口。输入租约绑定具体终端连接，不能由另一条普通 HTTP 请求凭对象 ID 代用；流大小、帧字节数和读写截止时间均受限。日志流与终端流是专用客户端协议，不扩大为公共业务事件平台。

| 接口族（拟定） | 用途与边界 |
|---|---|
| `GET /v1/hello, /services, /dependencies, /config` | 身份、服务集合、基础依赖诊断和脱敏的已加载配置 |
| `POST /v1/plans`、`POST /v1/operations` | 预览固定范围，受理声明操作；不接受任意脚本文本 |
| `GET /v1/operations/{id}`、`GET /v1/requests/{id}` | 查询已受理、合并及最终结果，解决重连后的不确定性 |
| `POST /v1/operations/{id}/cancel` | 显式取消业务任务，独立于 HTTP 等待中止 |
| `GET /v1/conditions` | 只读条件检查及有界等待，不产生服务控制动作 |
| `/v1/recovery/*` | 对指定目标暂停、恢复、重置预算、解除明确来源抑制 |
| `/v1/frontend-sessions/*` | 创建、重连、结束自己的前端上下文；读取能力也允许此类界面状态操作 |
| `/v1/tools/*` | 已声明工具的创建、查询、连接、输入租约、尺寸与结束；创建和输入均需控制能力 |
| `/v1/logs/*`、`/v1/events` | 有界日志读取/跟随及事件历史；首版不开放通用持续事件订阅 |
| `POST /v1/manager/shutdown` | 创建明确范围的 ExitOperation，不能立即关闭 socket |

所有变更请求带 request_id、project_id、manager_run_id、预期配置版本与明确目标；ID 重复但内容不同返回冲突。存储提交后以 202 和 operation_id 表示受理，不能把 HTTP 成功解释为业务完成。状态更新带单调 revision；断线后重取快照，不按客户端缓存推断当前状态。

结构化结果固定包含 `output_version、project_id、manager_run_id、operation_id（可空）、outcome、items[]、error（可空）`。单个目标仍使用数组；每项分别包含动作结果、当前观测、目标确认与清理结果。JSON stdout 只输出数据，提示和诊断进 stderr。有限读取正常结束不构造断线错误。

拟定 CLI 退出码：0 成功/明确已受理，1 业务失败，2 用法或配置错误，3 部分失败，4 等待/操作超时，5 已取消，6 结果未知，7 连接/身份/兼容问题，8 权限或协调冲突。JSON 的机器错误码提供具体原因；异步业务变更无 `--wait` 的 0 仅表示受理，输出必须标明 accepted。`start` 的 started/existing 是管理器入口核实结果，不等于业务全部存活；`run` 启动后保持进程运行，已有 manager 时返回非零冲突。

### 11.2 CLI 形态

`dw start` 与 `dw run` 的双入口在本次设计中确定；其余命令及参数细节仍供接口评审，均不是已实现命令。

```text
dw config validate -f base.yaml -f local.yaml
dw config apply --project example-local -f base.yaml -f local.yaml
dw start --project example-local -f base.yaml --services db,api
dw run --project example-local -f base.yaml --services db,api
dw instances list --format json
dw tui --project example-local [--read-only]
dw service restart --project example-local --services api,worker --wait --wait-timeout 60s
dw operation get <operation-id> --project example-local --format json
dw operation cancel <operation-id> --project example-local
dw wait --project example-local --services api --condition alive --timeout 30s
dw recovery pause|resume|reset --project example-local --services api
dw suppression release <suppression-id> --project example-local
dw logs --project example-local --service api --tail 100 [--follow]
dw task run <declared-action> --project example-local --params-file params.json
dw tool start <declared-tool> --project example-local
dw tool attach <task-id> --project example-local [--read-only]
dw session list|resume|end --project example-local
dw manager shutdown --project example-local [--stop-daemons db,@backend] [--all-daemons] --wait
```

`manager shutdown` 的 `--stop-daemons` 接受稳定 ID、分组与逗号分隔组合，`--all-daemons` 表示全部已纳入的后台服务；两者互斥。解析在选择展开处完成，未知 ID、未知分组、空分组、与当前纳入范围不一致一律拒绝受理并指出具体项，不降级为全部后台，不从运行进程反推成员；展开后的逐服务清单冻结进 ExitOperation，受理后新增纳入不进入本次退出。

创建新管理器时 start/run 的服务选择用于纳入范围；保存范围不因未再次传入参数而丢失。新增服务按首次接入处理；现有目标按保存意图处理，启动 manager 不等于人工 start 所有业务。重复 start 命中 existing 时不增加/移除范围；显式范围不同则要求使用管理操作，不隐式修改。`instances list` 发现当前部署域零个或一个驻留管理器及诊断状态，不作为多项目管理器列表。连接、状态、补全及版本查询都不隐式启动 manager，不访问外网。

### 11.3 两类等待

- **操作等待**绑定 operation_id。先查保存结果，再有界等待状态变化；极速完成也能立即返回。一旦该操作完成，之后业务退出不会改写原操作的历史结果。
- **条件等待**绑定选定且已纳入的服务集合和条件，查询当前观测。alive 要求有效实例存活且非僵尸；stopped 要求确认已停止且无尚未核实的实例/启动执行器，不接受意图停止、disabled、unknown 或僵尸代替。
- 两类等待均有总截止时间，不因重连或单次请求重试延长。超时返回 operation_id 或未满足目标及原因；关闭等待只停止客户端等待。空目标、未纳入、断线和不兼容均不算满足，不提供 ready 条件。

manager shutdown --wait 特殊处理目标管理器自身消失：先登记等待，再提交退出请求；漏掉在线终态时，按原 run/operation 查询脱敏 ExitReceipt 或由新运行查询前次结果，核实旧 manager 进程已结束，不能把 socket EOF 当成功。回执仅证明退出清理与提交已完成，旧进程仍活时继续有界等待。状态目录另设仅含结果的回执读取位置，沿用对应本地读取授权，不让客户端绕过 API 打开私有状态文件或配置秘密；权限不足、回执不匹配或无法确认旧进程时返回结果未知。查询回执不隐式创建 manager，也不重发退出请求。

config apply --wait 按交接种类核实旧运行清理结果、部署/项目身份、原候选、nonce、新 run_id 及入口可查询；foreground exec 可以保持 PID，不要求旧 PID 消失，不能把其交接准备回执当成 shutdown 的实际退出证据。客户端断线后只查询原操作，等待超时不另起 manager。applied 与新业务实例计划启动结果分开。

TUI 状态刷新采用带 revision 的有界查询或内部通知，不据此承诺公共事件订阅接口。客户端查询不需要可写偏好目录；偏好保存失败只影响偏好，manager 必需的状态写入故障仍按第 6 节处理。

非 TTY 环境明确使用 CLI，不能启动无法交互的 TUI。路径与本地用户身份从明确配置和 OS 身份接口取得，不依赖 USER 变量或交互式 shell 初始化；项目状态与诊断目录可按部署约束配置，但固定部署锁根不可由客户端改写。访问失败显示具体路径及原因。

## 12. 前端会话、工具终端与 TUI

### 12.1 生命周期分离

Connection 是传输连接，FrontendSession 是管理器内的展示上下文，Operation 是已受理任务，ToolTask 是具有 PTY 的独立任务。提交来源只记录 origin_session_id，不建立“前端结束就取消任务”的父子生命周期。

| 事件 | 前端会话 | 工具任务与业务 |
|---|---|---|
| 返回列表/退出客户端/网络断开 | 保留至自身截止时间，可重连 | 继续执行，撤销断开连接的输入权，不重放键入 |
| 主动结束前端/前端超时 | 结束该上下文 | 已受理任务和工具继续，业务不受此事件直接影响 |
| 结束工具/工具超时 | 仍可操作 dw | 只结束工具并确认其清理，释放自身影响，不回滚已发生业务变更 |
| 业务停止、重启、移除 | 保留，失效选择显示原因 | 不因同名目标关系自动关工具；声明占用的具体任务需协调 |
| 管理器正常退出 | 按退出流程结束 | 处理工具与必要任务清理、前台停止，后台按明确范围保留或停止 |
| foreground manager 的控制终端收到 Ctrl-C | 属于 `dw run` 的退出请求，不是某个 TUI 结束 | 按管理器正常退出处理；客户端/工具终端输入与此信号源分开 |
| 管理器异常退出后新运行 | 原会话不可恢复，历史身份仍可查 | 不承诺恢复原 PTY；旧工具执行器需核实、必要时清理，不能当成自然完成 |

会话空闲时限按管理器接受的显式用户活动计算，心跳、轮询、日志和工具输出不续期；工具空闲时限按接受的人工输入计算。最长生命周期从创建时起固定，不因重连延长。单次运行用单调时钟计时，并展示可理解的截止时间；前端、工具执行和工具清理具有独立期限。

### 12.2 管理器拥有 PTY 与终端状态

每个工具建立独立 PTY、进程身份及读取循环，启动前确定初始窗口尺寸，无客户端时使用声明默认尺寸。从创建起持续读取；不等待 TUI 聚焦，不在返回列表时关闭 master FD。终端解释和输出处理放在专用工作单元，不阻塞项目协调器。

唯一 TerminalOwner 负责连续读取与增量解释；正常支持负载内，原始 PTY 字节必须先完整进入解析器，才允许淘汰回滚、历史或订阅增量，不能在解析之前套用普通日志的随机丢弃策略。解析器的部分转义序列、UTF-8 缓冲与控制字符串都有长度上限。若故障或超出已验证容量导致解析前字节丢失，立即标记 terminal_state_invalid、显示缺口并保持有界排空；此时完整屏幕快照也不可信，不能伪报已重同步。恢复需经过可验证的终端状态重建或新工具任务，不能靠重放任意尾字节猜测状态。

管理器维护主/备用屏、光标、模式、尺寸、宽字符和有界回滚；由唯一终端解释器回复工具的终端状态查询。TUI 和 CLI attach 共用终端客户端，消费带 screen_revision 的快照与增量，不能分别向同一个工具重复发送查询回复。慢客户端丢失增量时重新取得一致屏幕快照，不能从任意 ANSI 尾字节重新解释状态。

TerminalOwner 在同一所有权上下文取得 revision=N 的快照并登记后续增量，帧携带 run_id、task_id、subscription_id、base_revision 和 revision。客户端只在基准匹配时应用增量，错代、缺帧或尺寸基准变化时获取同一订阅权限下的新快照；不能一边复制屏幕一边错过 N+1。终端协议发送受限单元格、属性、光标及模式，不把工具输出原样当客户端终端控制序列执行；日志原始查看以可见转义展示控制字节，不能借输出触发剪贴板等未声明终端副作用。

PTY 采用 [portable-pty](https://docs.rs/portable-pty/latest/portable_pty/) 作为候选；终端解释器单独评估 [vt100](https://docs.rs/vt100/latest/vt100/) 等 Rust 组件，PC 实现用来对照行为和回归样例，不直接链接其 Go 代码。终端查询回复、敏感输出投影和协议增量需由 dw 适配层补齐并验证，不能假定候选库已经完整满足。首版明确支持 UTF-8、中文宽字符、主/备用屏、常用光标和清屏、颜色、控制键与窗口调整；不承诺所有终端扩展。完整兼容清单在实现阶段用固定样例验收，未经实现的能力不在 TERM 或握手中宣称支持。

进程结束、输出排空和清理完成分别记录。PTY 的 stdout/stderr 标为 merged；读取同次返回数据和错误时先处理数据，再处理结束。工具主进程退出后仍有子进程持有 PTY，按截止时间收尾并标明未排空/清理未知，不能无限等候或无提示丢弃末尾输出。

### 12.3 单输入权与敏感输出

输入租约绑定 `task_id + frontend_session_id + connection_id + lease_generation`，同一时刻只有一个拥有者。控制能力、有效前端上下文、当前租约和工具可交互阶段同时满足才能输入或 resize；只读观察者不能通过调整窗口影响所有人。断线、前端结束或前端超时立即撤销对应租约并拒绝该上下文后续输入，工具本身继续运行；重新连接有效上下文或创建新前端后重新申请，不自动重发未获确认的输入。输入帧带序号，旧租约、重复或乱序帧拒绝。

工具进入取消、超时、清理或终态时，先使全部输入租约逻辑失效，拒绝新的人工输入和 resize。单一 PtyWriter 顺序处理输入、resize、终端回复及撤销屏障；每帧记录 queued/in_flight/written、租约代际和已写偏移。未进入系统调用的旧帧丢弃；已部分写入的字节不回滚、不重放，下一写入分段前重新检查代际。阻塞的在途写入可能晚于逻辑撤销返回，所以“撤销已接受”与 writer 确认屏障完成分开；确认前不把输入权转给新拥有者，工具清理也不能忽略该在途 IO。

PTY 写适配须提供有界分段与可唤醒的就绪等待，或其他经两平台验证的停止写入机制；不能依赖 abort 专用线程。无法结束的 IO 保持 cleanup_incomplete。管理器生成的必要终端查询回复独立分类且有界，不借此接受新的人工命令；输入权占用返回 busy 和当前拥有者，不无提示抢占。

PTY 输入和终端自动回复使用有界发送队列，不在终端解析锁内阻塞写入。队列满时明确拒绝该次输入或断开输入连接，保留工具执行与观察；不能将输入字节写入普通操作事件或诊断日志。

输出策略覆盖原始字节、滚动历史、屏幕快照与诊断副本。retain_output=true 时按限额保留；false 时不保存原始历史、回滚、落盘内容或供重连读取的旧屏幕。运行中的终端解析仍保留解释后续输入输出所必需的控制状态；重连显示“未留存，后续输出开始于此”，不以快照接口重新暴露连接前的屏幕内容。终端协议须支持从新游标开始的空白展示投影，旧单元格不得因后续全屏刷新被误当新输出发送。该隐私行为纳入专门验证，不仅关闭一个日志文件。

每个观察订阅记录 attach_output_seq。终端内存对单元格及其他可显示内容保存来源输出序号；滚动、拷贝、重排或切回备用屏必须保留来源，而不是给旧文字重新标成新输出。retain_output=false 的快照/增量均通过该订阅起点过滤，起点以前的内容显示空白；慢读者重同步仍保留原投影起点，真正断线重连建立新起点。工具在连接后重新输出相同文字属于新输出，服务端仅重发已有屏幕则不属于。终端模型不落盘、不建立历史屏幕副本，结束后释放；若候选库缺少来源追踪，需在适配层补齐或换库，不能默默退回未过滤快照。

### 12.4 TUI 组织

采用 [Ratatui](https://ratatui.rs/) 与 [crossterm](https://docs.rs/crossterm/latest/crossterm/)，主界面由项目/连接/权限栏、服务列表、详情及内容区、任务区和焦点帮助组成。界面线程持有渲染状态，协议更新通过消息交付，不在绘制路径等待业务操作。详情显示多维状态、依赖、最近检查、恢复预算及所有阻塞来源；内容区切换业务日志、动作输出和管理事件，工具在独立视图内显示。

选中项与批量选择绑定 service_id，不绑定排序后的行号；刷新、排序和过滤后保留原目标或明确取消选择，不能暗中选到相邻服务。打开操作菜单再次展示实际目标与影响。空项目、首次绘制前已结束的任务和断线均有明确状态，错误不能只靠颜色表示。

日志暂停只暂停滚动，按输出游标保留阅读位置；超出保留范围给出缺口提示。提供换行、放大、返回、原始文本与本地清屏；清屏只改变本客户端显示游标，不删除服务端历史或业务文件。读取特殊文本先转义 UI 标签，不能吞掉 JSON、方括号或中文。

工具焦点内 Ctrl-C/Ctrl-D、Tab、方向键按工具语义处理，不触发服务控制。拟定 `Ctrl-A` 后接 `Esc` 返回 dw，连续两次 `Ctrl-A` 输入该字符；实际帮助随焦点显示。dw 的“取消等待”和“取消任务”是分开的动作。返回与退出恢复用户终端输入/显示状态；SIGKILL 等无法处理的客户端终止不承诺执行恢复代码。

## 13. 日志、背压与资源限额

### 13.1 来源与游标

业务日志、动作输出、管理事件、管理器/客户端诊断分别编号。每条输出至少带 `source_id、instance_generation 或 task_id、seq、timestamp、stream_kind`。普通管道区分 stdout/stderr；PTY 使用 merged，不伪造来源。日志来源失效不改变业务存活结论。

每个来源在同一短临界区取得历史快照及高水位 H，同时登记从 H+1 开始的订阅。历史分页发送，期间实时内容进入独立有界队列；随后按序衔接。历史超出保留范围或实时队列丢弃时发送 `Gap{from_seq,to_seq,reason}`，客户端显示缺口。无明确丢弃时保证同一连续订阅内有序、不重不漏；断线后仅补保留范围。

历史快照是带高水位的受限页引用/游标，不为每个客户端复制或无限固定整段历史。页引用、待发送数据及快照副本共同计入全局额度；尚未发送的页被淘汰时给出对应 Gap。每订阅独立累计丢失区间和原因，Gap 使用预留控制位置，在后续数据前发送，不把丢失通知丢进已满的数据队列后再次丢弃。无法发送时在明确期限内关闭该订阅，保留重连后核实游标的依据。

每个订阅具有独立 subscription_id、游标和额度，关闭一个视图不关闭共享来源或其他订阅。客户端面板带 view_generation，切换服务后丢弃旧订阅迟到内容。终端屏幕流与普通日志流使用不同协议，前者缺增量重取屏幕，后者缺记录报告 Gap。

### 13.2 文件和标准流

文件日志按已打开文件身份跟随，并核对路径当前身份，处理 rename 轮转和原文件截断；旧文件尽量有界读完后转新文件，不能保证的间隙明确标记。文件不存在时按有界频率重试，显示“等待创建”；权限不足、读失败与来源关闭单独呈现。

UTF-8 按流增量解码，残缺字符跨读取保留，超长行按字节限制分段并标记。管道或文件读取先写有界缓冲/落盘队列，不同步调用 socket 发送。无人查看也持续排空前台和工具输出；慢读者只影响自己的订阅。

上述普通日志丢弃规则不用于 PTY 解析前的数据通道，PTY 先遵守第 12.2 节的解释完整性规则，再向历史/订阅分发。source close 和结束游标同样作为控制结果保存，不能因队列满丢失最终输出位置。

### 13.3 统一限额台账

| 资源 | 限额方式 | 达到限额时 |
|---|---|---|
| 待受理控制请求、在途操作 | 队列长度、总并发及每目标占用 | 受理前明确拒绝或说明已受理排队；保留停止/取消额度 |
| 检查和有限执行器 | 独立并发、执行/清理时限、输出额度 | 观测延迟可见，慢目标不耗尽其他控制能力 |
| 同一批次的启动命令 | `limits.max_parallel_starts`（缺省不限） | 目标在获得名额后才执行；停止与强停不排队 |
| 日志历史、每订阅队列 | 同时限制字节与条数、单条最大字节 | 淘汰有界历史或断开慢订阅，发送可见缺口 |
| 工具和前端会话 | 数量、执行时限、空闲时限 | 新建明确拒绝；已受理对象按生命周期处理 |
| 连接、待握手、订阅及历史读取 | 总数量、按 principal/项目额度、快照/引用页/队列总字节和空闲期限 | 受理前拒绝或明确结束超时读取；不能靠不创建前端会话绕过额度 |
| 终端状态 | 最大行列、单元格、回滚、快照及输入队列字节 | 拒绝非法尺寸，限制回滚，慢订阅重同步或断开 |
| 持久历史及输出文件 | 保留时间、总字节、轮转、磁盘低水位 | 清理可淘汰历史；活动控制/未决记录不可删，持久写失败显式受限 |
| 管理器诊断日志 | 单文件容量、保留份数、总字节 | 按策略轮转或截断并写标记；写入或轮转失败仅标诊断受限，不影响管理与控制入口 |

不设产品层面的服务数量硬上限，但所有队列与缓存有可配置的有限默认值，不能以服务数不限承诺内存无限。验收必须列出实际配置、服务/任务数量和资源预算。任何丢弃只适用于可丢的输出/历史；已受理变更、未决预算和活动占用不得被容量策略静默移除。

### 13.4 管理器诊断日志轮转

部署根下的管理器诊断日志由管理器进程与交接 helper 以追加方式打开，是唯一需要持久落盘且随运行时长增长的自身诊断输出。它必须有界：容量上限、保留份数按部署配置确定，缺省值有界（示例：单文件 8 MiB、保留 1 份历史、总量不超过 16 MiB）。超过上限时按固定策略轮转或截断尾部，只保留最近内容。

轮转只由管理器的写入侧在容量检查时触发，客户端查询、重开界面、反复重连、服务启停与检查都不触发截断，也不影响其他客户端已保留的内存日志历史（那是独立台账）。轮转或截断必须在文件中留下可辨识标记行，包含时间、原因与被丢弃的范围；该标记同时作为事件记录，便于客户端重新读取时区分轮转与断流，不显示为连接故障或管理器故障。轮转后客户端读取只看到保留区间，需要说明截断而不是伪造连续性。

轮转只作用于该日志文件，不改变控制状态、停服意图、暂停、恢复预算、计划启动资格或会话；状态写入失败与日志写入失败分别报告。路径不可写、磁盘满或 rename 失败时保留现有文件、继续管理，在诊断中标注轮转未完成并按有界退避重试，不因日志故障停止服务管理或关闭控制入口。

## 14. 本地权限与诊断

读取与控制 UDS 分开配置访问目录及权限，默认仅项目所属用户可访问。需要共享只读时，对读取入口显式授权本地 UID/组；控制入口保持独立。连接能力取入口、OS 对端身份和本地授权的交集，每个请求执行前检查。平台适配必须验证真实对端身份，不能相信请求中的 uid 字段。

有控制资格的用户选择只读后，该连接及前端会话固定只读；升级需显式新建控制连接。只读可管理自己的显示上下文，不能启停、预算重置、取消业务/工具任务、创建工具、获取输入或 resize。后台恢复策略不因只读客户端存在而暂停。对象 ID 不是权限凭据，读取工具输出也需经过授权及留存策略。

前端记录创建者本地 principal；resume/end 校验 principal、project_id、run_id 与有效期，恢复能力取当前连接授权和原会话能力的交集。只读连接不能通过恢复旧控制会话取得控制权；需要控制时显式建立新的控制会话。工具输出与输入按当前授权分别校验，持有 task_id 不等于输入授权。

SDK 连接池按 project、run、socket 路径及 capability 隔离，--read-only 不复用控制入口的 HTTP/WebSocket 连接。每条连接握手固定能力，服务端逐请求再次核对对象归属；项目或运行变更必须重新握手，不把重连到新 manager 当作原会话复活。

这些规则不隔离拥有相同 OS 身份完整权限的恶意进程。已声明 shell 以 manager 的身份执行，是明确授权能力，不是沙箱。普通服务 API 只允许 YAML 中声明的命令与参数，不将任意字符串拼入 shell；用户需要的交互 shell 通过独立工具能力提供。

配置快照、脚本请求及必要执行环境以私有文件权限保护，普通查询返回脱敏形式和来源。不能假定仅脱敏 argv 就覆盖 shell 脚本和业务输出中的秘密；工具敏感留存与业务日志访问由接入配置明确。普通事件不保存键入、凭据或完整敏感环境。诊断包默认只含版本、脱敏配置摘要、任务/实例标识、状态与错误，不自动打包业务日志、完整状态文件或脚本请求。

诊断需要明确区分：配置错误、连接/权限、实例冲突、身份无法确认、动作失败、业务条件失败、检查未知、持久状态故障、清理未完成和输出丢失。每类给出关联 ID 与本地诊断位置；查询不截断管理器日志、不自动检查更新，不依赖外网。

## 15. 验证策略与 PRD 追踪

本轮仅做文档和源码静态审阅。以下是进入实现后必须执行的验证计划，不表示已经通过测试。

### 15.1 功能域映射

| PRD 功能域 | 设计位置 | 主要交付 |
|---|---|---|
| F01 配置与接入 | §5、§7、§10、§14 | 严格 YAML、两种适配器、有效快照与显式应用 |
| F02 服务启动与接续 | §7—§10 | 实例确认、有限启动等待、保存范围与接续 |
| F03 观察与健康判断 | §9 | 存活/僵尸/卡死/未知、阈值与代际 |
| F04 自动恢复 | §6、§8、§9 | 有限预算、间隔与退避、稳定窗口重置、来源与恢复成功条件 |
| F05 操作协调与维护命令 | §6、§8 | 统一占用、取消、维护步骤、强组与清理 |
| F06 TUI | §12、§13 | 稳定选择、状态详情、日志与工具焦点 |
| F07 CLI | §11 | 同一协议、结构化输出、两类等待与帮助 |
| F08 日志与事件 | §13、§14 | 来源、游标、缺口、业务日志与管理器诊断日志轮转、敏感信息 |
| F09 交互会话 | §12 | 前端/工具分离、重连、输入权及各自超时 |
| F10 驻留管理器、接续与退出 | §6、§10 | 驻留、唯一管理权、失败退出及新运行放弃 |
| F11 分组与操作范围 | §8、§11、§12 | 固定目标、去重、不扩围、配置成员 |
| F12 只读访问 | §11、§14 | 服务端能力校验、主动只读及新连接升级 |
| F13 本地实例与连接兼容 | §10、§11 | 发现、握手、过期入口与兼容提示 |
| F14 依赖与启动诊断 | §8、§9、§12 | 基础依赖视图、阻塞原因及阶段耗时 |

### 15.2 验收覆盖分组

下表覆盖 A01—A76；分组用于安排验证，具体通过条件仍以 PRD 原条目为准。

| 验证组 | 验收编号 | 重点方法 |
|---|---|---|
| 首次接入、两种实例与状态核实 | A01、A02、A09、A20、A48、A49、A50 | 可控前台程序与后台脚本；脚本结果和真实实例交叉组合 |
| 观察、人工意图与恢复 | A04、A05、A06、A07、A08、A26、A27、A41、A54、A57 | 可控时钟/检查序列；预算代际、预期退出、成功/失败/未知阈值 |
| 并发、依赖、取消及强组 | A03、A10、A11、A21、A22、A23、A24、A25、A28、A55、A56、A59 | 并发相同目标、停止击中执行空档、组内故障与独立目标同时推进 |
| 驻留、退出、崩溃及接续 | A12、A15、A16、A42、A47、A51、A52、A60 | 关闭全部客户端；正常/失败退出；对每个持久化与执行边界注入崩溃 |
| 配置、应用及存储故障 | A17、A18、A19、A39、A40、A44 | 显式零值、路径/环境、旧范围清理、磁盘满/权限/损坏及迁移失败 |
| 日志、终端与显示 | A13、A14、A29、A30、A31、A32、A33、A34、A45、A53、A58 | 编号输出、轮转、UTF-8 分片、窗口、断线、输入租约与敏感留存 |
| CLI、权限、兼容与等待 | A35、A36、A37、A38、A43 | 原始协议绕过 UI 的拒绝验证，版本矩阵、极速完成、空/离线查询 |
| 容量、隔离与长期运行 | A46 | 声明负载下测量两项 1 秒指标、容量拒绝与资源回收趋势 |
| 部署单实例与双启动入口 | A61、A62、A63、A64 | 跨用户/项目/路径并发争用，重复 start/run，前台托管及双路径配置交接 |
| 身份证据、恢复时间语义与日志容量 | A65、A66、A67、A68、A69、A70 | 复用定位信息与跨启动代际证据、稳定窗口与退避注入、准备动作来源注入、退出范围表达错误、诊断日志超限轮转 |
| 启动裁决、卡死处置与命令级步骤 | A71、A72、A73、A75 | 构造“命令失败但实例存活”的三种裁决；在手动停止窗口内触发卡死检查；检查命令只告警不自杀后由 dw 处置；各命令分别声明四类步骤并覆盖前置失败、专用重启、只读命令与旧字段残留 |
| 运行时目标与展开顺序 | A74、A76 | 运行时目标：给出/未给/同时声明静态目标/首个失败四种；乱序传入服务与分组并含重复项，核对输出与执行顺序 |

### 15.3 必须优先验证的故障窗口

1. 同时 start、stop 到达重启空档、取消后迟到检查、旧实例退出通知到达新实例建立之后；验证只有一个执行者且无迟到启动。
2. runner 创建、身份保存、gate 放行、首动作开始、结果保存各边界终止 manager；验证 reserved 不丢、未知不重放、已执行动作不重复计次。
3. PID/PGID 复用、僵尸、后台脚本结束但实例未变、脚本非零但服务已启动、旧工具仍存活；验证身份核查及保守清理。
4. 强组停止和启动分别失败，同时有独立目标；验证全组停止屏障、对应抑制、无自动回滚及无范围扩张。
5. 退出 A 已停、B 强停失败，再重连旧 manager 与建立新 run 分别测试；验证只有新运行放弃旧退出，且清理/人工限制不被一并释放。
6. 终端无客户端大输出、备用屏重连、双客户端争输入、尺寸变化、敏感输出关闭后重连；验证可用性、输入不重放及内容不越过留存策略。
7. 数据保存失败时分别处于受理前与副作用后；验证不会假报完整成功、不会清零预算或绕过未决执行。
8. start 提交回执晚于 stop/cancel 到达；强组失败与兄弟步骤准入同时发生；验证 mutation_seq 与执行栅栏阻止迟到放行。
9. config apply 受理后断开全部客户端，分别在旧退出、候选读取和新启动阶段注入失败；验证冻结快照、有限交接所有者及结果回执，不多起 manager。
10. 正常退出先于 CLI 建立等待、退出包含强依赖组失败、运行目录被清理；验证退出回执、根来源抑制与稳定项目锁。
11. coordinator/store/executor/reader 异常结束、完成通道拥塞、PTY 部分写入时撤销租约；验证监督降级、关键结果不丢及清理未完成不释放。
12. 多个慢历史请求、Gap 与数据同时满队列、PTY 解析前流中断、旧屏幕重排后重连、只读连接恢复旧控制会话；验证总容量、敏感投影和权限交集。
13. 两用户、不同项目/状态目录和配置同时启动，锁已持有但 socket 不可连接，固定根缺失或不可写；验证只产生一个实际控制者，拒绝用户目录回退，CLI/TUI 多连接不占用管理权。
14. run 作为 PID 1 或系统托管进程时配置应用，在旧线程排空、锁继承、exec 失败及新入口发布各处注入故障；验证 PID/托管关系保持、新 run_id、三把锁连续独占，失败不转后台、不重复启动或误报实际退出。
15. 后台定位信息指向已被其他进程复用的 PID，分别在证据一致、证据矛盾、证据不可读、跨部署启动代际四种输入下观测；验证只有证据矛盾才判 confirmed absent 并放开启动。
16. 恢复预算在稳定窗口边界两侧注入退出（恰达窗口、差一个采样周期、窗口后被立即杀死），并在退避切换点注入人工 start；验证重置来源可区分、已排定时刻不被人工操作改写、耗尽后不补发。
17. 诊断日志在容量边界处注入 rename 失败、磁盘满与并发写入；验证轮转标记可见、客户端不把轮转读成断流、管理继续且状态写入不受影响。

单位验证针对状态归约、计划和序列边界；集成验证使用真实 OS 进程、UDS、PTY 与文件轮转；Linux/macOS 均执行平台适配测试。Rust 编译检查与 Clippy 用于类型和静态问题，并发仍需可控调度、取消交错及压力验证，不能把编译通过当成进程身份、跨进程状态或崩溃一致性已经正确。

脚本接入验收增加 Python 虚拟环境、shell 参数含空格/等号、解释器缺失、输出缓冲、脚本后台化及子进程遗留；完整场景见 [脚本协议 §10](SCRIPT-PROTOCOL.md)，覆盖退出码/响应/实际状态矩阵、PID 复用、旧响应、多个候选、僵尸、截止时间及强停范围。

本地文件验收增加部分写入、空间不足、文件/目录同步失败、rename 前后崩溃、提交确认丢失、临时文件残留、权威快照缺失/损坏、初始化中断、未知新版本、迁移失败及备份不可自动回退；同时核对同一快照中的意图、预算、操作和计划票据一致，完整快照开销计入容量验收。它们细化 A17—A20、A27、A40、A45、A46、A48、A50、A56、A60 的执行方式，不改变原通过条件。本轮仅规定验证场景，尚未运行实现测试。

### 15.4 性能与容量验收记录

不预设未经测量的最大服务数。每次报告必须记录 OS/架构、单机或容器及其 CPU/内存限制，前后台服务数量、输出速率/长行、检查频率与耗时、并发操作/工具/会话/客户端数量、所有缓存和队列额度、持续时间与循环次数。

在约定健康负载下分别测量：请求发出至明确受理/拒绝不超过 1 秒；管理器得到有效观测至已连接 TUI 显示不超过 1 秒。不能用业务启停总耗时替代第一项，也不能用探针周期掩盖第二项。报告逐请求结果、最大值及分位数，发现超出必须给出原因，不能只报告平均值。

慢脚本、慢读取、大输出和容量满分别注入；无关服务的受理/拒绝及观测到显示仍按上述两项 1 秒目标逐样本验证，容量满的明确拒绝也计入反馈时延，不能只证明最终有所响应。已受理请求无静默丢失，拒绝信息明确，内存/FD/执行器/订阅随保留策略回收而不持续增长。长期运行时长和负载数值按 PRD 的验收准备表填写，并与结果一同保存；这些是验收条件填写，不重新讨论首版范围。

## 16. 实现顺序与设计风险

以下为建议的内部实现顺序，全部完成才构成 PRD 1.5 首版，不将已确认功能挪到后续版本。本轮不执行这些阶段。

| 阶段 | 内容 | 进入下一阶段的条件 |
|---|---|---|
| 1. 契约与最小驻留 | Rust 模块依赖与领域模型、配置、状态存储、部署锁与项目锁、start/run、握手、监督及只读快照 | 部署域唯一实例与启动模式成立，关键任务失效不继续派发 |
| 2. 两种服务及协调核心 | 身份、执行边界、前台/后台适配、人工意图、操作查询 | 实际启停可确认，并发和崩溃窗口不会重复启动 |
| 3. 恢复与批量控制 | 检查阈值、预算、稳定窗口与退避、提交栅栏、依赖/强组、维护/清理、退出回执与接续 | 取消、失败退出及 A60 的持久行为闭合 |
| 4. 完整客户端 | CLI/TUI、只读权限、日志、前端和工具终端 | 无客户端运行、重连、输入权、日志连续性和敏感留存通过 |
| 5. 系统验收与交付 | 双路径配置交接、两平台/容器、故障注入、容量与文档 | 全部 A01—A76 及声明环境验收通过，限制可解释 |

| 主要风险 | 本设计的约束与验证重点 |
|---|---|
| 外部脚本副作用不可与状态文件原子提交 | gate 缩小窗口，used/reserved 保存不确定性；不宣称 exactly-once，未知先核实 |
| macOS/Linux 进程身份和进程组语义不同 | 平台适配与 PID 复用/孤儿实测；身份不确定时拒绝处置，接入契约排除逃逸副作用 |
| 旧前台标准流和父子关系不可重建 | 首版明确受限接续和清理路径，未确认结束不创建替代实例 |
| 终端解析比普通日志复杂 | 优先验证 Rust 终端候选组件的主/备用屏、中文、查询回复与敏感重连；PC 提供行为对照，限制能力必须准确声明 |
| 完整快照写入成本及输出争用磁盘 | 单写入者、有界控制记录、输出独立额度；验证快照规模、临时空间、同步延迟及故障后真实状态 |
| 同名服务、状态位置及外部管理器重叠 | 稳定 ID、唯一管理权、已知资源认领；外部 watchdog 停用及黑盒目标由接入验收落实 |
| 部署锁退化为用户锁、run 交接破坏托管 | 固定系统级锚点与部署权限、拒绝静默回退；原 PID 受控 exec，区分交接准备与实际退出回执 |
| 工具 shell 可以绕过受控业务入口 | 明确权限和目标声明；通用交互不声称自动理解或回滚任意 shell 行为 |
| Rust 异步取消与阻塞 IO 生命周期不同 | 协作取消、唯一退出等待者、专用文件写入/PTY 资源；不能以 Future 或句柄释放代替业务停止确认 |

下一次技术评审重点是上述执行、身份、持久化和终端协议能否在两平台兑现。本方案不再新增产品范围确认项；服务命令、卡死判据和负载参数按 PRD 接入准备表填写。后续实现不得以 PC 的默认行为覆盖本方案所承接的 PRD 1.5 规则。


### 0.16.0 控制与配置扩展

- actions 的 command/cwd/env 中原文服务 ID 引用编译为字面片段或 ServiceId 片段，逐目标执行前物化；普通环境展开结果不再次扫描，literal_args 与美元转义沿用既有规则。物化后的 cleanup 才进入持久状态。含动态模板的冻结候选使用格式 2，无模板和历史候选保留原摘要。
- 服务执行、计划与提交共用有效配置动词解析，标准 Action 身份参与计划摘要、请求去重与合并。裸维护名称和 task:/sequence: 别名指向同一身份；重名 action 继续通过显式任务入口调用。生命周期与维护任务的执行语义保持区分。
- `StopUntilRecovery` 是独立标准动作，CLI 为 `service stop --until-recovery`，API 可使用 stop_mode。保留原 desired、停止 fence/claim/清理及确认；准入暂停防止旧操作释放 claim 后新恢复抢入。抢占记录绑定 stop ID 与交集 service_uid，只豁免该来源产生的取消抑制。它不保证停服窗口或重置预算。
- 状态格式升级为 2，业务启动前备份迁移旧格式。旧版本拒绝新状态；包含新模板的候选也不能由旧二进制接续。start/reload/apply 共用基础环境过滤，继承的 DW_ROOT 仅用于路由，显式配置值仍有效。


### 0.16.1 临时停止的一次启动资格

StopUntilRecovery 的成功目标在确认 absent 且原 desired=running 时，和停止终态同次写入 ResumeTicket，绑定 service_uid 所在记录、intent_revision、instance_generation 与 stop_operation_id。派发使用 source=resume 的 Start，不分配故障 attempt、不占 reserved、不修改 used/next_allowed_ms；一次资格在准入提交中消费，重复派发在锁内重检资格后拒绝。失败的该次启动不重发资格，之后的自动重试走 recovery。人工生命周期变更和新实例观测作废旧资格；暂停、依赖、检查与安全限制仍有效。状态格式 3 明确区分旧版仅保留 desired 的语义。


### 0.17.0 Sidecar 配置激活

sidecar 是 ServiceConfig 上缺省 false 的角色，不是新的进程模式。启动范围在显式选择后补入所有 sidecar；运行时服务控制的选择器保持原范围。首次登记与既有登记的期望状态分别处理：新 sidecar 创建管理记录，已登记且 desired=running 的 sidecar 在每个 manager run 的启动阶段以 Source::Initial 受理；人工停服、暂停、执行不确定和必要清理保留。

热加载仅激活新增／新标记／重新启用目标：配置引用与新增管理记录同次保存，失败时恢复原记录；新配置发布后仍持有 reload 围栏，先按冻结的 intent_revision 受理 sidecar 初始启动、保存 claim，再重启观察器和解除围栏。初始准入只对内部 sidecar 激活请求开放 reload 围栏例外，并检查配置 revision、真实角色及运行控制；人工启停更新后的意图不能被迟到初始请求覆盖。结果提供独立启动 operation ID，业务失败不回滚已提交配置。

sidecar=false 跳过序列化以保留旧配置摘要；sidecar=true 的候选采用冻结格式 3，新 reader 支持格式 1/2/3，状态格式与 Source 类型保持原样。


### 0.18.0 服务运行时启动参数

`allow_runtime_args` 是服务级能力，可由 defaults 继承。只有显式 start/restart 可提交 `runtime_args`，动作参数仍使用独立的 params 映射。原始数组按序保存，不经过命令模板与 Shell 解释。服务记录的参数与运行意图、操作快照同次持久受理，失败撤回。执行器仅对启动主命令的副本追加快照中的参数。组合重启的停止阶段、前后步骤和检查均使用原命令。

计划摘要绑定显式修改方式和每个目标实际使用的动态参数。请求身份区分省略、重置、替换及参数顺序，操作合并还核对冻结的参数快照。实例记录只在 dw 启动或确认专用重启后的新实例时记录参数摘要。外部接管缺少依据时，带参数 start 拒绝报告已生效。公开计划、状态及操作查询展示数量，实际值仅保存在私有控制记录中。

普通 stop 和解除管理清空参数。其余启动来源沿用当前登记的参数，包括恢复、计划启动、临时停止后的拉起、sidecar 和序列生命周期阶段。配置切换和 manager 重新接续检查保存的参数是否仍获授权。状态格式 4 兼容迁移旧数据，开启参数授权的冻结候选使用格式 4。
