# dw 驻留管理器生命周期模块设计

版本：0.2

日期：2026-12-04

基线：[PRD 1.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/PRD.md)、[总体技术设计 v0.5](/Users/zhouyuan/Develop/github/deamon-watch/docs/TECHNICAL-DESIGN.md)、[业务脚本协议](/Users/zhouyuan/Develop/github/deamon-watch/docs/SCRIPT-PROTOCOL.md)

状态：模块设计，未进入实现

管理器生命周期覆盖部署域内唯一管理权、两种启动入口、旧状态接续、正常与异常退出，以及配置应用时的有限交接。每台机器的本机部署域、每个独立容器部署域各至多有一个驻留 manager；CLI/TUI 可以多个，退出客户端不触发服务停止，也不取消已受理任务。`dw run` 所在进程是 manager 本身，不能将它与连接该 manager 的 CLI/TUI 混淆。

## 1. 生命周期所有者与接口

`bootstrap` 装配平台、存储、协调、输出及 API；`supervisor` 监督其存续。ManagerLifecycle 在协调入口内推进业务阶段，不能绕过同一准入规则直接停止进程或修改恢复预算。

| 所有者/对象 | 职责 | 持久或跨模块依据 |
|---|---|---|
| DeploymentLease | 固定部署域 manager.lock 的排他锁 | 先于项目接续取得，贯穿整个驻留周期；跨用户、项目和状态目录共用 |
| ProjectLease | 稳定项目锁及权威状态位置 | 在 DeploymentLease 后取得；同一项目不允许从另一状态副本恢复 |
| ManagerRun | 一次逻辑管理运行的 run_id、OS 出生身份、启动模式、配置及退出原因 | 保存在 state.json；API 中同一身份称 manager_run_id；客户端重连不创建新 run，受控 exec 可保留 PID 并创建新 run |
| ManagerLifecycle | 启动、接续、ExitOperation 及配置交接阶段 | 发协调请求、接收执行/提交事实，不直接运行业务脚本 |
| Supervisor | 内部任务登记、失效分类、关键健康和最终 join | 只在完成必要收尾后关闭根运行时 |
| StartupWaiter | `start` 启动父命令的有界握手等待 | 只读取启动结果，不作为 manager 的生命维持者；`run` 不创建此类后台父子关系 |
| ConfigHandoffExecutor | detached 模式下已登记的有限后继启动执行者 | 固定候选、nonce、旧 run/exit、期限及脱敏回执；没有业务管理权 |
| ExecHandoff | foreground 模式下 bootstrap 持有的同进程交接上下文 | 旧运行收尾后携两把锁替换自身，不产生第二个 manager |

| 契约 | 输入/结果 | 边界 |
|---|---|---|
| StartManager | 项目、显式配置/候选、启动 nonce → 启动握手、已有实例或分类失败 | `start` 后台派生；仅同项目且同有效配置可返回已有实例；查询不隐式启动 |
| RunManager | 项目、显式配置/候选 → 当前进程的前台运行 | 已有任意 manager 则非零退出；不返回成功后假称正在托管 |
| ReconcileRun | 校验状态及旧运行记录 → 按目标核实清单 | 不把旧状态中的 alive 当当前事实 |
| BeginExit | 明确选定后台、全部受管前台及来源 → ExitOperation | 普通局部服务停止不能隐式变成 manager 退出 |
| ExitProgress | 每目标停止/清理结果及持久 CommitAck | 停止失败保持入口可用，不清空人工控制 |
| PublishExitReceipt | 已提交退出记录 → 原子发布回执 | 发布失败不能按正常退出关闭入口 |
| BeginHandoff | DurableRef + 旧退出/nonce/启动模式 → 有限执行者或 ExecHandoff | 保留当前启动模式；与提交 CLI 生命周期无关 |

持久化接口统一为 CommitCandidate(mutation_seq, expected_revision, commit_id, 完整候选) → CommitAck / CommitRejected / CommitUnknown。领域阶段只在对应提交被确认后继续；文件替换方式由 [本地状态模块](/Users/zhouyuan/Develop/github/deamon-watch/docs/design/03-LOCAL-STATE.md) 定义。

## 2. 唯一管理权、发现与资源认领

部署级锁位于固定系统/容器目录 `deployment_root/manager.lock`：Linux/容器的根目录为 `/var/lib/deamon-watch`，macOS 为 `/Library/Application Support/deamon-watch`。路径不由 YAML、用户 HOME、cwd、project_id 或 `state_dir` 决定；部署安装时准备目录、锁文件及运行身份权限。没有权限时明确失败，不能回退到用户私有锁或临时目录。宿主本机和各独立容器具有各自部署域；不将宿主所有容器合为一个实例配额，也不把同一容器的不同用户视为独立部署域。

启动顺序固定为验证入口与权限 → 取得 DeploymentLease → 核实部署发现记录 → 取得 ProjectLease → 校验固定 store_id 和权威状态位置 → 接续。除解析和读取用于分类的信息外，拿到两把锁前不得写控制状态、发布 manager 入口、核实并接管业务或派发脚本。改变项目、配置、状态目录或用户均不能绕过 DeploymentLease；项目目录迁移仍须显式完成，不能初始化另一份状态后接管同一项目。

| 机制 | 规则 |
|---|---|
| manager.lock | 部署域内固定 inode，排他持有；正常退出和崩溃均不删除文件，不能通过替换 inode 解锁 |
| project.lock | 位于稳定状态目录，次于部署锁取得；与 manager.lock 一样不替换、不随 socket 清理 |
| 锁 FD | 默认 CLOEXEC；业务、脚本、工具、gate runner、CLI/TUI 和有限 helper 均不继承；仅 §7 的同进程受控 exec 特许传递两把锁 |
| 部署发现记录 | 保存 deployment/project/store/run/socket/启动模式/版本/配置身份/诊断位置，客户端连接后再核实；不是存活或授权证据 |
| 运行 socket | 只有同时确认锁、路径归属及旧实例失效后才能清理残留；权限错误不解释为过期 |
| resource_key 认领 | 变更前排他认领，已知同一实例不被两个项目控制；注册记录只协调归属，不保存另一份控制状态 |
| 资源锁顺序 | DeploymentLease → ProjectLease → 稳定排序的必要资源认领；注册临界区内不等待脚本、进程或客户端 |

部署锁约束 dw manager，不代表外部 watchdog 已停止，也不能自动发现所有黑盒脚本背后的重叠。显式 resource_key 与已知实例冲突时拒绝控制；接入者仍需停用其他恢复器和确认遗留任务。业务归属仍依赖协议及 OS 身份，不通过全局扫描推断。gate runner、有限 helper 和客户端只是明确登记的其他角色，不能借此运行第二个管理循环。

`start` 遇到已存活、同项目且同有效配置的 manager，且未指定服务范围或显式范围与当前纳入范围一致时，核实后返回已有实例和当前阶段，不创建新 ManagerRun、不修改配置或范围、不放弃未完成退出；现有实例来自 `start` 或 `run` 均适用。项目、有效配置或显式范围不同均非零冲突，配置变更走显式 apply，范围变更走独立管理操作。`run` 遇到任意已有 manager 都非零失败，不能连接已有实例后返回托管成功。相同 YAML 路径不足以证明相同有效配置；摘要比较依据已冻结的有效值。

并发启动以实际获锁者为准，未获锁者只能核实已有实例或分类失败。锁被持有但发现记录残留、入口不可连接或身份未知时，报告 busy/unknown/permission 等原因；不删除锁文件、不杀旧 PID、不自动派生重试。CLI/TUI 发现入口不申请管理锁，也不自动启动 manager。

## 3. 启动阶段与可查询条件

| 阶段 | 工作 | 向用户报告 |
|---|---|---|
| resolving | 解析显式项目/配置位置，检查本地发现与归属 | 配置、目录、权限和重复实例错误分类 |
| acquiring | 依次获得部署、项目唯一管理权及必要资源认领 | 不能获得则按 start/run 规则返回；不替换活跃入口 |
| loading | 校验 state.json、版本及不可变配置，必要时迁移 | 损坏/未知格式进入诊断受限；不初始化空预算 |
| registering | 创建新 run_id，保存 OS 出生身份、启动模式和接续阶段 | 只有本次新的逻辑运行可以执行旧退出放弃逻辑；不以 PID 变化判定新 run |
| reconciling | 逐目标核实旧实例、执行器及清理事实 | 当前核实进度和限制；该目标核实前禁止业务放行 |
| serving | 控制入口可连接、身份匹配、初始快照可查询 | manager 已启动；业务启动/恢复结果另报 |

reconciling 可以与 serving 部分重叠：完成基础装配和可靠初始状态后，先提供带核实进度的 API；只有通过接续门槛的目标才能执行。不能为了让入口早可用而先自动启动全部服务。状态文件不可用时可以保留诊断入口，但握手必须明确 restricted，不能报告管理功能正常。

初次无历史的已选择启用服务，按默认启动/恢复规则进入协调器；有历史的服务优先应用已保存意图、抑制和预算。新增配置项不会因为启动 manager 自动加入原管理范围。后台先识别并接续已有合法实例，前台不接管任意外部 PID。

### 3.1 `start`：后台启动

启动父命令派生同一 manager run 核心，记录 `launch_mode=detached`，分离会话、终端与标准流，使用独立诊断路径和握手通道。父命令不先持锁再将锁交给任意子进程；实际驻留者按 §2 获得两把锁。握手包含 deployment_id、project_id、store_id、run_id、startup_nonce、manager 出生身份、配置摘要、启动模式、协议范围、控制入口及初始状态模式，父命令逐项核对后才返回。

父命令超时不代表 manager 未启动：继续提供原 nonce/诊断位置查询方式，不自动派生第二份；若已成为可连接的合法 manager，客户端可后续连接。启动命令返回后或启动终端关闭，manager 仍运行。

### 3.2 `run`：当前进程前台运行

`run` 直接在当前进程装配相同核心，记录 `launch_mode=foreground`；不 fork 为后台、不隐含 nohup、不转成仅等待另一个 manager 的代理。当前进程保持宿主终端或外部监督器的 stdio、PID 和退出结果归属，适合容器主进程及宿主服务管理器。初始化失败以非零退出；进入运行后，Ctrl-C/SIGINT、SIGTERM 走正常退出状态机，必要清理失败则保留进程和诊断入口，按同一规则报告失败。

退出独立 TUI、CLI 或连接断开不影响 `run`。关闭真实承载 `run` 的终端/宿主会影响 manager 本身；可处理的终端挂断信号进入正常退出，强制结束和环境销毁属于异常退出。此入口不承诺脱离承载进程存活。`service.mode=foreground` 表示业务生命周期归属，与 manager 的启动模式分别建模。

控制状态持久 revision 与面向观察/UI 的 view_revision 分开。manager 健康至少暴露协调循环进展时间、最近成功持久提交、写入健康及检查调度延迟；HTTP handler 能响应不等于控制循环正常。断线客户端标记快照过期，不能继续显示监控正常。

## 4. 正常退出状态机

ExitOperation 固定三个集合：全部受管前台、明确选择停止的后台、保持运行的后台。只因 manager 退出被停止的前台不写持续停服；明确要求停止业务的目标则保存持续停服意图。混合依赖只展示影响，不扩大后台停止范围。

```mermaid
stateDiagram-v2
  [*] --> active
  active --> exit_preparing: 已受理退出
  exit_preparing --> exit_draining: 抑制与执行栅栏已保存
  exit_draining --> exit_stopping: 冲突工作已完成必要清理
  exit_stopping --> exit_committing: 全部必要目标完成
  exit_preparing --> exit_failed: 准备失败
  exit_draining --> exit_failed: 未能清理
  exit_stopping --> exit_failed: 停止失败或未知
  exit_committing --> exit_failed: 状态或回执发布失败
  exit_committing --> terminating: 退出提交及回执成功
  exit_failed --> exit_preparing: 明确重试退出
  exit_failed --> active: 明确恢复管理
  terminating --> [*]: 普通退出释放锁 / 前台配置交接受控替换
```

active、exit_failed 等是管理器阶段，不替代业务存活或任务清理状态。总截止时间覆盖退出准备、任务收尾、目标停止和必要回执；达到期限仍不满足条件时转 exit_failed，根运行时及诊断/处理 API 继续存活。

1. 接受退出时先建立对应范围的内存 dispatch_epoch 栅栏，再持久保存退出操作、停止意图及根来源抑制；未确认提交不发新退出动作。
2. 拒绝新的冲突变更并停止新的自动恢复。已有动作是否越过执行边界分别处理；只能撤销未放行步骤，已经执行的工作核实真实结果。
3. 冲突维护/工具任务先取消推进并完成必要清理；不与业务停止竞争同一目标。无关组的收尾可以并行，前端会话结束不作为业务停止依据。
4. 停止遵守声明的逆依赖顺序、普通失败后强停、当前强组失败中止规则；独立组继续。每个前台确认停止时即提交其结果和计划资格，不等待所有目标成功。
5. 所有必要服务、工具和任务满足完成条件后，提交清理完成状态并按终结方式发布对应回执，再有界排空等待者、关闭入口。普通 shutdown 和 detached 交接发布 ExitReceipt，最终结束 OS 进程并释放两把锁；foreground 配置交接发布独立的 ExecHandoffPrepared，按 §7 保持两把锁并受控替换，不发布表示进程退出路径的 ExitReceipt。

exit_failed 保留逐目标成功/失败/未执行结果和对应抑制，不自动拉起已停前台。用户可以处理失败后重试退出，或明确恢复管理；后者只解除本次退出的控制来源，不清除其他人工意图、任务暂停及实际 SafetyBlock。重复部署终止请求关联当前退出，不隐含授权跳过强停失败或无限延长总时限。

## 5. 退出回执与前台计划资格

回执的公共字段至少包括格式版本、deployment_id/project_id/store_id、run_id、操作 ID、commit_id/revision、manager 出生身份、启动模式、清理结果、原因及生成时间。回执类型和用途明确区分，均只发布脱敏摘要；普通客户端不需读取私有 state.json 或环境。

| 回执类型 | 适用路径与证明范围 |
|---|---|
| ExitReceipt | 普通 shutdown 或 `process_exit` 交接，关联 ExitOperation；证明退出清理与终态已持久，还须独立验证进程真正结束 |
| ExecHandoffPrepared | `exec_replacement`，关联旧 ExitOperation、ConfigApplyOperation、候选摘要与 nonce；只证明旧逻辑运行的清理和交接准备已持久，不证明进程退出或配置应用完成 |
| 配置交接完成回执 | 关联原 apply、handoff_kind、候选、nonce 和旧/新 run；依据已提交结果报告 applied 或明确失败，不替代上述真实退出证明 |

“退出清理已经提交”与“旧进程已经结束”是两个事实。`shutdown --wait` 及 detached 配置交接必须同时核对成功回执和旧 manager 的 OS 进程实际结束；socket EOF、锁短暂可获得、某个同名 PID 消失均不能单独代替。foreground 配置交接不等待旧 PID 消失，而核对 `exec_replacement`、旧/新 run 关联、原 nonce 和新候选已进入可查询状态。两种等待不可混用；新 run 与旧 run 可以具有相同 PID/出生身份。回执发布失败时维持入口并报告未完成，不能直接退出或执行替换。

每个合规前台停止生成 PlannedStartTicket，绑定 service_uid、原 instance_id、exit_operation_id 和停止证据；仅因退出而停止且没有明确持续停服的目标才有资格。保存“已停结果＋票据”是同一 state.json 提交，以免其他目标失败导致资格丢失。

| 票据阶段 | 转换条件 |
|---|---|
| available | 已确认对应前台因退出停止，且票据持久保存 |
| reserved | 新运行通过控制门槛，唯一启动尝试与票据在同一准入提交中绑定 |
| consumed | 确认该计划尝试跨过执行边界；不能以后重领免费计划启动 |
| superseded | 人工/恢复等其他合法启动已替代原实例，或已观察到新的合法实例 |

能证明未执行的取消可让 reserved 恢复 available；是否执行未知则保留 reserved 和安全阻断。计划启动失败后的后续自动重试消耗故障恢复预算；reset budget 不重新创建票据。人工停服、暂停、disabled、恢复关闭、耗尽及独立抑制优先于计划资格。

## 6. 新运行接续与放弃旧退出

仅在取得唯一管理权或核验受控 exec 保留的两把锁、成功建立新的 ManagerRun 后执行接续。普通再次启动和受控替换分别记录来源；不以“PID 变了”代替 run 创建，也不因 exec 后 PID 相同复用旧 run。若旧退出无可靠成功终态，先将其标记 Abandoned；同一次状态提交解除 root_operation_id 指向该 ExitOperation 的控制抑制，并废止未派发的旧退出步骤。成功交接的旧退出按已完成处理，不伪装成 Abandoned。

| 旧记录 | 新运行处理 |
|---|---|
| 退出自身及其派生强组/退出驱动取消抑制 | 按根来源解除；未派发步骤许可失效 |
| 旧退出前的人工停服、用户暂停、独立取消/强组抑制 | 保留，不因新 run 重置 |
| cleanup_incomplete、execution_unknown、未知预算预留 | 重新核实，事实未解决前保留限制 |
| 已确认后台存活且身份合法 | 接续，不运行 start，不改写控制意图 |
| 已确认因退出停止且有计划资格的前台 | 控制门槛通过后派发一次计划启动 |
| 旧前台仍存活或无法确认 | orphan 受限接续，不重建不存在的 Child/标准流，不创建替代实例 |

放弃退出不是取消已发生的 OS 动作；旧 stop/force_stop 仍可能继续执行，必须先核实其结束，才允许冲突新动作。旧运行异常退出时，不以状态文件中较早的步骤阶段证明“尚未执行”。

如果进程已经停止而停止结果尚未提交，只有结合保存的退出步骤、原实例身份及可验证的执行证据确定停止来源，才补记计划资格；证据不足保留受限，不能把任意缺失实例当作免费计划启动。

A 已停、B 强停失败的场景中，连接仍活着的旧 manager 不解除退出；旧 manager 结束后建立新 run，才放弃旧退出。A 无其他限制时使用已保存资格启动；B 先核实旧实例和执行器。退出内部派生的 strong-group 抑制同根解除，但独立任务的真实清理限制继续阻断。

## 7. 配置应用的有限交接

配置解析与候选冻结由 [配置模块](/Users/zhouyuan/Develop/github/deamon-watch/docs/design/05-CONFIGURATION.md) 完成；FrozenCandidate 绑定不可变有效配置、环境、摘要及来源，StageCandidate 将其持久暂存并返回 DurableRef。ConfigApplyOperation 再绑定该引用与已确认影响范围。本模块负责候选与旧退出、新运行之间的交接，不在重启期间重读可变 YAML。

| ConfigApply 阶段 | 推进所有者及条件 |
|---|---|
| staged | 旧 manager 已保存候选引用和应用操作，尚未停止业务 |
| stopping_old | 旧 manager 按旧快照及真实旧范围执行 ExitOperation |
| awaiting_handoff | 旧退出清理及交接凭据已持久；detached 有限执行者等旧进程结束，foreground 等运行时收尾后受控替换 |
| starting_new | 后继取得两把锁或核验同进程继承的两把锁，以原凭据保存新逻辑运行 |
| applied | 新 run 已加载同一候选、关联原操作且可查询；业务计划启动结果另报 |
| failed / incomplete | 旧退出失败、交接超时/失效、候选损坏或新运行失败；保留原身份与证据 |

ConfigApplyOperation 固定 `launch_mode`、`handoff_kind`、旧 run/退出、候选摘要、一次 nonce 及有限期限。两条交接路径共享旧范围清理、候选冻结、前台计划资格及新运行核实，保留当前 manager 启动方式。不能把 foreground run 偷换成 detached，也不通过“先结束容器 PID 1，再等外部重启”实现一次配置应用。

### 7.1 detached：有限 helper 启动后继

交接执行者在旧 manager 退出前准备，脱离提交 CLI 与终端，持有唯一 nonce、候选摘要、旧 run/退出身份和有限期限。它不继承 DeploymentLease、ProjectLease、监听 FD、状态写入句柄，不执行 inspect/start/stop，不写另一份项目控制状态；只按授权写入自己的有界回执。它只在 `handoff_kind=process_exit` 下等待旧进程真正结束，再调用同一 run 核心启动 detached 后继。

```mermaid
sequenceDiagram
  participant O as 旧 manager
  participant H as 有限交接执行者
  participant N as 新 manager
  O->>O: 保存候选与 ConfigApplyOperation
  O->>H: 登记固定候选和一次交接凭据
  O->>O: 按旧范围完成退出并发布 ExitReceipt
  H->>H: 核对回执及旧 manager 真实结束
  H->>N: 启动同一候选和 nonce
  N->>N: 依次取得部署锁、项目锁并校验状态
  N->>N: 保存新 run 与应用关联
  N-->>H: 身份匹配且配置可查询
  H-->>H: 保存交接回执并结束
```

旧退出失败时终止交接并保持旧 manager 可连接；旧进程异常消失且没有成功回执时不自动启动后继。交接执行者不属于退出时必须杀掉的普通工具，但角色、期限和结果必须登记，不能成为无记录的第二个守护进程。

另一个合法启动先取得 DeploymentLease 时，交接不能抢锁或终止它；核实新 run 是否对应同一 candidate/nonce，否则报告冲突。占锁的项目不同也必须结束本次自动交接并保留可查询回执，不能换目录启动另一 manager。

### 7.2 foreground：原进程受控 exec

外部监督器托管 `dw run`，或它直接作为容器 PID 1 时，有限 helper 无法在旧主进程退出后保持原宿主关系。此路径由 bootstrap 在原进程内推进：旧逻辑运行完成清理，再替换为同一已核验 dw 二进制；OS PID、父进程关系和宿主 stdio 保留，后继创建新的 run_id。旧/新逻辑运行不并行存在，业务核实和状态写入始终只有一个所有者。

1. 旧运行按旧配置和实际范围完成全部前台服务、交互工具及必要执行器收尾；保留的 daemon 不进入清理目标。确认应清理范围的输出、子进程等待和执行事实已归并，不能将未知执行者交给后继掩盖。PID 1 已收养且需保留的 daemon 保存身份和回收登记，后继按相同 OS 父进程关系接续唯一回收，不要求该业务退出。
2. 持久保存候选引用、原操作关联、退出清理结果、前台计划资格、`exec_replacement` 凭据与有限期限；取得全部关键 CommitAck 并发布准备回执。回执只证明可进入替换，不能提前标记 applied。
3. 有界排空 API，关闭监听和普通连接，停止新业务/任务准入；显式 join 状态写入器、执行/输出监督任务、Tokio runtime 与专用线程。任何线程、写入或清理无法确认收尾时保持/恢复受限诊断，不能执行 exec。仅停止 runtime 不等于已结束阻塞线程。
4. 同步 bootstrap 确认固定二进制、argv/env 和交接凭据，只为 DeploymentLease 和 ProjectLease 的既有 FD 暂时解除 CLOEXEC，调用平台最小替换端口。其他控制、状态、业务和工具 FD 均已关闭或 CLOEXEC；不 fork 出管理后继、不解锁重锁、不进行权限/cwd/stdio 的隐式切换。
5. 后继内部入口先核实两把锁 FD 对应固定 inode、运行身份、原进程出生身份、候选和一次 nonce，再立即恢复 CLOEXEC；尚未完成校验不得创建线程或子进程。两把锁连续持有，后继不能按普通启动重新 open 同一锁并误报自己占用。
6. 校验持久交接记录，创建并提交新 ManagerRun 和原 apply 关联，再按接续门槛处理 daemon/前台计划启动。只有相同候选、原 nonce 和新 run 已可查询时，提交 applied 及交接完成回执；业务重启结果仍单独报告。

从旧 run 创建的等待/事件全部按旧 run 归属，不能因 PID/出生身份相同污染新运行。旧 run 在成功替换后逻辑结束；客户端通过部署发现记录和新的 run_id 重连，按原 operation 查询，由服务端核验交接 nonce，普通客户端无需获得私有凭据。`dw manager shutdown --wait` 不使用此捷径，仍要求目标 OS 进程真正结束。

exec 成功不运行 Rust 析构；Rust `CommandExt::exec` 的准备动作失败也可能改变进程状态，因此本设计采用预先冻结参数和最小平台替换端口，不依赖“返回错误后直接恢复完整运行时”。若替换调用返回错误，bootstrap 恢复两把锁的 CLOEXEC、保留准入栅栏与原操作身份、重建受限诊断入口并报告 exec 失败；已停前台不自动启动，不标记 applied。不可恢复的替换中断按异常结束核实，不能承诺原进程总能继续。Linux 的 exec/锁保持语义需与 macOS 同类能力分别验证。[Rust Unix CommandExt](https://doc.rust-lang.org/std/os/unix/process/trait.CommandExt.html)、[Linux execve](https://man7.org/linux/man-pages/man2/execve.2.html)、[Linux flock](https://man7.org/linux/man-pages/man2/flock.2.html)

### 7.3 共同失败处理与范围

后继失败或回执丢失后先按原 operation/nonce 查询；显式恢复复用原候选与操作身份，不能重放已确认执行的步骤。exec 成功后、保存新 run 前发生异常时，旧准备回执不能证明 applied，后续按凭据、候选及实际状态核实；不重置预算，不重复赠送计划资格。原 CLI 断开不影响已受理交接，后续可查回执或新运行归并结果。

移除后台只解除管理，业务继续；移除前台由旧实际范围确认停止后解除管理。管理方式变化和替换身份必须先处理旧实例，不能利用应用候选使旧实例提前失管。候选失败不报告自动回滚，不重新执行旧业务启动来掩盖失败。

## 8. supervisor、运行环境与异常退出

| 失效对象 | 对外行为 |
|---|---|
| coordinator 或状态写入器 | 立即停止新许可，提供可用诊断；无法安全维持时明确异常退出，不重建空状态继续运行 |
| 业务执行器 | 保留真实 OS 身份及 execution_unknown，由执行模块核实，不假报业务退出 |
| 检查/日志/终端组件 | 单独降级，显示未知/日志不可用/终端失步；不把组件故障等同业务死亡 |
| 前端/普通连接 | 仅关闭该连接及输入租约，已受理任务和业务继续 |

正常退出失败时，不取消根 supervisor 或关闭 API；任务级取消、工具结束、客户端断线和整个 runtime 关闭使用不同取消域。最终 join 不能靠 drop JoinSet 伪装成外部进程已清理，相关规则由 [执行模块](/Users/zhouyuan/Develop/github/deamon-watch/docs/design/02-EXECUTION-AND-ADAPTERS.md) 落实。

`dw start` 提供 detached manager，`dw run` 提供当前进程常驻前台入口；后者与 service.mode=foreground 是两层含义。两种入口共用管理、脚本、恢复及退出规则；差别限于宿主关系、启动等待与配置交接方式。SIGINT/SIGTERM 等部署请求进入同一退出流程，记录部署来源；外部 SIGKILL、宿主机崩溃或不可恢复故障仍是异常结束，不能承诺优雅退出。外部监督器的重启策略不是 dw 的启动/配置应用成功条件。

Linux 单容器部署明确由 manager 或已声明 init 负责孤儿回收。manager 直接作为 PID 1 时，平台适配需登记直接子进程与收养的 orphan，并保证退出状态只有一个消费方；通用 waitpid(-1) 回收循环不得与 Tokio Child/PTY 的唯一等待者竞争。实现应将收养识别、spawn 登记窗口及按 PID 回收的互斥关系纳入 ProcessRegistry 验证；不能仅增加一个后台 reaper 便宣告支持 PID 1。[Linux wait](https://man7.org/linux/man-pages/man2/wait.2.html)

namespace 的 PID 1 结束会导致其余进程被内核结束，因此“正常退出保留 daemon”只承诺 dw 不主动停止未选后台，不承诺后台跨容器销毁存活。foreground 配置应用采用原 PID 受控替换，不能主动终止 PID 1 再依赖容器重启来声称保留 daemon。使用 init 的部署也需验证信号转发、容器总退出期限及状态目录保留策略。部署锁目录属于各容器自己的部署域；多个容器误共享同一锁目录属于部署冲突，不改用私有锁绕过。[Linux PID namespaces](https://man7.org/linux/man-pages/man7/pid_namespaces.7.html)

## 9. PC 借鉴与验收

PC 的 [detached 启动入口](/Users/zhouyuan/Develop/github/process-compose/src/cmd/project_runner_unix.go:14) 提供终端分离和有界启动等待参考。dw 在此基础上增加部署唯一权、项目/run/nonce 核实、状态接续、失败退出仍可连接及按启动模式交接；不把 API 入口存活等同业务已启动。

| 场景 | 必须证明 | PRD |
|---|---|---|
| 不同用户/项目/配置/state_dir 并发 start/run、旧发现、权限失败 | 同一部署域只有一个 manager；固定锁不可绕过、删除或替换 | A15、A42、A47、A61 |
| 同配置重复 start、不同配置 start、任意已有实例时 run | start 仅合法同配置返回已有；冲突非零；run 不假称接管外部实例 | A61、A63 |
| start 握手超时/父命令消失，run 信号/宿主终端关闭 | 超时不重复派生；后台独立存续，前台不暗中后台化；独立客户端退出不影响服务 | A12、A43、A62 |
| 空项目、所有服务停止或恢复耗尽，全部客户端关闭 | manager 持续可连接并处理观察/任务 | A12、A43、A47 |
| 退出部分停止、强组失败、工具清理未知、回执保存失败 | 不报告正常退出，入口可用，已停前台不自动回滚 | A10、A40、A51、A56、A59 |
| A 已停/B 失败后重连旧 run 与建立新 run | 仅新 run 放弃旧退出及同根控制，其他限制不丢 | A05—A08、A54、A60 |
| manager 崩溃，旧前台/启动器仍活，停止证据不完整 | 不重复启动，不误重建父子关系，不错误赠送计划资格 | A27、A40、A52、A54 |
| apply 后断线、配置源变化、交接失效、另一启动抢先 | 候选固定、一个控制者、原结果可查，无自动重放/回滚 | A12、A18、A39、A51 |
| 前台 run 由 PID 1/宿主监督，配置应用与两把锁竞争 | 原 PID 受控替换、无失锁窗口，新 run 不依赖 PID 变化；daemon 不被交接主动停止 | A54、A61、A64 |
| exec 前线程未收尾、exec 返回错误、替换后提交前崩溃 | 不提前 applied；失败保留栅栏和可用诊断，异常按证据接续、不重复计划启动 | A40、A51、A54、A64 |
| 所有业务/工具/helper 的 FD 检查，受控 exec 的两把锁核验 | 管理锁不泄漏；只有核验的同进程后继可接续两把锁，并在 spawn 前恢复 CLOEXEC | A61、A64 |
| 终态早于等待建立、EOF 先到、成功回执但旧进程未结束 | 退出等待同时核实回执和真实结束，不丢极速结果 | A16、A38、A43 |
| Linux PID 1/init、macOS 本机，部署信号及孤儿场景 | 信号/回收/容器退出语义一致且限制明确 | A16、A46、A47、A51、A52 |

本模块对应 F01、F02、F05、F09、F10、F13。两平台部署锁、退出回执、PID 1 唯一回收、有限交接与受控 exec 必须在真实进程故障注入中验证；文档契约不代替这些实现验收。
