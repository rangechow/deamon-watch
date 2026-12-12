# dw 本地 API 与客户端模块设计

文档版本：0.3<br>
日期：2026-12-08<br>
状态：模块设计草案，接口与验证约束，不含实现<br>
需求基线：[PRD 1.6](../PRD.md)<br>
总体方案：[技术设计 v0.8](../TECHNICAL-DESIGN.md)<br>
相关模块：[协调与恢复](01-COORDINATION-AND-RECOVERY.md)、[输出与终端](06-OUTPUT-AND-TERMINAL.md)

本模块为 CLI、TUI 和本地自动化提供同一套读取与控制语义。服务端承担目标解析、能力检查、操作受理和结果解释；客户端只处理输入、传输、等待与展示，不在本地调用业务脚本，也不以缓存状态决定业务恢复。

## 1. 分层与接口所有权

| 层次 | 独占职责 | 不能承担 |
|---|---|---|
| api transport | UDS、HTTP/JSON、NDJSON/WebSocket、帧限额与连接生命周期 | 在 handler 内运行启停/恢复脚本 |
| api authorization | OS 对端身份、入口能力、主动只读限制、对象归属 | 相信请求自报 uid，凭 task_id 授予控制权 |
| protocol DTO | 版本化 JSON 类型、错误码、状态与流帧的显式映射 | 直接序列化内部领域对象或 state.json |
| client SDK | 发现/握手、能力隔离连接池、查询、去重关联与有界等待 | 自动重放结果未知的变更，遇错自动启动 manager |
| cli | 参数、显式目标、人工/JSON 输出、退出码 | 把 202 当作业务完成 |
| tui | 视图状态、输入焦点、稳定选择、确认与渲染 | 写入权威状态、根据行号推断目标 |

Rust 模块依赖为 cli/tui → client/protocol；api → application/ports/domain。网络 Future 的取消只取消该次等待，不释放 coordinator 中已受理操作的占用。API 与输出发送任务分别监督；一个慢日志连接不持有控制处理资源。

同一部署域仅有一个驻留 manager，可同时连接多个 CLI/TUI。客户端不取得 manager 唯一权锁；业务 runner、有限交接 helper 也不是第二个 manager，不能承担常驻调度或绕过 manager 准入。`start` 与 `run` 的启动准入均由 [管理器生命周期](04-MANAGER-LIFECYCLE.md) 的同一部署域锁约束。

## 2. 入口、身份和握手

当前唯一 manager 的读取 UDS 与控制 UDS 使用不同位置/权限，由部署域固定的发现入口定位。默认仅部署指定的管理用户可访问；显式共享只读时配置读取入口的本地 UID/组。管理器从平台接口核验真实对端身份，能力取入口、本地授权和连接主动选择的交集。

客户端先定位所在部署域的唯一 manager，再连接指定入口并执行 `/v1/hello`。`--project` 是连接后必须核验的预期项目身份，不能用来选择另一个并行 manager；历史项目记录不代表可连接的第二个实例。发现记录只用于定位，不证明锁空闲或 manager 已退出。入口权限不足、过期记录、身份不符和 manager 不存在分别报错，不删除有效入口，不静默改连其他项目，不隐式启动 manager。更换用户、配置文件、工作目录、状态目录或 socket 路径均不能选择新的唯一权域。

| hello 字段 | 约束 |
|---|---|
| deployment_id、deployment_scope | 当前固定部署域身份；scope 为 machine/container。每个容器是自己的部署域，不按整台宿主机合并所有独立容器 |
| project_id、manager_run_id | 必须与请求目标和发现后的实际连接核对；run 变化使原会话/流失效 |
| launch_mode、manager_process_identity | 实际运行方式 detached/foreground 及可核验的 OS 进程身份；run 是逻辑运行代次，同 PID 的受控 exec 也产生新 run |
| protocol_range、selected_protocol、output_version | 握手协商与结构化输出版本；无交集拒绝控制，仅保留双方支持的诊断 |
| build_version、config_revision | 展示 manager 构建及当前已加载配置；不能用客户端磁盘文件代替 |
| capabilities | 当前连接实际能力集合，最多 read/control 两类本地授权，不建设角色平台 |
| request_generation | 已持久公布的接收世代，以十进制字符串传输；客户端不能自行选择下一代 |
| state_revision、view_revision | 已提交控制状态版本与当前只读投影版本，二者语义分开 |
| manager_status、limits | 可连接/退出中/受限等状态及与客户端有关的有限帧、等待、分页额度 |

只读连接固定为只读；有控制资格的用户也必须显式新建控制连接才能恢复控制，不能在 403 后自动改连控制 socket。连接池键至少包含 deployment、project、run、socket path、OS principal 与 capability；只读 HTTP/WebSocket 不复用控制连接。

FrontendSession 恢复/结束校验创建者 principal、project、run 和有效期；恢复能力不超过当前连接与原会话能力的交集。每次控制请求及 WebSocket 输入仍检查对象归属与当前阶段，握手不是永久绕过检查的通行证。

## 3. 版本、基本类型与错误

v1 使用严格请求 DTO：拒绝未知/重复字段、非法枚举、非声明参数和超限嵌套。ID 为非空字符串，时间为 UTC RFC 3339，持续时间为有界非负整数毫秒；要求正值的 timeout 不能为 0。可能超出常见 JSON 精确整数范围的 revision/seq/generation 统一用十进制字符串。集合始终是数组，单目标也不退化为对象；null 只用于明确可空字段。

普通响应固定有 output_version、project_id、manager_run_id、operation_id（可空）、outcome、items[]、error（可空）。items 使用 kind 区分 service、operation、dependency、log_source 等记录，避免客户端凭某个可选字段猜类型。敏感参数、环境和内部存储路径不进入普通响应。

| HTTP / error.code | 含义与受理状态 |
|---|---|
| 200 | 读取/明确同步结果成功；查询一个失败操作仍可查询成功，操作结果在其记录中 |
| 202 | 已持久受理，返回 operation_id；outcome=accepted，不代表业务完成 |
| 400 invalid_request | 类型、参数、空目标或语法不合法，未受理 |
| 403 forbidden | 入口、principal、对象或主动只读限制，未受理 |
| 404 not_found | 项目内对象不存在；不自动创建或切到其他项目 |
| 409 conflict / stale_plan / stale_run | 内容与 request_id 冲突、目标占用或前置版本变化；未受理新操作 |
| 410 request_expired / cursor_expired | 旧世代无保留记录、保留范围或对象生命周期已结束 |
| 413 payload_too_large / 429 capacity_exceeded | 超过请求/资源额度；准入前拒绝，不静默丢弃已受理工作 |
| 503 storage_unavailable / manager_restricted | 当前不能完成持久受理；具体区分确定未提交与 acceptance_unknown |

error 包含 code、message、retry_disposition、details 和关联 request_id（可空）。retry_disposition 仅为 query_original、retry_read、requires_user_action 或 none，不提供“自动重发变更”指示。替换后提交未知、已发请求但响应丢失等情况不能宣称 not_accepted；先查原请求，再由协调/存储恢复流程给出事实。

请求解析、HTTP 错误、业务步骤失败和协议不兼容分开；错误码不能由 message 文本反向推断。服务端内部诊断保留关联 ID，客户端普通错误只给定位信息，不泄漏配置秘密。

## 4. 计划与控制请求

`POST /v1/plans` 只解析已声明动作、显式选择和参数，形成有限期计划。返回 plan_id、固定 service_id/service_uid 集合、配置版本、影响摘要、依赖范围内外关系、能力缺口、预计中断/保留范围以及是否需显式确认；预览不占用目标，不执行脚本，不创建恢复暂停。

高影响动作要求提交时绑定确认过的 plan_id；CLI 非交互模式用显式确认参数，不能等待 stdin。确认表示同意该实际目标与影响，不豁免服务端准入。计划过期、目标登记代次/配置/影响变化时返回 stale_plan 并要求重新预览，不能静默扩大目标。

`POST /v1/operations` 字段如下。API 再核对后交 coordinator；最终接纳、冲突占用、抑制和预算由后者原子决定。

| 字段 | 契约 |
|---|---|
| request_id | `<request_generation>:<随机值>`；随机部分至少 128 位，由客户端生成并保留至结果确定 |
| project_id、manager_run_id | 绑定当前控制入口；不匹配时不能将旧请求自动换绑新运行 |
| expected_config_revision | 防止按过期命令定义提交；不一致明确拒绝 |
| action、targets、params | 声明动作、精确 service_id/service_uid 数组及经声明校验的参数；无任意 shell 文本 |
| runtime_args | 0.18.0 起仅 start/restart 的计划和提交接受此字段。省略沿用各服务已存参数，空字符串数组清除，非空字符串数组替换。所有目标须启用 allow_runtime_args。顺序与重复项参与校验，最多 128 项、合计 16 KiB UTF-8，禁止 NUL |
| confirmed_plan_id | 可空；需要影响确认的动作必填，服务端核对实际计划一致 |
| origin_session_id | 可空，仅记录来源；不建立前端断线时取消操作的关系 |

```json
{
  "request_id": "8:01a7cc8f6c534198b21fbc88fa918cc0",
  "project_id": "example-local",
  "manager_run_id": "run-003",
  "expected_config_revision": "config-009",
  "action": "restart",
  "targets": ["api"],
  "params": {},
  "confirmed_plan_id": "plan-014",
  "origin_session_id": null
}
```

分组选择可以在 plans 输入，提交 operations 时以服务端返回的精确集合为准。多个分组取并集去重；未知分组和空匹配拒绝，空数组不表示全部。目标列表不包含未选依赖，范围外依赖仅作为只读条件；manager shutdown 的全部前台范围单独生成并确认。

明确的 pause/resume/reset/suppression release、task/tool 创建/取消、manager shutdown 通过各接口转换为同一协调命令，不能在 API 层直接改 state.json。对显示上下文的建立/结束只影响 SessionRegistry，按其自身能力处理。

## 5. 去重与重连

服务端为 request_id 保存规范化语义摘要与 operation_id：摘要包含项目、run、动作、配置、精确目标、参数和确认范围，不包含 HTTP 跟踪头或等待时长。相同 ID/摘要返回同一个结果；相同 ID 不同内容返回 conflict。客户端不能通过重复排序制造新操作，目标集合排序规则在 DTO 归一化时固定。

接收世代先持久提交再公布；同世代受理记录不提前淘汰。关闭水位持久化后才清理相应已完成去重记录；旧世代且无记录返回 expired，未签发世代拒绝。未决请求保留，已经存在的记录仍按原摘要查询/去重，跨 run 查询历史不要求伪造旧连接。

| 断点 | SDK 行为 |
|---|---|
| 尚未发送请求 | 可以取消本地准备；无业务操作 |
| 请求已发送、未收到明确受理 | 标记 acceptance_unknown，保存原 request_id，重连后查询 requests/id |
| 已收到 operation_id 后断线 | 查询原 operation；不再次提交业务动作 |
| hello 显示新 run | 重新握手，查询原操作/请求历史；旧前端、流和输入租约失效 |
| 旧请求 expired 或历史不可查询 | 展示结果无法确认及当前观测，不以新 ID 自动补做 |

query_original 不等于“查询失败就重新执行”。查询未受理的原请求需要明确服务端结论；操作结果未知也不能只凭当前 absent 决定启动。API 不宣称脚本副作用 exactly-once，执行窗口按 [执行与适配器](02-EXECUTION-AND-ADAPTERS.md) 处理。

## 6. 查询、分页与两类等待

| 接口 | 返回与边界 |
|---|---|
| GET /v1/services、/dependencies、/config | 当前投影、原因与有效性；配置只读已加载脱敏快照 |
| GET /v1/operations/{id}、/requests/{id} | 持久受理身份、阶段、逐目标结果、清理和保存状态；包含真实历史终态 |
| GET /v1/conditions | 固定已纳入对象的 alive/stopped 判定及未满足原因；只读且有界等待 |
| GET /v1/logs、/events | 有界历史/分页；日志跟随独立 NDJSON，events 不提供通用持续事件平台 |
| GET /v1/config-files | 按 `service`、`source`、`revision` 和可选的相对 `path` 返回目录条目或只读文件预览 |
| /v1/frontend-sessions、/tools | 对象列表与合法生命周期入口；工具 attach 经过独立能力及留存校验 |

服务快照的 `config_sources` 只列出已声明的源 ID，空列表省略。客户端使用同一快照中的 `config_revision` 作为 `revision`。预览接口要求读权限和管理器所属 UID 或 root 身份。管理器从已生效配置解析源路径，在锁外最多并行处理 4 个读取请求，读取前后均核对配置版本。切换配置导致版本不匹配时返回 `conflict`。路径为空时打开源本身。成功时 `items[0]` 包含 `root` 和 `truncated`，`kind=directory` 返回 `entries` 列表（每项有 `name` 和 `directory`），`kind=file` 返回 `text`。浏览限制见[使用说明](../USAGE.md#在-tui-查看服务配置文件)。

查询快照带 view_revision、state_revision、observed_at、manager_status 和 stale/受限原因。观察变化可以只推进 view_revision，不产生状态文件写入；state_revision 仅取已确认持久提交。不能因为 view_revision 已更新就显示某个控制已持久受理。

分页使用受限游标及快照边界，不为慢客户端无限固定全量数据。状态历史的保留到期返回明确失效；未知对象不退化为全部。客户端可用 after_view_revision 和有限 wait_ms 请求短等待，服务端注册等待与检查当前状态在同一可见性边界完成，避免极速完成事件丢失。

操作等待先查结果，已经完成立即返回；否则等待原 operation 的结果变化。一旦操作历史成功，之后业务退出不改写该历史结果，当前状态单独显示。条件等待固定已选对象，不创建操作、不消费预算、不改变意图。

| 条件 | 满足要求 |
|---|---|
| alive | 所有目标均已纳入且当前有效实例存在、非 OS 僵尸；不承诺业务 ready 或未卡死 |
| stopped | 所有目标实际停止，且无未核实实例、成员或仍可能启动业务的执行者 |
| 不满足 | unknown、断线、未纳入、disabled、仅有停服意图、僵尸都不能代替已停止 |

disabled 和停服意图只是控制配置，不能单独证明 stopped；若禁用服务已经人工启动或确实停止，仍按有效实际观测判断对应条件，不一概禁止其条件等待。

SDK 维护单一总等待截止时间，重连和每次短等待都不延长它。关闭等待或本地 Ctrl-C 仅取消等待，operation cancel 必须另行明确提交。超时返回原 operation_id 或未满足目标及原因。

`manager shutdown --wait` 在提交前建立等待关联；正常 socket EOF 不是退出成功。线上终态丢失时查对应脱敏 ExitReceipt，并核实旧 manager 的真实进程身份已结束；receipt 仅对应同 project/run/operation 和已提交结果。客户端不打开私有 state.json 或配置文件；离线读取沿用授权、不能触发 manager 启动，无法核实则结果未知。

`config apply --wait` 等待原 ConfigApplyOperation 的后继运行：部署域和项目一致、新 manager_run_id 已发布、确认的候选引用及 config_revision 已加载且可查询，并与原操作的交接身份匹配，才报告 applied。前台 `run` 的受控 exec 可以保留 PID，因此不要求旧 PID 退出或 PID 变化；旧 run 的清理与提交由该操作记录核实。后台交接仍需生命周期模块核实旧进程结束。applied 不代表每个业务服务均已启动成功；这些结果单列。两种等待不能共享“socket 断开即成功”或“PID 一定改变”的判定。

## 7. 输出流与工具连接

日志使用独立 HTTP NDJSON 连接，工具屏幕/输入使用已授权 UDS 上的 WebSocket。升级前和流生命周期内均核对能力，限制帧长度、握手/空闲时限、订阅和总字节。连接池按能力隔离，日志发送不会占用控制请求的执行队列。

日志 record/gap/end/error 及终端 snapshot/delta/resync_required 等帧由 [输出模块](06-OUTPUT-AND-TERMINAL.md) 定义。SDK 不把任意 ANSI 字节直接交给本地终端，不重放键入；输入租约绑定具体连接，普通 HTTP 请求不能仅凭 task_id 代写。

工具创建是有 operation_id 的受理结果，task_id 表示独立任务；attach 不会再次创建工具。只读可观察授权输出，不能输入或 resize。退出工具视图只关闭该订阅并撤销其连接输入权，工具任务继续；主动结束工具才提交取消/清理动作。

## 8. CLI 行为与结果

CLI 通过 clap 层解析命令后调用同一 SDK。帮助、版本、shell 补全、配置 validate/show-effective 不执行服务动作；查询不隐式创建 manager、不访问更新服务，不依赖可写偏好目录或 USER 环境变量。

| CLI 退出码 | 含义 |
|---|---|
| 0 | 查询成功、明确已受理、所等待操作成功，或启动入口确认 started/existing；输出 outcome 必须区分 |
| 1 / 2 | 业务失败 / 用法或配置错误 |
| 3 / 4 | 部分失败 / 等待或操作超时 |
| 5 / 6 | 已取消 / 结果未知 |
| 7 / 8 | 连接、身份或兼容错误 / 权限或协调冲突 |

`operation get` 查询到一个失败操作时，查询可成功、记录明确 outcome=failed；`--wait` 或专门等待操作的命令按该操作最终结果退出。组合失败优先呈现逐目标结果，不能用最后一个成功目标覆盖整体部分失败。服务等异步变更命令无 --wait 的 0 只表示 accepted，不输出“服务已启动”；管理器启动入口使用 §8.1 的 started/existing 结果。

JSON 模式 stdout 恰好一个有限结果对象，日志跟随则明确使用带版本 NDJSON 流；提示、错误诊断和警告写 stderr，非交互不输出颜色/动画。查询失败的结构化 error 与非零码一致。有限日志读取的正常 end 返回成功，不因服务器正常结束流产生伪连接错误。

首版命令覆盖总体方案 §11.2 的 start/run/manager/service/recovery/task/tool/session/logs/wait/config/instances；除本节已确定的启动语法外，其余最终参数在进入实现前按该 DTO 统一冻结，不增加任意远程命令入口。`instances list` 展示本部署域当前唯一 manager 的状态和可区分的历史信息，不提供启动或选择第二个 manager 的入口。

### 8.1 启动命令与重复请求

以下启动语法在本版设计中确定，尚未实现；示例中的文件和服务名仅说明参数，不是提供运行配置。

```text
dw start --project example-local -f base.yaml --services db,api
dw run --project example-local -f base.yaml --services db,api
dw tui --project example-local
dw manager shutdown --project example-local [--stop-daemons db,@backend] [--all-daemons] --wait
```

`--stop-daemons` 接受稳定 ID、已配置分组与逗号分隔组合，`--all-daemons` 表示全部已纳入的后台服务，两者互斥。解析在选择展开处完成：未知 ID、未知分组、空分组与当前纳入范围不一致一律拒绝受理并指出具体项，不降级为全部后台，也不从运行进程反推成员；展开后的逐服务清单冻结进 ExitOperation，受理后新增纳入不进入本次退出。

`start` 完成后台启动握手后返回，返回结果包含 deployment_id、project_id、manager_run_id、实际 launch_mode 和 outcome。新 manager 可查询时 outcome=started；这只证明管理器启动成功，不证明全部业务已启动或恢复成功。启动超时、失败或结果未知均非零返回，不能在缺少握手时宣称成功，也不能盲目重启另一个实例。

`run` 由调用者持续监督前台管理器，保持前台运行直至 manager 退出；可用性通过发现入口和 hello 查询，不能为表示“启动成功”提前退出。两种方式均不自动打开 TUI。只有无现存 manager 并通过共同准入后，显式服务选择才按首次纳入/保存控制状态规则处理；未重复传入的已保存纳入范围不会丢失。

| 部署域状态与命令 | 结果 |
|---|---|
| 无现存 manager，`start` 或 `run` | 竞争同一个部署域准入；只有获准者可以成为 manager，另一方按实际现存状态处理 |
| 已有 manager，`start` 的项目与规范化有效配置/执行环境匹配，未指定范围或显式选择与当前纳入范围一致 | 返回 0、outcome=existing 和当前真实身份/启动方式/状态，明确未新启动、未应用配置、未重启业务、未改变纳入范围；退出未完成时也不重置原 run 或抑制 |
| 已有 manager，`start` 配置不同或显式选择扩大/缩小纳入范围 | 冲突非零退出；配置变化提示显式 config apply，范围变化提示独立管理操作，不能借 start 静默修改 |
| 已有 manager，`start` 项目不同 | 项目冲突非零退出，展示当前项目；须显式退出并处理旧状态后才能启动另一项目，普通 apply 不用于改项目 |
| 已有任意活跃 manager，`run` | 一律冲突非零退出；即使项目/配置相同也不返回 existing 成功、不变为客户端，防止外部监督把短命进程当作前台 manager |
| 锁被持有但握手失败、交接尚不可核实、权限不足或身份无法确认 | 按原因返回 busy/权限/未知等非零结果；不能据不可连接推断无 manager 或创建第二个实例 |

是否匹配以严格加载后的有效配置与已选执行环境为准，不只比较文件路径或 mtime；文件内容不同但有效配置相同可返回 existing。已存在的 foreground manager 收到匹配的 start 也只报告其实际 foreground 方式，不将它后台化；变更启动方式需显式退出后重新启动。启动流程遇既有锁时不强杀现存 manager、不删除锁文件制造准入机会。

### 8.2 终端与退出边界

CLI/TUI 是独立客户端，退出、断线或取消本地等待不会使 manager 退出；`start` 成功后的后台 manager 也不依赖发起命令的终端。`run` 自己占用的宿主终端/监督环境属于管理器运行边界，手动关闭该终端或终止宿主可能结束 manager，不能承诺断开后继续存活。正常管理器退出按既定规则停止前台服务、保留 daemon；容器/宿主销毁或不可处理信号不属于正常退出保证。

`run` 的真实控制终端收到 Ctrl-C 等管理器信号时进入管理器退出流程；在另一个 TUI 的工具焦点中，Ctrl-C 只写入该工具 PTY。不能将“工具终端”“前端会话”与“前台运行 manager 的控制终端”共用一个退出动作。

## 9. TUI 状态与操作交互

界面拥有 UiState，包含连接/权限、最近快照、选中 ServiceUid、批量目标集合、内容来源、view_generation、日志阅读游标、焦点和确认计划。服务显示 ID 与登记 UID 一起校验；同名服务移除重建后不能继承旧选择去执行动作。

| 区域 | 数据与交互 |
|---|---|
| 顶栏/总览 | 部署域、项目、run、实际 launch_mode、版本、read/control、连接及调度状态、异常与操作数量 |
| 服务列表/详情 | 模式、意图、存活/僵尸/卡死/未知、最近有效观测、操作、恢复预算及全部阻塞来源 |
| 内容 | 业务日志、指定动作输出、管理事件；当前缓冲搜索、暂停跟随、换行、放大和本地清屏 |
| 任务/会话 | 固定目标、阶段/耗时/清理、前端和工具各自截止时间、输入者及单独结束入口 |
| 操作菜单 | 当前服务真实支持能力，禁止原因，高影响实际目标及中断/保留确认 |
| 依赖视图 | 简单关系表/缩进；范围内外、前置存活条件、等待对象/原因/时限，不显示 ready |

网络更新和输入通过消息进入 UI，绘制路径不等待业务操作。排序/刷新后维持原对象选择；筛选隐藏已选项时显示隐藏数量并要求显式保留/清除，不自动改选相邻行。确认提交使用冻结集合；新刷新只能使计划过期，不能自动增加成员。

连接断开将数据标记 stale，停止提交控制，不显示虚假 accepted；重连重新握手和拉取投影，再查询未知请求。状态颜色配文字，服务投影增加 process={instance_id,pid,name,uid,cpu_percent,rss_bytes,uptime_ms,sampled_at_ms}，每秒来自主进程的 OS 采样。CPU 首样本为 null；样本失败、实例不匹配、不再存活或超过 3 秒时 process=null。CLI status 增加 CPU%、RSS MiB 和 UPTIME s；TUI 详情同时显示名称及 UID。CPU/内存未可靠获取不显示假数值。窄窗口保留服务选择、状态和内容区，初次绘制与 resize 使用实际尺寸。

工具焦点内 Ctrl-C/Ctrl-D、Tab、方向键归工具，不能触发服务操作；拟定 Ctrl-A 后 Esc 返回 dw，双 Ctrl-A 输入该字符，帮助随焦点显示。返回列表、退出客户端、结束前端、结束工具、取消等待、取消操作分别显示，不能复用一个“退出”动作。

本地清屏只改变显示游标；暂停跟随不停止接收/监控，历史被淘汰显示 Gap。正常返回/退出恢复用户终端输入和显示状态；客户端被 SIGKILL 无法执行终端恢复代码，但不会因此主动停止 manager 或业务。该边界不适用于直接杀死 `dw run` 管理器进程。

## 10. 验证与参考

| 验证场景 | 必须满足 | PRD 对应 |
|---|---|---|
| 只读原始 HTTP/WebSocket、旧控制会话恢复、跨项目对象 ID | 服务端拒绝变更/输入，无隐式能力升级 | F12/F13，A36、A37、A42 |
| 相同 ID 重复/不同正文、提交确认丢失、过期世代及新 run | 一个受理记录，未知只查询，不自动重发 | F05/F07，A11、A24、A40 |
| 操作首次绘制前完成、等待断线重连、仅取消等待 | 已有终态不丢，总截止时间不延长，业务任务不被取消 | F07，A35、A38、A43、A55 |
| shutdown 先于结果读取，旧 manager 仍活或回执不匹配 | 不以 EOF/单个文件存在报告成功，不读私有控制状态 | F10，A16、A51、A60 |
| 退出时以分组、全部后台或错误范围表达一并停止后台服务 | 提交前展开为逐服务清单；空分组、未知分组与展开结果不一致报错，不退化为全部；未选中的后台保留 | F10，A69 |
| 排序/筛选/移除重建时批量选择、慢日志、窄窗口 | 目标稳定、焦点正确、控制保持响应，旧流不串面板 | F06/F08/F11，A21、A29、A30、A34、A46 |
| 非 TTY、不可写偏好、USER 缺失、有限日志正常结束 | CLI 可查询且输出/返回码一致，不启动业务或伪报连接失败 | F07，A35、A43、A44、A45 |
| 前端与工具/业务分别结束，未知/僵尸条件等待 | 生命周期分离，等待不把无效状态当满足 | F09/F14，A38、A53、A58 |
| 多 CLI/TUI、不同用户/目录/项目/配置发起 start/run | 只发现同域唯一 manager；项目不匹配拒绝；客户端数量不占 manager 唯一权 | F01/F07/F13，A61、A63 |
| 匹配 start、冲突 start、匹配/冲突 run、锁忙但入口不可达 | existing 不冒充新启动或改变范围；run 遇现存 manager 一律非零，无第二实例 | F01/F07，A61、A63 |
| detached/foreground 配置应用、同 PID 新 run、客户端中途断线 | 按原候选和新 run 核实 applied，保留原启动方式；shutdown 仍等待真实进程结束 | F07/F10/F11，A62、A64 |

平台对端身份、HTTP over UDS、终端升级与能力隔离、协议版本矩阵、TUI 中文/焦点恢复均需进入实现后验证。健康负载及慢客户端注入时，明确受理/拒绝与有效观测到显示分别满足 PRD 的 1 秒目标；不能用响应缓存掩盖状态过期或未持久受理。

PC 参考固定在总体设计提交：[UDS 服务端](/Users/zhouyuan/Develop/github/process-compose/src/api/server.go:17)、[客户端](/Users/zhouyuan/Develop/github/process-compose/src/client/client.go:50)可参考传输拆分；[路由与认证入口](/Users/zhouyuan/Develop/github/process-compose/src/api/routes.go:16)可参考集中检查位置。dw 的 read/control、持久受理、请求世代和工具输入权按本契约实现，不继承仅有 UI 限制或可截断共享日志的行为。
