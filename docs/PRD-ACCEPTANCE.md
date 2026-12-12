# PRD 验收证据矩阵

基线：当前 [PRD](PRD.md) v1.6 的 **76 项验收场景（A01—A76）**。日期：2026-12-09。对应实现版本：0.3.0。

本表记录当前工作树中实际存在的测试断言和实现依据，不把“有相关代码”“测试名称相似”或“某个平台编译通过”当作整项产品验收通过。表中的覆盖状态与本次执行结果分开：最终测试结果须以同一版本的完整运行记录为准。

- **自动化覆盖**：该项所列行为已有直接断言；平台、负载及人工体验范围仍受执行记录限制。
- **部分覆盖**：已有直接测试，但未覆盖该场景全部必要分支；最后一栏列出具体缺口。
- **待专项**：主要依据静态实现，尚缺该场景的完整行为测试。

## 执行范围与记录

| 验证对象 | 当前记录 | 不能据此声称的结论 |
|---|---|---|
| macOS 当前工作树 | macOS 27.2.1 ARM64 / Rust 1.100.1；`cargo test --offline --no-fail-fast`：183 通过、0 失败，默认忽略的性能专项另行通过 | 自动化通过不等于所有 PRD 环境与边界组合均已验收 |
| 控制定向测试 | 最终常规套件包含 command 6、control 6、发现契约 3、E2E 49、真实前端 7、交错 18、PRD 接续 3；macOS 单元 91、Linux 单元 96 | 不替代其他测试或整项 PRD 验收 |
| Linux ARM 容器 | Debian bookworm ARM64 / Linux 6.12.67-linuxkit / glibc 2.36 / Rust 1.89.0；`cargo test --locked -j1 --no-fail-fast`：188 通过、0 失败；默认忽略的跨 UID 与性能专项均另行通过 | 不能代表所有 Linux 发行版、x86_64 或容器外部署 |
| TencentOS／Linux 3.10／glibc 2.17 | 用户已确认暂时没有专用测试 VM；记录为未验收，未实跑 | 交叉编译、源码兼容性检查不能证明目标机运行通过 |
| 真实 PTY 自动化 | [frontend_contracts](../tests/frontend_contracts.rs) 使用实际 PTY、解析屏幕和发送按键；运行结果纳入集成记录 | 不等于人工视觉验收、真实 SSH 断网、全部终端模拟器或中文窗口组合 |
| 跨用户、宿主机与多个独立容器 | 有同用户跨 root 和 Linux 容器内 UID 1001／1002 实测（只读、控制拒绝、冲突、退出接管、异主残留拒绝）；完整宿主机／多容器组合未实跑 | 不把同用户临时目录测试当作跨权限或全部隔离环境验收 |
| 长期资源与容量 | 有保留上限、队列溢出和短周期负载测试 | 不等于数小时／数天 FD、任务、RSS、磁盘稳态验收 |

最终执行日志：macOS `/tmp/dw-acceptance-macos-complete.log`；Linux `/tmp/dw-linux-release-final.log`；macOS 性能 `/tmp/dw-acceptance-macos-performance.log`。`cargo fmt --all --check`、`cargo clippy --offline --all-targets -- -D warnings`、示例配置校验均通过；`cargo run --offline -- --version` 输出 `dw 0.3.0`，与 Cargo.toml、Cargo.lock、CHANGELOG 一致。所有测试均应使用明确的临时项目和可清理进程，部署域相关集成测试使用 [common::serial](../tests/common/mod.rs) 串行执行。

两平台核验同一源码、构建和测试文件集合（157 文件）的 SHA-256：`86bcea21c4d4a473fb2040702ba970fa048bcefbea68ae43cbcaca954d964265`。此前中途失败／中止的调试轮次不计入上述通过结果。

### 本轮响应数据

Debug 构建，12 个持续输出的前台服务（各约 20 行/秒）和 1 个真正脱离启动脚本的后台服务；后台卡死检查间隔 200ms。必须等 13 项全部存活且初始操作完成才采样；每个平台各 40 次受理样本，均无拒绝。

| 指标 | macOS p50 / p95 / max | Linux p50 / p95 / max |
|---|---|---|
| 操作受理（含前置 plan 请求） | 61.870 / 90.307 / 103.493 ms | 9.091 / 26.329 / 49.421 ms |
| 预览 | 1.427 / 4.141 / 7.169 ms | 2.509 / 7.065 / 11.127 ms |
| API 快照请求 | 5.100 / 8.761 / 14.602 ms | 5.951 / 9.188 / 15.956 ms |

真实 TUI 的观测到屏幕展示由独立 PTY 测试在两平台断言小于 1 秒（2 服务、1 TUI、132×36），不把 API 请求耗时当成屏幕展示耗时。这些结果不替代慢读者、数日稳态或生产旧内核的专项验收。

## 测试索引

下表中 `文件简称::函数名` 指向仓库中的具名测试，不表示该文件的所有测试都覆盖该场景。

| 简称 | 文件 |
|---|---|
| E | [tests/e2e.rs](../tests/e2e.rs) |
| I | [tests/interleave.rs](../tests/interleave.rs) |
| C | [tests/control_contracts.rs](../tests/control_contracts.rs) |
| M | [tests/command_contracts.rs](../tests/command_contracts.rs) |
| P | [tests/prd_contracts.rs](../tests/prd_contracts.rs) |
| F | [tests/frontend_contracts.rs](../tests/frontend_contracts.rs) |
| L | [tests/latency.rs](../tests/latency.rs) |
| D | [tests/domain_discovery_contracts.rs](../tests/domain_discovery_contracts.rs) |
| U | [tests/domain_users.rs](../tests/domain_users.rs)，Linux 专项需显式 `--ignored` |
| CFG | [src/config/loader/tests.rs](../src/config/loader/tests.rs) |
| OUT | [src/output/tests.rs](../src/output/tests.rs) |
| TERM | [src/terminal/tests.rs](../src/terminal/tests.rs) |
| SESSION | [src/app/sessions.rs](../src/app/sessions.rs) 内测试 |
| HEALTH | [src/app/observe.rs](../src/app/observe.rs) 内测试 |
| STATE | [src/store/tests.rs](../src/store/tests.rs) |

## A01—A20：接入、控制与配置

| 编号 | 场景／覆盖状态 | 现有直接证据 | 尚需验证的边界 |
|---|---|---|---|
| A01 | 首次接入两种方式；部分覆盖 | E::start_existing_run_conflict_and_shutdown；E::daemon_script_protocol_lifecycle；C::planned_start_respects_disabled_recovery_without_charging_enabled_services | 已有外部后台正常实例的首次接续、禁用／仅观察／已保存状态组合；重复 `start` 管理器不等于重复接入单个服务 |
| A02 | 动作与实际状态分别展示；部分覆盖 | E::daemon_zombie_blocks_restart_until_reaped；E::hang_check_triggers_restart_when_enabled；C::hang_recovery_waits_for_health_and_reports_persistent_hang_as_failure | 增加“启动返回成功但始终无实例”的逐项输出断言，以及 TUI 中动作／存活／卡死的并列展示 |
| A03 | 依赖与并行启动；部分覆盖 | E::strict_start_failure_blocks_the_dependent_while_error_does_not；E::group_phases_serialise_groups_and_keep_members_parallel；[run_dag](../src/app/ops/dag.rs) | 未知／僵尸依赖的开始时刻断言、无依赖组并行与不扩围的组合场景 |
| A04 | 人工停止优先于恢复；部分覆盖 | I::stop_during_in_flight_commit_fences_the_start；E::recovery_budget_and_manual_stop_intent | 前者注入的是人工重启 gate；仍需直接在自动恢复等待及脚本运行中插入停止，并覆盖无法确认停止 |
| A05 | 人工停服跨重启保留；自动化覆盖 | P::stopped_paused_disabled_and_recovery_budgets_survive_manager_restart 同时断言前台／后台停服保留、其他后台 PID 不变；E::recovery_budget_and_manual_stop_intent | 本次为正常退出后重启；异常退出旧实例边界另见 A52 |
| A06 | 用户暂停跨重启保留；部分覆盖 | P::stopped_paused_disabled_and_recovery_budgets_survive_manager_restart；E::pause_suppression_and_wait_conditions | 暂停跨重启已断言；仍缺暂停＋人工停服＋耗尽预算同时叠加时的解除顺序 |
| A07 | 多任务暂停的独立归属；部分覆盖 | C::exclusive_tool_keeps_its_claim_until_it_has_ended；M::failed_cleanup_blocks_changes_and_explicit_retry_does_not_replay_main；SESSION::lifecycle | 多个共享工具／维护任务与用户暂停叠加，逐个结束任务及前端后只释放本来源的完整序列 |
| A08 | 预算跨管理器重启保留；部分覆盖 | P::stopped_paused_disabled_and_recovery_budgets_survive_manager_restart 分别断言部分使用和耗尽预算；E::stable_window_disabled_keeps_explicit_reset_only | 还需保存中的长退避 next_allowed_ms 跨重启不缩短及 UI 重连次数不变的直接断言 |
| A09 | 超时／旧实例检查结果；部分覆盖 | [simple::business_fail_is_successful_check_but_wrong_or_reused_pid_is_rejected](../src/app/svc/simple.rs)；HEALTH::unknown_breaks_both_streaks；[run_check/apply_verdict](../src/app/observe.rs) | 在真实长检查执行期间切换实例、停止及取消，观察返回的旧结果被丢弃；HTTP 检查同样需要覆盖 |
| A10 | 单个／批量失败与取消；部分覆盖 | E::strong_group_start_failure_and_cancel；I::cancel_prevents_start_and_records_suppression；M::maintenance_before_failure_skips_main_and_runs_its_failure_and_cleanup | 强组停止失败、独立组继续、多个目标同时失败／取消及 TUI 逐项展示尚需组合验收 |
| A11 | 多入口并发与去重；部分覆盖 | I::concurrent_identical_requests_execute_once；I::one_claim_per_target；E::request_dedupe_and_read_only | 两个实际 TUI／CLI 并发提交的端到端场景；现有协调器测试证明的是共享准入层 |
| A12 | 客户端退出／断线不停止驻留；部分覆盖 | F::real_tui_retains_resumes_ends_sessions_and_routes_tool_input；后台启动的 E 系列测试在 CLI 返回后继续查询 | 真正 SSH 断网、关闭终端窗口、普通长任务断线和混合项目同场验证未实跑 |
| A13 | 日志轮转及慢读者；部分覆盖 | OUT::file_tailer_append_rotate_truncate；OUT::overflow_produces_gap；E::persisted_log_pagination_and_retention；L::a46_acceptance_and_display_latency | 在真实 WebSocket 慢读者／无人订阅期间测业务吞吐、查询与受理时延；与磁盘容量压力结合 |
| A14 | 前端与工具独立生命周期；部分覆盖 | F::real_tui_retains_resumes_ends_sessions_and_routes_tool_input；TERM::lease_and_cat_echo；TERM::terminate_kills_sleep | 工具运行时 resize、断线重新获取输入租约、超时及清理失败的完整 API／TUI 组合 |
| A15 | 单实例、目标重叠与监控异常；部分覆盖 | E::start_existing_run_conflict_and_shutdown；E::arbitrary_root_via_flag_and_env；E::inspect_verifies_members_individually；[domain](../src/platform/domain.rs) | 已识别同一业务 PID 被两个逻辑服务声明的拒绝接管，以及调度停滞故障注入 |
| A16 | 混合项目正常退出范围；部分覆盖 | E::start_existing_run_conflict_and_shutdown；E::daemon_script_protocol_lifecycle；E::shutdown_scope_expands_groups_and_rejects_bad_ones | 前台依赖＋保留后台下游＋工具任务同时存在时的清理顺序、范围预览和总时限 |
| A17 | 配置严格校验与只读校验；部分覆盖 | CFG::invalid_values；CFG::cycles_and_daemon_requirements；E::config_validation_errors；E::steps_on_a_read_only_command_are_refused | 禁用服务含错误字段、未实现参数、校验过程不执行声明命令的副作用哨兵测试 |
| A18 | 多层覆盖、空值与来源；部分覆盖 | CFG::merge_presence；CFG::invalid_values；CFG::digest_stable | 当前直接覆盖 false 和空列表；合法清零、更多层覆盖、显式 null 与字段来源输出需逐项断言 |
| A19 | 环境特殊字符与目录基准；部分覆盖 | CFG::env_file_parsing；CFG::merge_presence；CFG::digest_stable | 从不同客户端 cwd 加载同一配置、多服务环境隔离与字面模板的端到端执行输出 |
| A20 | 退出码与真实状态不一致；部分覆盖 | E::start_command_failure_with_a_live_instance_follows_the_declared_policy；E::strict_start_failure_blocks_the_dependent_while_error_does_not；[simple::management_results_keep_action_semantics](../src/app/svc/simple.rs) | 自定义成功退出码但业务未启动／未停止的实际脚本场景及原始退出码字段断言 |

## A21—A40：范围、交互、输出与访问

| 编号 | 场景／覆盖状态 | 现有直接证据 | 尚需验证的边界 |
|---|---|---|---|
| A21 | 分组共享成员与空范围；部分覆盖 | CFG::selection_preserves_group_and_call_site_order；E::request_dedupe_and_read_only；E::group_config_parses_and_owner_retains_access | 多组共享服务在停服／未纳入时仍可定位，空分组与未知分组在全部客户端入口一致拒绝 |
| A22 | 范围外依赖不扩围；部分覆盖 | [wait_alive](../src/app/ops/dag.rs) 只读检查范围外依赖；E::impact_confirmation_enforced_server_side 覆盖范围外下游影响 | 直接仅启动应用组，断言范围外依赖既未启动也未停止，并分别覆盖 alive／absent／unknown |
| A23 | 未知依赖恢复后只启动一次；自动化覆盖 | F::unknown_dependency_then_alive_starts_once_and_cancel_prevents_late_start：pid_file 无效→有效，断言 waiting_dependencies、真实启动计数为 1；再次等待时取消，再恢复依赖，断言取消终态且不迟到启动 | 当前覆盖范围外 order 依赖；范围内并行强组组合另见 A03/A24 |
| A24 | 各等待阶段收到停止；部分覆盖 | I::stop_during_in_flight_commit_fences_the_start；I::cancel_prevents_start_and_records_suppression；P::ordered_runtime_tasks_stop_or_continue_after_failure_and_claim_every_target | 维护占用不会被服务停止隐式取消；生命周期的依赖等待、存活确认、恢复退避、重启空档仍需分别注入人工停止 |
| A25 | 最后一个服务停止仍可连接；部分覆盖 | E::recovery_budget_and_manual_stop_intent；C::exclusive_tool_keeps_its_claim_until_it_has_ended；[serve](../src/app/lifecycle/startup.rs) | 一项只含单服务的测试应明确断言停止后管理器健康、第二客户端可查询，再重启时不重复计次 |
| A26 | 延迟检查与重复取消；部分覆盖 | E::a_hang_check_does_not_judge_a_target_that_is_busy；[apply_verdict](../src/app/observe.rs) 的 generation 校验 | 正在执行的检查、等待检查容量的检查分别被取消／换实例，随后只读观察恢复的确定性交错测试 |
| A27 | 每次恢复只计一次；部分覆盖 | I::recovery_attempt_is_charged_once；E::backoff_schedules_fast_then_slow_intervals；E::declared_actions_receive_operation_source_and_used_attempts | 未释放 gate 即取消、准备失败、多个步骤、超时、结束后间隔及显式重置竞态需要同一组预算断言 |
| A28 | 停止失败强停与快速退出；部分覆盖 | TERM::terminate_escalates_to_sigkill；M::daemon_force_stop_executes_its_own_steps_after_normal_stop_failure_steps；E::surviving_group_blocks_restart_until_reverified | 强组和独立组同批重启、强停失败不启动、快速退出不白等的计时断言 |
| A29 | TUI 重排不替换选中目标；部分覆盖 | F::real_tui_retains_resumes_ends_sessions_and_routes_tool_input 断言选择 b 后上下文恢复；[Ui::apply](../src/tui/ui.rs) | 连续状态重排、筛选、排序时同时触发操作，断言详情、日志、提交目标仍是原服务 |
| A30 | 历史与实时日志衔接；自动化覆盖 | OUT::subscribe_history_then_live；OUT::seq_eviction_and_gap；OUT::evicted_cursor_gap_in_subscription；E::persisted_log_pagination_and_retention | 当前为有限样本和指定缓冲上限；长时间网络慢读者负载另见 A13/A46 |
| A31 | 日志滚动、切源、特殊文本与清屏；部分覆盖 | OUT::pipe_reader_utf8_split_truncation_partial；TERM::retain_output_projection_is_per_cell；[日志视图](../src/tui/ui/render.rs) | TUI 暂停跟随／切换服务／本地清屏同时另一客户端保留历史，方括号与 JSON 的屏幕断言 |
| A32 | 中文与跨终端窗口尺寸；部分覆盖 | TERM::hello_utf8_and_exit_status；OUT::pipe_reader_utf8_split_truncation_partial；真实 PTY 的 F 系列 | macOS/Linux 本地与实际 SSH、中文宽字符和窗口反复缩放的视觉验收尚未完成 |
| A33 | 工具大输出与各自超时；部分覆盖 | SESSION::lifecycle；SESSION::activity_cannot_revive_expired_sessions_or_cross_principals；OUT::overflow_produces_gap；[tool_housekeeping](../src/app/lifecycle/tools.rs) | 大输出工具无人查看，同时触发前端 idle／工具 idle／max_runtime；验证输出不续期前端且清理状态独立 |
| A34 | 焦点内控制键与返回；部分覆盖 | F::real_tui_retains_resumes_ends_sessions_and_routes_tool_input 向 cat 输入服务快捷键并核对业务 PID；TERM::lease_and_cat_echo | 真正 Ctrl-C 交付工具、CLI 取消等待不取消任务、异常退出后用户终端 raw mode 恢复 |
| A35 | CLI 结构化输出与离线；部分覆盖 | E::persisted_output_and_diagnostics；E::persisted_log_pagination_and_retention；各 C 测试解析 JSON | 单／多／空／离线结果的统一 schema 参数化测试，stdout/stderr 分离与断网环境下无外网访问 |
| A36 | 只读执行端拒绝变更；部分覆盖 | E::request_dedupe_and_read_only；SESSION::readonly_session_stays_readonly_on_control_connection_and_activity_caps_lifetime；F::tool_websocket_enforces_session_capability_input_sequence_and_expiry；[authorize](../src/api/auth.rs) | 对所有变更路由、工具 WebSocket 输入和取消逐项发原始只读请求；只读期间恢复继续的断言 |
| A37 | 项目、历史与协议兼容；部分覆盖 | E::start_existing_run_conflict_and_shutdown；E::foreground_run_replaces_stale_discovery_after_lease_is_released；[Client::connect](../src/client/session.rs) | 旧协议／新协议、历史项目入口、启动握手超时及不可连接的分类退出码组合 |
| A38 | 操作等待与只读条件等待；部分覆盖 | E::pause_suppression_and_wait_conditions；多项 `--wait` 测试 | unknown、断线、未纳入服务和客户端中止等待后的操作继续执行，需要直接断言 |
| A39 | 配置移除、更名和改模式；部分覆盖 | E::foreground_config_apply_keeps_pid_and_changes_run；E::detached_config_apply_keeps_daemon_and_new_run；[reconcile](../src/app/lifecycle/reconcile.rs) | 现有 apply 测试主要修改恢复上限，不能据其名称声称覆盖后台保活；须补删除／更名／改模式及旧范围清理 |
| A40 | 存储失败、损坏与容量；部分覆盖 | E::storage_failure_restricts_then_recovers；E::automatic_storage_retry；E::offline_state_repair；I::storage_failure_keeps_fence_and_rolls_back_intent；I::final_result_waits_for_commit_ack_and_storage_failure_is_not_success；I::later_commit_ack_does_not_skip_the_next_writer_revision；I::abandoned_commit_waiter_does_not_prevent_storage_recovery；I::storage_retry_waits_for_an_older_successful_ack_after_a_rejection；M::cleanup_commit_failure_keeps_block_and_does_not_repeat_completed_cleanup；E::state_growth_preserves_stop_headroom_and_rejects_before_storage_failure；STATE::too_large_rejected；C::pty_gate_never_executes_the_declared_tool_without_a_permit | 已覆盖提交故障注入后的终态可见性与清理限制；真实 ENOSPC／inode 满、rename/fsync 每个系统调用失败点及工具受理提交故障仍需专项 |

## A41—A60：生命周期与故障边界

| 编号 | 场景／覆盖状态 | 现有直接证据 | 尚需验证的边界 |
|---|---|---|---|
| A41 | 非存活、僵尸、卡死、未知分离；自动化覆盖 | E::daemon_zombie_blocks_restart_until_reaped；E::simple_script_protocol_and_main_process_metrics；HEALTH::thresholds_and_streaks；HEALTH::unknown_breaks_both_streaks；HEALTH::success_threshold_resets_the_hung_verdict | 业务判据本身由接入方另验；不将 HTTP 响应等价为业务就绪 |
| A42 | 活跃管理权与入口异常；部分覆盖 | E::foreground_run_replaces_stale_discovery_after_lease_is_released；E::arbitrary_root_via_flag_and_env；E::another_root_cannot_bypass_an_occupied_domain_with_missing_discovery；[DomainLease](../src/platform/domain.rs) | 活跃锁＋不可连接 socket、权限不足、启动中无发现记录、残留文件归属异常的故障矩阵 |
| A43 | 空项目、空筛选与极速结果；部分覆盖 | F::empty_project_and_empty_filter_remain_safe_in_a_real_tui：空项目 CLI/真实 PTY、空筛选后按启动不扩围；F::instant_task_results_are_queryable_after_completion_with_real_exit_codes：极速成功/失败完成后再等待仍返回真实结果和退出码；[TUI::terminal_result_arriving_before_first_draw_is_visible_on_the_first_frame](../src/tui/ui/tests.rs)：最终结果先于首次绘制到达，首帧包含任务与成功/失败结果 | 首帧结果使用 Ratatui TestBackend 做确定性断言；尚未在同一次真实 PTY 会话中强制复现后端完成与首次绘制的竞态 |
| A44 | 最小环境与不可写偏好；部分覆盖 | F::real_tui_retains_resumes_ends_sessions_and_routes_tool_input 使用 `XDG_CONFIG_HOME=/dev/null`；CFG::env_file_parsing | 删除 USER、无 shell 初始化、只读 HOME、命令环境不继承未声明变量和错误定位 |
| A45 | 文件晚出现与末尾输出；部分覆盖 | OUT::file_tailer_append_rotate_truncate 从缺失文件开始；OUT::pipe_reader_utf8_split_truncation_partial；TERM::hello_utf8_and_exit_status | 快速退出的实际动作／服务跨持久化与 API 查询取得最后一批输出 |
| A46 | 响应时延、容量与长期回收；部分覆盖 | L::a46_acceptance_and_display_latency；F::real_tui_observation_to_display_meets_one_second_target；I::capacity_pools_are_independent；I::snapshot_budget_is_reserved_at_admission；I::completion_budget_is_reserved_and_released | L 的 display 样本实际是 HTTP 快照耗时；F 才测观测时间至屏幕变化，且只有 2 服务/1 TUI/132×36。还缺慢 WS 读者、约定容量上限和长时间 FD/RSS/线程回收曲线 |
| A47 | 后台启动与无客户端驻留；部分覆盖 | E::start_existing_run_conflict_and_shutdown；F::real_tui_retains_resumes_ends_sessions_and_routes_tool_input | 真正关闭启动终端、启动握手期间异常和只查询未运行项目不触发启动的独立断言 |
| A48 | 前台长运行与极速退出；部分覆盖 | 各 E/C 测试的 sleep 服务验证启动不等待退出；[start_foreground](../src/app/svc/foreground.rs) 记录实际 wait 结果 | 专门使用退出码 0、非零、信号以及 250ms 确认窗口前后退出的命令，核对输出与状态 |
| A49 | 前台自行退出与恢复；部分覆盖 | E::recovery_budget_and_manual_stop_intent；I::recovery_attempt_is_charged_once | 当前主要注入 SIGKILL；须补自然 exit 0／非零和受控停止的对照，断言预算与退出来源 |
| A50 | 两种模式混合依赖与启停；部分覆盖 | E::strict_start_failure_blocks_the_dependent_while_error_does_not 使用 daemon 前置与 foreground 下游；[统一 DAG](../src/app/ops/dag.rs) | 混合组的并发停止／重启、停止优先、强组失败及范围不扩大的组合 |
| A51 | 管理器退出失败保持可连接；部分覆盖 | E::failed_exit_then_recover_management；E::surviving_group_blocks_restart_until_reverified；M::failed_cleanup_blocks_changes_and_explicit_retry_does_not_replay_main；I::exit_success_is_hidden_until_receipt_publication_and_receipt_failure_stays_connected | 声明 cleanup 和回执失败已直接断言仍在线；旧工具跨运行清理不明与强组失败的完整组合仍需专项 |
| A52 | 管理器强制终止后的前台旧实例；部分覆盖 | E::manager_crash_leaves_orphan_restricted；E::surviving_group_blocks_restart_until_reverified | OS 身份暂时无法读取、旧实例组成员残留及重启后核实解除的完整分支 |
| A53 | 前端结束不结束工具；部分覆盖 | F::real_tui_retains_resumes_ends_sessions_and_routes_tool_input；SESSION::lifecycle；[工具生命周期](../src/app/lifecycle/tools.rs) | 前端 idle／max_lifetime 到期而工具仍运行、普通任务继续和仍有效工具重连的同场断言 |
| A54 | 正常退出后的计划启动尊重控制；部分覆盖 | C::planned_start_respects_disabled_recovery_without_charging_enabled_services；P::stopped_paused_disabled_and_recovery_budgets_survive_manager_restart 覆盖停服、暂停、禁恢复、耗尽与后台原 PID 接续 | 计划启动失败后下一次自动恢复才计次仍需专门故障注入 |
| A55 | 人工取消、恢复取消与等待取消；部分覆盖 | I::cancel_prevents_start_and_records_suppression；[finalize/cancel](../src/app/ops/completion.rs) | 取消自动恢复后暂停后续尝试、已运行实例不回滚、仅取消 CLI 等待三者的并列测试 |
| A56 | 任务清理不明保留限制；部分覆盖 | M::failed_cleanup_blocks_changes_and_explicit_retry_does_not_replay_main；M::nested_cleanup_retry_survives_manager_restart_without_replaying_successful_command；E::escaped_descendant_is_reported_not_assumed_clean；C::exclusive_tool_keeps_its_claim_until_it_has_ended；C::escaped_tool_cleanup_reverify_updates_live_state_and_preserves_other_pauses（保留exit7与用户暂停） | 工具超时清理失败和跨用户暂停叠加仍需专项；本轮已直接覆盖逃逸后代清理确认后状态、占用及本任务限制一起释放 |
| A57 | 禁用与仅观察人工操作；自动化覆盖 | F::disabled_manual_controls_keep_recovery_disabled_and_observe_rejects_mutations：禁用服务可人工启停，意外退出不恢复且 used 不变；不声明 start/stop 的仅观察 daemon 从服务启停/重启、维护及独占工具入口均拒绝，查询与 PID 检查仍可用；CFG::observe_daemon_without_mutation_commands_is_valid_but_switching_to_managed_requires_them | 仅观察改为 managed 时缺少 start/stop 按配置错误拒绝，不合成占位命令；执行平台与最终结果以本轮统一记录为准 |
| A58 | 业务变化不关闭前端／工具；部分覆盖 | F::real_tui_retains_resumes_ends_sessions_and_routes_tool_input 证明工具焦点不触发业务；[独立会话注册表](../src/app/sessions.rs) | 业务停止、重启、配置移除时保持前端／工具连接，显示失效目标且不错误认领同名新服务 |
| A59 | 强组停止／启动屏障与独立组；部分覆盖 | E::strong_group_start_failure_and_cancel；M::daemon_force_stop_executes_its_own_steps_after_normal_stop_failure_steps；[run_restart](../src/app/ops/dag.rs) | 强组停止失败与启动失败分别注入；同时证明其他组继续、未运行成员有抑制、已运行成员不回滚 |
| A60 | 放弃未完成退出后新运行接续；部分覆盖 | P::new_run_abandons_failed_exit_and_releases_only_its_suppression：A 已停、B 停止及强停失败，杀管理器后重启；断言 abandoned、保存旧失败、A 计划启动不计次、其他用户暂停保留、B PID 不变 | 还缺同一失败强组里尚未执行停止步骤的目标，以及遗留执行器仍活／身份未知分支 |

## A61—A76：部署、恢复策略与命令契约

| 编号 | 场景／覆盖状态 | 现有直接证据 | 尚需验证的边界 |
|---|---|---|---|
| A61 | 部署域单实例；部分覆盖 | E::arbitrary_root_via_flag_and_env；E::start_existing_run_conflict_and_shutdown；U::cross_uid_discovery_control_conflict_handoff_and_stale_entry_are_enforced；D::tampering_with_lock_contents_cannot_redirect_discovery_or_create_another_manager | Linux 容器内跨 UID 已验；同宿主多个独立容器分别运行、宿主与容器同时运行仍未专项实跑 |
| A62 | 前台 run 与信号退出；部分覆盖 | E::foreground_config_apply_keeps_pid_and_changes_run 验证 PID／启动模式及 SIGTERM 正常清理 | Ctrl-C、真实容器入口／外部托管、关闭全部客户端和退出清理失败后持续可连接 |
| A63 | 重复 start/run 与配置／范围冲突；部分覆盖 | E::start_existing_run_conflict_and_shutdown；E::arbitrary_root_via_flag_and_env | 对原管理器为 run、退出失败状态、范围扩大／缩小／一致三个分支分别断言运行代次和抑制不变 |
| A64 | 配置应用保持启动方式；部分覆盖 | E::foreground_config_apply_keeps_pid_and_changes_run；E::detached_config_apply_keeps_daemon_and_new_run；E::executable_local_deployment_root | 新运行启动失败、旧范围清理失败、handoff 中断及明确前台中断预览；后台保活不能仅凭测试名称推断 |
| A65 | 附加身份矛盾与不可核实；部分覆盖 | E::pidfile_identity_evidence_confirms_absence_only_on_conflict；[inspection::evidence_matching_rules / conflicting_evidence_proves_absence_but_unreadable_evidence_does_not](../src/app/svc/inspection.rs) | 真实 PID 复用、读取权限失败与声明身份的僵尸实例组合；当前测试主要构造证据矛盾 |
| A66 | 稳定窗口重置；部分覆盖 | E::stable_window_resets_budget_and_records_its_source；E::stable_window_disabled_keeps_explicit_reset_only；CFG::recovery_stable_window_and_backoff_decode_strictly | 管理器接管已长期存活后台实例立即满足窗口、窗口之前反复退出及重置与恢复并发 |
| A67 | 有限退避与人工介入；部分覆盖 | E::backoff_schedules_fast_then_slow_intervals；CFG::recovery_defaults_keep_fixed_interval；E::recovery_budget_and_manual_stop_intent | 已排定 next_allowed_ms 后人工启动／重启不改时间、耗尽与长短间隔同场组合 |
| A68 | 命令获得来源与恢复计次；部分覆盖 | E::declared_actions_receive_operation_source_and_used_attempts；M::maintenance_before_failure_skips_main_and_runs_its_failure_and_cleanup；M::manager_exit_runs_foreground_stop_steps_with_the_exit_context | 已覆盖 manual/recovery/exit 与维护；还需 planned_start、无法获取及业务环境／日志隔离哨兵 |
| A69 | 退出后台范围展开，部分覆盖 | E::shutdown_scope_expands_groups_and_rejects_bad_ones、E::builtin_all_limits_reload_and_shutdown_to_included_daemons、[scope_tests](../src/app/lifecycle/shutdown.rs) | 提交前展示内容与实际停止清单完全一致、展开后范围变化拒绝、组内停止失败不整体成功 |
| A70 | 管理器诊断日志有界；部分覆盖 | E::manager_diagnostic_log_rotates_with_a_marker_and_stays_bounded；[diag::rotates_and_keeps_bounded_copies / read_tail_follows_rotation_and_reports_truncation](../src/output/diag.rs) | 权限／磁盘满导致轮转失败仍持续管理、多客户端各自历史与长时间容量上限 |
| A71 | 存活与命令失败三种裁决；部分覆盖 | E::start_command_failure_with_a_live_instance_follows_the_declared_policy；E::strict_start_failure_blocks_the_dependent_while_error_does_not | 三种策略分别乘以身份未知／僵尸／未出现，逐项断言不放行及原始退出码保留 |
| A72 | 操作占用时跳过卡死巡检；部分覆盖 | E::a_hang_check_does_not_judge_a_target_that_is_busy；[spawn_watchers](../src/app/observe.rs) | 现有测试偏重停止窗口；重启、工具占用与检查容量竞争下 streak／confirmed_hung 不变也需直接断言 |
| A73 | 检查判定、dw 处置与恢复确认；部分覆盖 | E::hang_check_triggers_restart_when_enabled；C::hang_recovery_waits_for_health_and_reports_persistent_hang_as_failure；[confirm_hang_recovery](../src/app/observe.rs) | 检查脚本告警／诊断调用次数、重启过程不重复处置、检查自身错误停止实例后结果被降为未知 |
| A74 | 维护任务运行时目标与失败策略；自动化覆盖 | P::ordered_runtime_tasks_stop_or_continue_after_failure_and_claim_every_target 明确注入首目标失败，验证 skipped／continue_on_failure、全目标占用和顺序；E::runtime_targets_run_once_per_target_and_report_independently 验证缺目标拒绝；E::static_targets_and_runtime_targets_are_mutually_exclusive；C::runtime_task_preview_preserves_order_and_different_params_do_not_merge | 当前证明冻结范围内的控制冲突与逐目标输出；更复杂业务脚本自身行为不属于通用验收 |
| A75 | 命令自身四阶段与一层展开；部分覆盖 | E::command_level_steps_follow_their_own_command；E::steps_on_a_read_only_command_are_refused；I::failing_prepare_keeps_cleanup_and_original_error；M 四项命令契约测试 | 显式旧服务级字段拒绝、所有主命令类别的成功／失败后步骤、嵌套步骤只展开一层的计数应逐项断言 |
| A76 | 调用／声明顺序与去重；部分覆盖 | P::ordered_runtime_tasks_stop_or_continue_after_failure_and_claim_every_target 断言声明乱序的状态输出、混合分组 plan 和操作记录；CFG::selection_preserves_group_and_call_site_order；E::group_phases_serialise_groups_and_keep_members_parallel | 单项已覆盖顺序和并行；仍可补“混合组乱序传入＋真实依赖”的同场对照，并核验旧冻结候选兼容 |

## 优先补充的专项

1. 已补混合项目控制状态跨重启；继续补长退避时间跨重启、多个控制叠加解除，以及计划启动失败后的计次（A06/A08/A54）。
2. 已补“退出一半失败→管理器异常结束→新一次运行”；继续覆盖尚未执行的强组停止步骤与遗留执行器身份未知（A60）。
3. 已补维护首目标失败、继续处理和执行期间全范围冲突；继续验收工具逃逸后代导致清理不明、核实后同步释放状态与占用（A56）。
4. 真实两名用户、宿主机加两个独立容器、Linux 目标版本、SSH 断线和中文窗口变化分别留运行记录（A12/A32/A61/A62）。
5. 约定负载与持续时间，记录受理、观测到真实屏幕两个独立指标，以及 FD、线程／任务数、RSS、磁盘占用的时间序列（A46）。

本表不将上述缺口默认解释为实现缺陷；缺少测试证据与已确认行为不符合 PRD 是不同结论。新测试加入后，应更新具体函数和直接断言范围，再调整覆盖状态。
