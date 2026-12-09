# dw 重点模块详细设计索引

版本：0.3<br>
日期：2026-12-08<br>
状态：模块设计草案，供接口与行为评审；不包含实现代码<br>
需求基线：[PRD 1.6](../PRD.md)<br>
架构基线：[技术设计 v0.8](../TECHNICAL-DESIGN.md)

七份模块文档把已认可的总体方案细化为资源所有权、状态转换、消息契约、失败路径和验收场景。继续使用 Rust、单个本地状态快照及前后台两种服务适配。本次按已确认需求收敛为每台机器或每个独立容器一个驻留管理器、一个当前项目、多 CLI/TUI，并提供 `dw start` 后台启动与 `dw run` 前台常驻；不引入 SQLite、业务 ready、自动扩围或工作流平台。旧稿见 [模块 v0.1 冻结索引](../archive/design-v0.1/README.md)。

## 1. 文档与阅读顺序

| 文档 | 主要解决的问题 | 总体设计对应 |
|---|---|---|
| [01 操作协调与自动恢复](01-COORDINATION-AND-RECOVERY.md) | 谁决定下一步、何时持久受理、停止如何优先、依赖/强组/恢复如何推进 | §3—4、§6、§8—9 |
| [02 执行器与服务适配](02-EXECUTION-AND-ADAPTERS.md) | 进程归谁等待、执行许可怎样放行、如何确认真实实例及必要清理 | §5.4、§6.3、§7 |
| [03 本地状态存储](03-LOCAL-STATE.md) | state.json 保存什么、提交未知怎样接续、损坏及满盘时如何限制 | §6、§10—11 |
| [04 管理器生命周期](04-MANAGER-LIFECYCLE.md) | 驻留/唯一权、正常及失败退出、新 run 接续、配置交接和监督 | §5.3、§10 |
| [05 配置加载与生效](05-CONFIGURATION.md) | YAML 存在性合并、环境/来源、能力校验、冻结候选及旧控制归并 | §5 |
| [06 输出与交互终端](06-OUTPUT-AND-TERMINAL.md) | 日志连续性、无客户端排空、工具重连、输入撤销及敏感内容留存 | §12—13 |
| [07 API 与客户端](07-API-AND-CLIENTS.md) | 读取/控制能力、请求去重、两类等待、CLI/TUI 一致行为 | §11—12、§14 |
| [业务脚本协议](../SCRIPT-PROTOCOL.md) | 推荐 v2 三字段响应、兼容 v1 完整字段、OS 身份与资源观测、身份判定、启停结果矩阵与旧脚本兼容 | 独立线协议契约，02 负责接入 |

建议先评审 01、03、02 的“决定—保存—执行”链，再看 04、05 的启动/退出/配置链，最后评审 06、07 的客户端及数据通道。文档数量不代表 crate 数量；首版仍为一个 Cargo package、一个公开 dw 二进制和内部模块。

## 2. 模块依赖与控制方向

```mermaid
flowchart TB
  UI[CLI 和 TUI] --> SDK[Client]
  SDK --> API[本地 API 与权限]
  API --> CO[Coordinator]
  CFG[配置加载与冻结] --> CO
  CO --> DOMAIN[纯领域规则]
  CO --> STORE[本地状态写入者]
  CO --> EXEC[执行器与服务适配]
  EXEC --> CO
  CHECK[只读检查] --> CO
  EXEC --> OUT[日志和工具终端所有者]
  OUT --> API
  CO --> VIEW[不可变查询视图]
  VIEW --> API
  BOOT[Bootstrap 与 Supervisor] --> CO
  BOOT --> STORE
  BOOT --> EXEC
  BOOT --> OUT
```

domain 只处理输入事实并产生决定，不执行 IO。application 拥有权威领域状态，外部 adapter 回传事实；日志、检查、客户端或任务回调不能自行发起恢复。资源专属所有者管理 Child、FD、文件、PTY、输入和输出缓冲，supervisor 负责其生命周期，所有权不能用一个全局锁替代。

## 3. 共同身份与版本

| 名称 | 作用与生命周期 |
|---|---|
| deployment_id / deployment_scope | 固定安装级身份与 machine/container 部署域；不由 project_id、用户或状态路径另造唯一权 |
| launch_mode | manager 的 detached/foreground 运行方式；分别由 start/run 选择，不等同于服务模式 |
| project_id / store_id | 配置项目身份与持久目录身份；重连、manager 重启不改变 |
| service_id / service_uid | 配置引用名称与本次服务登记；同名重新登记分配新 UID |
| manager_run_id / run_id | 同一逻辑运行身份的对外/内部称呼；真实启动或成功受控 exec 建立新代次，PID 可以不变；重连与重复 start 不变 |
| handoff_kind | process_exit / exec_replacement；区分实际进程退出交接与保持 PID 的运行替换 |
| instance_id / instance_generation | 业务实例身份和领域代次，连同 OS 出生信息核查；不是脚本 PID |
| operation_id / step_id / invocation_id | 用户操作、计划步骤、一次实际脚本调用；不相互代替 |
| request_id / request_generation | 一次 API 受理的去重身份及已持久公布的接收世代 |
| config_revision / candidate_digest | 生效行为与环境的配置标识，以及包含来源清单的不可变候选标识 |
| state_revision / revision | state.json 的持久版本；API 使用 state_revision，CommitAck 使用 revision |
| view_revision | 当前 run 的内存查询视图版本；观察更新可使其变化，不证明新控制已落盘 |
| intent_revision / dispatch_epoch | 持久意图版本与本运行内即时执行栅栏；旧提交回执不能覆盖较新栅栏 |
| check_generation / source_epoch / lease_generation | 检查、输出来源、输入租约各自的代次；不能统一为一个全局 generation |

不同边界分别定义 DTO 并显式转换，脚本协议字段仍以 SCRIPT-PROTOCOL.md 为唯一来源。存储格式、API 版本和脚本版本独立演进，不能用一个 schema_version 同时控制三者。事件中的不适用关联字段显式为空，不使用看似有效的假 ID。

bootstrap 按 DeploymentLease → RootLease → ProjectLease → 资源锁取得唯一权；部署根为安装级固定位置，不能回退成用户/项目级锁。三把管理锁不被业务、普通 helper 或客户端持有；foreground 配置交接仅允许同一可信 dw 后继受控继承，保持原进程托管关系。锁身份与控制快照不可互相替代。

## 4. 共同消息契约

| 交互 | 决策/资源所有者 | 完成依据 |
|---|---|---|
| SubmitOperation → AdmissionResult | API → coordinator | 已提交才 accepted；未知返回查询关联而非伪报拒绝后重新执行 |
| CommitCandidate → CommitAck/CommitRejected/CommitUnknown | coordinator → StoreWriter | 原子发布并完成所需同步；结果未知不等于回滚 |
| PrepareExecutor → ExecutorPrepared | coordinator → execution owner | 已登记未放行执行者、OS 身份和移交的唯一 gate 写端，不是业务已启动 |
| ExecutionPermit / GateReleaseHandle → ExecutionEvent | coordinator 最终放行，execution owner 回事实 | 当前许可核对后一次非阻塞写入，成功写入为放行点；执行者不缓存旧许可迟到放行 |
| ScheduleCheck → Observation | scheduler → check worker → coordinator | 有界且关联当前实例；检查器不作业务处置 |
| Freeze/StageCandidate → DurableRef | config → StoreWriter | 冻结候选已经持久；不是应用完成 |
| PublishReceipt → ReceiptRef | 生命周期 → StoreWriter | 来源于已提交结果；ExitReceipt 还需真实进程退出，exec 交接准备回执只证明旧逻辑运行已完成准备 |
| OpenSubscription / RevokeInput | API → 输出/会话所有者 | 来源代次和权限有效；输入撤销须收到 writer 屏障完成 |

不可丢完成结果按已登记工作预留容量；有界检查结果必须被处理，不能通过合并最新值跳过中间 unknown/fail 而错误累计连续阈值。仅 UI 最新快照可以合并；输出数据可以按协议丢弃并报告 Gap。控制、检查、输出和持久化队列分别限额，不让慢读者堵住停止命令。

## 5. 跨模块评审主线

| 主线 | 必须同时成立的条件 |
|---|---|
| start/run | 固定部署域唯一权 → 项目状态锁 → 启动模式与握手；相同 start 返回已有状态，所有重复 run 冲突；多客户端独立 |
| 人工启动 | 固定合法目标 → 持久运行意图/准入 → 注册执行器 → 当前许可 → 真实存活确认；已有合法实例不重复启动 |
| 启动期间人工停止 | 即时栅栏先阻止旧放行，停止意图再持久保存；已放行执行者核实清理，不能只撤销 Future |
| 强组重启 | 范围不扩张、组内全部必要停止成功才启动；一个失败中止本组后续，独立组继续 |
| 自动恢复 | 当前证据、意图/暂停/安全状态、预算和间隔均满足；一次尝试首动作开始记一次 |
| 管理器退出 | 前台及明确选择后台的停止、任务/输入/输出必要清理、持久终态/回执均完成；失败仍可连接 |
| 新管理器接续 | 先唯一权与完整状态，再核实旧执行者/实例；只解除旧退出根控制，不消除其他事实和人工选择 |
| 配置应用 | 冻结内容和确认范围 → 旧范围清理 → detached 有限 helper 或 foreground 受控 exec → 同一候选新 run；保持原模式与托管关系，不自动回滚或重放 |
| 终端重连 | 任务继续、代次/能力有效、屏幕投影及增量连续；旧输入不重放、敏感旧内容不泄漏 |
| 实例定位证据（v0.7） | 基础定位信息可选附加身份证据；证据一致按既有判定，证据矛盾才判 confirmed absent 并放开启动，缺失或不可读保持 unknown，跨启动代际按不可核实处理 |
| 恢复时间语义（v0.7） | 稳定窗口在观察侧按实例真实存活起点计时并重置预算；退避在同一次恢复终态提交中排定；隐藏的重置或排定不改写人工操作与已定时刻 |
| 动作注入（v0.7） | 已声明动作与实例检查取得同一快照的来源与已用次数；两通道一致，不写入业务日志、业务进程环境或状态文件 |
| 退出范围表达（v0.7） | 分组与“全部后台服务”在受理时展开为稳定 ID 集合并冻结；错误表达拒绝，不降级为全部、不从运行进程反推成员 |
| 启动存活裁决（v0.8） | 命令失败而实例已核实存活时，按服务声明决定归类与依赖传播；僵尸、缺失或身份不可核实一律判失败，裁决不改写存活确认 |
| 卡死处置边界（v0.8） | 检查命令只判定、告警与采集诊断，不停止进程；处置由协调器执行。检查派发前检查目标占用，被占用时本轮置 unknown 且不进入计数 |
| 运行时目标（v0.8） | 维护命令目标可由调用提供，静态声明与之互斥；按目标顺序逐目标执行全部步骤与收尾，失败后其余标记未执行，逐目标结果独立 |
| 命令级步骤（v0.8） | 前后置步骤绑定到具体命令；服务级集合已删除，只读定位与卡死检查命令禁止声明；步骤只展开一层 |
| 展开顺序（v0.8） | 目标解析保留声明与传入顺序并按首次出现去重；顺序用于展示与选择，不替代依赖调度 |
| 诊断日志容量（v0.7） | `manager.log` 由写入侧按容量策略轮转并写标记；查询与重连不触发截断，失败仅标诊断受限，不影响控制状态 |

脚本执行结果、业务后置状态、清理结果和持久提交结果分开展示。例如 stop 报错但业务已停止仍保留动作失败，不发无目标强杀，也不自动继续本次 restart 的启动。

## 6. 验收组织与当前边界

模块中的场景细化 PRD A01—A70，不把模块完成等同于首版完成。每份文档列明负责的 F/A 条目；跨模块需要共同验证的时序按上表组织，避免各组件单独成功而组合后出现第二实例、旧输入写入或控制记录丢失。

实现后的验证分三层：纯领域状态转换与可控消息交错；真实 OS 进程/文件/UDS/PTY 故障；声明负载下的两项 1 秒指标及资源回收。macOS/Linux 均验证，记录机器/容器限制、服务/输出/检查/客户端规模，不能只以 Rust 编译通过或平均延迟作为结果。

本次产物是七份模块设计及本索引；没有新产品范围需要确认，没有创建实现工程、业务脚本或运行配置。后续接口冻结需在这些契约内解决平台同步、进程身份、gate 放行和终端解析验证，不以削减已确认行为规避失败。
