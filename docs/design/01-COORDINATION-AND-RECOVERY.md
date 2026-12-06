# dw 操作协调与自动恢复模块设计

文档版本：0.2  
日期：2026-12-04  
状态：详细设计草案，不包含实现代码  
需求基线：[PRD 1.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/PRD.md)  
架构基线：[技术设计 v0.5](/Users/zhouyuan/Develop/github/deamon-watch/docs/TECHNICAL-DESIGN.md)  
脚本契约：[dw-script-v1](/Users/zhouyuan/Develop/github/deamon-watch/docs/SCRIPT-PROTOCOL.md)

本模块决定“是否允许执行下一步”，统一人工操作、自动恢复、计划启动、维护和退出清理。它保存业务意图、占用、预算及操作进度，将进程执行、检查和文件保存交给资源所有者；没有一个执行器或检查回调可以自行触发下一次启动。

## 1. 职责与所有权

`domain` 提供纯状态归约、准入和计划规则；`application::coordinator` 是每项目唯一领域状态写入者。领域层不依赖 Tokio、文件、HTTP、PTY 或 TUI。固定的操作来源、状态和适配器类别用 enum 表达，服务/运行/步骤等标识用不同 newtype 表达，具体类型布局在实现时冻结。

首版每机器/独立容器只存在一个当前项目协调器所属的驻留管理器。bootstrap 在建立可变管理态前按顺序持有 DeploymentLease 与 ProjectLease；coordinator 接收已核实的部署/项目/run 上下文，不能自行另取用户级锁或因配置路径变化重建控制核心。唯一权不可确认或核心所有者失效时立即封住新派发并诊断，不能以新项目实例绕过。多 CLI/TUI 共用同一协调器，断线不释放管理权。

| 所有者 | 持有与决定 | 不持有或不决定 |
|---|---|---|
| coordinator | 已提交领域状态、未决提交、即时执行栅栏、操作占用、调度索引及唯一 GateReleaseHandle | 不持有业务 Child、状态文件写句柄或 UI 对象，不等待磁盘/脚本 |
| domain | 合法状态转换、依赖计划、准入结果、下一状态及效果描述 | 不读取当前时间、环境或操作系统；所需事实由输入提供 |
| check scheduler | 检查时刻、有限并发额度、当前检查轮次 | 不修改意图或预算，不停止/重启业务 |
| executor / process adapter | 已登记进程及唯一等待者、信号、输出和清理 | 不消耗下一次预算，不自行重试或扩大目标 |
| store writer | 单个完整快照的序列化、持久发布及提交结果 | 不读取最新业务状态来重写候选，不执行脚本 |

Rust 并发边界采用资源所有者与有界消息，领域状态不放进一个跨 await 持有的全局互斥对象。协调器每轮只处理有限事件和推进有限步骤；较大的计划计算在冻结输入上异步完成，返回后重新核对版本。查询读取不可变 `Arc<Snapshot>`，不能被外部动作耗时阻塞。

PC 的 [停止请求代次](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:508) 和 [启动前停止核对](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:1096) 提供了停止优先的参考。dw 将其扩展到持久准入和异步提交窗口，不直接移植 ProjectRunner 的共享映射及局部锁。

## 2. 领域对象与状态维度

| 对象 | 本模块需要的字段与约束 |
|---|---|
| `ServiceControl` | service_uid、desired_state、intent_revision、managed/enabled 配置引用；登记 UID 隔离同名重建 |
| `Operation` | operation_id、来源、request_id、固定 targets、config_revision、计划摘要、组集合、deadline、phase、outcome |
| `TargetOperation` | 单目标阶段、当前 step、目标条件、清理结果、blocker；汇总不能覆盖逐目标结果 |
| `Step` | step_id、声明动作、前置条件、执行身份、阶段截止时间、原始结果；一个根操作内每个声明步骤只展开一次 |
| `GroupPlan` | 选中目标内的 strong 连通分量、定向依赖边、当前阶段、首次失败、未派发步骤 |
| `Claim` | owner_operation_id、固定目标集合、冲突类别、生命周期；等待期间仍拥有本次已登记占用 |
| `Suppression` | source_id、root_operation_id、来源类型、目标交集、解除规则；表示控制选择 |
| `SafetyBlock` | 实例身份未知、执行未知或清理未完成等事实及证据；不能作为普通暂停解除 |
| `RecoveryBudget` | budget_epoch、limit、used、reserved 按 attempt_id 的记录、next_allowed_at |
| `PlannedStartTicket` | service_uid、退出根操作、原实例代次、available/reserved/consumed/superseded、绑定尝试 |
| `Observation` | service_uid、instance_generation、check_generation、config_revision、采样时段、有效期、事实及原因 |

服务同时展示运行意图、实际存活、业务卡死评估、操作阶段、恢复状态和观测时效；不将它们压成一个 running/failed 枚举。没有 ready 状态。操作执行成功、实例存活和业务推进正常可以出现不同结果。

### 2.1 操作阶段与结束

| 阶段 | 进入条件 | 可以离开的条件 |
|---|---|---|
| queued | 已持久受理，等待调度或执行资源 | 获得本步资源；取消则不再启动非清理步骤 |
| waiting_dependencies | 某次启动所需依赖尚未满足 | 得到当前有效存活证据，或失败/取消/到期 |
| executing | 已登记执行器，准入持久提交且许可有效 | 收到执行结果；失联不能当作执行完成 |
| confirming | 动作结果已知，等待目标条件 | 条件确认、期限到达或产生新的阻断事实 |
| cleaning | 需要终止执行器、排除残留或执行必要 cleanup | 必要清理确认结束；未知时保持本阶段和占用 |
| terminal | 本次计划不再有可执行步骤，必要清理已确认 | 仅查询历史；不因重连或巡检重新打开旧操作 |

outcome 与 phase 独立。例如超时已经确定，但清理仍在进行时，显示 timed_out + cleaning，不能报告“安全结束”。业务后置状态仍未知而执行器清理已确认时，可以结束本次操作为 unknown，但对应实例 SafetyBlock 继续存在，不能因操作进入 terminal 就释放安全限制。取消已受理不等于取消完成。

单目标结果保留执行、脚本、目标条件及清理四层。汇总中全部成功才是 success；成功与失败/取消/未执行混合为 partial，失败与超时等原因在 items 中保留；没有任何成功时按实际失败原因汇总。不得把被强组中止的步骤统计成成功。

## 3. 消息与跨模块接口

接口名称是模块契约，不是公开 HTTP 或脚本线协议。每个异步结果带其适用的 run_id、operation_id、step_id、service_uid、instance_generation、intent_revision 和 config_revision；不适用项显式为空。执行许可另绑定 dispatch_epoch 和截止时间。

| 输入 / 输出 | 所有者之间的契约 | 错误与背压 |
|---|---|---|
| `SubmitOperation` → `AdmissionResult` | API 传授权上下文、规范化目标、请求摘要、来源及计划确认；coordinator 返回 accepted/merged/rejected | 接受前检查请求及未来完成事件额度；容量不足明确拒绝 |
| `CancelOperation` / `SetIntent` | 定位原操作和目标交集，先建立即时栅栏，再提交持久控制 | 使用预留控制额度；未授权或无效请求不能建立栅栏 |
| `CommitCandidate` → `CommitAck / CommitRejected / CommitUnknown` | mutation_seq、expected_revision、commit_id、完整不可变候选；写入器返回实际提交身份 | 同项目最多一个提交在途；未知时停止新提交与派发，不能推断回滚 |
| `PrepareExecutor` → `ExecutorPrepared` | 创建尚未放行业务动作的执行者，返回身份、清理句柄及唯一 gate 写句柄 | 准备失败可结束步骤；身份未知不得继续 |
| `ExecutionPermit` / `GateReleaseHandle` → `ExecutionEvent` | coordinator 最终核对许可后一次非阻塞放行；执行者只回传开始、退出、目标核实及清理事实 | 每个已登记执行者预留可靠回执位置；不能因队列满丢结果 |
| `ScheduleCheck` → `Observation` | 在固定实例/检查代次执行有界只读检查 | 检查满载产生延迟/未知，不伪造业务死亡 |
| `DeadlineReached` / `RetryDue` | 携带调度代次和计划时间，只提出推进请求 | 旧定时器无效；醒来后重新准入，不能直接调用 start |
| `PublishSnapshot` | 只读服务、操作和阻断视图 | watch 可合并中间视图，不用它承载可靠执行完成事件 |

领域拒绝至少区分 permission_denied、invalid_target、stale_plan、unsupported、conflict、capacity_exceeded、suppressed、identity_unknown 和 storage_unavailable。已开始的业务失败属于步骤/操作结果，不回写成“请求未受理”。oneshot 等待者消失只表示客户端离开，不取消已受理工作。

监督器持续收集 coordinator、writer、executor 和检查工作者的退出。核心任务失效关闭新的执行许可并保留诊断；executor 失效建立 execution_unknown，不凭 JoinHandle 结束推断业务停止。一般业务失败不终止 manager。

## 4. 操作受理与执行栅栏

### 4.1 受理顺序

1. 校验调用能力、项目/run、请求世代、配置/计划版本及非空目标；目标按 service_uid 去重。
2. 查询 request_id 和内容摘要。同 ID 同内容返回原记录，不同内容拒绝；过期世代无保留记录时拒绝重新受理。
3. 冻结 targets、依赖图、操作组、已确认影响及总截止时间；高影响请求必须匹配预览的确认范围。
4. 一次检查并登记全部冲突 Claim，避免跨目标逐个获取造成死锁；为操作终态和必要清理预留资源。
5. 形成待提交候选。正常 API 只有持久 CommitAck 后才返回 accepted/operation_id；保存结果未知则返回可查询关联标识和 unknown，不声称已受理成功。
6. 获得执行资源并到达具体步骤时重新核实意图、实例、依赖、抑制和时限；恢复预算在首个恢复动作派发前才预留。

start/run 是 bootstrap 入口，不能当成绕过上述准入的业务 start。重复匹配 start 返回 existing，不生成操作、不修改服务范围、预算或退出抑制；已有管理器时 run 冲突。配置应用冻结 launch_mode 与项目身份；foreground 成功 exec 后即使 PID 未变也建立新 run_id，旧 permit、定时器和回调全部失效。旧运行排空和持久交接准备完成后才能移交，exec 失败未进入新 run 时不得执行“放弃旧退出”或重新计划启动。

相同目标的等价在途操作仅在来源、配置、步骤边界和期望影响均一致时合并，并返回 merged_into；人工 stop 不能合并到自动恢复，人工操作不能因为合并而消耗恢复预算。不同冲突请求明确拒绝或按已声明策略进入有界队列。stop/cancel 可以改变旧计划的意图，但其实际变更执行必须等待旧执行器完成必要清理。

### 4.2 持久快照与即时停止

协调器维护三个不同概念：已提交领域状态、唯一在途完整候选、当前内存 dispatch_epoch。后续领域变更有界排队，上一提交结果明确后才从已确认 revision 构造新候选；当前观测、执行完成和停止栅栏仍立即处理，不让磁盘耗时阻塞消息接收。

```mermaid
sequenceDiagram
  participant API
  participant C as Coordinator
  participant S as State writer
  participant E as Executor gate
  API->>C: start
  C->>S: candidate N, expected revision R
  API->>C: stop through authorization and capacity checks
  C->>C: dispatch_epoch advances; old start fenced
  S-->>C: CommitAck N
  C->>C: record commit; current fence still wins
  C->>S: candidate N+1 with stop intent
  S-->>C: CommitAck N+1
  C->>E: cancel unopened gate or reconcile opened action
```

有效 stop/cancel、强组失败和 manager 退出先递增其影响范围的 dispatch_epoch，再提交持久意图。CommitAck 只能确认它对应的候选，不能覆盖更新的栅栏。最终放行同时要求已提交准入、当前意图版本、有效栅栏、当前实例身份和未过期许可；门闩放行前再核对一次。

执行许可校验与 gate 放行是协调器内一个可排序的短事件：coordinator 独占准备阶段移交的 GateReleaseHandle，在无 await 的事件内核对当前状态并尝试一次非阻塞单字节写入。成功写入为放行点；stop 在此前处理则旧许可失效，在其后处理则进入实际核实和清理。Deferred 只允许稍后重新核对，不把旧许可排给 executor 自动重写。平台细节见 [执行模块 §3](/Users/zhouyuan/Develop/github/deamon-watch/docs/design/02-EXECUTION-AND-ADAPTERS.md)，此窄同步端口不包含身份 IO、磁盘或等待可写，也不让 coordinator 持有业务 Child。

stop/cancel 保存失败时保留本运行的内存阻断，返回未持久确认，不能撤销栅栏继续旧启动。manager 此时崩溃后，由已保存未决步骤重新核实事实；不能宣称尚未保存的停服意图已经跨运行可靠存在。提交未知的具体处理交给 [本地状态模块](/Users/zhouyuan/Develop/github/deamon-watch/docs/design/03-LOCAL-STATE.md)。

## 5. 准入矩阵与来源

`source` 固定区分 manual、recovery、planned_start、maintenance 和 manager_exit。退出停止不写人工停服意图；人工 stop 则必须写持续停服。操作来源在受理时冻结，不能在失败后改名来绕过预算或暂停。

| 当前条件 | 明确人工启停/重启 | 自动恢复 / 计划启动 |
|---|---|---|
| observe 或所需能力缺失 | 拒绝对应变更 | 不执行 |
| enabled=false | 允许明确的已支持操作；不因此启用恢复 | 不执行 |
| 恢复关闭、用户恢复暂停、预算耗尽 | 允许人工操作，不重置或增加预算 | 不执行；计划启动也遵守这些限制 |
| 持续停服意图 | stop 保持；明确 start/restart 改为运行 | 不执行 |
| 取消、强组失败等控制抑制 | 仅解除本次明确操作涉及的来源及选中目标；展示其他仍生效项 | 解除前不执行 |
| maintenance Claim、执行未知或清理未完成 | 不绕过；允许核实和针对已确认目标的清理 | 不执行 |
| 依赖存活证据缺失/过期/unknown | 启动等待有界新观测，不能扩围 | 同样等待，不猜测启动 |

操作者无控制权限时拒绝其人工请求，manager 已授权的自动恢复不因客户端为只读而停止。恢复预算只约束 recovery；planned_start 不消费次数，但预算耗尽仍阻止计划启动。SafetyBlock 与 Suppression 必须分表义保存，即使最终放在同一 state.json 中也不能混成一个 pause 标记。

## 6. 依赖计划与强组失败

配置先验证完整有向图无环、引用存在和必要检查能力。操作只对固定目标生成动作图；所有范围外边保留为观测条件或停止影响提示，不进入实际目标。依赖条件仅为当前实例 alive 且非僵尸，不增加业务卡死 pass 或 ready 门槛。

选中目标间 strong 边按无向连通分量形成操作组，方向继续用于启动正序/停止逆序；只有 order 边的目标各自独立。一个组的运行期异常不会建立级联停止或重启。

| 计划状态 | 推进条件 | 失败处理 |
|---|---|---|
| group stopping | 强组下游实际停止后，才放行其依赖的停止；普通逆序按尝试安排 | 强组中止未派发步骤；独立目标继续自己的停止 |
| group stop barrier | 本次需停止的全部强组成员已经确认停止，且停止操作成功 | 任一失败、未知或清理未完成，不进入启动阶段 |
| group starting | 当前成员所需依赖有有效存活证据 | 失败冻结该组剩余步骤，相应未运行成员保存组失败抑制 |
| group terminal | 成员完成或被明确中止，必要清理结束 | 已运行者不回滚，独立组仍推进并分别汇总 |

普通停止失败但实际 absent 仍是失败，不为获得成功码再调用强停，也不进入该目标的重启启动。普通停止失败、原实例仍可确认且执行器清理完成时，强停成功并确认整个目标 absent，可以按协议记为“经强停完成”。此规则由 [执行适配器](/Users/zhouyuan/Develop/github/deamon-watch/docs/design/02-EXECUTION-AND-ADAPTERS.md) 返回四层结果，协调器不能只读取 observed_liveness 来覆盖错误。

强组失败时，已放行的并行步骤仍按真实结果收尾；立即禁止其后续新步骤，不承诺撤销已发生变化。抑制绑定失败组的 root_operation_id 和目标，已运行成员不自动停服。若成员结果暂未知，先保留 SafetyBlock，核实未运行后保存相应抑制，不在未知窗口补启动。

独立组继续调度不等于忽略依赖：它如果依赖失败组的未运行服务，仍等待或到期失败。专用不可拆分 restart 只能用于独立单服务重启；强组联合重启必须具备分别确认 stop/start 的能力。总截止时间覆盖依赖、动作、确认和清理，普通停止阶段保留强停及确认预算，不能为每个成员无限续期。

## 7. 取消、维护与来源解除

| 事件 | 立即措施 | 持久影响与释放条件 |
|---|---|---|
| 人工 stop | 建立目标栅栏，旧启动/恢复不再放行 | 保存停止意图；失败也不撤销 |
| 取消人工 start/restart | 撤销未放行步骤，已运行实例不因取消被杀 | 对本次未完成启动目标保留取消抑制，显式后续操作可解除对应来源 |
| 取消 recovery | 取消后续步骤并处理已执行者 | 保存自动恢复暂停；已经开始的尝试仍计次 |
| 维护/工具任务超时或取消 | 不启动新业务步骤，推进执行器终止和必要 cleanup | Claim 与本任务临时暂停保留到真实收尾完成 |
| 关闭 TUI、结束前端或取消等待 | 仅解除相应前端/等待连接 | 不改变操作、Claim、预算或任务暂停 |

准备、完成、失败处理和清理动作按根操作一次展开；拆分 restart 的内部 stop/start 不递归展开两套外层钩子。失败处理结果不能吞掉原错误，cleanup 失败单独显示。人工取消只保留必要收尾，不继续尚未开始的业务后置动作，不执行隐式自动补偿。

解除 Suppression 的请求指定 source_id/root_operation_id 和选中目标交集。例如来源覆盖 A/B，只启动 A 只解除 A 对应部分。任务完成只释放该任务的暂停和 Claim，不触及用户暂停或其他任务；SafetyBlock 仅在重新核实/清理事实满足后解除。

新 ManagerRun 放弃旧未完成退出时，原 ExitOperation 的未派发步骤失效，与该退出同根的派生组失败抑制一并解除；旧执行器、未知实例和其他根操作限制保留。这个行为由 [驻留生命周期模块](/Users/zhouyuan/Develop/github/deamon-watch/docs/design/04-MANAGER-LIFECYCLE.md) 发起，同一快照保存放弃及来源解除，普通客户端重连不触发它。

## 8. 观察与业务卡死状态机

检查器只提供事实。coordinator 依次核对 run、service_uid、实例代次、check_generation、config_revision 和有效期，再更新当前观测。旧结果可保留为诊断，不能更新当前阈值、解除阻断或发起恢复。前台退出是直接实例事实，不伪装为检查器失败。

每服务同类检查最多一轮在途；旧轮超时/取消后需要确认执行器清理，不能无限叠加新检查。调度拥塞显示 delayed/unknown，并打断需要连续有效证据的序列；只读检查与业务执行使用独立额度。取消特定轮次递增检查代次，不永久关闭后续观察。

| 有效本轮结果 | failure_streak | success_streak | 用户可见判断 |
|---|---|---|---|
| fail | 加一 | 清零 | 达 failure_threshold 才确认业务卡死；未到阈值显示证据不足 |
| pass | 清零 | 加一 | 达 success_threshold 才确认恢复正常；一次成功不能提前解除异常 |
| unknown / 检查自身错误 | 清零 | 清零 | 当前无法确认；历史确认结论保留但标明时效，不当作新有效事实 |
| 实例/配置/检查代次变化 | 清零 | 清零 | 新代次重新累计，旧结果不能继承为正常 |
| 未配置 | 无计数 | 无计数 | not_configured，不显示已确认非卡死 |

启动宽限和任务声明的处置暂停只抑制不合适的动作，仍展示真实观测。宽限结束后重新依据当前有效证据决策，不能用过期计数触发恢复。liveness 与 hang_assessment 分离：OS 已确认 zombie 不因脚本稍早的 alive 报告降成正常；身份冲突则为 unknown。业务卡死默认仅观察。

## 9. 有限恢复与计划启动

恢复决策先判断：纳入管理、managed、enabled、运行意图、恢复开启、无有效暂停/控制抑制/安全阻断/冲突、预算可用、间隔已到。拒绝保存为可查询的原因集合，不在每次轮询堆积重复任务。同服务最多一个排队或执行中的 recovery Operation。

| 触发事实 | 唯一恢复计划 | 成功条件 |
|---|---|---|
| 非预期 absent，包括前台自行退出码 0 | 确认无旧执行者后 start | 新实例 alive 且非僵尸 |
| zombie | 按能力清理并确认旧范围结束，再 start | 新实例 alive 且非僵尸；未回收僵尸时不能重叠启动 |
| 已确认业务卡死且 on_hang 允许重启 | stop、必要 force_stop、start、卡死确认 | 新实例存活，且原卡死条件按成功阈值消除 |
| unknown、证据过期或默认 on_hang=observe | 不发变更；继续有界观察 | 不以强杀或启动代替证据 |
| 受控重启/停止/退出的预期结束 | 归属原操作 | 不生成第二次故障恢复 |

预算不是单个计数器：reserved 逐 attempt_id 保存。首个实际恢复动作派发前，在同一候选中登记尝试及预留，只有持久确认才允许执行。确认该尝试首动作已开始时将一次 reserved 转 used；后续步骤、强停及确认失败均不重复计次。

| 情况 | 预算与调度 |
|---|---|
| 等待依赖或排队后取消，能证明动作未开始 | 不计 used，释放已建立但确定未执行的预留 |
| 开始事实未知或 manager 在边界崩溃 | 保留 reserved 和执行阻断，不退款、重放或假报次数 |
| 已开始后失败/超时 | 消耗本次尝试；收尾结束后固定间隔才允许下一次 |
| 人工 start/restart | 不建立恢复预留，不补充已有额度 |
| 重置预算 | 新 budget_epoch；未决预留继续占用，其他抑制和 SafetyBlock 不变 |

`next_allowed_at` 从上一次恢复任务真实结束计算，不从发起时计算。当前运行使用单调时钟计时，跨运行保存可解释的截止信息；墙钟回拨采取保守等待，不并发补发遗漏轮次。执行器清理未完成时不产生“重试间隔已到即可放行”的通道。达到上限保持观察、诊断和人工控制，manager 不退出。

计划启动使用退出来源票据，不建立故障恢复 used。符合条件的前台停止结果与票据在同一快照提交，不等待整个退出成功；票据绑定原实例和退出根操作。派发前 available→reserved，确认开始后 consumed；能证明未执行的取消可恢复 available，未知继续 reserved。任何合法替代启动或新实例接续使旧票据 consumed/superseded，不允许多次重启 manager 重复领取免费启动。

计划启动仍受人工停服、禁用、恢复关闭、暂停、耗尽及其他抑制约束。它失败后的后续自动尝试使用正常恢复预算；无法确认旧前台消失或旧动作结果时先保留阻断。恢复成功不会自动重置预算；普通启动也不会等待业务卡死 pass。

## 10. 可观测性与确定性验收

操作查询至少暴露固定目标与组、来源、阶段耗时、当前 step、阻断原因、意图版本、清理状态、逐层结果、预算 used/reserved 和下次允许时间。内部 mutation_seq/commit_id 用于关联诊断，不作为普通用户必须理解的流程选项。事件记录状态变更与原因，重复观测可聚合，不保存无界轮询事件。

验证时使用可控时钟和可暂停的存储/执行/检查边界枚举顺序；这些是实现阶段的验收计划，不是以文本检查替代并发测试。

| 编号 | 必须固定的交错 | 通过条件 |
|---|---|---|
| C01 | start 提交在途，stop 到达，旧 CommitAck 晚到 | 旧步骤未放行；保存失败仍保留本运行栅栏，未假报持久成功 |
| C02 | CommitAck 与强组兄弟失败同时到达 | 组内新步骤受栅栏约束，独立组不受额外限制 |
| C03 | 两客户端同时 start；同 request_id 内容相同/不同 | 一次实际执行；返回原操作或明确冲突，无双实例 |
| C04 | 依赖 unknown→alive 与取消同时到达 | 按协调器事件顺序只放行有效请求，取消后无迟到启动 |
| C05 | 强组停止/启动失败，另有独立组及范围外依赖 | 全组停止屏障、组内中止、独立推进和范围不扩张同时成立 |
| C06 | stop 报错但 absent；stop 失败后强停成功；强停失败但 absent | 四层结果不被存活状态覆盖，只有合法完成路径进入 restart 启动 |
| C07 | 首动作放行前后崩溃，重复 Started 回调、重置时仍有 reserved | 预算恰好转换一次；未知不退款；重置不放开未知执行 |
| C08 | fail/pass/unknown 混合，成功阈值为 3，新实例收到旧结果 | 阈值真实生效，unknown 打断，旧代次不污染新代次 |
| C09 | 取消维护后执行器仍活，前端结束，用户已有暂停 | Claim/任务暂停持续；仅真实清理释放自身来源 |
| C10 | 退出中 A 已停、B 失败；同 run 重连与新 run 分别处理 | 只有新 run 放弃旧退出根；A 票据保留，其他抑制及 B 清理阻断不丢 |
| C11 | 操作完成早于客户端订阅，或等待者消失 | 终态可查询，业务不被客户端 Future 生命周期取消 |
| C12 | 检查/日志/提交拥塞，注入无关目标控制 | 有界拒绝与可靠完成事件成立，约定负载下两项 1 秒目标仍逐样本验证 |
| C13 | 多客户端及不同项目/用户同时请求启动 manager | 只有持有部署与项目唯一权的一个协调器能派发；客户端数量不改变控制权 |
| C14 | 匹配 start、退出失败重连、foreground 配置 exec 成功/失败 | existing 不改意图/抑制；只有真正的新 run 接续，旧许可失效，计划票据与预算规则不因 PID 未变失守 |

## 11. PRD 对照与技术门槛

| 需求 | 本文对应位置 |
|---|---|
| F02、F11、F14；A03、A21—A24、A50、A59 | §4—§6 的固定目标、依赖、强组与启动诊断 |
| F03；A09、A26、A41 | §8 的实例/检查代次、阈值、未知与时效 |
| F04；A04—A08、A27、A49、A54 | §5、§9 的来源准入、有限预算及计划启动 |
| F05；A10—A11、A20、A25、A28、A55—A57 | §2—§7 的操作生命周期、结果、取消和清理 |
| F10；A40、A51—A52、A60 | §4、§7、§9 的持久栅栏、旧退出根及未知接续 |
| F07、F12；A36、A38、A43、A46 | §3、§5、§10 的权限、等待、快照与背压 |
| F07、F10、F13；A61—A64 | §1、§4、§10 的部署唯一权、双启动入口与逻辑运行交接 |

实现前必须冻结消息 envelope、执行许可的最终放行归属、状态快照提交结果类型及错误分类。完成实现后，先证明 C01—C14 的不变量和两平台执行边界，再进行真实负载验收；Rust 类型检查和单次成功演示不能代替跨提交、取消、崩溃与旧实例结果的交错验证。
