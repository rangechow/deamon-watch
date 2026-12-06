# deamon-watch 技术设计 v0.2 整体审阅

日期：2026-12-04  
需求基线：[PRD 1.2 冻结快照](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/PRD-v1.2.md)  
审阅对象：[技术设计 v0.2 冻结快照](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md)  
修订结果：[技术设计 v0.3 冻结快照](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.3.md)

本文件保留当次审阅结论。后续 v0.4 已改用本地状态文件并补齐业务脚本协议，v0.5 按 PRD 1.3 补齐机器/容器单实例与 start/run。当前方案见 [技术设计](/Users/zhouyuan/Develop/github/deamon-watch/docs/TECHNICAL-DESIGN.md) 与 [脚本协议](/Users/zhouyuan/Develop/github/deamon-watch/docs/SCRIPT-PROTOCOL.md)；以下存储选型只反映 v0.3 历史状态。

## 审阅结论

v0.2 已覆盖 14 个功能域和 A01—A60，没有发现需要增加首版功能域或重新确认产品范围的问题。但若直接进入实现，异步提交、项目锁、配置交接、任务失效及终端数据通道仍有可能违背已确认需求的缺口。

本轮将可由 PRD 推导的规则直接修订到 v0.3，并把 Rust 选型从库名称进一步落实为模块依赖、类型边界、资源所有者、消息类别和监督退出。下面的 P1/P2 是设计修订优先级，不代表已经在软件中复现了缺陷：本项目尚未实现，本轮没有编写代码、构建工程、执行应用或运行功能测试。

## 需求一致性审阅

| 编号 | 优先级与问题 | v0.2 场景与证据 | v0.3 修订与验收关联 |
|---|---|---|---|
| R01 | P1：停止优先在异步提交窗口不完整 | start 写入在途，stop 已到协调器但未落盘；旧 CommitAck 可能重新发布旧候选并启动。[原 §3.2](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:104)、[§6.2](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:299) | mutation_seq/预期版本、即时执行栅栏、回执不覆盖新意图，gate 再校验；保存失败保留阻断并报告未持久受理。见 §6.2；A04、A11、A24、A40、A59。 |
| R02 | P1：项目权威锁位置矛盾 | §6.1 放在运行目录，§10.1 放在稳定状态目录；运行目录清理可能破坏唯一管理权。[原 §6.1](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:287)、[§10.1](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:469) | 统一 state/project.lock，inode 稳定且不得随入口清理；发现记录只用于定位。见 §6.1、§10.1；A15、A42、A47。 |
| R03 | P1：配置应用缺少跨旧管理器退出的执行所有者 | CLI 断线后谁启动后继、是否重读已变化的配置文件均未明确；旧 manager 结束后无法继续本身任务。[原 §5.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:244) | 持久 ConfigApplyOperation、冻结候选、有限 detached 交接执行器及运行身份回执；旧退出失败不启动后继，不引入第二个长期管理器。见 §4、§5.3；A12、A39、A51。 |
| R04 | P2：退出派生的强组抑制来源不明确 | ExitOperation 内部组失败若留下独立 group_failure，新运行即使放弃退出也可能无法计划启动。[原 §8.2](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:406)、[§10.4](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:495) | 控制抑制绑定 root_operation_id，放弃退出解除同根派生控制；其他用户操作来源及实际 SafetyBlock 保留。见 §4、§8.3、§10.3—10.4；A54、A56、A59、A60。 |
| R05 | P2：统一准入可能把暂停恢复扩大为禁止人工操作 | 统一检查“抑制/预算”未明确按人工、自动和计划来源分流。[原 §8.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:425) | 明确准入矩阵：暂停/恢复关闭/预算耗尽不阻止人工启停；observe、身份未知及实际冲突仍限制相应操作。见 §8.3；A06、A08、A55、A57。 |
| R06 | P2：restart 与 hooks 缺少防重复展开规则 | 拆成公开 stop+start 会重复外层准备/清理；专用 restart 可能被再次包 stop。[原步骤声明](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:242)、[后台适配器](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:370) | 根操作按目标分配唯一声明步骤，内部阶段不递归公开操作；取消只保留必要清理，未知不重放。见 §5.2；F05、A10、A20、A27、A56。 |
| R15 | P2：服务移除后重用 ID 的状态归属需明确 | 原来只规定 stable service_id，未把一次服务登记与同名重建分开。[原对象表](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:122) | 增加 service_uid，显示更名保留，解除后同名重建不自动继承旧暂停/预算；不同业务替换使用新身份。见 §4、§5.2；A18、A39。 |

其余已确认语义继续保留：前后台混合管理、首次接入立即启动、有限恢复、业务卡死默认观察、无 ready 条件、不扩大依赖范围、强组只约束当前联合操作、前端结束不取消已受理任务、正常退出保留后台、A60 新运行仅放弃旧退出及其自身限制。没有为 Rust 调整这些产品规则。

## 架构与 Rust 适配审阅

| 编号 | 优先级与问题 | v0.2 场景与证据 | v0.3 修订与验证 |
|---|---|---|---|
| R07 | P2：模块职责存在，但依赖与类型边界不足 | 只列模块及 Tokio 单写任务，仍可能照搬 PC 共享控制对象。[原 §3.1](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:85) | 单 Cargo package 内分 domain/application/ports/adapters/protocol/client/UI；领域不依赖 IO 框架，固定 Driver 用 enum，ID/许可用 newtype，trait 只用于窄边界。见 §3.1。 |
| R08 | P1：任务失效与关键消息没有完整监督规则 | coordinator/store/executor panic 或通道关闭后，可能继续提供旧快照、丢失完成事件或提前释放占用。[原 §3.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:114) | supervisor 持有任务登记及退出结果；区分可靠完成、一次等待、最新快照和可丢输出通道；关键失效停止派发，取消域分离，部分 IO 进度持久留在所属任务。见 §3.4；A15、A24、A40、A46、A51、A56。 |
| R09 | P2：runner 与 Child 的物理所有权未明确 | runner 再 spawn 会让“manager 唯一等待者”与真实父进程不一致。[原 §6.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:309) | 最小同步 gate runner 获准后 exec 替换自身，manager 保持直接 Child/PTY Child 所有权；FD/CLOEXEC 和 exec 失败握手明确，放行不等于执行成功。见 §6.3；A11、A27、A48、A52。 |

PC 本地基线仍为 `190d0262d156e3727206cbacce38c03adf409450`。其 [ProjectRunner](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:45) 提供行为参考，但共享映射及局部锁不原样转成 Rust 全局互斥对象。

本轮补查了 PC 的 Rust client：[lib.rs](/Users/zhouyuan/Develop/github/process-compose/crates/client/src/lib.rs:10) 嵌入原服务协议，其 [生成器](/Users/zhouyuan/Develop/github/process-compose/crates/client/src/lib.rs:42) 排除 101 升级接口；[命令包装](/Users/zhouyuan/Develop/github/process-compose/crates/client/src/cli/exec.rs:13) 调用外部 PC 二进制。可以借鉴协议与客户端分层，不能据此认为已有 Rust 管理核心或可直接复用的工具重连实现。

Rust 机制依据：资源专属任务与有界消息参照 [Tokio channels](https://tokio.rs/tokio/tutorial/channels)，IO 进度按 [select 取消安全](https://docs.rs/tokio/latest/tokio/macro.select.html#cancellation-safety) 设计，监督不依赖 [JoinSet 的析构](https://docs.rs/tokio/latest/tokio/task/struct.JoinSet.html) 完成业务清理，gate 进程替换遵守 [Unix CommandExt](https://doc.rust-lang.org/std/os/unix/process/trait.CommandExt.html)。这些是约束依据，不是已验证实现。

## 协议、终端与容量审阅

| 编号 | 优先级与问题 | v0.2 场景与证据 | v0.3 修订与验收关联 |
|---|---|---|---|
| R10 | P2：正常退出可能只给等待方留下 EOF | 终态提交后关闭入口，CLI 尚未来得及查询就断线。[原 §10.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:485)、[§11.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:579) | 预登记等待、持久脱敏 ExitReceipt、有界排空；回执与旧进程结束分别核实，断线不当成功，不要求客户端打开私有数据库。见 §10.3、§11.3；A16、A38、A43、A51。 |
| R11 | P1：PTY 解析前丢弃会使权威屏幕失真 | 原始 ANSI 字节若套用普通日志队列丢弃，完整快照也无法修复；敏感重连还缺少来源追踪。[原 §12.2—12.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:606)、[§13.2](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:646) | 先连续解析再淘汰历史/增量；原始流损坏明确终端失步；快照与订阅原子衔接，敏感订阅按连接起点与内容来源投影，旧屏幕不借刷新泄漏。见 §12.2—12.3、§13.2；A13、A14、A30、A32、A33、F08。 |
| R12 | P2：输入撤销与阻塞写入存在时间差 | 旧输入已经通过检查并在系统调用中阻塞，撤销租约后仍可能继续写入。[原 §12.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:616) | 唯一 PtyWriter、分段偏移、撤销屏障及完成确认；逻辑撤销后拒绝新输入，在途未清理不交接租约、不释放任务影响。见 §12.3；A14、A33、A53、A56。 |
| R13 | P2：只限单队列不能限制全部连接与历史副本 | 多个慢历史读取固定/复制大量页；Gap 若放入满数据队列也会丢失。[原 §13.1—13.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:638) | 全局连接、握手、订阅、页引用和字节额度；历史采用受限游标，Gap 独立累计并预留控制位置。见 §13.1、§13.3；A13、A30、A46。 |
| R14 | P2：会话恢复及连接池可能绕过主动只读 | session 仅持 ID，未保存创建者；只读可能复用控制池或从旧控制上下文恢复能力。[原会话对象](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:136)、[§14](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/TECHNICAL-DESIGN-v0.2.md:665) | principal/project/run 校验，当前连接与原会话能力取交集，SDK 按项目/运行/入口/能力隔离连接池。见 §4、§14；A36、A37、F09/F12。 |

## 需要确认与实施前验证

**本轮没有必须再次向用户确认的产品需求。** 上述规则均为已确认需求的实现约束，已写入 v0.3。首版仍采用 Rust，Python/shell 接入方式不变，也不新增远程控制、工作流编排或业务就绪判断。

下面四类属于进入实现后的技术验证门槛，尚不能仅靠文档宣告成立；不需要现在修改产品范围或要求用户选择技术细节。

| 验证门槛 | 必须证明的内容 | 失败时的处理 |
|---|---|---|
| Unix 身份与 gate | macOS/Linux 上 exec 身份延续、唯一等待者、进程组、FD 不泄漏；PID 复用不会误处置 | 调整平台适配，不放宽身份确认与不重复启动要求 |
| 提交与接续 | stop 与 CommitAck 交错、预算预留、退出根抑制、配置交接、SQLite 故障及回执一致 | 修正协议和状态归约，保留未知，不自动重放外部副作用 |
| 终端与敏感输出 | PTY 可中断读写、主/备用屏与中文、解析连续性、每订阅来源投影、输入撤销屏障 | 补适配层或换候选组件，不能静默关闭首版已承诺功能 |
| 容量与故障隔离 | 慢读者/慢任务、完成通道和快照总额度、无客户端运行下仍满足约定两项 1 秒目标 | 调整资源模型及实现，按真实负载重新验证，不能只以“Rust 更快”作为通过依据 |

实际服务命令、卡死判据、解释器环境、支持的 OS 版本及容量负载，继续按 PRD 的“接入与验收准备信息”填写。它们不构成未确认的首版范围。

## 本轮验证边界

- 核对功能域、验收编号及新增修订对应场景；编号完整不替代语义审阅。
- 校验 Markdown 内的本地文件引用、示例 YAML/JSON 语法和代码围栏；没有执行示例脚本。
- 保留 v0.2 原稿供比对，PRD 1.2 与 PC 源码保持不变。
- 仅完成设计修订与静态检查，不将并发、平台、PTY、性能或故障注入计划写成已通过测试。
