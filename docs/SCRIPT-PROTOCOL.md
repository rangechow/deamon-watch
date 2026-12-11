# deamon-watch 业务脚本接入协议

文档版本：0.5<br>
线协议：`dw-script-v2`（三字段响应），兼容 `dw-script-v1`<br>
日期：2026-12-09<br>
需求基线：[PRD 1.6](PRD.md)；所属方案：[技术设计 v0.8](TECHNICAL-DESIGN.md)

## 1. 范围与职责

本协议覆盖 `inspect/start/stop/force_stop/restart/reload/check`。新接入推荐 v2，响应只含 `ret_code`、`message`、`pid`。业务脚本负责可靠定位真实主业务进程、执行业务动作和提供卡死判据；dw 负责调用关联、从 OS 读取身份、验证状态、资源采样、阈值和恢复决策。

管理动作的结果与实例存活是两件事。命令返回非成功码但实例已核实存活时，按服务声明的 `alive_overrides_command` 取值决定归类（见技术设计 §7.1.1）；检查命令不得停止目标进程，处置由 dw 执行（见 §8.1）。

v2 描述单主进程，不要求脚本实现系统指标采集。若需要显式管理主进程以外的成员，继续使用 v1 的完整成员协议，不能把独立实例当成一个 PID。维护任务和交互工具保持原有退出码、日志和 PTY 契约。

## 2. 配置与兼容

dw 0.6.0 的 YAML 使用 `schema_version: 2`，所有命令对象统一通过 `command` 数组声明，旧 `argv` 字段拒绝加载。该配置迁移不改变脚本请求、响应协议或 `response` 的含义，升级步骤见[使用指南](USAGE.md#从-05-及更早版本升级配置)。

每个 daemon 动作显式声明 `response`，不猜测 stdout 格式，也不在解析失败后降级：

| response | stdout | 适用范围 |
|---|---|---|
| `dw-script-v2` | 恰好一个三字段 JSON 对象 | 全部七种动作；推荐新接入使用 |
| `dw-script-v1` | 原完整响应信封 | 全部七种动作；兼容既有配置与成员管理 |
| `exit_code` | 普通日志 | start/stop/force_stop/restart/reload |

exec 卡死检查支持显式选择 v2；未声明 response 时仍默认 v1，保留既有行为。PID 文件内置定位适配器仍可替代 inspect，并支持可选的附加身份证据，见第 5 节。

### 2.1 注入给动作的执行上下文

除下面第 3 节的请求与 `DW_PROTOCOL`/`DW_REQUEST_FILE` 外，dw 对已声明的管理动作与各命令自身的前后置步骤（`before`/`after_success`/`after_failure`/`cleanup`）及 inspect/check 命令注入本次操作上下文。这些值取自同一份准入快照，不在脚本侧各自计算。

| 变量 | 值 | 缺失时 |
|---|---|---|
| `DW_OPERATION_SOURCE` | 见下表 | 不设置；脚本必须显式区分，不能默认按 `manual` 处理 |
| `DW_ATTEMPT_USED` | 本次操作的已用恢复次数（十进制整数）；`recovery`/`hang` 来源为本次预留后的计次，其余来源为操作开始时的持久值 | 不设置 |
| `DW_ATTEMPT_LIMIT` | 该服务的恢复上限 | 不设置 |

| 来源取值 | 含义 |
|---|---|
| `manual` | 用户显式启动、停止或重启 |
| `initial` | 首次接入时的默认启动 |
| `recovery` | 非存活或僵尸触发的自动恢复 |
| `resume` | 0.16.1 起，成功临时停服授权的一次预期拉起，不消耗恢复预算 |
| `hang` | 已启用卡死处置后的自动重启 |
| `planned` | 管理器退出后的计划性启动 |
| `maintenance` | 声明维护动作 |
| `config_apply` | 配置应用引发的变更 |
| `exit` | 管理器退出清理 |
| `task` | 工具或维护任务 |
| `observe` | 周期检查，不属于任何操作 |

相同信息在请求的 `params` 中以 `source`、`attempt_used`、`attempt_limit` 三个键提供，供 v2 脚本从 `DW_REQUEST_FILE` 读取，不必解析环境变量。这些值只用于脚本内部分支（例如按次数决定是否清理残留状态），不改变准入、预算、抑制或目标范围判定；脚本不能借此获得额外尝试额度。它们不写入业务进程环境，也不进入业务日志。

```yaml
services:
  api:
    mode: daemon
    daemon:
      inspect: {command: [python3, ./admin/manage.py, inspect], response: dw-script-v2}
      start: {command: [python3, ./admin/manage.py, start], response: dw-script-v2}
      stop: {command: [python3, ./admin/manage.py, stop], response: dw-script-v2}
      confirmation: {interval: 250ms, timeout: 5s}
      watch_interval: 1s
    checks:
      hang:
        exec: {command: [python3, ./admin/manage.py, check], response: dw-script-v2}
        interval: 1s
        timeout: 2s
        failure_threshold: 2
        success_threshold: 1
```

`success_exit_codes` 保持默认 `[0]`；超时、取消和信号终止单独记录。业务状态与脚本是否成功执行分开。

## 3. 请求与调用关联

command 按数组执行，不自动插入 shell。stdin 关闭；dw 设置：

| 环境变量 | 内容 |
|---|---|
| `DW_PROTOCOL` | 配置声明的 `dw-script-v2` 或 `dw-script-v1` |
| `DW_REQUEST_FILE` | 私有、不可变 UTF-8 JSON 请求的绝对路径 |

请求字段保持现有结构：`protocol`、`invocation_id`、`project_id`、`service_id`、`service_uid`、`manager_run_id`、`operation_id`、`step_id`、`action`、`config_revision`、`intent_revision`、`deadline_at`、`timeout_ms`、`expected_state`、`expected_instance`、`params`。v2 只改变 protocol 值，不删除动作所需的输入身份。

inspect 使用 `expected_state: observe`；start 使用 `absent` 且 expected_instance=null；其余动作使用 `same_instance`，携带 dw 已核实的目标。脚本无需回显项目、服务或调用标识；dw 通过本次执行器、私有请求和独立 stdout 关联结果。周期检查的 operation_id/step_id 为 null。

`expected_instance` 仍提供 pid、uid、OS 出生身份及内部实例标识。stop/force_stop/restart/reload 在实际变更前必须核对这个目标，不能按同名进程或陈旧 PID 文件任意处置。精简的是输出，不取消变更前的目标核对。

## 4. v2 响应

```json
{"ret_code": 0, "message": "running", "pid": 1234}
```

| 字段 | 约束 |
|---|---|
| `ret_code` | 必填整数，只允许 0、1、2；含义由 action 决定 |
| `message` | 必填字符串，用于展示和诊断；允许空串，dw 不解析其文字判断状态 |
| `pid` | 必填正整数或 null；真实主业务进程 PID，不能填启动脚本 PID、0 或负数 |

stdout 限 64 KiB，允许末尾空白/换行，不允许 BOM、前缀日志、重复键、未知字段、错误类型、缺字段或多个 JSON 对象。诊断日志写 stderr。

脚本正常完成检查后以配置的成功退出码退出，即使 ret_code 为 1 或 2。非成功退出码、缺失/非法响应、执行器清理未确认、超时、取消或信号终止均是执行/协议异常；检查有效结果为 unknown，不能当成业务不存在或卡死。

## 5. inspect 与内部实例身份

| ret_code | 业务含义 | pid |
|---|---|---|
| 0 | 定位到主业务进程 | 必须为正整数 |
| 1 | 已可靠确认未运行 | 必须为 null |
| 2 | 无法确认 | 必须为 null |

```json
{"ret_code": 1, "message": "service is not running", "pid": null}
```

定位到 PID 后，dw 独立读取有效 UID、进程名、OS 出生身份及僵尸状态，生成内部 instance_id，再通过现有观测路径交叉核对。Linux 身份为 boot_id + start_ticks；macOS 为 boot_sec/boot_usec + start_sec/start_usec。出生身份保持内部及请求契约，脚本不负责生成或回传。

OS 确认僵尸时显示 zombie，不增加 ret_code。报告 PID 不存在、无权读取、身份冲突或旧实例仍活时按 unknown 处理。单独 PID、进程名、端口、HTTP 200 或 kill(pid, 0) 都不替代完整业务归属及 OS 核验。首次定位的业务归属由脚本保证，dw 不能仅从任意 PID 推导它属于哪个服务。

ret_code=1 必须基于可靠定位方式。文件缺失不天然意味着业务已退出；只有接入方保证业务存活期间 PID 记录始终有效，才可据此报告不存在。旧已知主进程或成员仍活/无法核实时，dw 不接受 absent 并启动副本。

### 5.1 内置 PID 文件适配器

内置适配器读取的 PID 文件允许两种内容：`<pid>`，或 `<pid> <starttime>`。第二个字段是可选的附加身份证据，与 dw 从 `/proc/<pid>/stat` 第 22 字段读到的值同源，建议直接写入该值（LANG=C、以空白分隔）。

| 读到的内容 | dw 判定 |
|---|---|
| `<pid>`，进程在 | alive（僵尸则 zombie） |
| `<pid>`，进程不在 | 按 `missing_means_absent` 给出 absent 或 unknown |
| `<pid> <starttime>`，进程在且 starttime 相同 | alive（僵尸则 zombie） |
| `<pid> <starttime>`，进程在但 starttime 不同 | confirmed absent，reason 说明定位信息已被其他进程复用 |
| 第二个字段不可解析，或 `/proc/<pid>/stat` 不可读 | unknown，不判 absent |
| 字段数超过两个，或第一字段非法 | unknown（接入错误），不判 absent |

`starttime` 是启动以来的单调 tick 计数，不含时间戳语义；接入方不应把它替换为 wall clock。跨部署启动代际（主机重启、容器重建）后该证据不具可比性，dw 按不可核实处理，不据此判 absent。starttime 一致只证明是同一进程，不改变业务卡死判据，也不使 dw 认领其他目标。

## 6. 管理动作

| 动作 | ret_code=0 | pid |
|---|---|---|
| start/restart | 动作报告成功，仍需独立 inspect 确认 | 新实例正整数 PID |
| reload | 动作报告成功，必须仍为原实例 | 原实例正整数 PID |
| stop/force_stop | 动作报告成功，仍需确认目标已停止 | null |

管理动作 ret_code=1 表示确定失败，2 表示结果未知；pid 可为已知正整数或 null，仅作诊断。失败或未知不会自动重放。start/restart 的报告 PID 必须能由 OS 核实，reload 还需匹配请求中的出生身份及 UID。

启停最终成功仍同时要求成功退出码、有效业务响应、后置条件满足和必要清理完成。收到 JSON 后脚本尚未退出，仍视为执行中。start 脚本成功但未出现业务实例，不算启动成功；失败后已有实例则记录动作失败及真实存活，不再重复启动。

## 7. 停止、强停与清理

服务已停止时公开 stop 为 no-op，不调用无目标脚本。已停止服务的公开 restart 进入启动分支。停止失败但服务已经退出时保留动作失败，不把本次 restart 继续推进为启动；只有目标仍在、身份可核实且执行器清理完成时，才允许按配置强停。

PID 复用后新进程不属于旧停止授权。v1 的旧主退出、成员残留清理仍限定在逐项核验的旧边界；v2 不凭主 PID 扩大到未知成员。执行超时/取消时继续监督执行器和必要后代，未确认收尾时保留限制，不并发派发另一个可能冲突的控制脚本。

后台业务须脱离有限启动器的进程组，并关闭或重定向继承的 stdin/stdout/stderr。dw 不为排空协议管道而杀死已验证、已移交的合法业务实例。

## 8. 业务卡死 check

| ret_code | 含义 | pid |
|---|---|---|
| 0 | pass | 必须为本次 expected_instance.pid |
| 1 | fail：明确的业务异常 | 必须为本次 expected_instance.pid |
| 2 | unknown | 当前目标 PID 或 null |

```json
{"ret_code": 1, "message": "no progress in observation window", "pid": 1234}
```

dw 在执行检查前和接受 v2 响应时核对捕获的 OS 身份、UID 及非僵尸状态。PID 不匹配、实例已退出/替换或无法核验时结果为 unknown。检查结束后还核对实例/检查代次；旧结果不能更新新实例阈值或触发恢复。

success_exit_codes 中的退出码 + ret_code=1 表示检查器执行完成且业务失败；检查器自身异常均为 unknown。unknown 打断连续计数，不充当通过或失败。普通 start 不以 check pass 为门槛；卡死恢复按配置的连续阈值确认。HTTP 检查保持既有语义，不套用脚本 JSON，也不能替代实例身份。

### 8.1 检查器不得停止目标进程

检查命令只负责判定、告警与诊断采集，不得在自身执行过程中停止或强杀目标进程。

原因：dw 在接受 v2 响应后会以捕获的出生身份与 UID 重新核验该实例。检查器已把进程杀掉时核验失败，本轮结果按 unknown 处理，而不是 fail，因此无法据以触发处置；同时检查器的副作用会破坏只读观测契约。

正确接入：检查器判定业务异常后返回 `ret_code=1` 与当前业务 PID，由 dw 执行停止与重启。告警与诊断采集（例如抓取堆栈）在检查器内部完成，这些操作是只读的。

### 8.2 检查器自行处理启动期

dw 不在检查路径上内置启动期豁免。是否在实例启动初期跳过判定，由检查器读取进程启动时刻或业务自身的时间标记自行决定；启动期内的结果按 `ret_code=0` 返回，不要返回 2，否则会打断连续计数并清除已确认的卡死结论。

### 8.3 目标被操作占用时本轮不执行

目标正被进行中的操作占用（例如手动停止或重启）时，dw 本轮不派发检查。此时不调用检查器，结果置为 unknown 并记录原因，不进入失败或成功连续计数，也不改变上次确认结论。占用结束后的下一轮恢复正常。

### 8.4 检查结果的告警不重复

dw 不对卡死结果做告警去重，也不在检查路径上额外通知。恢复操作占用目标期间不会重复派发处置；重启后检查通过即清除已确认的卡死结论。仅当重启无法消除卡死条件时才会重复处置，此时按 `recovery.max_attempts` 停止并保持异常可见。需要在单次卡死事件内只告警一次时，由检查器自行去重。

## 9. dw 内置资源观测

dw 每秒独立采样已纳入、最近观测存活的主进程；不调用业务脚本、不在 API handler 中同步采样，不聚合 worker/子进程，不写入控制快照。数据通过服务视图的 `process` 字段提供：

| 字段 | 含义 |
|---|---|
| instance_id、pid | 内部实例关联 |
| name、uid | OS 进程名、有效 UID |
| cpu_percent | 相邻同实例采样的用户态+内核态 CPU 时间差 / 单调经过时间 × 100；一个核满载为 100%，可超过 100% |
| rss_bytes | 当前实际驻留内存字节数 |
| uptime_ms | OS 出生时刻至采样时刻的运行时长 |
| sampled_at_ms | 本次观测的时间戳 |

Linux 读取 `/proc/<pid>/stat`，按 CLK_TCK 和页大小换算；macOS 读取 PROC_PIDTASKINFO。每次采样前后核对出生身份和 UID。首次采样、计数回退或实例替换时 CPU 为 null，不能伪造 0%。采样失败、服务不再存活、实例不匹配或样本超过 3 秒时 process=null；CLI/TUI 显示 `-`。CPU/内存不参与卡死或恢复决策。

`dw status` 文本增加 CPU%、RSS MiB、UPTIME s 列，JSON 返回 process 对象；TUI 详情展示同一份指标。

## 10. 兼容与验证

v1 响应信封、完整实例及成员字段、身份回显和错误分类保持不变，详见[原 v1 完整契约（文档 v0.2）](archive/SCRIPT-PROTOCOL-v0.2.md)。保留旧配置中 exec 检查默认 v1；新示例显式声明 v2。脚本协议版本与本地 API 版本、状态快照版本分别演进。

验证覆盖三字段严格解析、状态/PID 组合、脚本非零退出、非法 JSON、错误目标 PID、出生身份不匹配、真实 daemon 启停/重启、业务 fail/unknown、CPU 差分、真实 RSS 和实例替换后的指标清除；既有 v1 与成员管理回归继续运行。CLI 核对退出码、stdout 和 stderr；Linux/macOS 平台能力分别验证并报告执行范围。
