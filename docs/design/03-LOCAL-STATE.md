# dw 本地状态存储详细设计

版本：0.3<br>
日期：2026-12-08<br>
状态：详细设计，尚未实现<br>
基线：[PRD 1.6](../PRD.md)、[总体技术设计 v0.8](../TECHNICAL-DESIGN.md)

本模块负责把已确认的控制决定保存到本地文件，并准确报告“已提交、确定未提交、提交未知”。采用单个权威 state.json 完整快照，不使用数据库、提交日志回放或每服务独立覆盖文件。业务副作用的事实核实由执行模块负责，存储模块不能因为某个步骤记录较旧就决定重放脚本。

## 1. 职责与资源所有权

| 所有者 | 持有内容 | 边界 |
|---|---|---|
| coordinator | 已确认领域状态、待提交变更、即时执行栅栏 | 生成完整候选；不在事件处理内同步写文件 |
| StoreWriter 专用线程 | 状态目录句柄、当前提交身份、临时文件、提交阶段 | 每项目最多一个提交在途；不调用业务脚本 |
| bootstrap | DeploymentLease、ProjectLease、StoreWriter 生命周期 | 先部署锁再项目锁，之后加载/迁移；普通子进程不继承，只有受控 exec 后继可接续三把锁 |
| 查询端 | 内存不可变视图、经授权的脱敏回执 | 不直接读取私有状态文件，不修改持久格式 |

Rust 边界采用 StorePort 的窄契约和有界消息句柄，文件句柄由写线程独占。候选为不可变拥有值或共享不可变对象；不能把 coordinator 的可变集合借给后台线程后继续原地修改。序列化和摘要计算也在有界存储工作中完成，不长期占用协调任务。

## 2. 文件组织与权威性

项目状态之外，安装级固定 deployment_root 含稳定 `manager.lock` 和 `deployment.json`：前者授予整个机器/独立容器的唯一驻留管理权，后者仅记录部署身份及范围，不保存第二份业务状态。Linux/容器使用 `/var/lib/deamon-watch`，macOS 使用 `/Library/Application Support/deamon-watch`；安装准备权限与服务身份。用户、项目 YAML、cwd、state_dir 和 CLI 不能改变锁根，缺失或不可访问时失败，不回退 `$HOME` 或临时目录。详细发现/部署规则见 [生命周期模块](04-MANAGER-LIFECYCLE.md)。下表均为当前项目状态目录内的文件。

| 位置 | 内容 | 丢失或损坏后的含义 |
|---|---|---|
| project.lock | 稳定 inode 的项目状态单写锁 | 不能替代 manager.lock；三把锁均不得在线删除/替换，换路径不产生另一份管理权 |
| project.json | project_id、store_id、初始化格式 | 固定项目身份；与 state.json 不匹配时拒绝管理 |
| state.json | 唯一当前控制快照 | 已初始化项目缺失/损坏则受限，不能自动初始化为空 |
| .state.*.tmp | 本次完整候选临时文件 | 不具权威性，不因时间最新就自动提升 |
| backups/ | 有界旧有效快照 | 仅供明确修复，不能自动回退控制意图或预算 |
| configs/ | 按摘要寻址的不可变配置候选 | state 引用前必须持久；引用对象损坏不能重读 YAML 代替 |
| receipts/ | 脱敏退出/交接结果 | 证明已提交结果，不单独证明旧进程已结束 |
| invocations/ | 私有脚本请求文件 | 关联未决执行器；业务脚本只读，不作为 dw 控制来源 |
| output/、events/ | 输出与历史事件 | 可轮转和丢弃并报告缺口，不参与状态重建或副作用重放 |

私有目录默认 0700、文件默认 0600。回执读取区按照本地读取授权单独设置；不得为了读取回执开放完整配置或 state.json。记录相对状态根目录的受控路径，不接受状态文件中的任意绝对路径作为清理目标。临时文件使用排他创建，不跟随不受信任的链接覆盖其他文件。

容器重建后是否仍保留目录属于部署条件；整个状态卷删除后无法仅凭进程名恢复原意图和预算。不同独立容器不得误共享部署锁根。运行 socket、发现缓存与持久目录分开，清理 socket 不删除部署锁、项目锁或持久记录。锁失效判断依赖 OS 锁与进程身份，不能仅凭发现记录缺失而重建锁锚点。

## 3. 快照格式

### 3.1 信封与字节规则

| 字段 | 约束 |
|---|---|
| format_version | 持久格式正整数，首版 1；与 API/脚本协议版本独立 |
| project_id、store_id | 与固定初始化标记一致，不能从客户端当前路径重算 |
| revision、previous_revision | 无符号单调版本；JSON 使用十进制字符串；初始 revision 为 1、previous_revision 为 0 |
| commit_id | 每份候选唯一；重试同一提交只核实原 ID，不重新生成副作用 |
| saved_at | UTC 时间，供诊断；不决定执行顺序，也不替代单调时钟 |
| payload_bytes | payload 原始 UTF-8 字节数，受最大快照额度约束 |
| payload_sha256 | payload 原始字节 SHA-256，小写十六进制；不是访问认证 |
| payload | 下节完整控制记录；必须一个 JSON 对象 |

写入使用 UTF-8、无 BOM，payload 紧凑编码，映射键采用固定排序、数组按其语义保留顺序；只允许 schema 定义的数值，不使用 NaN、浮点时间或未定义类型。读取以实际 payload 值的原始字节片段计算长度和摘要，不能重新序列化后比较；摘要只保证该片段完整，外层还需独立校验字段、项目身份、提交关系与引用。

serde_json 的 RawValue 可保留原 JSON 值的字节表示，适合承接这一步；重复键和 schema 校验仍需显式完成，不能因 JSON 可解析就视为有效快照。[RawValue 官方文档](https://docs.rs/serde_json/latest/serde_json/value/struct.RawValue.html)

### 3.2 payload 分区

| 分区 | 必须保留的内容 |
|---|---|
| manager_runs | 当前与必要历史 run、deployment_id、launch_mode、OS 出生身份、启动 nonce、退出来源、未完成退出关联；run_id 不以 PID 代替 |
| service_controls | service_id/uid、纳入范围、运行意图、意图版本、有效配置引用 |
| instances | 实例代次、出生身份、已知成员、来源、预期退出原因；不是新运行的实时存活证明 |
| suppressions、safety_blocks | 按来源/目标保存控制抑制及清理/执行不确定事实，不合并成一个 paused |
| recovery_budgets | budget_epoch、used、reserved、limit、next_allowed_ms、最近重置来源、attempt 关联 |
| operations、steps、executors | 固定计划、占用依据、调用身份、执行边界、结果与清理状态 |
| request_index | request_generation、关闭水位、request_id、请求摘要、operation_id |
| planned_starts | 退出来源、原实例、资格状态、消费/替代尝试 |
| config_applies | 不可变候选引用、旧/新 run、部署/项目绑定、launch_mode、handoff_kind、阶段、交接 nonce 与结果 |
| task_records | 工具/维护任务及实际影响；不保存可跨重启复活的 PTY/连接句柄 |
| evidence、recent_results | 驱动控制的观测证据和有界完成摘要；旧观测不作为当前事实 |

UI 的 view_revision 与持久 revision 分开。新观测、连接状态和瞬时进度可以更新内存视图；只有 CommitAck 后，操作才显示 durably accepted。持久字段的读者通过领域映射使用值，不能把整个存储 DTO 直接当 API 响应。

### 3.3 校验不变量

- ID、服务登记和外键引用一致；同名重新登记不能继承旧 uid 的控制记录。
- 每个 reserved 对应唯一未决尝试；used/reserved 非负，不因 limit 下调而截断。允许 used+reserved 大于新 limit，此时不能准入新的自动尝试。
- 未决执行器、SafetyBlock 与目标占用可追溯；领域占用可按保存计划重建，不能只恢复操作列表而丢掉占用。
- planned_start 的 available/reserved/consumed/superseded 与绑定尝试一致；同一次资格不会重新变回可用，除非证明尚未执行的取消。
- 退出抑制保留 root_operation_id，未完成 cleanup 不被误存成普通可解除暂停。
- 生效配置及操作引用的候选已经发布且摘要一致；新旧 manager 不同时取得业务管理权。

## 4. 模块接口契约

以下是内部设计消息名，不是 Rust 实现或公开 HTTP 路由。

| 输入 | 前置条件/内容 | 输出与失败 |
|---|---|---|
| LoadState | 已持有 DeploymentLease 与 ProjectLease，固定状态根 | Loaded(snapshot)、NewProject、Restricted(reason) |
| Initialize | 已持三把锁，确认全新目录与固定 project/store 身份 | 初始 CommitAck；中断留下受限初始化，不隐式重试为另一项目 |
| CommitCandidate | mutation_seq、expected_revision、commit_id、完整候选、必要附属引用 | CommitAck、CommitRejected 或 CommitUnknown，见下节 |
| ResolveCommit | 当前唯一未决 commit_id/expected_revision；仍持锁 | Committed、NotCommitted、Restricted；只核实文件，不执行业务 |
| PublishImmutable | 配置内容/摘要或私有请求、受控种类和额度 | DurableRef；内容寻址对象已存在时先校验，不覆盖不同内容 |
| PublishReceipt | 已提交操作结果和 state revision、run/nonce | 可校验 ReceiptRef；失败不能继续正常退出/交接 |
| Prune | 当前引用集合、保留策略和容量额度 | 清理报告；不删除活动/未决记录，不触发业务行为 |

CommitAck 包含 mutation_seq、commit_id、previous_revision、revision。CommitRejected 表示能够证明当前权威快照未被本次候选替换，附阶段和错误；CommitUnknown 表示替换/同步/通知窗口不能判定，不能解释为失败回滚。写线程失效或通道断开不是 CommitRejected，coordinator 进入存储受限并交由 supervisor 处理。

## 5. 一次提交的顺序

```mermaid
sequenceDiagram
    participant C as Coordinator
    participant W as StoreWriter
    participant F as 本地文件系统
    C->>W: CommitCandidate expected_revision R
    W->>W: 校验候选与额度
    W->>F: 排他创建同目录临时文件
    W->>F: 完整写入并同步文件
    W->>F: 按策略发布上一有效快照备份
    W->>F: rename 覆盖 state.json
    W->>F: 同步父目录
    W-->>C: CommitAck revision R+1
    C->>C: 应用已提交变更并再次检查执行栅栏
```

管理器按变更次序分配写入版本，复制快照前先占用名额，最多四份候选同时等待回执。两个共享名额可承担普通准入或在途更新，停止和退出保留一个名额，在途更新和必要清理保留一个名额。持锁时只做非阻塞入队。持久写入线程核对预期版本，先前候选失败后拒绝依赖它的旧候选。回执不会用旧候选替换最新内存视图，也不会清掉较新的栅栏。

普通提交、重复请求和在途合并都等待同一笔准入的确认。若保存明确失败，按相反顺序撤销有交叠的目标修改。若替换结果未知，保留请求、运行意图和未知结果，不放行业务命令。重试时写线程核对原提交标识、版本和摘要，恢复成功后管理器使用实际确认的最新版本继续分配。重试写入期间若又有事实变更，继续保持受限，直到最新快照也获确认。

写文件不原地截断，不先删除 state.json，不在其他挂载点创建临时文件。若使用 BufWriter，先 flush 再同步底层文件；检查所有写入、同步、rename 返回值。文件关闭不会可靠报告所有错误；Rust rename 也不支持跨挂载点原子搬移。[Rust File](https://doc.rust-lang.org/std/fs/struct.File.html#method.sync_all)、[Rust rename](https://doc.rust-lang.org/std/fs/fn.rename.html)

文件同步和目录发布同步是不同阶段。Linux 需考虑父目录项的持久性；macOS 的平台适配必须验证目标文件系统上实际同步方式，不能把不支持的目录同步当成功。首版只声明经验证的本地部署组合。[Linux fsync](https://man7.org/linux/man-pages/man2/fsync.2.html)

## 6. 故障窗口与判定

| 停止点 | 可确认事实 | 后续行为 |
|---|---|---|
| 创建/写临时文件失败 | 当前 state 未替换 | CommitRejected，无新副作用；残片按受控目录清理 |
| 临时文件 sync 或备份发布失败 | 当前 state 未替换 | CommitRejected，保留旧快照；不能忽略同步错误 |
| rename 返回明确失败且核实旧文件仍在 | 候选未发布 | CommitRejected；不删除旧文件重试 |
| rename 是否完成不明，或其后目录 sync 失败 | 当前可见文件可能为新快照，持久结果未确认 | CommitUnknown，冻结新提交/派发，ResolveCommit |
| 目录同步完成、Ack 丢失 | 可能已提交 | 用同 commit_id 查询核实；不重复扣预算/生成新操作 |
| 已放行业务、结果提交失败 | 外部效果可能发生 | 保留真实观察与安全限制，恢复后核实执行器；不回退已发生的业务 |

ResolveCommit 读取并校验当前 state.json：若为目标 commit_id，则重新完成必要同步后确认 Committed；若仍为已知旧版本且能证明该候选未发布，则 NotCommitted；出现不相关版本、内容冲突或身份损坏则 Restricted。不以 mtime、临时文件完整或备份“更新”来选择权威。已进入下一次真实运行时，加载当前有效快照后仍重新核实所有未决执行步骤。

停止/取消保存失败仍保留本运行内的即时栅栏，并报告没有持久受理；不能因提交候选撤销继续旧启动。其跨运行局限由未决执行接续处理，不向用户承诺未保存的意图已经落盘。

## 7. 初始化、迁移和修复

初始化先发布 project.json，再发布初始 state.json，两者均同步成功后才放行业务。空目录可以初始化；存在标记、旧快照、备份或其他项目记录但状态不完整时，返回受限，不把“缺文件”当全新目录。项目锁即使在初始化失败后仍保持稳定位置，不能通过删锁消除歧义。

迁移在唯一锁下、业务执行前完成。先读旧版、验证完整性与不变量，生成新的完整候选并保留可验证旧版备份，再按同一提交协议发布。未知较新格式拒绝写入；不存在旧版→新版的受支持转换则报告，不猜字段默认值。此前未实现的设计版本没有需要自动导入的 SQLite 数据文件。

修复通过明确的受限管理流程执行：展示将采用的来源、可能丢失的记录与未决实例，持锁保存原始损坏材料，并重新核实进程与控制约束。不能自动提升备份、按人工编辑预算绕开未知执行，或默认解除所有停服/暂停。完成明确修复并持久发布有效快照前，只提供只读诊断；之后才可对已核实对象按正常准入执行清理。存储损坏不等同于可查询控制状态下的单目标 SafetyBlock，不能借“清理”绕过先提交再执行。首版不提供通用数据库修复工具。

## 8. 附属文件和回执

配置候选发布先于 state 对其引用。崩溃发生在发布后、引用前，只留下可清理的无引用对象；反过来必须禁止。同一逻辑候选的有效值、执行环境和来源文件摘要一并冻结，详见 [配置模块](05-CONFIGURATION.md)。

ExitReceipt 至少含 deployment/project/store/run、operation_id、提交 revision/commit_id、清理结论、完成时间和回执版本。它由已提交结果生成并独立原子发布，证明必要退出清理完成；shutdown 等待仍须验证旧进程真正结束。配置交接另含 handoff_kind、launch_mode、candidate_digest、handoff_nonce、新 run 或明确失败：process_exit 后继必须重新取得三把锁；exec_replacement 使用独立的交接准备回执，不能作为旧 PID 已结束的证据。

foreground exec 前必须结束在途提交并停止/join StoreWriter，不能让线程继续写旧快照；同一可信 dw 后继验证继承的三把锁及交接身份后才创建新 writer。新逻辑 run 重新核验当前快照并加载原候选，成功后提交 applied；PID 未变不等于可跳过新运行规则，exec 失败也不等于已进入新 run。普通业务与 detached helper 不继承三把锁。

detached 配置交接执行器不写 state.json，只在被授权的回执位置发布有限执行结果；新 manager 取得唯一权后验证并归并，不能让两个进程同时更新控制快照。exec 后继自行提交应用结果，不依赖存活的 CLI 或额外驻留进程。回执发布与验证约束见 [管理器生命周期](04-MANAGER-LIFECYCLE.md)。

## 9. 去重、保留与容量

request_id 绑定已公布接收世代，完整请求摘要包含固定目标、参数和配置版本；同 ID 不同摘要拒绝。同世代记录在关闭前不淘汰；世代递增与关闭水位先随 state 持久提交再公布/清理。关闭世代无记录的重复请求返回 expired，不作为新操作受理；已有未决记录不因过期删除。客户端未知结果只查询原请求。

保留完整未决对象及有效控制记录，完成摘要、旧 run、备份和日志分别设置保留界限。删除完成操作前先确认已无 suppression、ticket、receipt、dedup 等有效引用；必要时保留最小来源墓碑，不留下悬空 root_operation_id。不得仅按年龄清除 cleanup_incomplete 或 reserved。

容量准入计入当前快照、临时副本、备份、附属对象、序列化缓冲及排队候选的峰值。接受任务时为终态/必要清理预留逻辑额度，停止与取消有控制预留；真实磁盘满仍可能发生，按故障规则处理。只读观察不逐样本写盘，日志不占控制队列；不能为了减小文件清空预算或未决记录。

监测排队等待、序列化/文件同步/目录同步耗时、各类字节、未决提交数、最近失败阶段与已确认 revision。状态展示必须区分 store_degraded 与业务异常。容量测试将完整保存成本计入两项 1 秒目标，不以平均写入时长代替逐请求反馈验证。

## 10. 验收与跨模块约束

| 场景 | 必须观察到的结果 |
|---|---|
| start 提交在途时 stop 到达 | 即时栅栏生效，旧 Ack 不放行启动；失败保存不伪报持久停止 |
| used/reserved、意图、票据更新中途故障 | 全部来自同一完整版本，不出现预算退款而执行记录仍在 |
| 每个写入/同步/替换边界崩溃 | 正确分类未提交/已提交/未知，无临时文件自动提升 |
| state 缺失/损坏、初始化中断、未知格式 | 诊断受限，不空状态启动，不自动回退备份 |
| Ack 丢失、旧世代重试、记录淘汰 | 原操作可查询或明确 expired，不重复执行 |
| 配置引用/回执发布失败 | 不启动后继或假报配置/退出完成；旧权威记录仍可解释 |
| 换用户/项目/状态目录，部署锁占用但发现缓存缺失 | 未取得部署唯一权就不能加载写入；无用户级锁回退或自动删锁 |
| foreground exec 时提交在途、锁接续失败、PID 未变 | writer 先排空；唯一权连续、逻辑 run 区分；替换回执不能假报进程退出，失败不伪报 applied |
| 大量未决任务、满盘、慢同步 | 新工作明确受理/拒绝；保留终态额度和停止栅栏，无界限外丢控制状态 |
| 稳定窗口重置与显式重置并发、退避排定同批提交 | 两者都推进 budget_epoch 并保留各自来源；reserved 不被清零；重置或排定写入失败时不报告已重置 |
| 管理器诊断日志轮转与状态提交并发 | 轮转只作用于日志文件，不改变控制状态、停服意图、暂停、预算与计划启动资格；写入失败仅标诊断受限 |

本模块承接 F04、F05、F08、F10、F13，重点对应 A04—A08、A18、A24、A39—A40、A46、A51、A54—A56、A59—A61、A64、A66—A67、A70。进入实现后的门槛是两平台真实文件系统故障注入、提交回执交错及容器持久卷重启验证；这些是待执行验收，不是已通过的测试。
