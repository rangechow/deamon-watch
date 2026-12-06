# dw 驻留管理器生命周期模块设计

版本：0.1  
日期：2026-12-04  
基线：[PRD 1.2](/Users/zhouyuan/Develop/github/deamon-watch/docs/PRD.md)、[总体技术设计 v0.4](/Users/zhouyuan/Develop/github/deamon-watch/docs/TECHNICAL-DESIGN.md)、[业务脚本协议](/Users/zhouyuan/Develop/github/deamon-watch/docs/SCRIPT-PROTOCOL.md)  
状态：模块设计，未进入实现

管理器生命周期覆盖唯一管理权、启动握手、旧状态接续、正常与异常退出，以及配置应用时的有限交接。CLI/TUI 是连接方，不拥有 manager 或业务实例；退出客户端不触发服务停止，也不取消已受理任务。

## 1. 生命周期所有者与接口

`bootstrap` 装配平台、存储、协调、输出及 API；`supervisor` 监督其存续。ManagerLifecycle 在协调入口内推进业务阶段，不能绕过同一准入规则直接停止进程或修改恢复预算。

| 所有者/对象 | 职责 | 持久或跨模块依据 |
|---|---|---|
| ProjectLease | 稳定项目锁及本发现域内权威状态位置 | 从接续开始持有到退出收尾；发现文件不授予 lease |
| ManagerRun | 一次真实驻留进程、出生身份、run_id、配置及退出原因 | 保存在 state.json；客户端重连不创建新 run |
| ManagerLifecycle | 启动、接续、ExitOperation 及配置交接阶段 | 发协调请求、接收执行/提交事实，不直接运行业务脚本 |
| Supervisor | 内部任务登记、失效分类、关键健康和最终 join | 只在完成必要收尾后关闭根运行时 |
| StartupWaiter | 启动父命令的有界握手等待 | 只读取启动结果，不作为 manager 的生命维持者 |
| ConfigHandoffExecutor | 已登记的有限后继启动执行者 | 固定候选、nonce、旧 run/exit、期限及脱敏回执；没有业务管理权 |

| 契约 | 输入/结果 | 边界 |
|---|---|---|
| StartManager | 项目、显式配置/候选、启动 nonce → 启动握手或分类失败 | 重复请求不创建第二个管理者；查询不隐式启动 |
| ReconcileRun | 校验状态及旧运行记录 → 按目标核实清单 | 不把旧状态中的 alive 当当前事实 |
| BeginExit | 明确选定后台、全部受管前台及来源 → ExitOperation | 普通局部服务停止不能隐式变成 manager 退出 |
| ExitProgress | 每目标停止/清理结果及持久 CommitAck | 停止失败保持入口可用，不清空人工控制 |
| PublishExitReceipt | 已提交退出记录 → 原子发布回执 | 发布失败不能按正常退出关闭入口 |
| BeginHandoff | 已暂存候选的 DurableRef + 绑定旧退出及 nonce → 有限执行者登记 | 不持有业务控制权，不依赖提交 CLI 存活 |

持久化接口统一为 CommitCandidate(mutation_seq, expected_revision, commit_id, 完整候选) → CommitAck / CommitRejected / CommitUnknown。领域阶段只在对应提交被确认后继续；文件替换方式由 [本地状态模块](/Users/zhouyuan/Develop/github/deamon-watch/docs/design/03-LOCAL-STATE.md) 定义。

## 2. 唯一管理权、发现与资源认领

启动必须验证 project_id、固定 store_id、状态目录归属及有效配置身份。每个用户发现域记录该项目唯一权威位置，改变目录属于显式迁移，不通过不同 cwd 或另建状态目录获得第二份控制权。

| 机制 | 规则 |
|---|---|
| project.lock | 位于稳定状态目录；inode 不替换、不随 socket 清理；锁 FD 不继承给业务和交接子进程 |
| 发现记录 | 保存项目/run/socket/版本/配置来源/诊断位置，客户端连接后再核实；不是存活或授权证据 |
| 运行 socket | 只有同时确认锁、路径归属及旧实例失效后才能清理残留；权限错误不解释为过期 |
| resource_key 认领 | 变更前排他认领，已知同一实例不被两个项目控制；注册记录只协调归属，不保存另一份控制状态 |
| 资源锁顺序 | 对参与的一组项目/资源锁按稳定排序申请；注册临界区内不等待脚本、进程或客户端 |

持有项目锁不等于外部 watchdog 已停止，也不能自动发现所有黑盒脚本背后的重叠。显式 resource_key 与已知实例冲突时拒绝控制；接入者仍需停用其他恢复器和确认遗留任务。跨用户或命名空间的未知归属不通过全局扫描推断。

同一项目已有 manager 时，显式 start 核实身份后返回已存在/连接结果，不创建新 ManagerRun、不放弃其未完成退出。发现记录失效但锁仍被持有时，仅提供分类诊断；不能删除锁文件后继续启动。

## 3. 启动阶段与可查询条件

| 阶段 | 工作 | 向用户报告 |
|---|---|---|
| resolving | 解析显式项目/配置位置，检查本地发现与归属 | 配置、目录、权限和重复实例错误分类 |
| acquiring | 获得唯一项目管理权及必要资源认领 | 不能获得则拒绝；不替换活跃入口 |
| loading | 校验 state.json、版本及不可变配置，必要时迁移 | 损坏/未知格式进入诊断受限；不初始化空预算 |
| registering | 创建新 run_id，保存本次出生身份和接续阶段 | 只有本次实际运行可以执行旧退出放弃逻辑 |
| reconciling | 逐目标核实旧实例、执行器及清理事实 | 当前核实进度和限制；该目标核实前禁止业务放行 |
| serving | 控制入口可连接、身份匹配、初始快照可查询 | manager 已启动；业务启动/恢复结果另报 |

reconciling 可以与 serving 部分重叠：完成基础装配和可靠初始状态后，先提供带核实进度的 API；只有通过接续门槛的目标才能执行。不能为了让入口早可用而先自动启动全部服务。状态文件不可用时可以保留诊断入口，但握手必须明确 restricted，不能报告管理功能正常。

初次无历史的已选择启用服务，按默认启动/恢复规则进入协调器；有历史的服务优先应用已保存意图、抑制和预算。新增配置项不会因为启动 manager 自动加入原管理范围。后台先识别并接续已有合法实例，前台不接管任意外部 PID。

启动父命令创建 detached manager，分离终端与标准流，使用独立诊断路径和握手通道。握手包含 project_id、run_id、startup_nonce、manager 出生身份、协议范围、控制入口及初始状态模式，父命令逐项核对后才返回。

父命令超时不代表 manager 未启动：继续提供原 nonce/诊断位置查询方式，不自动派生第二份；若已成为可连接的合法 manager，客户端可后续连接。启动命令返回后或启动终端关闭，manager 仍运行。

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
  terminating --> [*]: 排空后释放锁并退出
```

active、exit_failed 等是管理器阶段，不替代业务存活或任务清理状态。总截止时间覆盖退出准备、任务收尾、目标停止和必要回执；达到期限仍不满足条件时转 exit_failed，根运行时及诊断/处理 API 继续存活。

1. 接受退出时先建立对应范围的内存 dispatch_epoch 栅栏，再持久保存退出操作、停止意图及根来源抑制；未确认提交不发新退出动作。
2. 拒绝新的冲突变更并停止新的自动恢复。已有动作是否越过执行边界分别处理；只能撤销未放行步骤，已经执行的工作核实真实结果。
3. 冲突维护/工具任务先取消推进并完成必要清理；不与业务停止竞争同一目标。无关组的收尾可以并行，前端会话结束不作为业务停止依据。
4. 停止遵守声明的逆依赖顺序、普通失败后强停、当前强组失败中止规则；独立组继续。每个前台确认停止时即提交其结果和计划资格，不等待所有目标成功。
5. 所有必要服务、工具和任务满足完成条件后，提交退出清理完成状态并发布 ExitReceipt，再有界排空等待者，关闭入口并最终释放锁退出。

exit_failed 保留逐目标成功/失败/未执行结果和对应抑制，不自动拉起已停前台。用户可以处理失败后重试退出，或明确恢复管理；后者只解除本次退出的控制来源，不清除其他人工意图、任务暂停及实际 SafetyBlock。重复部署终止请求关联当前退出，不隐含授权跳过强停失败或无限延长总时限。

## 5. 退出回执与前台计划资格

ExitReceipt 字段至少包括格式版本、project_id/store_id、run_id、ExitOperation ID、commit_id/revision、manager 出生身份、清理结果、退出原因及生成时间。只发布脱敏摘要；普通客户端不需读取私有 state.json 或环境。

“退出清理已经提交”与“旧进程已经结束”是两个事实。shutdown --wait 或配置交接必须同时核对成功回执和旧 manager 实际结束；socket EOF、锁短暂可获得、某个同名 PID 消失均不能单独代替。回执发布失败时维持入口并报告退出未完成；不能因内存状态已经完成而直接退出。

每个合规前台停止生成 PlannedStartTicket，绑定 service_uid、原 instance_id、exit_operation_id 和停止证据；仅因退出而停止且没有明确持续停服的目标才有资格。保存“已停结果＋票据”是同一 state.json 提交，以免其他目标失败导致资格丢失。

| 票据阶段 | 转换条件 |
|---|---|
| available | 已确认对应前台因退出停止，且票据持久保存 |
| reserved | 新运行通过控制门槛，唯一启动尝试与票据在同一准入提交中绑定 |
| consumed | 确认该计划尝试跨过执行边界；不能以后重领免费计划启动 |
| superseded | 人工/恢复等其他合法启动已替代原实例，或已观察到新的合法实例 |

能证明未执行的取消可让 reserved 恢复 available；是否执行未知则保留 reserved 和安全阻断。计划启动失败后的后续自动重试消耗故障恢复预算；reset budget 不重新创建票据。人工停服、暂停、disabled、恢复关闭、耗尽及独立抑制优先于计划资格。

## 6. 新运行接续与放弃旧退出

仅在取得唯一管理权、成功建立新的 ManagerRun 后执行接续。若旧退出无可靠成功终态，先将其标记 Abandoned；同一次状态提交解除 root_operation_id 指向该 ExitOperation 的控制抑制，并废止未派发的旧退出步骤。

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
| awaiting_handoff | 有限交接执行者已登记并存活，等待成功回执与旧进程结束 |
| starting_new | 交接执行者按固定凭据启动后继；后继获得锁后保存本阶段 |
| applied | 新 run 已加载同一候选、关联原操作且可查询；业务计划启动结果另报 |
| failed / incomplete | 旧退出失败、交接超时/失效、候选损坏或新运行失败；保留原身份与证据 |

交接执行者在旧 manager 退出前准备，脱离提交 CLI 与终端，持有唯一 nonce、候选摘要、旧 run/退出身份和有限期限。它不继承项目锁、监听 FD、状态写入句柄，不执行 inspect/start/stop，不写另一份项目控制状态；只按授权写入自己的有界回执。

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
  N->>N: 取得唯一锁并校验持久状态
  N->>N: 保存新 run 与应用关联
  N-->>H: 身份匹配且配置可查询
  H-->>H: 保存交接回执并结束
```

旧退出失败时终止交接并保持旧 manager 可连接；旧进程异常消失且没有成功回执时不自动启动后继。交接执行者不属于退出时必须杀掉的普通工具，但角色、期限和结果必须登记，不能成为无记录的第二个守护进程。

另一个合法启动先取得锁时，交接不能抢锁或终止它；核实新 run 是否对应同一 candidate/nonce，否则报告冲突。后继失败或回执丢失后先按原 operation/nonce 查询；显式恢复复用原候选与操作身份，不盲目再次运行启动。原 CLI 断开不影响已受理交接，后续可查回执或新运行归并结果。

移除后台只解除管理，业务继续；移除前台由旧实际范围确认停止后解除管理。管理方式变化和替换身份必须先处理旧实例，不能利用应用候选使旧实例提前失管。候选失败不报告自动回滚，不重新执行旧业务启动来掩盖失败。

## 8. supervisor、运行环境与异常退出

| 失效对象 | 对外行为 |
|---|---|
| coordinator 或状态写入器 | 立即停止新许可，提供可用诊断；无法安全维持时明确异常退出，不重建空状态继续运行 |
| 业务执行器 | 保留真实 OS 身份及 execution_unknown，由执行模块核实，不假报业务退出 |
| 检查/日志/终端组件 | 单独降级，显示未知/日志不可用/终端失步；不把组件故障等同业务死亡 |
| 前端/普通连接 | 仅关闭该连接及输入租约，已受理任务和业务继续 |

正常退出失败时，不取消根 supervisor 或关闭 API；任务级取消、工具结束、客户端断线和整个 runtime 关闭使用不同取消域。最终 join 不能靠 drop JoinSet 伪装成外部进程已清理，相关规则由 [执行模块](/Users/zhouyuan/Develop/github/deamon-watch/docs/design/02-EXECUTION-AND-ADAPTERS.md) 落实。

本机提供 detached manager 和供宿主服务管理器托管的常驻前台入口；后者与 service.mode=foreground 是两层含义。SIGTERM 等部署请求进入同一退出流程，记录部署来源；外部 SIGKILL、宿主机崩溃或不可恢复故障仍是异常结束，不能承诺优雅退出。

Linux 单容器部署明确由 manager 或已声明 init 负责孤儿回收。manager 直接作为 PID 1 时，平台适配需登记直接子进程与收养的 orphan，并保证退出状态只有一个消费方；通用 waitpid(-1) 回收循环不得与 Tokio Child/PTY 的唯一等待者竞争。实现应将收养识别、spawn 登记窗口及按 PID 回收的互斥关系纳入 ProcessRegistry 验证；不能仅增加一个后台 reaper 便宣告支持 PID 1。[Linux wait](https://man7.org/linux/man-pages/man2/wait.2.html)

namespace 的 PID 1 结束会导致其余进程被内核结束，因此“正常退出保留 daemon”只承诺 dw 不主动停止未选后台，不承诺后台跨容器销毁存活。使用 init 的部署也需验证信号转发、容器总退出期限及状态目录保留策略。[Linux PID namespaces](https://man7.org/linux/man-pages/man7/pid_namespaces.7.html)

## 9. PC 借鉴与验收

PC 的 [detached 启动入口](/Users/zhouyuan/Develop/github/process-compose/src/cmd/project_runner_unix.go:14) 提供终端分离和有界启动等待参考。dw 在此基础上增加项目/run/nonce 核实、状态接续、失败退出仍可连接及持久交接；不把 API 入口存活等同业务已启动。

| 场景 | 必须证明 | PRD |
|---|---|---|
| 重复 start、旧发现、权限失败、锁仍被持有 | 唯一管理权不被绕过，其他项目不受影响 | A15、A42、A47 |
| 空项目、所有服务停止或恢复耗尽，全部客户端关闭 | manager 持续可连接并处理观察/任务 | A12、A43、A47 |
| 退出部分停止、强组失败、工具清理未知、回执保存失败 | 不报告正常退出，入口可用，已停前台不自动回滚 | A10、A40、A51、A56、A59 |
| A 已停/B 失败后重连旧 run 与建立新 run | 仅新 run 放弃旧退出及同根控制，其他限制不丢 | A05—A08、A54、A60 |
| manager 崩溃，旧前台/启动器仍活，停止证据不完整 | 不重复启动，不误重建父子关系，不错误赠送计划资格 | A27、A40、A52、A54 |
| apply 后断线、配置源变化、交接失效、另一启动抢先 | 候选固定、一个控制者、原结果可查，无自动重放/回滚 | A12、A18、A39、A51 |
| 终态早于等待建立、EOF 先到、成功回执但旧进程未结束 | 退出等待同时核实回执和真实结束，不丢极速结果 | A16、A38、A43 |
| Linux PID 1/init、macOS 本机，部署信号及孤儿场景 | 信号/回收/容器退出语义一致且限制明确 | A16、A46、A47、A51、A52 |

本模块对应 F01、F02、F05、F09、F10、F13。平台锁、退出回执、PID 1 唯一回收及有限交接必须在真实进程故障注入中验证；文档契约不代替这些实现验收。
