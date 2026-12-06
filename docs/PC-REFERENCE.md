# process-compose 参考依据与 dw 取舍

查阅日：2026-12-03。配套文档：[dw PRD](/Users/zhouyuan/Develop/github/deamon-watch/docs/PRD.md)。本附录用于说明需求来源，不表示 dw 已实现或兼容 PC。

当前需求已更新为 [当前 PRD](/Users/zhouyuan/Develop/github/deamon-watch/docs/PRD.md)（2026-12-04）：首版包括后台脚本接管、前台进程托管和独立于客户端的驻留管理器；管理器正常退出停止前台服务、保留后台服务，客户端退出不影响管理。此前取消业务就绪判断及调整首次接入、平台和强停的要求继续有效。下方历史能力与验收映射保留对应的 [PRD 0.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/PRD-v0.3.md) 口径，不覆盖新的需求决策。

## 证据范围

- 发布基线：截至 2026-12-03，[GitHub Releases](https://github.com/F1bonacc1/process-compose/releases) 全部公开记录 73 条（70 条非预发布、3 条预发布），v0.4.2 至 v1.124.0；已逐条阅读并与全部 79 个远程 tag 核对。完整版本索引、六个仅有 tag 的版本及当前风险见 [全版本发布审阅](/Users/zhouyuan/Develop/github/deamon-watch/docs/PC-RELEASE-AUDIT.md)。
- 本地源码基线：`190d0262d156e3727206cbacce38c03adf409450`（2026-11-18）。覆盖 `src/cmd`、`app`、`types`、`loader`、`health`、`command`、`tui`、`api`、`client`、`scheduler`、`mcp`，以及 `www/docs` 和 `docs/release-notes.md`。
- 本地源码晚于发布基线。[Unreleased](/Users/zhouyuan/Develop/github/process-compose/docs/release-notes.md:3) 的探针并发启停修复单独看待，不能算作 v1.124.0 已发布内容。下方源码链接指向本地副本的已核对行号，更新副本后可能变化。
- **下方 dw 取舍是 PRD 0.3 的历史需求建议，不是 PC 功能声明。** P0 为当时首版建议；P1 为后续增强；独立立项表示当时尚未承诺交付。“仅通过脚本管理后台服务”是当时边界，已被 PRD 1.1 的两种管理方式替代。

## 近期发布带来的需求启示

下表保留 2026 年十个版本的重点；日期沿用发布记录标题，不是统一时区的 API 发布时间。全版本索引统一使用 `published_at` 转换后的北京时间，避免把 tag 时间、正文日期和实际公开发布时间混用。

| 版本与日期 | 需求启示与发布依据 |
|---|---|
| v1.87.0 · 2026-01-03 | 依赖关系需要可解释；定时执行应有独立任务语义，不能等同于服务保活。[发布页](https://github.com/F1bonacc1/process-compose/releases/tag/v1.87.0) |
| v1.90.0 · 2026-01-31 | 分组应贯穿查询与批量操作；端口/资源归属需要考虑子进程，交互终端需要历史滚动。[发布页](https://github.com/F1bonacc1/process-compose/releases/tag/v1.90.0) |
| v1.94.0 · 2026-02-21 | 网络 API、MCP 与本地交互是不同接入面；增加接入面时要同时设计权限、结构化结果与诊断。[发布页](https://github.com/F1bonacc1/process-compose/releases/tag/v1.94.0) |
| v1.100.0 · 2026-03-20 | 后台启动管理器须等待控制入口就绪；诊断输出应支持无颜色模式；自更新和任意信号操作不自动进入 dw 首版。[发布页](https://github.com/F1bonacc1/process-compose/releases/tag/v1.100.0) |
| v1.103.0 · 2026-04-03 | 终端复制、上下文帮助有产品价值；退出清理和界面状态收敛应纳入验收，不能只测正常启动。[发布页](https://github.com/F1bonacc1/process-compose/releases/tag/v1.103.0) |
| v1.110.0 · 2026-05-01 | 状态订阅、命令面板、启动耗时分析适合后续增强；后台服务资源不可沿用启动脚本的数值。[发布页](https://github.com/F1bonacc1/process-compose/releases/tag/v1.110.0) |
| v1.116.0 · 2026-06-16 | 动作成功码需要明确；未聚焦 PTY 仍须消费输出；日志背压和旧实例就绪结果不能阻塞或污染当前状态。[发布页](https://github.com/F1bonacc1/process-compose/releases/tag/v1.116.0) |
| v1.120.0 · 2026-07-11 | 交互终端与普通日志能力要明确区分；选择范围、文本转义和网络入口信任边界必须有独立验证。[发布页](https://github.com/F1bonacc1/process-compose/releases/tag/v1.120.0) |
| v1.122.0 · 2026-08-18 | 取消依赖等待后不能迟到启动；人工重启不能误触项目退出；分组操作错误、文件触发来源及客户端日志归属必须可见。[发布页](https://github.com/F1bonacc1/process-compose/releases/tag/v1.122.0) |
| v1.124.0 · 2026-10-27 | 日志历史与订阅衔接、中文宽字符、排序后选择稳定性、结构化类型兼容及无变更配置应用均需验收。[发布页](https://github.com/F1bonacc1/process-compose/releases/tag/v1.124.0) |

## 能力映射与产品分期

| 能力 | PC 可核查依据 | dw 取舍 |
|---|---|---|
| 01 配置、环境与覆盖 | [配置入口及环境文件](/Users/zhouyuan/Develop/github/process-compose/src/cmd/root.go:143)、[合并规则](/Users/zhouyuan/Develop/github/process-compose/src/loader/merger.go:16) | **P0 / F01**：显式配置、校验、脱敏实际配置与来源；合并规则由 dw 独立定义，热更新后置。 |
| 02 后台服务与一次性动作 | [daemon 协议](/Users/zhouyuan/Develop/github/process-compose/www/docs/launcher.md:295)、[完成条件](/Users/zhouyuan/Develop/github/process-compose/src/types/process.go:593) | **P0 / F02、F05**：启动动作完成与后台实例运行分别判断；维护任务完成不触发服务恢复，不引入前台业务托管。 |
| 03 脚本与 HTTP 检查 | [探针模型](/Users/zhouyuan/Develop/github/process-compose/src/health/probe.go:12)、[HTTP 执行](/Users/zhouyuan/Develop/github/process-compose/src/health/health_checks.go:122) | **P0 / F03**：支持只读脚本与 HTTP 检查、超时和失败原因；存活、就绪、健康分别解释，HTTP 可达不自动证明后台实例身份。 |
| 04 自动恢复与动作结果 | [恢复策略](/Users/zhouyuan/Develop/github/process-compose/www/docs/launcher.md:346)、[成功退出码](/Users/zhouyuan/Develop/github/process-compose/www/docs/launcher.md:271) | **P0 / F04**：有限重试、人工意图优先；动作退出码与业务结果分开，不套用 PC 默认无限预算或退出联动。 |
| 05 CLI 查询与等待 | [状态输出](/Users/zhouyuan/Develop/github/process-compose/src/cmd/list.go:36)、[is-ready 等待](/Users/zhouyuan/Develop/github/process-compose/src/cmd/is_ready.go:20) | **P0 / F07**：结构化输出及有总时限的条件等待；超时、未知和断线不能报告条件满足，不照搬无限等待。 |
| 06 分组与批量操作 | [namespace CLI](/Users/zhouyuan/Develop/github/process-compose/src/cmd/namespace.go:10) | **P0 / F11**：分组用于筛选与明确批量目标，展示逐项结果；不因过滤隐藏依赖或扩大操作范围。 |
| 07 只读使用 | [read-only 选项](/Users/zhouyuan/Develop/github/process-compose/src/cmd/root.go:147)、[TUI 保存行为](/Users/zhouyuan/Develop/github/process-compose/src/tui/view.go:600) | **P0 / F12，dw 独立要求**：只读入口限制业务变更；PC 该选项的已读用途涉及本地 TUI 配置保存，不能据此声称 PC 已有服务端只读权限控制。 |
| 08 管理器连接与实例发现 | [UDS 地址选择](/Users/zhouyuan/Develop/github/process-compose/www/docs/client.md:41)、[attach](/Users/zhouyuan/Develop/github/process-compose/src/cmd/attach.go:8)、[后台启动就绪](/Users/zhouyuan/Develop/github/process-compose/src/cmd/project_runner_unix.go:41) | **P0 / F13**：可辨认本地管理实例、连接目标及启动失败；多实例发现是 dw 需求推导，PC 的 list 仅列当前实例中的进程。 |
| 09 版本与运行身份 | [版本命令](/Users/zhouyuan/Develop/github/process-compose/src/cmd/version.go:23)、[服务器状态元数据](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:1746) | **P0 / F13**：显示客户端/管理器版本与配置身份；不兼容时明确拒绝无法可靠解释的操作，不将解析错误当业务异常。 |
| 10 日志历史与实时跟随 | [多进程日志选择](/Users/zhouyuan/Develop/github/process-compose/src/cmd/logs.go:20)、[历史与订阅衔接](/Users/zhouyuan/Develop/github/process-compose/src/pclog/process_log_buffer.go:158) | **P0 / F08**：业务日志、动作输出、事件分开，历史衔接与丢弃可见；跨服务聚合和高级检索 **P1**。 |
| 11 交互终端 | [PTY 创建与输入输出](/Users/zhouyuan/Develop/github/process-compose/src/command/command_wrapper_pty.go:22) | **P0 / F09**：仅连接 dw 创建的已声明管理会话，支持断开重连、输入所有权与清理；复制等增强 **P1**。 |
| 12 管理器与业务退出 | [PC down 的整体停止](/Users/zhouyuan/Develop/github/process-compose/src/cmd/down.go:10)、[keep-project](/Users/zhouyuan/Develop/github/process-compose/src/cmd/root.go:134) | **P0 / F10**：退出界面、停管理器、停业务后退出分别定义；服务全停或预算耗尽不隐式关闭管理器。 |
| 13 依赖诊断 | [依赖图输出](/Users/zhouyuan/Develop/github/process-compose/src/cmd/graph.go:15)、[启动关键链](/Users/zhouyuan/Develop/github/process-compose/src/cmd/analyze_critical_chain.go:23) | **P0 / F14**：基础列表/树、直接阻塞原因和目标范围；高级图、图导出与关键链分析 **P1**。 |
| 14 管理器自身诊断 | [路径信息入口](/Users/zhouyuan/Develop/github/process-compose/src/cmd/info.go:18)、[客户端与服务器日志](/Users/zhouyuan/Develop/github/process-compose/www/docs/logging.md:83) | **P0**：管理器故障与服务故障分开展示；客户端不能覆盖管理器诊断日志，启动失败时仍能定位信息。 |
| 15 状态订阅 | [monitor 的初始快照与 JSONL](/Users/zhouyuan/Develop/github/process-compose/src/cmd/process_monitor.go:28) | **P1**：为自动化提供过滤、初始快照及持续变化；断线与数据缺口明确，不把控制请求自动重发。 |
| 16 资源指标 | [daemon 返回未知](/Users/zhouyuan/Develop/github/process-compose/src/app/process.go:818)、[子进程汇总](/Users/zhouyuan/Develop/github/process-compose/src/app/process.go:832) | **P1**：基于可靠后台实例身份采集，注明 CPU/内存口径、采样时刻和缺失；不拿管理脚本资源充当业务资源。 |
| 17 TUI 操作增强 | [命令面板](/Users/zhouyuan/Develop/github/process-compose/src/tui/command-palette.go:58)、[主题与布局选项](/Users/zhouyuan/Develop/github/process-compose/src/tui/tui_option.go:30) | **P0** 保留基础快捷键、帮助与响应性；命令面板、复制、主题和布局定制 **P1**。 |
| 18 定时运行 | [schedule 的时区/间隔/启动触发/并发字段](/Users/zhouyuan/Develop/github/process-compose/src/types/schedule.go:8) | **独立立项**：定时维护与长期保活区分；先定义重叠、错过执行、暂停和重启接续规则，不进入首版。 |
| 19 文件触发 | [watch 的过滤、去抖与级联](/Users/zhouyuan/Develop/github/process-compose/src/types/watch.go:32) | **独立立项**：文件变化触发动作须显式启用并与人工意图协调；不默认增加级联重启。 |
| 20 远程 API 与 MCP | [API 路由](/Users/zhouyuan/Develop/github/process-compose/src/api/routes.go:60)、[MCP 控制工具](/Users/zhouyuan/Develop/github/process-compose/www/docs/mcp-server.md:226) | **独立立项**：复用现有能力与权限边界，明确认证、授权和审计；首版不因提供本地 CLI/TUI 而开放网络控制。 |

## 历史问题与 dw 验收对应

| dw 验收 | 可核查的 PC 来源 | 提炼的质量要求 |
|---|---|---|
| A18、A19 | [显式 false 的本地合并用例](/Users/zhouyuan/Develop/github/process-compose/src/loader/merger_test.go:568)，[is_disabled 替代字段](/Users/zhouyuan/Develop/github/process-compose/src/loader/mutators.go:264)，v1.63.0、v1.124.0 | PC 已用 is_disabled 解决特定 false 覆盖需求；dw 直接区分缺省与显式值，不引入同义双字段。环境值不损坏，列表清空独立验收。 |
| A21、A22 | [namespace 选择回归](/Users/zhouyuan/Develop/github/process-compose/src/app/namespace_filter_test.go:220)，v1.120.0、v1.122.0 | 操作目标稳定、共享成员去重，筛选不删除依赖事实。 |
| A23 | [短暂未就绪回归](/Users/zhouyuan/Develop/github/process-compose/src/app/readiness_regression_test.go:74)，v1.124.0 | 下游等待有效就绪，不把暂时未就绪误报为依赖退出。 |
| A24 | [等待阶段重启与停止回归](/Users/zhouyuan/Develop/github/process-compose/src/app/restart_pending_regression_test.go:74)，v1.122.0 | 取消等待后不能迟到启动，也不能遗留第二个实例。 |
| A26 | [探针启停回归](/Users/zhouyuan/Develop/github/process-compose/src/health/health_checks_test.go:127)，本地 Unreleased | 延迟启动的旧检查不能在停止后恢复执行。 |
| A28 | [快速停止回归](/Users/zhouyuan/Develop/github/process-compose/src/app/stop_exit_regression_test.go:13)，本地源码，未标发布版本 | 已退出的实例应及时确认，不能因错过通知而耗尽退出预算。 |
| A29 | [列表选中目标维护](/Users/zhouyuan/Develop/github/process-compose/src/tui/proc-table.go:597)，v1.124.0 | 排序刷新不能将操作转移到另一服务。 |
| A30、A31 | [历史与实时订阅](/Users/zhouyuan/Develop/github/process-compose/src/pclog/process_log_buffer.go:156)、[日志渲染](/Users/zhouyuan/Develop/github/process-compose/src/tui/log-viewer.go:92)，v1.120.0、v1.124.0 | 有限保留范围内不重不漏、不串来源，展示格式不损坏文本。 |
| A32、A34 | [终端字符处理](/Users/zhouyuan/Develop/github/process-compose/src/tui/ansi_terminal.go:263)、[输入焦点](/Users/zhouyuan/Develop/github/process-compose/src/tui/terminal-view.go:483)，v1.103.0、v1.110.0、v1.124.0 | 中文显示、窗口变化与控制键归属属于终端可用性要求。 |
| A33 | [未聚焦 PTY 排空回归](/Users/zhouyuan/Develop/github/process-compose/src/tui/terminal-view_drain_unix_test.go:25)，v1.116.0 | 没有客户端查看时，任务仍须正常推进。 |
| A35、A37 | [客户端日志隔离](/Users/zhouyuan/Develop/github/process-compose/src/cmd/root.go:38)、[管理器就绪等待](/Users/zhouyuan/Develop/github/process-compose/src/cmd/project_runner_unix.go:41)，v1.100.0、v1.122.0、v1.124.0 | 查询不破坏诊断证据；管理器能接收控制后才报告启动成功。 |
| A41 | [v1.76.1 探针回归修复](https://github.com/F1bonacc1/process-compose/releases/tag/v1.76.1)、[当前成功判断](/Users/zhouyuan/Develop/github/process-compose/src/health/health_checks.go:93) | 旧回归已修与当前 success_threshold 静态局限分开；dw 验证每类检查和阈值的实际行为。 |
| A42 | [v1.24.0 控制入口占用修复](https://github.com/F1bonacc1/process-compose/releases/tag/v1.24.0) | 新启动不能删除或抢占已有管理器的有效入口。 |
| A43、A45 | [v0.8.0 快速退出日志修复](https://github.com/F1bonacc1/process-compose/releases/tag/v0.8.0)、[v1.46.0 空配置修复](https://github.com/F1bonacc1/process-compose/releases/tag/v1.46.0) | 空项目和极速动作仍有明确结果；末尾输出不能随动作结束丢失。迟到文件跟随是 dw 外部日志接入需求。 |
| A44 | [v0.65.1 最小环境修复](https://github.com/F1bonacc1/process-compose/releases/tag/v0.65.1)、[v1.5.0 不可变环境支持](https://github.com/F1bonacc1/process-compose/releases/tag/v1.5.0) | 无用户偏好写权限不妨碍客户端查看；与 F12 控制权限只读分别定义。 |
| A46 | [v0.6.0 文件关闭修复](https://github.com/F1bonacc1/process-compose/releases/tag/v0.6.0)、[v0.77.4 探针泄漏修复](https://github.com/F1bonacc1/process-compose/releases/tag/v0.77.4) | 循环操作后检查实际资源回收，不能只测单次功能。 |

## 不能直接照搬的六点

1. **启动脚本不是后台服务实例。** PC 的 daemon 模式有独立假设；dw 仍须通过声明的检查确认实际运行、就绪和停止，不能由启动器退出码或 PTY 状态替代。
2. **服务、维护任务、管理会话生命周期不同。** 不将一次性任务结束视为服务死亡，不复制前台业务进程、任意 PID 信号、自动副本或任意后台 stdin 接管能力。
3. **退出与恢复策略必须服从 dw 的运行意图。** 人工停止、取消等待和恢复预算耗尽不能引发迟到启动；某次维护/重启结束不应隐式结束整个管理项目。
4. **分组筛选不能重写依赖事实。** PC v1.120.0 的跨 namespace 依赖裁剪不能成为 dw 默认规则；dw 应展示范围外依赖并阻塞或要求明确纳入。
5. **客户端选项不等于服务端权限。** PC 的 read-only 选项、API token 和 MCP 接入不能直接证明具备 dw 所需的只读授权；实例发现与版本兼容也需要 dw 自己定义契约。
6. **界面完整不等于观测可靠。** 未知资源不能显示零，旧快照不能表示健康，日志不可读不能表示进程死亡；源码修复与发布记录用于设计验收，不能替代 dw 自己的实现和测试证据。
