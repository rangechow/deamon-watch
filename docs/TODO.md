# dw 待办与后续需求

按你的决定整理的待办清单。已完成的项目在 [IMPLEMENTATION.md](IMPLEMENTATION.md) 中；这里只记录**尚未做**和**明确暂缓**的部分。

## 1. 明确暂缓（需求层面的取舍）

### 1.1 原子命令组装（restart 组合）
现状（已修正）：`prepare` / `after_success` / `on_failure` / `cleanup` 现在按根操作、每目标只展开一次，restart 的 stop/start 两个阶段不再各跑一遍。

你提出的方向是**由业务方声明一条完整的 restart 命令**，而不是由 dw 组装。这一点已经支持：后台服务声明 `daemon.restart` 后，单目标 restart 直接调用该命令并核验"旧实例消失、新实例出现"，不再拆分。

缺口（暂不考虑）：
- 前台服务没有"restart 命令"的概念（它是长期进程），只能用 stop+start 组合。
- 强依赖组的联合重启必须拆分（设计要求），无法用单条命令。
- 若要支持"声明式原子多步编排"（一个动作内多条命令、整体成功/失败语义、只展开一次钩子），需要新增配置语法与执行契约，属于新需求。

记入待办，不排期。

## 2. 平台

- 只在 **macOS arm64** 上开发和验证。
- Linux 适配路径（`/proc` 出生身份、`boot_id`、`prctl`、目录 fsync）已写在 `cfg` 后面，但**未编译、未运行**。迁移时需要：编译检查 → 真实进程身份/僵尸测试 → 目录同步语义验证。
- 容器场景：PID 1 的孤儿回收、信号转发、保留 daemon 的边界未验证。

## 3. 并发与执行边界

- 并发模型是"一把 `Mutex<Core>`，绝不跨 `await` 持有"，不是设计里的单协调任务 + 消息通道。已用确定性交错测试覆盖关键窗口（停止/放行、去重、取消、占用、存储故障、钩子、额度）。
- 消息额度已按类别拆分（普通变更 / 停止预留 `/limits.stop_reserve` / 维护任务 / 检查并发信号量），但"完成回执"与"输出订阅"仍各自用简单有界队列，没有逐工作登记的额度账本。
- 执行器逃出进程组的后代：已实现检测（信号前采样祖先链 + session，报告 `descendants_escaped` 并落 SafetyBlock，不处置逃逸进程）。
- 后台 `members`：已实现逐成员 OS 交叉核验（成员不可核实 → 整个实例 unknown，拒绝变更）。

## 4. 存储

- 旧格式迁移已实现（原地升级、保留旧文件、启动前完成）；**损坏**或未知**更新**格式仍只能走 `dw state check/restore/reinit`。
- 提交失败后的恢复有三条路径：自动重试、`dw manager storage-retry`、离线修复。
- 提交已带 `expected_revision`/`mutation_seq`，陈旧候选被拒绝；准入时按 `operation_state_bytes` 预留快照预算。
- 磁盘容量预留：已实现按操作预留（超出即 `capacity_exceeded`）；仍没有跨项目的全局磁盘配额。
- 请求世代的关闭水位已持久化（`request_generation_watermark`），重启后仍能区分 `expired` 与 `not_found`。

## 5. 输出与终端

- 回滚历史（scrollback）已随快照下发；`retain_output=false` 的句柄按设计不下发。
- 终端 `retain_output=false` 已改为逐字符来源网格（附加前写入的单元格逐格隐藏）。
- `terminal_state_invalid` 已接入：超长/畸形转义序列超过上限即置位，并通过快照与 API 暴露。
- 日志落盘已有大小轮转 + 按时间淘汰 + 低水位暂停（`low_water_bytes`，暂停原因可见）；控制状态写入不受影响。

## 6. 客户端

- TUI：已有日志过滤（`/`）、放大（`+`/`-`）、运行中工具选择器（`T`）与 scrollback 渲染；增量基准不匹配时仍只提示，不自动重取快照（`dw tool attach` 会自动 resync）。
- 只读/控制授权支持 uid 与 gid 列表；组授权在 macOS 上按 uid 的账号组集合判定（无可移植的按 pid 读取附加组 API）。
- 无 TUI 的批量选择持久化、无"操作菜单"的可用能力诊断展示（只有按键与确认框）。

## 7. 其它

- 事件与操作输出的历史读取有 `--tail`（最新 N 条）与 `--after`/`--limit` 游标分页。
- 诊断包默认不含业务日志；`--include-output <source>` 可按来源显式加入，并在 `notes.json` 记录该授权。

## 8. 本轮已补齐（供对照）

以下各项目曾在上一轮报告中列为缺口，现已有实现与自动化测试：

| 项 | 状态 |
|---|---|
| 钩子在 restart 两阶段各跑一次 | 已修正：每根操作每目标展开一次，`run_dag` 分 `HookMode::Full/None`；后台 restart/reload 也走钩子 |
| 前台 `exec` 交接（`dw run` + `config apply`） | 已实现并有端到端测试（PID 不变、新 run、前台重启、SIGTERM 正常退出） |
| detached `config apply` | 已实现并有端到端测试 |
| `on_hang: restart` | 已实现并有端到端测试 |
| exit_failed 后恢复管理 | 新增 `dw manager recover [--force]` 与 `/v1/manager/recover` |
| 事件/操作输出落盘 | 已实现（NDJSON + 轮转 + 丢失可见 + `--persisted`） |
| 服务端强制影响确认 | 已实现（`plan_id` 绑定、TTL、影响摘要） |
| 诊断包 | 已实现（脱敏，无业务日志/环境值） |
| shell 补全 | 已实现 |
| A46 时延测量 | 已实现（`--ignored` 测试，含实测数据） |
| 任意部署根目录 | 已实现（`--root` / `DW_ROOT`；唯一性按根计） |
| 并发关键窗口测试 | 已实现（10 个交错测试） |
| 提交 `expected_revision`/`mutation_seq` | 已实现（拒绝陈旧候选 + 单测） |
| 消息额度分类 | 已实现（普通/停止预留/任务/检查）并有交错测试 |
| 状态格式迁移 | 已实现（原地升级、保留旧文件、端到端测试） |
| 执行器/成员残留阻断 | 已实现（未确认清理写 SafetyBlock，需 reverify） |
| 按 gid 授权 | 已实现（`read_gids`/`control_gids`，从 OS 读对端组） |
| 日志按时间保留 | 已实现（`max_age_secs`） |
| 历史游标分页 | 已实现（`--after`/`--limit`） |
| scrollback 下发 | 已实现（快照含回滚行；`retain_output=false` 不下发） |
| 逐成员 OS 核验 | 已实现（成员不可核实 → 实例 unknown，拒绝变更） |
| 逃逸后代检测 | 已实现（信号前采样，报告并阻断，不处置逃逸进程） |
| 快照预算准入 | 已实现（`operation_state_bytes` 预留，超出即拒绝） |
| 请求世代关闭水位 | 已实现（持久化，重启后区分 expired/not_found） |
| 逐工作完成额度账本 | 已实现（四类池 + 逐 holder 预留/归还） |
| 全局磁盘低水位 | 已实现（`low_water_bytes`，暂停输出并可见） |
| TUI 过滤/放大/工具选择/scrollback | 已实现 |
| 诊断包业务输出开关 | 已实现（`--include-output`，授权留痕） |
