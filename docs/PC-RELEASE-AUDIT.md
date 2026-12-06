# process-compose 全版本发布审阅

查阅日期：2026-12-03（Asia/Shanghai）  
用途：为 [dw PRD 0.3](/Users/zhouyuan/Develop/github/deamon-watch/docs/archive/PRD-v0.3.md) 筛选可借鉴的特性、必须防止的故障，以及应保持独立的产品语义。能力与源码映射另见 [PC 对照依据](/Users/zhouyuan/Develop/github/deamon-watch/docs/PC-REFERENCE.md)。

需求已更新为 [当前 PRD](/Users/zhouyuan/Develop/github/deamon-watch/docs/PRD.md)（2026-12-04），首版加入前台进程托管并明确长期驻留管理器；正常退出管理器停止前台服务、保留后台服务，退出客户端不影响管理。本审阅保留截至 2026-12-03 的发布研究及 0.3 版映射，下方排除前台托管等旧取舍不覆盖当前 PRD。

## 覆盖范围与核验方法

这次逐条阅读了 GitHub 当前全部 **73 条公开 Release**：70 条非预发布、3 条预发布，范围 **v0.4.2—v1.124.0**，公开时间跨度为北京时间 **2022-04-06—2026-10-27**。同时读取远程全部 **79 个 tag**，与本地 tag 名称及对象逐一比对；73 个 Release 的 tag 均在其中，另外 6 个只有 tag，单列提交线索。

| 核验项 | 结果与边界 |
|---|---|
| Release 列表 | [API 第 1 页](https://api.github.com/repos/F1bonacc1/process-compose/releases?per_page=100&page=1) HTTP 200，73 条、73 个唯一 id，没有后续分页 Link；[第 2 页](https://api.github.com/repos/F1bonacc1/process-compose/releases?per_page=100&page=2) HTTP 200，空数组 |
| 正文 | 73 条均有正文；依赖维护或信息很少的版本保留在索引，不为了凑功能而扩大解释 |
| 预发布 | v0.4.2、v0.5.2、v0.55.0，单独标识，不算作正式发布承诺 |
| tag 交叉核对 | `git ls-remote --tags origin`，去除 annotated tag 的 `^{}` 解引用行后 79 个；本地同样 79 个，名称与 tag 对象一致。未修改或 fetch 参考仓库 |
| 源码基线 | 本地非 shallow 仓库，HEAD `190d0262d156e3727206cbacce38c03adf409450`（2026-11-18），晚于最新公开 Release；当前静态审阅以此为准 |
| 日期规则 | 下方索引使用 API `published_at` 转北京时间；不使用 tagger/commit 时间冒充发布时间，正文日期可能与公开日期不同 |
| 可复核清单 | [版本清单与摘要](/Users/zhouyuan/Develop/github/deamon-watch/docs/research/pc-release-inventory.json)：记录 Release id、URL、发布时间、更新时间、正文 SHA-256、逐版筛选结论、tag 对象及覆盖核验信息 |

“全部”指本次查询时公开可见的 Release 和远程 tag，不包含未公开草稿、已删除记录或每个未打 tag 的提交。GitHub tags API 曾返回限流，随后通过只读 Git refs 完成了 tag 核验。版本号有跳跃不代表遗漏；项目的[发布工作流](/Users/zhouyuan/Develop/github/process-compose/.agent/workflows/generate-release-notes.md:27)说明 minor 会随新增功能数量递增。当前 [release-notes.md](/Users/zhouyuan/Develop/github/process-compose/docs/release-notes.md:3) 只有 2026 年十个版本和 Unreleased，单读这个文件无法完成全历史审阅。

## 值得进入 dw 的特性

筛选原则是：优先提取用户操作、状态解释和失败处理的要求；不照搬 PC 的字段、默认策略或所有能力。下方“首版”沿用 PRD 0.3 的历史建议范围；当时已确认后台脚本接管、TUI 与 CLI，后续确认和扩展以当前 PRD 为准。

| 能力主题 | 关键演进依据 | 对 dw 的取舍 |
|---|---|---|
| 后台服务、探针与依赖 | [v0.15.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.15.0) daemon、HTTP/exec 探针；[v0.16.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.16.0) 健康依赖；[v1.63.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.63.0) 项目就绪等待 | **首版 F02/F03/F07**。命令完成、真实存活、就绪、健康分开；项目等待有明确目标和时限。后台身份仍由接入能力确认 |
| TUI 和管理器分离 | [v0.20.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.20.0) 客户端；[v0.51.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.51.0) attach TUI；[v1.24.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.24.0) 后台运行 | **首版 F06/F10/F13**。退出界面、断开会话、停止管理器和停止业务分别定义 |
| 人工控制与退出策略 | [v1.0.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.0.0) 逆依赖关闭、人工停止修复；[v1.18.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.18.0) 全停后保留项目、逐目标停止结果 | **首版 F04/F05/F10**。停服意图持续有效，有限恢复预算，停止确认后再推进依赖链 |
| 配置组合、校验和环境 | [v0.40.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.40.0) 多文件；[v0.75.1](https://github.com/F1bonacc1/process-compose/releases/tag/v0.75.1) 变量/模板/严格校验；[v1.64.1](https://github.com/F1bonacc1/process-compose/releases/tag/v1.64.1) dry-run | **首版 F01**。显式来源、无副作用校验、真实生效配置、缺省与显式空值区分；模板不扩展为任意求值平台 |
| 日志阅读与故障定位 | [v0.10.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.10.0) 折行/跟随/缓冲；[v0.45.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.45.0) 搜索；[v1.46.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.46.0) 多进程日志 | **首版 F08** 提供单服务、动作和事件视图；聚合和高级检索后置，保留有界、丢弃可见 |
| 分组和目标范围 | [v0.51.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.51.0) namespace；[v1.90.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.90.0) 分组控制；[v1.122.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.122.0) 多分组 | **首版 F11**。多组并集去重、配置成员可见；筛选不改变依赖或意图 |
| 可用的终端会话 | [v0.88.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.88.0) 仅输出 PTY；[v1.85.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.85.0) 交互；[v1.116.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.116.0) 按键与输出排空 | **首版 F09** 只接管 dw 创建的管理会话；输入归属、断开重连、输出排空、退出清理必须一起交付，不承诺任意业务 stdin |
| 基础可用性和最小环境 | [v0.65.1](https://github.com/F1bonacc1/process-compose/releases/tag/v0.65.1) 无 USER/缺失日志目录；[v1.5.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.5.0) 不可变环境；[v1.75.1](https://github.com/F1bonacc1/process-compose/releases/tag/v1.75.1) 非 TTY 错误处理 | **首版非功能要求**。客户端查看不依赖偏好目录可写；管理器的必要持久状态仍要求可靠保存 |
| 结构化接口与连接就绪 | [v1.5.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.5.0) JSON；[v1.100.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.100.0) 后台控制入口就绪等待；[v1.124.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.124.0) 输出类型修正 | **首版 F07/F13**。类型稳定、返回码真实、数据与提示分流；控制入口就绪不等于业务就绪 |
| 观测增强 | [v1.63.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.63.0) 递归资源；[v1.87.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.87.0) 依赖图；[v1.110.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.110.0) 推送/关键链/活动提醒 | **基础依赖诊断首版；指标、推送和高级分析后置**。活动不等于健康，采样不能拖慢控制，后台资源必须归属真实实例 |
| 个人操作效率 | [v0.29.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.29.0) 复制；[v1.0.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.0.0) 主题；[v1.110.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.110.0) 命令面板 | **基础帮助/焦点/排序首版；定制与复制后置**。优先保证目标稳定和错误可见 |
| 扩展自动化与控制入口 | [v1.87.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.87.0) 定时任务；[v1.94.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.94.0) MCP/token；[v1.122.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.122.0) 文件触发 | **有需求再独立立项**。定时、文件变化和崩溃恢复有不同意图与计数语义；远程入口不能自动继承本地信任 |

前台业务托管、副本扩缩容、任意 PID 信号和 sudo 提权不进入当前定位。业务特殊命令通过配置声明接入，不引入 NRC 名称、目录或协议。

## 历史已修复问题：转成验收，不当成当前缺陷

下表的“修复”表示发布说明明确记载了相应修正，不表示本次重新执行并证明所有场景已无缺陷。多个版本出现同一类问题，只能说明该领域应长期回归；除说明明确指出的回归外，不能推定是同一个 bug 复发。

| 问题族 | 具体版本证据 | dw 应保留的验收 |
|---|---|---|
| 人工停止被恢复覆盖 | [v1.0.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.0.0) 人工停止仍自动重启；[v1.40.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.40.0) 重启等待中 stop 被忽略；[v1.122.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.122.0) 等待依赖时停止/重启产生孤儿实例 | A04/A11/A24：在各等待阶段施加停止，旧动作不得迟到执行；并发提交不产生双实例 |
| 就绪、健康与依赖混淆 | [v1.76.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.76.0) 修复失败探针触发重启；[v1.76.1](https://github.com/F1bonacc1/process-compose/releases/tag/v1.76.1) 明确修复前一版引入的 readiness 健康状态回归；[v1.124.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.124.0) 临时未就绪被误判失败 | A09/A23/A41：存活、就绪、健康、未知分别验证，阈值实际生效，不互相冒充 |
| 退出与短生命周期竞态 | [v0.40.1](https://github.com/F1bonacc1/process-compose/releases/tag/v0.40.1) SIGTERM 后不等待；[v1.27.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.27.0) 短项目 TUI 挂起；[v1.46.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.46.0) 空配置/跳过依赖退出；[v1.122.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.122.0) 重启误触项目结束 | A16/A25/A28/A43：空项目和瞬间动作仍可结束并留结果，业务重启空档不关闭管理器 |
| 历史与实时日志丢失 | [v0.8.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.8.0) 快速退出丢日志；[v1.78.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.78.0) 分页；[v1.124.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.124.0) 超过 256 行回放、订阅交界重复/遗漏、多来源提前结束 | A13/A30/A45：编号日志校验边界、跨批次回放和末尾输出；可见丢弃与无声丢失区分 |
| 输出背压与文本损坏 | [v0.81.4](https://github.com/F1bonacc1/process-compose/releases/tag/v0.81.4) 超长行停滞；[v1.116.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.116.0) 日志 WebSocket 死锁、未聚焦 PTY 堵塞；[v1.120.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.120.0) 方括号被误解析 | A13/A31/A33：慢客户端不拖住服务，后台持续有界排空，原始文本不吞字 |
| TUI 焦点与目标不稳定 | [v1.24.2](https://github.com/F1bonacc1/process-compose/releases/tag/v1.24.2) 快捷键冲突；[v1.103.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.103.0) 焦点帮助；[v1.124.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.124.0) 宽字符及排序后选中对象跳变 | A29/A32/A34：操作依据稳定服务身份，终端输入不误触业务控制，中文与窗口变化可用 |
| 配置覆盖与隐式环境 | [v1.63.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.63.0) 新增 is_disabled 解决 false 覆盖；[v1.78.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.78.0) 环境优先级；[v1.124.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.124.0) 含等号环境值丢失 | A17/A18/A19：显式值、清空、字面文本与来源可验证。不能笼统声称 PC 仍无法覆盖为 false |
| 热更新扩大操作或意外重启 | [v1.34.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.34.0) 禁用项被启动/解析失败退出；[v1.122.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.122.0) 未选进程被拉起；[v1.124.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.124.0) 无变化也重启、调度重载失效 | A39 保留选择与意图；热更新后置，未来必须增加无变化、非法变更和调度迁移验收 |
| 诊断日志被客户端破坏 | [v0.43.1](https://github.com/F1bonacc1/process-compose/releases/tag/v0.43.1) 已分离客户端日志；[v1.122.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.122.0) 默认路径隔离；[v1.124.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.124.0) 自定义路径隔离 | A35：高频查询和重连都不截断管理器日志；默认与自定义路径均验收 |
| 观测使界面变慢 | [v1.63.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.63.0) 递归资源采集；[v1.64.1](https://github.com/F1bonacc1/process-compose/releases/tag/v1.64.1) 明确修复性能回退并分离刷新；[v1.73.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.73.0) 低开销默认；[v1.110.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.110.0) CPU 采样调整 | 指标后置；未来独立采样预算、慢采集降级；首版 A46 覆盖检查/日志/会话组合负载 |
| 本地入口被破坏或未就绪 | [v1.24.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.24.0) 删除已占用 socket；[v1.100.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.100.0) 后台入口未就绪即返回 | A37/A42：区分活跃、残留和权限不足，不抢占有效入口，启动等待有时限 |
| 配置与接口的兼容变化 | [v0.21.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.21.0) on-failure 更名；[v1.18.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.18.0) stop 返回 list→map；[v1.110.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.110.0) API 字段大小写；[v1.124.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.124.0) namespace 固定数组 | A35/A37：单个、多个、空值类型一致，版本可识别，升级说明包含迁移，不盲信同一 major 内绝对兼容 |
| 多次使用后的资源泄漏 | [v0.6.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.6.0) 日志文件未关闭；[v0.21.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.21.0) 结束后探针继续；[v0.77.4](https://github.com/F1bonacc1/process-compose/releases/tag/v0.77.4) 探针 goroutine 泄漏 | A26/A46：旧任务清理、反复取消与重新接入、句柄和内存有界；不等于停服后永久禁用观察 |
| 网络监听器的信任边界缺失 | [官方 GHSA-5gm3-9crp-6g3v](https://github.com/F1bonacc1/process-compose/security/advisories/GHSA-5gm3-9crp-6g3v) 标注受影响版本 ≤1.116.0、修复版本 1.120.0；开启 MCP SSE 时存在浏览器 DNS rebinding 风险，REST 的 token 校验并未自动保护独立 MCP 监听器 | 已发布修复，不称当前漏洞；dw 首版不默认开放网络控制，未来每个传输入口独立验证认证、授权及来源 |

## 对 PRD 的实际调整

本次没有因发布版本增多而增加功能域。保留 **14 个功能域、8 个待确认决策**，将验收由 40 项增至 **46 项**：

- 新增 A41—A46：检查类别与连续成功阈值、连接入口占用、空项目/极速动作、最小环境、迟到日志与末尾输出、反复操作的资源回收。
- 补强 A10/A11/A17/A37：单服务 TUI 错误直接可见；并发启动只执行一次；未知字段和未实现参数不能默默忽略；管理器启动有截止时间。
- 明确指标的采样与界面刷新分离，远程传输入口各自验证信任；这些仍属后续能力的约束。
- 修正参考含义：PC 的 read-only 与 dw 控制授权不是同一能力；is_disabled 的历史补丁已存在；namespace 依赖裁剪是有意设计而非未修缺陷。

迟到业务日志跟随、控制授权只读、本地实例发现和持久停服意图来自 dw 使用场景的需求推导；不宣称 PC 已实现同样的保证。

## 当前源码的风险与契约差异

本节基于本地 PC 提交 `190d026`（含 v1.124.0 之后的提交），只做源码与测试静态审查，**未运行复现，也未验证已发布二进制**。下表区分有意的产品语义、静态可见的契约缺口和仍需复现的并发推断；不能据此把历史已修问题说成当前仍存在。dw 的 F/A 编号对应当前 PRD，要求仍按该文档的建议范围确认。

| 编号／分类 | 触发条件与当前判断 | 源码依据 | dw 要求与验收 |
|---|---|---|---|
| R01 连续成功阈值：已声明的未实现能力与误用风险 | 配置 `success_threshold > 1`。官方仓库文档明确标注该值只是未来实现的占位；当前运行代码也未发现消费它，检查为 `ok` 就进入成功回调并设置 Ready。不能把配置可加载当成阈值已生效，也不把已披露的限制包装成新发现漏洞。 | [官方文档限制](/Users/zhouyuan/Develop/github/process-compose/www/docs/health.md:73)、[阈值字段](/Users/zhouyuan/Develop/github/process-compose/src/health/probe.go:18)、[完成回调及检查库配置](/Users/zhouyuan/Develop/github/process-compose/src/health/health_checks.go:93)、[Ready 更新](/Users/zhouyuan/Develop/github/process-compose/src/app/process.go:1164) | F03、A41：阈值为 3 时单次成功不通过；失败或未知打断计数，之后连续 3 次才通过。显示状态、依赖放行与恢复判定均遵守同一约定；未实现参数拒绝加载。 |
| R02 `--read-only`：设计差异，不作漏洞判断 | 需要的是“不能执行启停”的观察权限。当前 flag 的实际作用是抑制 PC home 创建和 TUI 偏好保存；启停快捷键仍调用项目操作，控制 API 也没有依据该 flag 区分读写权限。它不能作为 dw 只读控制权限的实现依据，亦不应因名称差异直接定性为安全漏洞。 | [目录创建条件](/Users/zhouyuan/Develop/github/process-compose/src/cmd/project_runner.go:98)、[不保存 TUI 偏好](/Users/zhouyuan/Develop/github/process-compose/src/tui/view.go:599)、[启停快捷键](/Users/zhouyuan/Develop/github/process-compose/src/tui/view.go:306)、[API 鉴权与变更路由](/Users/zhouyuan/Develop/github/process-compose/src/api/routes.go:46) | F12、A36：在请求执行处落实读取／控制能力，不能只隐藏按钮。F06/F07、A44 另行覆盖不可写偏好目录下的客户端可用性；两种“只读”不混为一谈。 |
| R03 配置覆盖：设计差异，已有布尔替代能力 | 必须分别讨论布尔值覆盖与列表清空，详见下方 R03a/R03b。`disabled` 原字段的 false 合并行为仍有限制，但 `is_disabled` 已能解决这个具体场景，不能概括成“PC 无法覆盖 false／无法启用服务”。列表清空是另一项契约，不能用布尔替代字段是否存在来判断。 | [原布尔合并测试](/Users/zhouyuan/Develop/github/process-compose/src/loader/merger_test.go:568)、[is_disabled 转换](/Users/zhouyuan/Develop/github/process-compose/src/loader/mutators.go:264)、[列表合并规则](/Users/zhouyuan/Develop/github/process-compose/src/loader/merger.go:16) | F01、A18：dw 直接区分缺省与合法的显式 false、0、空字符串、空列表；同时验证覆盖来源与重复加载的一致性，不要求复刻 PC 的字段替代方案。 |
| R04 按 namespace 裁剪依赖：有意的设计差异 | 只选择部分 namespace 时，PC 删除被排除服务及剩余服务指向它们的依赖，让选中服务能够启动。这是明确实现和测试的行为，不是当前未修 bug。 | [裁剪实现与说明](/Users/zhouyuan/Develop/github/process-compose/src/admitter/admitter.go:12)、[对应测试](/Users/zhouyuan/Develop/github/process-compose/src/app/namespace_filter_test.go:35)、[v1.120.0 发布记录](/Users/zhouyuan/Develop/github/process-compose/docs/release-notes.md:58) | F02/F11、A22：dw 保留范围外依赖检查；不通过筛选删除业务前置条件，需要启动范围外服务时明确扩大目标集。 |
| R05 后台 daemon 协议：设计局限与静态风险 | `is_daemon` 以启动命令成功码进入 launched 等待，保存的 PID 来自启动命令；自定义停止命令结束时通知 daemon stopped，此处没有再次确认真实后台业务退出。脚本返回成功但业务未启动／未停止，或缺少合适观测时，不能获得 dw 所要求的业务状态保证。**指标方面当前已主动返回不可用值，不能把历史 daemon CPU/RAM 汇总问题说成仍未修复。** | [daemon launched 条件](/Users/zhouyuan/Develop/github/process-compose/src/app/daemon.go:27)、[启动命令 PID](/Users/zhouyuan/Develop/github/process-compose/src/app/process.go:170)、[自定义停止命令](/Users/zhouyuan/Develop/github/process-compose/src/app/process.go:616)、[daemon 指标不可用](/Users/zhouyuan/Develop/github/process-compose/src/app/process.go:818) | F02/F05、A02/A20：动作返回码与业务观测分别展示，确认真实运行、停止和就绪后才报告相应结果。资源与端口观察继续后置，仅归属于已确认业务实例。 |
| R06 普通 Start 的并发窗口：静态推断，尚未复现 | 两个客户端同时启动同一个未运行服务。普通 `StartProcess` 先查询当前对象，再创建并登记新对象；这些步骤分别保护，但该路径未见覆盖整个检查与认领过程的协调。存在两个请求均观察到空、随后各自启动的可能交错。**这是普通 Start 的源码推断，不是已发布事实，也不能与已经修复的 Pending restart 问题混写。** | [普通 Start 路径](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:699)、[创建后登记](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:271)、[登记方法](/Users/zhouyuan/Develop/github/process-compose/src/app/project_runner.go:632) | F05、A11：TUI 与 CLI 同时提交普通 start，同一目标只执行一次实际启动，其余请求明确合并、等待或拒绝；不能只测试一个请求已完成后的重复启动。 |
| R07 TUI 单服务停止失败：静态可见的反馈缺口 | 用户从 TUI 停止单个服务，底层操作返回错误。该处理函数结束进度显示后只记录内部错误日志，未在此路径直接显示错误原因。**这与已修复的 namespace 操作错误提示是不同路径。** | [Stop 快捷键入口](/Users/zhouyuan/Develop/github/process-compose/src/tui/view.go:306)、[单服务停止结果处理](/Users/zhouyuan/Develop/github/process-compose/src/tui/proc-table.go:631) | F05/F06/F07、A10：单服务及批量操作失败、超时或结果未知时，TUI 直接提供结果与原因，CLI 返回相应失败结果，不能只写内部日志。 |

R03 的两项边界应分开记录：

- **R03a：布尔覆盖已有替代能力。** 原合并测试仍期望 `disabled: true` 被 `disabled: false` 覆盖后为 true，但 v1.63.0 已发布 `is_disabled` 以支持 false 覆盖。当前 [IsDisabled 字段是字符串](/Users/zhouyuan/Develop/github/process-compose/src/types/process.go:57)，[合并后执行转换](/Users/zhouyuan/Develop/github/process-compose/src/loader/loader.go:75)，`is_disabled: "false"` 会明确设置 `Disabled = false`；[专门测试](/Users/zhouyuan/Develop/github/process-compose/src/loader/mutators_test.go:665)覆盖了原值 true 被该替代字段改为 false。因此这里是字段与合并契约的取舍，不是 PC 完全缺少该能力。
- **R03b：列表清空是独立局限。** [一般列表采用追加](/Users/zhouyuan/Develop/github/process-compose/src/loader/merger.go:155)；namespace 和 watch paths 虽分别整体替换，但[仅在覆盖列表非空时替换](/Users/zhouyuan/Develop/github/process-compose/src/loader/merger.go:19)，显式空列表不能通过这条分支清空基础列表。此结论不应外推为所有字段的所有零值行为；`0` 的具体效果需逐字段核查。

### 已在当前源码修复、但应与已发布版本分开的回归

下列两项已进入 `190d026`，不是上表所列的“当前仍有风险”。本地提交顺序显示它们位于 v1.124.0 版本更新提交之后；应标为 **Unreleased／发布后源码修复**，不能倒写成 v1.124.0 已交付。测试文件的存在也不代表本次已经运行测试。

| 回归与状态 | 当前源码证据 | dw 验收映射 |
|---|---|---|
| 并发停止探针与延迟启动：Release Notes 已列 Unreleased。修复并发关闭崩溃，并阻止已停止或被替换的探针在初始延迟结束后重新开始。 | [Unreleased 记录](/Users/zhouyuan/Develop/github/process-compose/docs/release-notes.md:3)、[生命周期控制](/Users/zhouyuan/Develop/github/process-compose/src/health/health_checks.go:62)、[并发停止测试](/Users/zhouyuan/Develop/github/process-compose/src/health/health_checks_test.go:127)、[取消延迟启动测试](/Users/zhouyuan/Develop/github/process-compose/src/health/health_checks_test.go:176)。本地提交：`096b393`。 | F03/F05、A26；重复创建／取消后的回收还由 A46 覆盖。取消旧操作的检查不等于永久关闭服务的只读观察。 |
| 收到停止信号后极速退出：当前源码已修复，但本地 Release Notes 尚未单列。修复业务退出早于停止等待建立时丢失退出通知，避免白等超时并尝试处置已结束进程。 | [停止等待实现](/Users/zhouyuan/Develop/github/process-compose/src/app/process.go:592)、[#589 回归测试](/Users/zhouyuan/Develop/github/process-compose/src/app/stop_exit_regression_test.go:13)。实现提交 `eea4ce6`，合并提交 `190d026`／PR #591。 | F05、A28；A43 另行覆盖首屏绘制前操作已结束时仍能看到最终结果，不把两种快速结束场景混为同一实现。 |

已发布修复仍应作为历史验收来源保留，例如 namespace JSON 集合类型、Pending stop/restart、旧就绪对象及 namespace 操作错误提示；当前源码已经修正的行为不再列作未解决问题。上表映射用于约束 dw 的产品结果，不要求复制 PC 的内部实现。

## 全部 73 条公开 Release 索引

按公开时间倒序；日期统一为北京时间。“用途”表示主要参考方向，不代表该版本全部能力都进入 dw 首版。摘要筛掉贡献者名单、重复提交列表和例行依赖更新，保留用户可见变化与重要修复。

### 2026 年

| 版本 | 公开日期 | 分类 / 用途 | 筛选结果 |
|---|---|---|---|
| [v1.124.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.124.0) | 2026-10-27 | 特性、修复与兼容变更 / dw首版 | 扩展模板字段并定位渲染错误，客户端日志可独立配置。修复临时未就绪依赖、无变化更新却重启、调度重载、共享副本配置、日志历史/实时衔接、宽字符与选中目标跳变；namespace JSON 固定为数组，客户端不再循环联网查更新，环境值中的等号得以保留。 |
| [v1.122.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.122.0) | 2026-08-18 | 特性与修复 / dw首版 | 加入文件监听重启及多 namespace。修复人工重启误触项目退出、未启动成员无法按组启动、重载扩大目标范围，以及依赖等待中停止/重启导致死锁和孤儿实例；分组失败在 TUI 可见，客户端日志与服务器分离。 |
| [v1.120.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.120.0) | 2026-07-12 | 特性、修复与安全修复 / dw首版 | 增加主题、跨 namespace 依赖裁剪及选择范围保持、探针调试和交互进程日志能力提示。修复日志标签误解析、初始终端折行及 MCP SSE 的 Host/Origin/认证信任边界；依赖裁剪是 PC 的设计选择，dw 不采用。 |
| [v1.116.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.116.0) | 2026-06-17 | 特性与修复 / dw首版 | 加入交互会话按键发送、成功退出码、进程级继承、分组环境变量和 MCP 日志检索/依赖图。修复无人查看的 PTY 堵塞、旧实例就绪污染、日志 WebSocket 背压死锁及继承配置反复重载失败。 |
| [v1.110.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.110.0) | 2026-05-02 | 特性、修复与接口调整 / 后续 | 加入活动/静默提醒、状态推送与 monitor、命令面板、启动关键链分析和可选 MCP 控制工具，扩展终端组合键。修复 daemon 混入资源总量、CPU 采样阻塞及 Swagger 与 API 字段大小写不一致。 |
| [v1.103.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.103.0) | 2026-04-04 | 特性与修复 / dw首版 | 交互终端支持选字复制、应用方向键和焦点帮助；修复 ANSI 格式显示及退出后未回收僵尸进程。 |
| [v1.100.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.100.0) | 2026-03-20 | 特性与修复 / dw首版 | 加入进程环境文件、无颜色日志、信号操作、自更新和退出原因日志。修复后台管理器尚未就绪即返回、退出编辑未结束、编辑序列化类型及项目运行器并发问题。dw 只采纳符合后台脚本管理边界的能力。 |
| [v1.94.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.94.0) | 2026-02-22 | 特性 / 后续 | 加入 REST/WebSocket token 认证、MCP stdio/SSE、关闭模板渲染及 JSON 日志美化；网络接入与控制能力需分开界定，后续 v1.120.0 又补齐 MCP SSE 信任边界。 |
| [v1.90.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.90.0) | 2026-02-01 | 特性与修复 / dw首版 | 加入 CLI/TUI/API 分组启停重启、UDP 与子进程端口识别、交互终端历史滚动；修复连接地址环境变量及 Windows 停止处理。 |
| [v1.87.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.87.0) | 2026-01-04 | 特性与修复 / 参考 | 加入多格式依赖图、cron/间隔任务、交互终端鼠标与转义键；修复前台环境变量、go install 版本信息及终端布局。图与调度应分别取舍，定时任务不等于服务自动恢复。 |

### 2025 年

| 版本 | 公开日期 | 分类 / 用途 | 筛选结果 |
|---|---|---|---|
| [v1.85.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.85.0) | 2025-12-06 | 特性与修复 / dw首版 | 首次支持交互进程及返回界面的转义操作，并修复字形、颜色、特殊组合键、初始终端尺寸、shell 结束和输出排空问题。健康检查改用与进程相同的 shell 配置，扩充未知字段的严格/非严格校验，并修复进程克隆及改进递归资源采集性能。 |
| [v1.78.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.78.0) | 2025-11-16 | 特性与修复 / dw首版 | 新增 Wayland 剪贴板支持和 go install 安装方式；修复环境变量优先级、进程日志分页、分组日志中的空名称，并使客户端遵循 PC_LOG_LEVEL。 |
| [v1.76.1](https://github.com/F1bonacc1/process-compose/releases/tag/v1.76.1) | 2025-11-06 | 回归修复 / dw首版 | 修复 v1.76.0 引入的进程健康状态处理回归，具体涉及 readiness 健康状态赋值。该版本是前一版本探针处理变更的纠正，不能把此历史回归写成当前仍存在的缺陷。 |
| [v1.76.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.76.0) | 2025-11-05 | 特性与修复 / dw首版 | 增加项目级严格校验模式，修复退出期间并发访问运行进程集合和主题参数缺失处理，使失败探针能够触发重启策略。此版本对健康状态的处理随后在 v1.76.1 修复了回归。 |
| [v1.75.2](https://github.com/F1bonacc1/process-compose/releases/tag/v1.75.2) | 2025-09-20 | 修复 / dw首版 | 修复关闭过程中的状态展示，使 TUI 能显示正在终止的进程，而非在长时间退出期间缺少可见状态。 |
| [v1.75.1](https://github.com/F1bonacc1/process-compose/releases/tag/v1.75.1) | 2025-09-13 | 特性与修复 / dw首版 | 加入 recipes、envsubst 环境展开及通过环境变量启用/禁用进程；修复停止超时后向进程组发送 SIGKILL、非 TTY 错误处理、关闭未打开 WebSocket 的 panic，以及日志就绪等待与跳过退出的处理。还限制提示消息的并发处理，避免同时存在多个提示协程。 |
| [v1.73.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.73.0) | 2025-08-10 | 特性与修复 / dw首版 | 增加项目名称、按状态着色、HTTP 探针请求头、可配置日志级别和环境模板；资源采集默认使用较低开销模式并允许显式启用更精确采集。修复永远无法就绪的依赖导致下游无限等待、逆序关闭遗漏依赖，以及 up 未暴露独立资源刷新频率的问题。 |
| [v1.64.1](https://github.com/F1bonacc1/process-compose/releases/tag/v1.64.1) | 2025-05-11 | 特性与性能修复 / dw首版 | 增加不启动项目的 dry-run 配置校验及独立于状态表刷新的资源刷新频率。修复递归进程资源监控造成的 TUI 性能回退，表明增强观测不能牺牲控制与状态界面的响应。 |
| [v1.63.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.63.0) | 2025-05-06 | 特性与修复 / dw首版 | 增加项目就绪查询/等待、就绪后脱离 TUI、分组日志、日志缓冲清理、探针环境与调试输出、递归 CPU/内存采集和配置 Schema；以新增 is_disabled 字段绕过原 disabled 无法被 false 覆盖的问题。修复重复加载项目、IsRunning 状态序列化、设置文件错误处理和退出响应；脱离界面的提示不再误称关闭项目。 |

### 2024 年

| 版本 | 公开日期 | 分类 / 用途 | 筛选结果 |
|---|---|---|---|
| [v1.46.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.46.0) | 2024-12-21 | 特性与修复 / dw首版 | 增加 TUI 脱离/重新连接、多进程日志跟随、相对继承文件位置的工作目录、稳定进程颜色和命令生成环境变量。修复 process_started 依赖被跳过时关闭卡住、空 processes 配置崩溃，以及项目更新忽略 PC_CONFIG_FILES。 |
| [v1.40.1](https://github.com/F1bonacc1/process-compose/releases/tag/v1.40.1) | 2024-11-11 | 修复 / dw首版 | 通过跟踪已结束进程，修复进程过快退出时，对被跳过进程给出错误原因的问题。 |
| [v1.40.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.40.0) | 2024-11-10 | 特性与修复 / dw首版 | 增加单进程状态查询、配置继承、显式启动禁用进程及可配置 daemon 启动超时。修复非严格模式漏检依赖、daemon 处于启动中时 down 卡住、停止已被杀死 daemon 的竞态，以及重启等待期间收到 stop 后仍再次启动的问题。 |
| [v1.34.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.34.0) | 2024-10-04 | 特性与修复 / 后续 | 增加进程在线编辑、项目配置重载、OpenAPI 3、IPv6 端口信息、TUI CPU/汇总资源和帮助面板执行操作。修复重载启动原本禁用进程、重载解析失败导致退出、SIGHUP 退出处理，以及不必要的提权密码提示。 |
| [v1.27.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.27.0) | 2024-09-15 | 特性与修复 / dw首版 | 增加停止超时后的强制终止、后台执行长时间停止并显示进度、项目在线更新和 ls 简写。修复进程与日志竞态导致丢行、短生命周期项目或禁用任务造成 TUI 退出挂起，并改进初始选中对象。 |
| [v1.24.2](https://github.com/F1bonacc1/process-compose/releases/tag/v1.24.2) | 2024-08-23 | 修复 / dw首版 | 修复单字符快捷键与命令输入模式冲突；进程信号发送改用 os.Process.Signal。 |
| [v1.24.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.24.0) | 2024-08-18 | 特性与修复 / dw首版 | 增加后台运行、无 TUI 配置、多环境文件、日志清屏/位置标记和跳过进程时退出的选项，并在后台启动前校验配置。修复创建 Unix socket 前未检查占用的问题，避免移除仍在使用的控制入口。 |
| [v1.18.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.18.0) | 2024-08-10 | 特性、修复与接口变更 / dw首版 | 增加即使所有进程停止仍保持项目运行、全屏/隐藏禁用项、HTTP 探针端口模板和更完整 CLI 文档；改进停止失败原因及批量停止，单目标失败不立即终止全部。批量停止 API 从名称列表改为逐目标结果映射，区分已停止与不存在，并修复缺失的状态提示。 |
| [v1.9.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.9.0) | 2024-07-26 | 特性与修复 / dw首版 | 增加内存监控、sudo 进程、禁用 .env 加载，并允许就绪依赖跨越上游重启继续等待。修复管理器关闭竞态和高输出进程的远程日志通道竞态。 |
| [v1.6.1](https://github.com/F1bonacc1/process-compose/releases/tag/v1.6.1) | 2024-05-18 | 特性与修复 / dw首版 | 增加环境变量自动展开的转义或禁用方式，以及更灵活的 TUI 刷新间隔表达。修复点击 TUI 边框导致崩溃。 |
| [v1.5.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.5.0) | 2024-05-07 | 特性与修复 / dw首版 | 增加日志就绪依赖、列表 wide/JSON 输出及供不可变环境使用的 read-only 模式；该模式不应误读为控制面授权只读。修复搜索取消、无界面模式加载设置的问题，并允许显式空值或 false 清除禁用 TUI 的环境开关。 |
| [v1.2.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.2.0) | 2024-04-07 | 特性与修复 / dw首版 | 增加单字符快捷键、禁用依赖校验，以及 HTTP/WebSocket 使用 Unix domain socket 的支持。修复 liveness 逻辑与文档不一致、Windows 主题加载和带域用户名的日志路径问题，并让搜索选中首个匹配对象。 |
| [v1.0.1](https://github.com/F1bonacc1/process-compose/releases/tag/v1.0.1) | 2024-03-24 | 特性与修复 / 后续 | 新增浅色主题，修复主题选择回退、自定义样式保存和白色背景主题支持。 |
| [v1.0.0](https://github.com/F1bonacc1/process-compose/releases/tag/v1.0.0) | 2024-03-23 | 特性与修复 / dw首版 | 增加主题与显示设置持久化、全屏切换、临时进入后台 shell、逆依赖关闭和列表/日志焦点切换，退出搜索后保留选择。修复人工停止后仍自动重启，以及 process_started 条件未真正等待依赖启动；加强依赖合法性校验。 |
| [v0.88.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.88.0) | 2024-03-03 | 特性 / 参考 | 引入仅输出方向的初期 PTY 支持，改善进程搜索/筛选，并允许编译时定制 TUI 品牌。不能将该版本的 PTY 能力描述为完整交互输入。 |
| [v0.85.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.85.0) | 2024-02-10 | 特性 / dw首版 | 增加快捷键帮助和按名称过滤服务，可切换隐藏禁用项；少量服务时列表自动收缩，为日志留出空间。 |
| [v0.81.4](https://github.com/F1bonacc1/process-compose/releases/tag/v0.81.4) | 2024-01-29 | 特性与修复 / dw首版 | 增加全部进程退出后保留 TUI 的选项，改善空值显示。修复超长日志行导致输出停滞，并将致命错误送到 stderr。 |
| [v0.80.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.80.0) | 2024-01-14 | 特性与修复 / dw首版 | 增加 TUI namespace 选择、状态图标和关闭 HTTP 服务的选项；修复状态竞态及搜索显示。Wayland 复制限制和无界面日志噪声也得到处理。 |
| [v0.77.8](https://github.com/F1bonacc1/process-compose/releases/tag/v0.77.8) | 2024-01-06 | 修复 / dw首版 | 修复按进程清单启动时未保留完整进程集合的问题，并修复命令模板渲染。 |

### 2023 年

| 版本 | 公开日期 | 分类 / 用途 | 筛选结果 |
|---|---|---|---|
| [v0.77.6](https://github.com/F1bonacc1/process-compose/releases/tag/v0.77.6) | 2023-12-15 | 修复 / dw首版 | 修复命令模板渲染；配置文件缺失时增加直接错误提示，避免用户只能查内部日志。 |
| [v0.77.4](https://github.com/F1bonacc1/process-compose/releases/tag/v0.77.4) | 2023-12-09 | 特性与修复 / 参考 | 增加前台进程及项目内存信息查询。修复 readiness 探针 goroutine 泄漏和失败时传递依赖跳过问题；前台业务托管不属于 dw 当前范围。 |
| [v0.75.1](https://github.com/F1bonacc1/process-compose/releases/tag/v0.75.1) | 2023-11-19 | 特性 / dw首版 | 增加全局/局部变量、Go 模板、严格校验、服务描述和项目状态查询，支持直接执行程序以及依赖在后台时连接主程序输入输出。日志可按行刷出，配置接入和执行边界更加明确。 |
| [v0.69.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.69.0) | 2023-10-03 | 特性 / 参考 | 增加远程关闭项目、日志轮转/压缩/配置，以及 CLI 指定排序列和正反序。dw 可借鉴排序与日志体验，不能将关闭项目等同于单纯断开界面。 |
| [v0.65.1](https://github.com/F1bonacc1/process-compose/releases/tag/v0.65.1) | 2023-09-18 | 特性与修复 / dw首版 | 支持设置 TUI 刷新频率、隐藏禁用进程和仅运行选定 namespace；修复状态竞态。未设置 USER 或日志目录不存在的环境也可正常启动。 |
| [v0.60.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.60.0) | 2023-07-22 | 特性与修复 / 参考 | 增加副本与动态扩缩容、端口查看、批量停止、父进程停止选项和指定进程结束后退出项目。补充依赖环检查、探针工作目录，修复端口冲突、CLI 失败返回码、重启竞态及日志特殊字符显示。 |
| [v0.55.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.55.0) **预发布** | 2023-07-11 | 预发布特性 / 参考 | 预发布验证副本与动态扩缩容、端口查看、依赖环检查，以及 CLI 错误提示和非零返回码；不能把预发布等同于正式版本承诺。 |
| [v0.51.4](https://github.com/F1bonacc1/process-compose/releases/tag/v0.51.4) | 2023-06-17 | 特性与修复 / dw首版 | 单进程日志文件改为进程启动时创建，允许先由准备步骤建立目录。修复关闭客户端 TUI 时误提示将停业务，以及关闭管理器时的少见崩溃。 |
| [v0.51.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.51.0) | 2023-06-11 | 特性 / dw首版 | 客户端可通过 attach 使用与服务器相同的 TUI；增加 namespace 和进程表列排序。 |
| [v0.45.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.45.0) | 2023-06-11 | 特性 / dw首版 | 增加日志正则搜索及上/下一个匹配，进入选择模式时保持当前阅读位置，并改善日志处理性能。 |
| [v0.43.1](https://github.com/F1bonacc1/process-compose/releases/tag/v0.43.1) | 2023-05-13 | 特性与修复 / dw首版 | 支持通过环境设置端口、TUI 和配置路径，客户端可持续读取单进程日志。修复客户端与服务器共用内部日志文件的问题。 |
| [v0.40.2](https://github.com/F1bonacc1/process-compose/releases/tag/v0.40.2) | 2023-02-20 | 维护 / 无直接影响 | 正文仅有依赖维护，没有可提炼的独立用户功能或行为修复。 |
| [v0.40.1](https://github.com/F1bonacc1/process-compose/releases/tag/v0.40.1) | 2023-02-01 | 修复 / dw首版 | 修复收到 SIGTERM 后未等待进程真正结束的问题；退出结果需要以清理完成为依据。 |
| [v0.40.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.40.0) | 2023-01-23 | 特性 / dw首版 | 支持显式指定并合并多个配置文件，形成基础配置与覆盖配置的接入方式。 |
| [v0.29.7](https://github.com/F1bonacc1/process-compose/releases/tag/v0.29.7) | 2023-01-07 | 修复 / dw首版 | 修复合并日志的并发竞态及 TUI 模式终止信号处理，增加 SIGHUP 支持。 |
| [v0.29.4](https://github.com/F1bonacc1/process-compose/releases/tag/v0.29.4) | 2023-01-06 | 特性与修复 / dw首版 | 改进 YAML 解析错误输出并提示此前被忽略的配置拼写错误；增加配置/日志路径查询和版本构建信息。 |

### 2022 年

| 版本 | 公开日期 | 分类 / 用途 | 筛选结果 |
|---|---|---|---|
| [v0.29.1](https://github.com/F1bonacc1/process-compose/releases/tag/v0.29.1) | 2022-12-17 | 行为调整 / dw首版 | 明确 Unix/macOS 默认使用 Bash，允许在配置中指定 shell，并使用专用环境变量避免继承用户 SHELL 带来的歧义。 |
| [v0.29.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.29.0) | 2022-12-09 | 特性与修复 / 后续 | 增加日志文本选择与复制；修复调整日志或进程区域大小后对话框无法显示的问题。 |
| [v0.28.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.28.0) | 2022-11-22 | 特性 / dw首版 | 增加进程工作目录、指定子集启动和服务详情，显示运行数量与总数；补充正式 macOS 支持。 |
| [v0.24.1](https://github.com/F1bonacc1/process-compose/releases/tag/v0.24.1) | 2022-11-07 | 修复 / dw首版 | 修复项目运行时间极短时触发竞态并偶发崩溃的问题。 |
| [v0.24.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.24.0) | 2022-11-06 | 特性 / 参考 | 支持 ANSI 彩色日志和可配置快捷键/描述，明确管理器内部日志位置。 |
| [v0.21.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.21.0) | 2022-11-02 | 特性与修复 / 参考 | 增加某进程失败后退出项目的策略；修复进程结束后 readiness 探针仍运行及 TUI 不退出的问题。恢复策略名称由 on-failure 改为 on_failure，体现配置兼容迁移需求。 |
| [v0.20.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.20.0) | 2022-10-25 | 特性 / dw首版 | 增加客户端模式和进程重启操作，调整 Swagger 默认地址并保留旧地址兼容。 |
| [v0.17.2](https://github.com/F1bonacc1/process-compose/releases/tag/v0.17.2) | 2022-09-27 | 维护 / 无直接影响 | 正文仅有运行工具链与依赖维护，没有独立用户功能或行为修复说明。 |
| [v0.17.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.17.0) | 2022-08-20 | 特性 / dw首版 | 增加日志区和进程区的全屏/半屏切换快捷键。 |
| [v0.16.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.16.0) | 2022-07-19 | 特性 / dw首版 | 增加等待依赖达到健康条件后启动的能力，并加入启动时检查新版本。dw 可采纳依赖条件，版本联网检查不是首版必要功能。 |
| [v0.15.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.15.0) | 2022-07-10 | 特性 / dw首版 | 增加后台 daemon 管理、存活与就绪探针，并同时提供 HTTP 与脚本检查。 |
| [v0.12.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.12.0) | 2022-06-26 | 特性 / dw首版 | 增加管理器优雅退出能力。 |
| [v0.11.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.11.0) | 2022-06-23 | 特性与行为调整 / dw首版 | 支持配置进程终止参数，默认终止方式从 SIGKILL 改为 SIGTERM。dw 应将优雅停止和超时处置表达为声明的脚本能力。 |
| [v0.10.2](https://github.com/F1bonacc1/process-compose/releases/tag/v0.10.2) | 2022-06-09 | 特性与行为调整 / 参考 | 增加 Darwin 初期支持及退出确认；停止进程时扩展到后代进程清理。dw 仍不能据此承诺清理已经 daemonize 的任意业务后代。 |
| [v0.10.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.10.0) | 2022-05-31 | 特性 / dw首版 | 增加日志折行、跟随开关和屏幕缓冲上限控制，并改善日志处理性能。 |
| [v0.8.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.8.0) | 2022-05-10 | 特性与修复 / dw首版 | 引入 TUI、REST/Swagger 和 PID、状态、退出码、重启次数、运行时长展示；修复进程快速退出造成日志丢失的问题。 |
| [v0.6.0](https://github.com/F1bonacc1/process-compose/releases/tag/v0.6.0) | 2022-04-17 | 特性与修复 / 参考 | 增加 Windows 支持，并修复进程结束后日志文件未关闭的问题；跨平台扩展不属于 dw 首版必要范围。 |
| [v0.5.2](https://github.com/F1bonacc1/process-compose/releases/tag/v0.5.2) **预发布** | 2022-04-07 | 预发布特性 / 参考 | 预发布增加日志级别设置。 |
| [v0.4.2](https://github.com/F1bonacc1/process-compose/releases/tag/v0.4.2) **预发布** | 2022-04-06 | 首次预发布 / 参考 | 首次预发布；正文仅说明初始版本状态，没有列出可独立映射的功能。 |

## 另外 6 个 tag：没有公开 Release 正文

这些 tag 在远程和本地均存在，以下仅根据 tag 注释及邻近提交提供线索。不能把邻近提交概括成正式 Release note，也不把 tag/commit 日期写成公开发布时间；未对这些版本逐个构建或复现。

| tag | 提交依据 | 可确认的线索 |
|---|---|---|
| [v0.10.1](https://github.com/F1bonacc1/process-compose/tree/v0.10.1) | [52e214c](https://github.com/F1bonacc1/process-compose/commit/52e214c4fa96e771cb53bb999d511a77646fdcf4) | 轻量 tag 指向描述更新；最近提交增加退出确认和停止后代进程，相关正式 Release 说明后来见 v0.10.2。 |
| [v0.29.5](https://github.com/F1bonacc1/process-compose/tree/v0.29.5) | [eb277ee](https://github.com/F1bonacc1/process-compose/commit/eb277eebd001ca91975db80b780f5f1379b113ca) | annotated tag 注释为 Log race condition；目标提交修复 unified log 竞态，公开 Release v0.29.7 也记录此项。 |
| [v0.50.0](https://github.com/F1bonacc1/process-compose/tree/v0.50.0) | [cdbf5ec](https://github.com/F1bonacc1/process-compose/commit/cdbf5ecf82a38fd0cc5e3ac56b493a56e6c7cf45) | tag 注释只有版本号；最近提交涉及 namespace、TUI 排序和客户端 TUI，公开 Release v0.51.0 记录相应功能。 |
| [v0.65.0](https://github.com/F1bonacc1/process-compose/tree/v0.65.0) | [6ea26fd](https://github.com/F1bonacc1/process-compose/commit/6ea26fdd13d5de631a7bb54d43b6374cffe1e8d2) | tag 注释只有版本号；最近提交涉及日志结构、隐藏禁用项和 namespace 过滤，公开 Release v0.65.1 记录相关变化。 |
| [v0.75.0](https://github.com/F1bonacc1/process-compose/tree/v0.75.0) | [fec4d3a](https://github.com/F1bonacc1/process-compose/commit/fec4d3ad5160537cadf89fe64b28f261bf6a62c4) | tag 注释只有版本号；目标提交改发布名称大小写，近期提交增加 process run 命令，相应公开 Release 为 v0.75.1。 |
| [v1.75.0](https://github.com/F1bonacc1/process-compose/tree/v1.75.0) | [e9adf53](https://github.com/F1bonacc1/process-compose/commit/e9adf53e2a51df628790b853fe84d7f6bbc6707b) | tag 注释只有版本号；目标提交更新 Nix 版本，近期提交涉及 recipe 和等待 ready 日志/跳过后的退出修复。仅作为tag/提交线索，不视为公开 Release 正文。 |

版本索引与清单的数量、tag 集合及来源链接已做一致性核验。本次只做文档、发布记录和静态源码审阅，没有运行 PC 的故障复现或 dw 功能测试。
