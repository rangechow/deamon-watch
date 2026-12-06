# deamon-watch 业务脚本接入协议

文档版本：0.2  
线协议：`dw-script-v1`  
状态：技术设计契约草案，尚未实现  
日期：2026-12-04  
需求基线：[PRD 1.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/PRD.md)  
所属方案：[技术设计 v0.5](/Users/zhouyuan/Develop/github/deamon-watch/docs/TECHNICAL-DESIGN.md)

本协议规定 dw 如何调用业务方的 Python、shell 或其他可执行脚本，如何识别业务实例，以及何时可以认定 start/stop 等操作完成。协议与语言无关，不嵌入 NRC 的服务名称、日志规则或卡死判据。本文只定义接口、行为和验收，不提供实现代码。

v0.2 仅同步部署单实例与 start/run 的架构基线，线协议仍为 `dw-script-v1`，请求/响应字段及业务结果契约不变。脚本不持有部署锁或项目锁；两种 manager 启动方式调用相同脚本协议。manager_run_id 标识逻辑运行，受控 exec 可在 PID 不变时更换该值，旧响应仍按原 run 拒绝污染新运行。历史见 [文档 v0.1](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/SCRIPT-PROTOCOL-v0.1.md)。

## 1. 适用范围与职责

协议覆盖单服务 `inspect/start/stop/force_stop/restart/reload/check`。daemon 通过 inspect 定位真实业务实例；foreground 的存活与退出由 dw 原生观测，其专用管理脚本及 exec 卡死检查也遵守相同的目标约束。长期 foreground 业务进程、普通维护/钩子任务和交互工具不必改造成此协议：维护/钩子使用既定参数与退出码执行契约，工具 PTY 保留正常交互流；本协议不解析它们的 stdout 为 JSON。

| dw 负责 | 业务接入方负责 |
|---|---|
| 固定实际目标、权限与操作准入；有限恢复预算和取消规则 | 提供明确命令、解释器、权限、业务范围及可靠的定位方式 |
| 传递本次请求、监督脚本进程、执行截止时间与必要清理 | 只操作声明目标；在实际变更前核对预期实例，不处理同名替换进程 |
| 解析结果并与 OS 及后续独立检查交叉核实 | 如实报告结果；检查只读；业务卡死判据能区分当前实例与旧证据 |
| 保存原始退出结果、动作结果、真实状态及未知原因 | 不绕过 dw 无限重试、扩展目标或启动另一套后台恢复器 |

dw 能保证经过其协调入口的动作顺序，不能仅靠包装任意黑盒脚本证明其内部没有越界。接入前需停止其他恢复执行者；业务的启动锁或等价机制还需避免外部工具在“检查后、启动前”制造第二个实例。JSON 响应、退出码和一次 OS 查询都不构成任意外部副作用的 exactly-once 保证。

## 2. YAML 声明与兼容模式

每个脚本动作显式声明 `response`，不按 stdout 内容自动猜测，不在协议解析失败后退回退出码模式。

| response | stdout / stderr | 可用范围 |
|---|---|---|
| `dw-script-v1` | stdout 恰好一个响应 JSON；stderr 为诊断日志 | 本协议全部七种动作 |
| `exit_code` | 两者均为普通动作日志；按 success_exit_codes 判断脚本结果 | start/stop/force_stop/restart/reload 的传统脚本适配 |

inspect 需要结构化实例信息，check 需要实例关联的 pass/fail/unknown，不能仅用一个退出码替代。PID 文件内置适配器是显式配置的另一种 inspect 实现，遵守第 5 节，不能因脚本解析失败临时切换。传统 check/inspect 可以增加薄包装脚本，无需修改业务程序。

下面为 daemon 配置片段，路径和时长仅为示例。每种有限动作仍可声明 `success_exit_codes`，缺省 `[0]`，集合非空、值为 0—255 的互异整数；信号终止和超时不是退出码。

```yaml
daemon:
  inspect:
    argv: [/opt/example/.venv/bin/python, /opt/example/admin/manage.py, inspect]
    response: dw-script-v1
    timeout: 2s
  start:
    argv: [/opt/example/.venv/bin/python, /opt/example/admin/manage.py, start]
    response: dw-script-v1
    success_exit_codes: [0]
    timeout: 20s
  stop:
    argv: [/bin/bash, /opt/example/admin/stop-with-identity-check.sh]
    response: exit_code
    success_exit_codes: [0]
    timeout: 15s
  force_stop:
    argv: [/opt/example/.venv/bin/python, /opt/example/admin/manage.py, force-stop]
    response: dw-script-v1
    timeout: 5s
  confirmation:
    interval: 250ms
    timeout: 5s
```

`confirmation` 控制动作后的实际状态轮询，不是业务 ready 检查；interval 和 timeout 均为正值，配置快照明确记录。动作执行、后置确认、执行器清理各自有截止时间，且不越过所属操作的总截止时间；总时限耗尽后仍未清理的目标保持受限，不因操作超时放弃监督。

`exit_code` 不豁免身份与范围约束。旧 stop/force_stop 若只会按名称查杀，需要包装脚本读取预期身份并校验，或改用已验证的内置目标处置能力。仅在外部调用前先检查一次、随后调用可误杀任意同名进程的旧脚本，不算满足该契约。能力不足时拒绝受管接入或该动作，不静默降为观察/弱校验。

## 3. 请求、传输与调用身份

### 3.1 输入通道

dw 将配置中的 argv 按参数数组执行，设置独立 cwd/env，不自动插入 shell。普通 stdin 关闭，调用上下文通过私有文件交付：

| 环境变量 | 内容 |
|---|---|
| `DW_PROTOCOL` | 固定 `dw-script-v1` |
| `DW_REQUEST_FILE` | 本次不可变 UTF-8 JSON 请求文件的绝对路径 |

这两个变量由 dw 保留，YAML 不得覆盖。参数值经声明校验后进入请求 `params`；需要 argv/env 的已有参数仍按配置传递，不拼接进 shell 源码。请求文件在放行脚本之前完整发布，默认目录 0700、文件 0600，不向普通事件输出文件内容。脚本只读该文件，不修改 dw 的 state.json 或控制记录；这些权限隔离不等同于沙箱，可信业务脚本仍按部署用户权限运行。

生命周期动作在放行前持久登记 invocation_id、步骤、请求摘要、目标和执行器身份；只读周期检查不因每次轮询强制写入控制快照，但其请求及执行资源仍被监督，可能驱动变更的结果随准入证据保存。请求文件在执行器及必要清理确认完成后按保留策略删除；未决调用不提前清理。文件数量、总字节及生成速率有额度，不能让周期检查无限占用磁盘。

### 3.2 请求字段

| 字段 | 约束 |
|---|---|
| `protocol` | 必填字符串，精确为 dw-script-v1 |
| `invocation_id` | 每次实际脚本调用唯一；一次 operation 的各次轮询、各步骤也各不相同 |
| `project_id`、`service_id`、`service_uid` | 目标项目、配置 ID 和本次服务登记 UID；三个均非空 |
| `manager_run_id` | 发起调用的 manager 运行代次；连接重连不改变它 |
| `operation_id`、`step_id` | 业务操作关联标识；无操作所属的周期检查两者均为 null，其余均非空 |
| `action` | inspect、start、stop、force_stop、restart、reload 或 check |
| `config_revision`、`intent_revision` | 本次不可变配置及意图版本的非空字符串，不当作数值计算 |
| `deadline_at`、`timeout_ms` | UTC RFC 3339 截止时间和正整数毫秒预算；dw 自身用单调时钟执行超时 |
| `expected_state` | observe、absent 或 same_instance，含义见下文 |
| `expected_instance` | null 或第 5 节完整实例描述；不能用省略字段表示“不检查” |
| `params` | 已校验的业务参数 JSON 对象；无参数时为 `{}` |

inspect 使用 `expected_state: observe`，expected_instance 为已知实例提示或 null，不授权任何变更。start 使用 `absent` 且 expected_instance=null；dw 只有先确认不存在并通过准入才调用它。stop/force_stop/restart/reload/check 使用 `same_instance` 并携带已确认实例。对于 stop/force_stop，same_instance 指同一代受管范围，旧主进程已结束而旧成员残留时按 §5.1 的受限清理规则执行；其他动作不能借此绕过主实例条件。服务已经停止时，公开 stop 在 dw 内形成 no-op 结果，不调用一个无目标的破坏性脚本。已停止服务的公开 restart 走可见的启动分支，不把 null 目标交给仅支持 same_instance 的专用 restart 脚本。

下面是首次启动请求。示例 ID 和路径没有真实业务含义：

```json
{
  "protocol": "dw-script-v1",
  "invocation_id": "inv-start-001",
  "project_id": "example-local",
  "service_id": "db",
  "service_uid": "svc-db-registration-01",
  "manager_run_id": "run-003",
  "operation_id": "op-018",
  "step_id": "step-start-db",
  "action": "start",
  "config_revision": "config-sha256-example",
  "intent_revision": "7",
  "deadline_at": "2026-12-04T04:00:20Z",
  "timeout_ms": 20000,
  "expected_state": "absent",
  "expected_instance": null,
  "params": {}
}
```

invocation_id 用于关联，不是业务幂等开关，也不是认证凭据。结果丢失时不能因同一个 ID 再次执行变更脚本；重新查询与重新执行是两件事。独立 inspect 可以重新调用，未知 start/stop 等先核实执行者和实际状态。新的人工动作或合规恢复尝试分配新调用身份，但不能绕过上一动作的未知执行/清理限制。

## 4. 响应与错误分类

### 4.1 响应信封

结构化模式必须输出一个 UTF-8 JSON 对象，可带末尾空白/换行，不允许 BOM、进度前缀、多个对象或其他 stdout 日志。v1 严格拒绝重复键、未知字段、错误类型、缺字段及未知枚举；后续不兼容变化使用新协议版本，不自动协商降级。业务可变诊断信息放入定义的 reason/message 字符串，不任意添加顶层字段。

| 字段 | 含义 |
|---|---|
| `protocol`、`invocation_id`、`project_id`、`service_id`、`service_uid`、`action` | 必填，逐项回显请求值并由 dw 校验 |
| `action_result` | success、failure、precondition_failed、unsupported 或 unknown |
| `data` | success 时为对应 action 的数据对象；其他结果必须为 null |
| `error` | success 时为 null；其余为 `{code, message}`，均非空字符串 |

错误 code 为有界机器可读字符串，至少区分 `instance_mismatch`、`multiple_instances`、`permission_denied`、`locator_unavailable`、`action_failed`、`unsupported`、`internal_error`；不能仅靠 message 推断成功。dw 自身还产生 protocol_error、spawn_error、timed_out、cancelled、cleanup_incomplete 等执行错误，不要求脚本伪造响应来代表被强制终止。

start/stop/force_stop/restart/reload 的 success 数据统一为 `effect: changed|noop|unknown` 和 `instance: 实例对象|null`。instance 是动作后的报告，仅供核对与诊断，不能替代 dw 独立 Inspect；effect 不决定最终成功。start/restart 成功报告必须带声称运行的实例，stop/force_stop 成功报告 instance=null，reload 带原实例。

```json
{
  "protocol": "dw-script-v1",
  "invocation_id": "inv-start-001",
  "project_id": "example-local",
  "service_id": "db",
  "service_uid": "svc-db-registration-01",
  "action": "start",
  "action_result": "failure",
  "data": null,
  "error": {"code": "action_failed", "message": "business launcher returned an error"}
}
```

建议协议默认请求上限 1 MiB、响应上限 64 KiB，纳入配置与容量记录；它们是单次调用资源默认值，不是服务数量上限。所有字段和嵌套容器受总大小及解析深度限额约束。超限后记协议错误，仍通过有界丢弃排空输出并终止/清理调用，不能让满缓冲堵住控制线程。stderr 走操作日志的独立限额；stdout 协议原文可能含敏感信息，不默认复制到公开事件。

### 4.2 四类结果分别记录

| 层次 | 示例与判定 |
|---|---|
| 执行结果 | 未能启动、正常退出及原始 code、被 signal 终止、超时、取消；Unix signal 单独存，不伪装成原始 128+signal 退出码 |
| 脚本结果 | 结构化 action_result，或 exit_code 模式的成功码匹配；解析失败不能产生 success |
| 业务结果 | 独立确认的 alive/absent/zombie/unknown、目标身份和动作后置条件；不由退出码代替 |
| 清理结果 | 脚本、可继续产生副作用的后代、管道/必要收尾是否结束；仍未确认则保留目标限制 |

结构化动作成功至少同时要求：脚本正常退出且 code 在成功集合内、响应有效并为 success、该动作所需后置条件满足、必要清理完成。收到响应但脚本未退出时仍是执行中；先输出 success 后继续启动/停止业务的脚本不能让 dw 提前释放目标。

| 退出/协议组合 | 解释 |
|---|---|
| 成功码 + 有效 success | 脚本报告成功，继续核对业务后置条件 |
| 非成功码 + 有效 success | 不一致的脚本失败，保留原始码和正文，不接受 success |
| 任意正常退出码 + failure/precondition_failed/unsupported | 动作失败；成功退出码不能覆盖正文失败 |
| 正常退出 + action_result=unknown | 动作结果未知，核实真实状态和执行者，不自动重放 |
| 无有效响应、超限、身份回显不符 | protocol_error；执行退出情况单独保留，业务是否变更仍独立核实 |
| 超时、信号终止或取消 | 保留真实原因，即使已收到 success 也不视为完整成功；进入清理与状态核实 |

inspect 成功执行可以返回 liveness=unknown；check 成功执行可以返回业务 fail。这些不等于检查器自身故障。反之，检查器退出非成功码、协议失败或超时均产生观测 unknown，不能直接当作业务死亡/卡死。

## 5. 如何确定业务进程存在

### 5.1 实例及管理范围

一个 service 对应一个逻辑实例及一个主业务进程，可带明确归属的子进程，不在首版增加任意副本发现/管理。`Instance` 字段固定为：

| 字段 | 规则 |
|---|---|
| `instance_id` | 非空代次标识；同一实例稳定，不同实例不同；可由业务生成或由完整 OS 出生身份确定，不能只用服务名或 PID |
| `pid` | 正整数主业务 PID；不得用仅负责启动的脚本/解释器 PID 代替后台业务 PID，不接受 0 或负数表示进程组；解释器自身长期运行业务时可以是业务 PID |
| `uid` | 非负整数 OS 有效用户 ID，与接入声明的归属条件及实际 OS 结果一致 |
| `os_identity` | Linux 或 macOS 的带类型出生身份，见下文；由定位方提供、dw 独立读取核对 |
| `members` | 除主进程外的已知受管成员数组，各元素仅含 pid/uid/os_identity；无成员时 `[]`，不允许重复 PID |

Linux os_identity 固定为 `{kind: "linux", boot_id: UUID字符串, start_ticks: 十进制整数字符串}`，start_ticks 对应 `/proc/<pid>/stat` 的 starttime 原始时钟刻度，不换算为浮点秒；PID 状态中的 Z 判为僵尸。macOS 固定为 `{kind: "macos", boot_sec: 十进制整数字符串, boot_usec: 十进制整数字符串, start_sec: 十进制整数字符串, start_usec: 十进制整数字符串}`，分别取本次系统启动与进程开始的秒/微秒，避免文本日期舍入。uid、进程状态、可执行文件/业务实例标记等归属条件另行核实；不把启动时刻或名称单独当作业务归属证明。[Linux /proc stat](https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html)、[Apple proc_bsdinfo 定义](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/proc_info.h)、[Apple sysctl 定义](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/sysctl.h)

进程检查必须处于与管理器一致的本机/容器 PID 可见域，不能返回宿主机 PID 供容器内直接处置。脚本无法提供该身份信息时，需薄适配或内置 PID 定位适配器补齐；不把缺失字段默认为已确认。出生身份、OS 状态和归属读取期间发现变化时重试有界检查或返回 unknown，不能拼接两代进程的字段。

管理范围由配置/接入约定明确为单进程或带子进程的受管实例；members 不能扩大到其他服务。dw 将旧已知成员与新观测合并核实，不能因后一次响应省略旧成员就认为其已结束。配置声明进程组时还需核实组归属；不能仅凭 pgid 向未知成员广播信号。主进程退出但已知受管子进程仍在，不算整个目标停止；已知子进程残留/未知时仍禁止新副本。多个独立主实例不能塞入 members 来规避重复实例检查。

主进程已确认结束但旧成员残留时，inspect 报 unknown、reason_code=members_remaining、instance=null，dw 保留历史完整 Instance 作为旧管理边界。可以在通过清理准入后将该边界作为 stop/force_stop 的 expected_instance：脚本逐项核对旧主身份已结束及幸存成员的出生身份/归属，只处置已确认的旧成员，已结束者跳过。旧成员 PID 已复用、出现替换主实例、存在未知执行器或范围无法确认时仍阻断，不向新进程发送信号。此许可仅用于既有对象清理，不把 unknown 改成 alive/absent，也不授权 start、专用 restart、reload 或 check；整个旧范围及当前服务均确认 absent 后才允许下一启动阶段。

### 5.2 inspect 数据

inspect 的 success data 为 `{liveness, instance, reason_code, reason, evidence}`。reason_code/reason 为非空字符串；evidence 固定为 `{source, reference}` 两个有界字符串，说明定位依据，不能用任意大业务数据代替。示例：

```json
{
  "protocol": "dw-script-v1",
  "invocation_id": "inv-inspect-002",
  "project_id": "example-local",
  "service_id": "db",
  "service_uid": "svc-db-registration-01",
  "action": "inspect",
  "action_result": "success",
  "data": {
    "liveness": "alive",
    "instance": {
      "instance_id": "db-generation-008",
      "pid": 1234,
      "uid": 1000,
      "os_identity": {
        "kind": "linux",
        "boot_id": "550e8400-e29b-41d4-a716-446655440000",
        "start_ticks": "908172"
      },
      "members": []
    },
    "reason_code": "instance_verified",
    "reason": "one matching business instance",
    "evidence": {"source": "business-instance-record", "reference": "db-generation-008"}
  },
  "error": null
}
```

| liveness | 必需数据 | dw 接受条件 |
|---|---|---|
| alive | instance 非 null | PID、出生身份、归属及本次观察一致，主进程存在且非僵尸；不代表业务仍能推进 |
| zombie | instance 非 null | OS 确认相同主实例为僵尸；不能显示正常运行，也不能当成已清理 |
| absent | instance=null | 声明定位方式有可靠的不存在判据；旧已知主实例/成员均已排除，且不存在未决启动者或范围内残留 |
| unknown | instance=null，明确原因 | 权限不足、多个主实例、定位不可用、身份冲突或无法得到可靠结论；已知候选只作受限诊断，不任取一个控制 |

dw 保存 script_liveness 和经交叉核验后的 effective_liveness。身份/归属冲突、多个候选或无法核实时 effective=unknown，不能选择对启动更方便的一方；若身份一致且 OS 已确认为 zombie，即使脚本稍早报告 alive，也采用更新的 zombie 事实，不掩盖 PRD 要求的僵尸恢复判断。正常状态迁移需结合观测时序核实；整个目标的 absent 仍满足上表的范围及未决执行条件。持续监视显示来源、最后已知实例和新鲜度，不能因 unknown 丢掉已有身份。

以下不能单独作为可靠结论：

- `kill(pid, 0)`、进程名、端口监听或 HTTP 200：不能证明完整业务归属或非僵尸；权限错误不能解释为不存在。
- PID 文件存在：可能陈旧或已复用；文件缺失：也可能是存活进程删除了定位文件。
- start 脚本退出成功：说明启动动作报告成功，不证明后台进程已经出现。
- inspect 返回另一个 PID：不证明已知旧实例已结束；旧实例未排除时按冲突处理。

Linux 的 signal 0 只做存在/权限检查，僵尸仍可能存在；发送信号成功也不等于目标已退出。[Linux kill](https://man7.org/linux/man-pages/man2/kill.2.html)

### 5.3 PID 文件适配与可靠的 absent

PID 文件适配必须显式配置定位路径、归属校验条件、主进程/子进程范围及不存在判据。PID 只能是合法正整数；适配器直接读取 OS 出生信息，核查业务归属后建立 instance_id，并继续绑定该代次，不用 PID 数值作为持久身份。

若使用“文件缺失表示未运行”，业务必须在接入验收中证明：实例运行期间记录始终有效，只有相关进程结束后才移除，启动过程受互斥约束且不会产生未记录实例。不能证明时使用结构化业务 inspect；缺失/无效文件本身返回 unknown。发现陈旧 PID 或另一个新实例时仍检查旧已知实例、未决启动器及同范围候选，不能直接借 stale 文件授权 start。

结构化 inspect 的 absent 同样依赖明确的业务实例定位契约。dw 不承诺从任意进程名全局扫描推导可靠不存在。已经确认不存在时，后续 start 仍在业务自身的启动锁/等价保护内复查；若外部程序抢先创建实例，脚本返回 precondition_failed，dw 重新观察，不并行再起一份。

## 6. 各动作的前后条件

| 动作 | 执行前 | 脚本要求与 dw 完成条件 |
|---|---|---|
| inspect | 只读、明确服务定位范围 | 按第 5 节报告；不停止、不启动、不修复 PID 文件造成业务变化 |
| start | 明确 absent、无未知启动器/残留，意图和准入有效 | 在实际启动前检查不存在；有限脚本结束后，dw 独立确认合法业务实例 alive 且非僵尸 |
| stop | same_instance；无冲突执行器 | 在实际停止前核对预期代次；dw 确认原主实例和受管成员已结束、服务范围无替换实例 |
| force_stop | 普通停止失败/未达目标，且原目标仍可确认；旧停止脚本已完成必要清理 | 只强停同一已确认范围，再确认实际停止；不得按名称扩大目标 |
| restart | same_instance；独立单服务操作且声明专用能力 | 脚本必须先确认旧实例停止，失败不继续启动；dw 核实旧身份消失、新身份不同且 alive，内部顺序另由接入验收证明 |
| reload | same_instance，显式声明能力 | 脚本结果有效、原实例仍匹配且存活；只表示声明动作完成，不凭进程仍在宣称业务配置已经生效 |
| check | same_instance、当前检查代次 | 只读业务卡死判定，绑定当前实例；不停止/重启，不返回 ready |

所有破坏性脚本在产生副作用前再次核对 expected_instance。发现原实例消失且另一代实例出现时返回 precondition_failed/instance_mismatch，不转而处理新实例；dw 的事后 Inspect 也记录冲突。只确认旧实例已退出、但同一服务已被外部重新启动，不能报告“服务已停止”。

start 之前已经有合法存活实例时，dw 直接接续并形成 no-op 成功，不再调用 start；此前动作超时/失败但实例后来出现时，则保留原操作错误与当前存活，不把原错误追改为成功。下一次独立人工操作可以根据新观测重新决策，不能重放旧步骤。

专用 restart 不可用于强依赖组的联合重启；这类操作必须拆为可分别确认的 stop/start，并经过全组停止屏障。reload 不支持时报告 unsupported，不能偷偷改为 restart。同一旧实例仍在运行不能作为重启完成；脚本自称“热重启”而 PID/出生身份不变时，应接入 reload 或明确的维护动作。

OS 僵尸不是成功运行，也不是已完成清理。强信号不能替代父进程回收；相关身份仍存在时保持受阻及诊断，不能为了恢复而创建重叠实例。业务进程确实活着但卡死的处置只在该服务 on_hang 策略启用后执行，仍经过相同的停止/启动协议。

## 7. 动作结果与实际状态矩阵

表中的“脚本成功”指执行完成、成功退出码及结构化 success（兼容模式则为成功退出码），并且必要执行器清理已完成。后置条件由 dw 在确认期限内独立核实，不直接采用 start/stop 自报的 instance/effect。

### 7.1 启动

| 脚本结果 | 实际状态 | 操作及后续处理 |
|---|---|---|
| 调用前已确认合法存活 | alive | 不调用脚本，接续/no-op 成功 |
| 成功 | 合法新实例 alive | 启动成功，不等待 ready |
| 成功 | 一直 absent | 等待确认期限后启动失败；后续恢复按已确认预算/间隔/抑制决定，不复用本调用 |
| 成功 | zombie | 启动失败；先确认旧实例清理，不直接创建第二份 |
| 成功 | unknown/多实例/身份冲突 | 完成条件未知或冲突，保留安全阻断；无盲目重试 |
| 确定失败 | 已有合法实例 alive | 显示“动作失败、实例存活”；原操作失败，不重复启动、不自动回滚已运行目标 |
| 确定失败 | absent 且执行清理完成 | 操作失败；是否允许后续恢复由上层规则决定 |
| 超时/取消/协议错误/结果未知 | 任意 | 保留真实错误及当前观测，先处理执行/清理不确定性；不能仅因 absent 就重新派发 |

### 7.2 停止与强停

| 普通停止/强停结果 | 实际状态 | 操作及后续处理 |
|---|---|---|
| 调用前已确认整个目标 absent | absent | stop no-op 成功，不调用 stop 或 force_stop |
| 普通停止成功 | 原目标和范围均 absent | 停止成功 |
| 普通停止成功但确认期限后仍活；或失败/超时 | 原身份仍可确认 | 旧执行器必要清理完成后发起 force_stop；成功且确认 absent 才记“经强停完成”，保留原步骤错误 |
| 普通停止确定失败 | 已确认整个目标 absent | 不发无目标强停；记录“已停止、动作失败”，目标操作失败，重启不继续启动 |
| 普通停止超时/结果未知 | 已确认整个目标 absent | 不强杀；保留超时/未知结果及清理限制，不能把整个操作改为成功 |
| force_stop 成功 | 整个目标 absent | 停止成功，可按已固定计划继续；仍保存普通停止失败与强停记录 |
| force_stop 成功 | 仍活/僵尸/成员残留 | 停止失败，不进入重启启动阶段 |
| force_stop 确定失败 | 任意，包括 absent | 目标操作失败；展示真实状态，不把进程消失伪装成强停成功 |
| 任一步骤后身份替换、权限不足或状态 unknown | 无法确认整个目标停止 | 受阻/未知，不猜测强杀，不进入重启启动阶段 |

失败/超时但仍有可能继续产生副作用的脚本后代时，先完成执行器清理，不能同时启动另一个强停脚本与它竞争。没有强停能力且目标仍在，按停止失败处理。超过时限仍为未知的步骤可报告操作未完成/失败原因，但安全占用持续存在，不能靠终态显示释放实际限制。

这些结果沿用 PRD 批量规则：强组失败中止该组未执行步骤，对相应未运行成员保留恢复抑制；已经运行的成员不自动回滚。其他独立目标/组继续推进。人工停服失败仍保留停服意图；正常退出中需要停止的目标失败时，manager 保持可连接并报告未完成。

## 8. 业务卡死检查

check 的 success data 固定为 `{verdict, instance_id, os_identity, reason_code, reason, evidence}`。verdict 为 pass/fail/unknown；实例 ID 和 OS 出生身份必须匹配 expected_instance。evidence 仍为 `{source, reference}`；未配置检查时显示未配置，不伪造 pass。

```json
{
  "protocol": "dw-script-v1",
  "invocation_id": "inv-check-009",
  "project_id": "example-local",
  "service_id": "db",
  "service_uid": "svc-db-registration-01",
  "action": "check",
  "action_result": "success",
  "data": {
    "verdict": "fail",
    "instance_id": "db-generation-008",
    "os_identity": {
      "kind": "linux",
      "boot_id": "550e8400-e29b-41d4-a716-446655440000",
      "start_ticks": "908172"
    },
    "reason_code": "progress_stalled",
    "reason": "no progress within the declared observation window",
    "evidence": {"source": "instance-progress", "reference": "db-generation-008/window-21"}
  },
  "error": null
}
```

这里 success 表示检查器成功执行，fail 表示声明的业务推进条件失败。检查器异常退出、权限不足、解析失败、超时、旧实例响应或无法确认关联时，有效结果为 unknown；未知打断连续有效计数，不充当成功或业务死亡。脚本负责业务观察窗口和证据真实性，dw 负责调用截止时间、实例代际、结果新鲜度、启动宽限与连续成功/失败阈值。

响应到达时若配置/检查代次已变化或实例被替换，记录为过期诊断，不更新新实例的阈值和恢复判据。普通 start 不以 check pass 为门槛；仅在已启用业务卡死恢复时，恢复完成还需按阈值确认原卡死条件消除。HTTP 检查遵守相同观测语义，但不套用本脚本 stdout 信封，也不能代替进程身份检查。

## 9. 超时、取消、重启接续与输出

脚本应在 deadline 前结束并配合终止；dw 不仅依赖脚本自律，独立维护单调时钟截止时间。取消等待不取消业务动作；实际取消动作则撤销未放行步骤，处理已执行脚本的终止、强停及必要清理，保留原始退出/取消结果。

有限管理脚本的执行器与其创建的后台业务分开登记。start 可把有意创建、定位并验证的 daemon 移交为业务实例；脚本退出不等于 daemon 退出，停止脚本也不能通过杀死自己的解释器来宣称业务已停。即使 start 返回失败，也先核实可能已经产生的业务实例。已验证移交的 daemon 只核实其业务状态，不作为临时脚本后代一起清理，启动执行器完成不要求它退出；未确认归属的后代不能擅自当作已移交或已结束。

daemon 在移交前必须关闭或重新定向从有限脚本继承的 stdin/stdout/stderr 及控制 FD，输出交给已声明的业务日志来源，不能继续占用脚本协议管道或混入协议 stdout。业务方可通过包装脚本完成重定向。无法满足时报告接入/清理异常，保持有界读取与诊断，不能为了等到 EOF 而杀死已验证的业务 daemon。临时执行器的强停范围必须排除已移交实例；二者共用进程组且无法安全区分时，不向整个组盲发强信号。

未确认脚本/后代结束时保留 execution_unknown/cleanup_incomplete、目标占用及该任务的暂停来源。之后看见 absent 也不能证明不存在仍可能启动业务的执行者；只有核实该执行范围结束后才能解除对应安全阻断。管理器重启后先读取本地持久记录并核实执行者/业务实例，不重放旧变更调用，不因重新连接 TUI 释放限制。

stdout/stderr 始终有界持续读取。输出被丢弃、日志保存失败、管道尚未关闭与进程退出分别记录；日志文件写失败不改写业务存活结论。业务/脚本后代持有管道导致 EOF 不到达时，按清理截止时间处理，不能无界等待或伪报清理成功。敏感参数、请求正文和工具输入不进入普通操作事件。

## 10. 接入验收与 PRD 对照

以下是进入实现后的契约验收场景，本文没有运行这些测试。每种声明能力需在 macOS/Linux 的实际支持环境验证；缺少能力时在接入时拒绝相应受管动作，不以兼容模式忽略。

| 编号 | 场景 | 必须满足 |
|---|---|---|
| S01 | Python 虚拟环境、shell 解释器、argv 含空格/等号，解释器缺失 | 不隐式激活/拆词；启动错误与脚本失败分开 |
| S02 | 响应混入日志、多 JSON、重复/未知键、版本错误、超限、关联 ID 不符 | 明确协议错误，无自动退出码降级，无无限缓存 |
| S03 | success_exit_codes 自定义；非成功码带 success、成功码带 failure | 原码保留，矛盾不能被转成完整成功 |
| S04 | start 成功但 absent/zombie/unknown；start 失败但业务 alive | 按 §7.1 处理，无第二实例，无 ready 门槛 |
| S05 | stop 失败但 absent；stop 失败后合法强停成功；强停失败但 absent | 区分失败与经强停完成，无无目标强杀，失败不进入重启启动 |
| S06 | PID 复用、出生身份变化、旧响应、权限不足 | 无误接管/误杀，旧实例结果不作用于新实例 |
| S07 | PID 文件残留/丢失、已知旧进程仍活、两个独立候选 | unknown/冲突；不任取一个，不默认 absent |
| S08 | 主进程退出但子进程残留/未知、成员 PID 复用；僵尸未回收 | 仅清理身份可核实的旧成员，替换进程不受影响；整个范围 absent 后才可启动，无重叠实例 |
| S09 | 输出 success 后脚本继续运行；超时后后代仍可启动业务 | 不提前完成，不释放占用，不重复恢复 |
| S10 | stop 前/过程中目标被外部替换 | 预期身份校验失败，不处理同名替换目标 |
| S11 | 专用 restart 停止失败、原身份未改变；强组联合重启 | 失败不启动；强组必须拆分并完成停止屏障 |
| S12 | 检查自身失败、业务 fail、未知、旧心跳、实例替换及连续阈值 | 观测分类正确、阈值实际生效、默认卡死仅观察 |
| S13 | manager 在调用前后崩溃、请求/响应丢失，CLI 断线重连 | 核实执行事实、不重放、预算不退款/重置，任务继续可查询 |
| S14 | disabled、observe、人工停服、恢复暂停及预算耗尽 | 协议不改变原准入矩阵；observe 禁止业务变更，人工能力不被自动预算误禁 |
| S15 | 无客户端大输出、响应超限、日志满盘、遗留管道 | 读取有界、故障分类明确，无关服务控制与状态刷新仍按容量目标验收 |

S01—S15 细化 F01/F03/F04/F05/F06/F10/F12，以及 A04、A07、A10—A11、A17—A20、A24、A27、A40、A45—A46、A48、A50、A52、A55—A60；不新增产品范围。接入清单需填写真实命令、身份定位/不存在依据、子进程范围、强停能力、卡死判据、解释器环境与各阶段时限。

PRD 负责规定用户可见行为；本协议规定 dw 与业务脚本的边界；技术设计负责调度、持久化及平台实现。三者发生冲突时先修订设计契约，不用某个脚本的现有行为覆盖已确认需求。
