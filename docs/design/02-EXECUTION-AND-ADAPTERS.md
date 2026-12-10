# dw 进程执行与服务适配模块设计

版本：0.3

日期：2026-12-08

基线：[PRD 1.6](../PRD.md)、[总体技术设计 v0.8](../TECHNICAL-DESIGN.md)、[脚本协议 v1/v2](../SCRIPT-PROTOCOL.md)

状态：模块设计，未进入实现

本模块把协调器允许的操作变成可监督的本机进程动作，并报告可核实的执行事实。它负责前台业务、后台管理脚本及有限命令的执行边界；不决定人工意图、自动恢复次数、强依赖失败传播或是否进入下一业务步骤。

## 1. 模块边界与资源所有权

`adapters::process` 内部使用固定的 Foreground/Daemon 枚举选择业务适配器；操作系统差异集中在窄的 Unix 平台端口。执行器不持有可直接修改的 ServiceControl，不通过 Arc<Mutex> 共享整个项目状态。协调器、文件写入器与执行器通过有界消息交互。

manager 自身的 `dw start`/`dw run` 属于 bootstrap 生命周期入口，不作为服务 ExecutionSpec 执行；gate runner、有限配置交接 helper 和客户端不拥有 manager 角色。所有实际管理运行必须先取得 DeploymentLease，再取得 ProjectLease，方可装配业务执行器；具体规则见 [生命周期模块](04-MANAGER-LIFECYCLE.md)。

| 所有者 | 独占资源 | 向外提供 |
|---|---|---|
| ExecutionSupervisor | 执行器注册表、任务句柄、完成消息额度 | Prepare/Cancel 请求入口，任务失效报告；不产生业务执行许可 |
| ChildOwner | 一个直接子进程句柄、唯一退出等待、阶段定时器及终止状态 | 带身份的进程退出事实和清理进度 |
| GateController | runner 准备握手、exec 错误通道；准备完成前的 gate 写端 | 将唯一 GateReleaseHandle 移交 coordinator，之后无权自行写 gate |
| SourceReader 的进程流实现 | 普通日志 stdout/stderr 读取端、解码器及偏移 | 一次移交给输出模块独占，回传记录、StreamsFinished、错误及缺口 |
| ScriptResponseReader | 结构化脚本 stdout 的唯一读取端与有界原始响应 | 归脚本适配器解析，回传协议/排空结果，不作为普通日志公开 |
| ForegroundInstanceOwner | 长期业务 ChildOwner、实例身份与受管范围 | 原生存活/退出观测；不随启动操作完成而释放 |
| DaemonAdapter | 本次脚本调用上下文及经核验的业务身份 | 动作结果和独立实例观测；不把脚本 Child 当业务实例 |
| UnixIdentityAdapter | 平台身份读取、稳定句柄及受限信号能力 | Verify/Signal/Observe 结果，保留平台错误分类 |

ChildOwner 的“唯一等待者”是 OS 子进程退出状态的唯一消费方；查询者读取其保存的结果，不各自调用 wait。PTY 子进程遵守同一约束，PTY 原始流解析与输入权交给 [输出与终端模块](06-OUTPUT-AND-TERMINAL.md)。

每个读取端只选择一个归属：普通日志交 SourceReader，结构化 stdout 交 ScriptResponseReader，PTY 交 TerminalOwner；不把同一 FD 复制给两套 reader/decoder。执行器保留进程等待职责，汇总各读取者的完成事实；各类 stderr 仍按声明进入有界动作/业务日志。

进程句柄的释放不是业务清理指令。Tokio 默认丢弃 Child 不会终止子进程，kill_on_drop 也不能代替范围确认和退出回收；本模块显式推进终止、等待和清理。[Tokio 进程生命周期](https://docs.rs/tokio/latest/tokio/process/index.html#caveats)

## 2. 执行对象与内部端口

对象字段是内部契约，不直接作为 API 或状态文件序列化格式。PID 等平台值和领域 ID 分开建模，避免把某次脚本 invocation_id 当作 ServiceInstance 的 instance_id。

| 对象 | 必要内容 | 不变量 |
|---|---|---|
| ExecutionSpec | 命令 kind、固定 argv/cwd/env、配置摘要、标准流策略、执行及清理期限 | 已经配置校验；执行时不重读可变 YAML，不拼接额外 shell 文本 |
| ExecutionContext | project/run/service_uid、operation/step/invocation、预期实例 | 调用关联固定，未知结果不能复用该调用重放变更 |
| PreparedExecution | execution_id、runner 出生身份、受管临时范围、完成额度 | 准备阶段尚未执行业务命令；不能由 UI 持有 |
| ExecutionPermit | 已提交准入 revision、run、目标、step、intent_revision、dispatch_epoch、截止时间 | 只由协调器构造，一次放行；版本检查通过才可消耗 |
| ProcessIdentity | PID、出生身份、用户、可见域和额外归属依据 | 不以单独 PID、名称、端口判断归属 |
| ExecutionReport | 执行/协议/后置条件/清理四类结果、时间与原始错误 | 结果各自表达，不压缩成一个 success 布尔量 |

| 端口消息 | 输入与输出 | 错误及等待规则 |
|---|---|---|
| PrepareExecutor | Spec + Context → ExecutorPrepared（含 PreparedExecution 与唯一 GateReleaseHandle）或 PrepareFailed | 只准备 runner/管道；资源不足在业务放行前明确拒绝 |
| GateReleaseHandle.try_release | 当前 Permit + Prepared → Released、Deferred、NotReleased 或 Unknown | coordinator 调用窄同步非阻塞端口；不得把许可排给可自行迟到放行的后台队列 |
| CancelExecution | execution_id + 原因 + 清理期限 → CleanupProgress | 不因调用者取消等待而中止收尾；可重复查询 |
| InspectInstance | 配置定位方式 + 已知实例 → VerifiedObservation | 只读；超时、歧义、权限错误均保留 unknown |
| SignalVerifiedScope | 许可 + 预期身份集合 + 信号策略 → DispatchFacts | 发信号结果不是停止完成，身份变化不改杀新实例 |
| ExecutionEvent | run/execution/step + 单调局部序号 + 事实 | 完成额度预留；协调器按身份和序号去重，迟到事实只归原执行 |

执行事实至少区分 Prepared、GateReleased、AttemptBegan、ExecFailed、ChildExited、StreamsFinished、CleanupIncomplete、ExecutionLost。报告中的磁盘提交 revision 由协调器填写或关联，执行器不自行提交新的 state.json；持久化边界见 [本地状态模块](03-LOCAL-STATE.md)。

## 3. gate runner 与业务执行边界

runner 是同一 dw 二进制的最小同步内部入口，不启动 Tokio、文件写入器或项目控制循环。准备进程不是业务动作；其用途是先拿到可核实身份、保存执行记录，再决定是否放行。

```mermaid
sequenceDiagram
  participant C as 协调器
  participant S as 状态写入器
  participant E as 执行器
  participant R as gate runner
  C->>E: PrepareExecutor
  E->>R: 启动等待许可的 runner
  R-->>E: Prepared 身份与握手
  E-->>C: ExecutorPrepared 并移交唯一 gate 写端
  C->>S: CommitCandidate 执行记录及预算预留
  S-->>C: CommitAck
  C->>C: 核对当前意图和 dispatch_epoch
  C->>R: try_release 单次非阻塞写入
  C-->>E: GateReleased 事实
  R-->>E: AttemptBegan 或 ExecFailed
  R->>R: exec 替换为目标命令
  E-->>C: 执行与退出事实
```

ExecutorPrepared 将 gate 的唯一写端移给 coordinator，executor 不保留写副本。coordinator 在同一个无 await 的短事件中核对已提交准入、run/step/目标、intent_revision、dispatch_epoch、有效身份证据和截止时间，然后调用平台封装的 GateReleaseHandle.try_release，最多进行一次非阻塞单字节写入。身份采样、磁盘提交及等待可写均在该事件之前或之外完成；coordinator 不直接展开平台系统调用或持有业务 Child。

成功写入放行字节才是线性化点，随后立即标记句柄已消费。stop/cancel 先被协调器处理则旧 gate 不再写入；放行先发生则后续停止进入真实核实/清理。向 executor 队列发送一条消息不算最终放行，executor 不得保存旧许可后自行写入；迟到 CommitAck 也不能复活许可。

EAGAIN/EINTR 等明确未写入时返回 Deferred，退出本轮，不自旋；可写通知只能请求 coordinator 重新核对全部条件。EPIPE 明确 gate 失效并推进准备进程清理，平台适配须处理 SIGPIPE；无法确认的异常结果保留 Unknown，不退款或重放。关闭未放行句柄使 runner 收到 EOF，不执行业务。Linux 非阻塞小管道写入语义可作为实现依据，macOS 同样需验证。[Linux pipe](https://man7.org/linux/man-pages/man7/pipe.7.html)、[Linux write](https://man7.org/linux/man-pages/man2/write.2.html)

这只是执行准入的短同步边界，不把文件提交与 OS 放行变成原子操作。写入后、结果持久化前崩溃仍依据此前登记的执行者核实，不能凭缺少 GateReleased 记录认定未执行。关联停止顺序见 [协调模块](01-COORDINATION-AND-RECOVERY.md)。

| 执行阶段 | 可证明的事实 | 取消/崩溃后处理 |
|---|---|---|
| planned / preparing | 未放行业务命令 | 结束准备资源；确认 runner 未执行才释放预留 |
| prepared / awaiting_commit | runner 等待许可，身份已经取得 | 控制通道关闭则 runner 不执行业务；仍确认 runner 回收 |
| permitted / gate_released | 放行已发生，不代表 exec 成功 | 不将“没有响应”解释为没执行；核实通道、进程和业务 |
| attempting / running | 首动作开始事实已确认或目标已经运行 | 协调器按一次尝试记次；后续失败不自动退款 |
| exited / draining | 直接子进程已退出，输出及后代可能未结束 | 分别确认末尾输出、后代与业务实例 |
| cleaned | 执行器所负清理义务已确认 | 可释放执行资源；业务操作是否完成由协调器判定 |
| unknown | 执行边界或清理证据不足 | 保存 execution_unknown/cleanup_incomplete，阻断冲突动作 |

runner 获准后用 exec 替换自身，不再创建长期代理进程。直接 Child 的 PID/出生身份仍由 manager 跟踪，可执行文件归属按 runner 阶段与业务阶段分别核验。exec 错误通过独立通道报告；错误通道 EOF、gate 放行或进程消失中的任意单项都不能单独证明命令成功开始。

stdio、会话/进程组、信号状态、控制 FD 与 CLOEXEC 在 exec 前明确准备；exec 成功不会执行 Rust 析构。pre_exec 中不获取普通 Rust 锁、分配业务对象或运行异步逻辑；DeploymentLease、ProjectLease、状态文件写入句柄和监听 FD 不得泄漏给业务。所有管理锁默认 CLOEXEC；fork 的临时副本在子进程进入 gate 准备/等待之前关闭，不能使业务或未放行 runner 延长 manager 唯一权。仅 §8 的同进程受控替换允许传递三把锁，不能将该例外用于任何业务 exec 或 helper。[Rust Unix CommandExt](https://doc.rust-lang.org/std/os/unix/process/trait.CommandExt.html)

首动作预算以已确认 AttemptBegan/等价执行证据推进，无法确定时保留 reserved；不把 exec 失败后的业务失败、重启内部 stop/start 和钩子分别重复记成多次恢复。具体预算归约由协调模块负责。

受控命令除协议变量外，还由 dw 注入本次操作来源、本次已用恢复次数与恢复上限；这些值取自同一份准入快照，只在执行环境与 v2 请求 params 中可见，不写入业务日志、业务进程环境或状态文件。缺失时脚本必须显式区分，不能默认按人工操作处理；注入值不改变准入、预算或目标范围。准备动作失败时该目标不进入后续变更步骤，独立目标或组继续。

## 4. 三类命令的生命周期

| 维度 | 长期 foreground | daemon 管理脚本 | 有限维护/检查 |
|---|---|---|---|
| 长期对象 | 当前业务进程及受管成员 | 独立的后台业务实例 | 无需服务保活的动作/任务 |
| 结束判据 | 启动先确认存活；业务退出另报 | 脚本退出与独立业务后置条件分别确认 | 命令结果及必要清理完成 |
| 标准流 | 持续业务日志，stdin 不接用户终端 | 结构化协议 stdout 或显式退出码日志 | 普通日志；交互任务单独使用 PTY |
| 执行时限 | 不套用有限脚本总运行时限 | 执行、后置确认、清理分别有期限 | 声明执行时限与清理期限 |
| 正常 manager 退出 | 必须确认停止 | 未明确选择停止的业务保留 | 必要任务结束并清理 |

### 4.1 前台适配器

ForegroundInstanceOwner 在启动准入后接收长期 Child 的所有权；启动 Operation 完成并不销毁该 Owner。首次有效存活且非僵尸观测与已知退出事件竞争时，必须按该实例事实顺序归约：确认时已退出不能报启动成功，启动成功后再退出则保留历史启动结果并记录新故障。

stdout/stderr 在 spawn 后一次移交给输出模块的 SourceReader 并发读取；执行器保留 Child 与唯一退出等待者，读取者回传 StreamsFinished/读取失败事实，不拥有业务停止权。启动完成不等待 EOF，业务退出也不丢弃尚未读到的末尾数据。直接子进程退出状态保存一次；服务以 0 自行结束仍报告非存活，是否恢复由运行意图和策略决定。

默认停止为正常终止、等待宽限、必要时强制终止、核实整个已确认范围；信号策略来自有效配置。专用停止脚本如已声明，则按同一协议和后置确认处理，不叠加隐藏的第二次普通停止。子进程逃离已知范围或身份不明时，记录限制，不能全局同名查杀。

### 4.2 后台适配器

后台执行链为 Inspect → 接续或准入 Start → 脚本结果 → 独立 Inspect。服务已合法存活时无需调用 start；多个独立候选、旧成员残留或无法确认旧启动器结束时，不得进入新启动。脚本失败但业务已出现仍记录真实存活，不能为修正脚本结果再启动一份。

结构化调用先生成私有不可变请求文件，再按配置 `command` 数组执行；协议由配置显式选择。v2 解析器校验 ret_code/message/pid 三字段及唯一对象、大小、类型和枚举，调用关联由独立执行器维护；v1 继续核对全部回显身份。`response: exit_code` 只按明确成功码解释动作结果，不解析 stdout 为协议，不在结构化解析失败后降级。exec check 的 pass/fail/unknown 交给检查调度器归约，不直接触发处置。

动作、协议和 OS 观察之间的完整组合规则以 [脚本协议 §4—§8](../SCRIPT-PROTOCOL.md) 为唯一契约来源；本模块只负责执行与事实，不复制另一套成功规则。

### 4.3 daemon 移交

脚本创建的 daemon 经业务定位和 OS 身份核查后，可移交为 ServiceInstance；这不是把任意脚本后代自动放出管理范围。即使 start 已报错，也先识别可能创建的实例。已验证 daemon 不作为临时执行器清理目标，启动执行器完成不要求它退出。

移交前 daemon 必须关闭或重定向继承的协议 stdout/stderr/stdin 和控制 FD，输出进入已声明业务日志。无法满足时报告接入/清理异常，不能为了获得 EOF 杀死合法业务。执行器与 daemon 共用进程组且无法区分时，不向整个组发送强停；清理仅针对可核实的临时范围。

普通维护/钩子沿用任务参数和退出码，不强制使用单服务脚本 JSON；它们同样不能留下未知的变更执行者。工具任务的 PTY 生命周期由终端模块处理，业务选中项不会自动变成工具的目标占用。

## 5. 实例核验与安全处置

UnixIdentityAdapter 的读取结果为 Verified、Absent 或 Uncertain，并携带原始 OS 状态及原因。Verified 只证明此次读取的身份和归属；信号前需要再次核验，平台可提供稳定句柄时优先使用。可见域不一致、权限不足、出生身份变化和多个候选均不推断为不存在。

| 情况 | 行为 |
|---|---|
| Linux / macOS 身份读取 | 分别按脚本协议的 boot/start 身份格式核验，不把 Linux `/proc` 假设带入 macOS |
| 脚本称 alive，OS 对同一身份确认 Z | 采用已确认的 zombie 事实，不能隐藏为健康或直接当 absent |
| PID 被复用 | 新身份不属于旧停止授权；记录冲突，不追杀替换进程 |
| 主进程已结束，旧成员仍在 | 保留原代次边界；仅 stop/force_stop 可清理逐项核实的旧成员 |
| 已知成员从新响应中消失 | 仍逐项核实旧成员，不能把“未列出”等同已结束 |
| 组内包含未知/独立业务成员 | 不使用整个组广播扩大目标，保持受限并报告原因 |
| PID 文件仅含基础定位信息，目标存在 | 按既有规则给出 alive 或 zombie，不引入附加证据也能工作 |
| PID 文件含附加身份证据且与当前进程出生身份一致 | 按既有规则给出 alive 或 zombie；证据一致不改变卡死判据 |
| PID 文件含附加身份证据但与当前进程不一致 | confirmed absent，标注定位信息已被其他进程复用，允许后续准入启动 |
| 附加证据不可解析，或进程出生身份不可读 | unknown，不判 absent，不放开新启动 |
| 记录的操作系统启动代际与当前不同 | 证据不具可比性，按不可核实处理，不据此判 absent |

管理器能回收自己的直接子进程；对其他父进程的僵尸不能承诺通过 SIGKILL 清除。旧前台 orphan 无法重建原父子 wait 和标准流，仅显示真实身份/限制并提供针对已验证范围的清理；不能把它静默转换为正常 foreground Owner。

成员快照只包含已知受管边界，不证明任意脚本永远不会 fork、setsid 或外部拉起。接入验收需覆盖其实际子进程模型；无法证明完成条件时返回 unknown，而非无限扩大扫描范围。两平台稳定身份与信号窗口的保证必须在实现验证中说明，不能仅以类型安全宣称跨进程原子性。

资源观测由独立采样器每秒执行，不运行脚本。根据已验证 PID 读取 CPU 累计时间、RSS、运行时长、进程名和 UID，采样前后验证出生身份；CPU 差分使用单调时钟。API 返回主进程样本，首次 CPU 或失败/过期样本为未知；详见脚本协议 §9。

## 6. 停止、强停与取消

停止作用于既定实例/成员边界，先处理冲突执行器，再执行业务停止。普通 stop 失败或确认期限后目标仍活时，仅在原目标和执行器清理状态可确认后进入 force_stop；无法确认时保持受阻，不并发发送两个变更脚本。

| 结果 | 向协调器报告 |
|---|---|
| 调用前整个目标已 absent | no-op 停止成功，未执行脚本 |
| 普通 stop 成功且整个范围 absent | 停止完成 |
| 普通 stop 失败，随后强停成功且范围 absent | 经强停完成，原始普通停止错误保留 |
| 普通 stop 失败但整个目标已 absent | 已停止、动作失败；不制造无目标强停，不允许本次 restart 继续启动 |
| 强停失败，即使目标已 absent | 强停失败及真实状态分别保留 |
| 强停后僵尸、旧成员残留、身份变化或未知 | 未完成/失败及限制，不允许新副本 |

取消不是销毁 Future。未放行阶段撤销许可并回收 runner；已执行阶段发送正常终止、按期限强停已确认执行范围、等待直接子进程与必要后代。已经移交的业务是否停止由取消所属业务操作决定，不能因为取消启动结果等待就额外回滚已运行实例。

清理状态分为 not_needed、pending、in_progress、confirmed、incomplete；它与脚本成功/失败、超时/取消正交。即使操作已向用户报告超时，只要存在可能继续产生副作用的执行者，目标限制和必要暂停仍保留。后续确认结果作为原调用的补充事实，不能自动重执行原调用。

## 7. 监督、容量与错误传播

supervisor 保存执行器任务句柄并收集正常返回、panic、线程退出及通道关闭。执行器失效不等于其 OS 进程结束；相关目标进入 execution_unknown，重新观察和清理。不可丢的完成消息按已登记执行预留额度；结果消费者暂不可用时保留结果，不丢弃后声称已结束。

| 资源 | 准入与释放 |
|---|---|
| 执行器/runner 数量、FD 和管道 | 准备前预留；直接进程退出和必要清理结束后释放 |
| 检查并发 | 独立于业务动作额度，慢检查不耗尽全部控制资源 |
| 完成消息 | 随执行预留，协调器确认接收后释放；不与可丢输出共享容量 |
| 普通日志和有限协议响应 | 独立限额；普通日志超限产生 Gap，协议响应超限报错并有界终止/清理；不阻塞控制任务 |
| PTY 原始流 | 必须先进入 TerminalOwner 连续解析，再丢弃历史/增量；解析前丢失标 terminal_state_invalid，不用普通日志 Gap 冒充屏幕已重建 |
| 清理与停止工作 | 保留能力，不能被普通启动耗尽后无法收尾 |

错误至少区分 spawn_error、permission_denied、identity_mismatch、protocol_error、timed_out、cancelled、execution_unknown、cleanup_incomplete。瞬时观察失败不能直接改写业务退出；文件保存失败由协调器保持持久化受限，执行器仍报告真实进程事实。

### 7.1 复合操作（sequences）

`sequences.<name>` 把多个阶段串成**一个** operation，因此沿用同一次准入、同一个 claim、同一条取消路径与同一条审计记录。阶段类型只有两种：`task: <actions 名称>` 复用维护命令的步骤与清理语义（逐目标串行），`operation: start|restart` 复用生命周期 DAG（依赖拓扑、fence 与分组阶段）。

阶段在执行器内部依次调用，**不重新准入**：`run_dag` 与维护动作的逐目标执行都被当作子例程。阶段入口检查取消、整体期限、存储与安全阻塞；生命周期阶段复用显式启动的意图更新与抑制释放，并在持久化确认后执行。维护阶段复用参数校验、步骤与清理执行器，不改写 `desired`，也不参与启动依赖拓扑。一个操作继续持有自己的 claim，不重新消耗容量池。

`stop` 不作为可声明的阶段：停止顺序由 `depends_on` 反向 DAG 与分组阶段推导，扁平阶段列表无法在不与那套模型冲突的前提下表达它。

阶段共用同一个目标集（仅 `targets_from: runtime`），从加载期就排除"部分阶段作用于子集"的歧义。

`pause_recovery` 在准入后立即写入绑定本 operation 的 `TaskPause`，覆盖从准入到终态的全程，包括 `cleartsm` 与 `start` 之间的空窗。抑制随状态持久化：管理器在执行中被杀，重启后仍生效，直到该 operation 被判定终态；终态后自动释放，无需人工恢复。既有 safety block 未解决时保留对应目标的抑制，因为那才是恢复必须继续受阻的真实原因。

`on_stage_failure` 默认 `stop`：某阶段失败即跳过其余阶段并标记 `skipped`。`continue` 允许普通阶段失败后继续，混合成功与失败聚合为 `partial`，取消与超时保留专门结果；它不允许越过整体期限、未完成清理或未知执行器。任务局部期限覆盖主命令及普通前后步骤，必要清理继续使用自己的收尾期限。

每阶段完成即将进度写入 `Operation.extra.stages`，当前阶段单独记录为 `stage_running`；写入失败停止后续业务效果。重启时保留完成记录、将已记录的运行阶段判为 `unknown`，不依据可能已变化的新配置推断未开始阶段。`Operation` 与 `TargetResult` 的结构不变；每个目标在 `items` 中仍只有一行，后续阶段成功则覆盖结论，`skipped` 保留原结论并追加原因。

`TaskPause` 与受理同次提交安装，并在终态提交中与取消抑制衔接后释放。已进入生命周期阶段的序列取消后沿用手工启动／重启的取消抑制。重启协调完成执行器、实例与清理核实后，移除终态操作无阻塞目标的暂停，保留安全边界；纯维护阶段不自动改写启动意图。

## 8. 管理器启动与自替换的进程边界

manager 的 `launch_mode=detached|foreground` 与业务 `service.mode=daemon|foreground` 相互独立；后台启动的 manager 同样拥有其前台服务，前台运行的 manager 同样保留未明确选择停止的 daemon。退出独立 CLI/TUI 只改变连接，不向 manager 或业务执行范围发信号。

| 入口/阶段 | 进程行为 | 所有权和完成事实 |
|---|---|---|
| `dw start` | 有限父命令派生同一 run 核心，子进程分离会话及终端、使用独立标准流 | 子进程自行取得部署锁和项目锁；父命令核对有界启动握手，返回后不再拥有 manager 生命周期 |
| `dw run` | 当前进程直接运行管理核心，不 fork/daemonize，不隐含 nohup | 当前进程持有三把锁，保留宿主 stdio/监督关系；任意已有 manager 时非零失败 |
| detached 配置 apply | 旧 manager 正常退出后，有限 helper 启动 detached 后继 | helper 不继承锁，也不控制业务；后继按正常锁顺序取得唯一权 |
| foreground 配置 apply | 旧运行完成全部必要清理与持久提交后，原进程受控 exec | 仅同一 manager 的三把锁跨替换保留；新逻辑 run 保持旧 PID/宿主关系，不产生第二管理者 |

这些入口不使用业务恢复预算或 GateReleaseHandle；不能把 manager 本身作为一项可重试业务命令，让执行器在未知启动结果下重复 spawn。`start` 超时和 helper 未收到结果均先依据原启动身份/操作查证，不自动重派；`run` 返回“已有实例”不能算托管成功。

受控 exec 由收尾后的同步 bootstrap 独占执行，普通执行器只提供已确认的清理、唯一 wait、输出收尾及 FD 释放事实。不能在 Tokio worker 内直接 exec，依赖系统销毁其他线程来代替已登记工作收尾；状态写入器、阻塞线程和日志线程均需显式停止/join。保持运行的 daemon 按保存的真实身份留待后继核实，不为满足线程收尾而结束业务。

平台替换端口预先冻结同一已核验 dw 二进制、argv/env、原操作/候选及一次凭据。三把锁的 FD 所有权从旧 bootstrap 移交同进程后继，先核验固定 inode/部署域/项目/出生身份，再立即设回 CLOEXEC，随后才能创建子进程；原业务 FD、PTY、监听端、状态写入句柄不得混入继承白名单。标准输入输出沿用 `run` 宿主约定，不以配置应用改变用户、会话或工作目录。新运行必须创建新 run_id，不能把相同 OS ProcessIdentity 当作旧逻辑运行未结束。

替换调用返回错误时报告明确 ExecHandoffFailed，恢复锁的 CLOEXEC 并交还 bootstrap 受限诊断流程；不重放已停业务、不退款恢复预留、不伪造 applied。受控替换、业务 runner exec 及普通 spawn 的错误是不同事实，使用不同上下文归属；不可恢复的 OS 替换中断按异常 manager 结束接续。完整交接阶段、回执和恢复规则以生命周期模块为准。

## 9. PC 借鉴及验证门槛

PC 固定源码中的 [Unix Stop](/Users/zhouyuan/Develop/github/process-compose/src/command/stopper_unix.go:15) 展示进程组和信号调用，[daemon 判定](/Users/zhouyuan/Develop/github/process-compose/src/app/daemon.go:27) 展示脚本与长期对象区分。dw 保留这些机制参考，但以实例出生身份、唯一资源所有者和独立后置确认替代“成功码等于后台已运行”的假设。

| 场景 | 通过条件 | PRD |
|---|---|---|
| 每个 gate/commit/exec 边界中断、迟到取消 | 无未授权动作，未知不重放，reserved 不错误退款 | A04、A11、A24、A27、A40 |
| 前台极快退出、退出码 0、末尾输出 | 不假报持续运行，退出事实可查，日志尾部被处理 | A45、A48、A49 |
| PID 复用、僵尸、旧主退出而成员残留，含带/不带附加证据及跨启动代际 | 证据矛盾才判 confirmed absent 并放开启动；证据缺失或不可读保持 unknown；不误杀新实例，范围未清理不启动副本 | A02、A09、A41、A52、A65 |
| Python/shell、协议错误、start/stop 与实际状态交叉 | 按脚本协议 S01—S15 分类，兼容模式不绕过核验 | A17—A20、A27、A50 |
| timeout/cancel 后脚本后代仍活、daemon 管道未脱离；自动恢复、人工与计划启动分别触发前置动作 | 保留限制，既不泄漏未知执行者，也不误杀已移交业务；动作取得真实来源与已用次数，缺失时显式区分 | A10、A20、A51、A55、A56、A68 |
| 无客户端大输出、慢命令、执行资源满 | 有界读取、明确拒绝；无关目标反馈满足容量验收 | A12、A13、A30、A46 |
| start/run 并发、父命令退出、run 收到 SIGINT/SIGTERM | 至多一个 manager；后台握手与前台宿主关系清晰，执行器不得重复派生管理者 | A61—A63 |
| 业务、gate runner、PTY、有限 helper 继承 FD 审计 | 不持有部署/项目管理锁或私有控制 FD，manager 消失后不被业务残留占锁 | A61、A64 |
| foreground apply 的线程未收尾、同 PID 新 run、exec 错误 | 无未完成 IO 被替换截断；三把锁连续持有且不泄漏，失败不假报应用完成 | A40、A51、A54、A64 |

对应功能域为 F02、F03、F04、F05、F08、F10。进入实现前需先验证 macOS/Linux 的身份连续性、唯一等待者、进程组边界、FD 不泄漏及阻塞读写收尾；上述为验收要求，不是已运行测试的结论。
