# dw 配置加载与生效详细设计

版本：0.4<br>
日期：2026-12-09<br>
状态：详细设计，配置热加载已实现<br>
基线：[PRD 1.6](../PRD.md)、[总体技术设计 v0.8](../TECHNICAL-DESIGN.md)

本模块将显式 YAML 和环境输入转换为可解释、不可变的 ProjectConfig。校验和预览不执行脚本，编辑磁盘文件不改变运行行为。`config reload` 在当前管理器中切换冻结候选，`config apply` 保留显式重启管理器的应用方式；不提供自动文件监听、字段级差异工具或 YAML 工作流语言。

每台机器或每个容器作为固定部署域，同域只运行一个驻留 manager 并加载一个项目。配置文件、project_id、工作目录和可选状态路径都不是另建 manager 唯一权域的开关；deployment_id、唯一权锁位置和 manager 的 detached/foreground 启动方式不由业务 YAML 任意覆盖。

## 1. 边界与 Rust 表达

| 组件 | 输入/输出 | 责任 |
|---|---|---|
| SourceLoader | 显式文件清单 → 有界原始字节及 SourceId | 固定读取内容、路径、顺序和摘要；不自动发现其他文件 |
| NodeParser | 字节 → 带来源的 RawNode | 保存字段存在性、标量类型、行列位置，拒绝重复键 |
| LayerMerger | 有序节点 → MergedNode + provenance | 按明确规则覆盖，不用 Rust 默认值推断是否提供 |
| Resolver | 合并节点 + 冻结环境 → ResolvedConfig | 仅在允许字段插值，解析路径，构建每动作独立环境 |
| Validator/Normalizer | 候选 → ProjectConfig 或错误集合 | 类型、引用、能力及默认化；不运行 inspect 或业务动作 |
| CandidateBuilder | ProjectConfig + 来源 + 执行环境 → FrozenCandidate | 内容摘要、脱敏预览、不可变存储内容 |

RawNode 区分 Missing、Null、Scalar、Sequence、Mapping；Missing 是内部存在性，不是 YAML 值。类型化阶段再映射为 enum/newtype/Option，避免一开始反序列化为带默认 bool/u64 的结构导致 false/0 丢失。ProjectConfig 与持久运行控制、HTTP DTO 分开。

大文件解析、图检查和摘要计算在有界工作任务中进行，结果返回 coordinator 时再次核对旧 config_revision 和计划范围。任何阶段都不能修改 manager 全局环境、占用业务目标或申请执行许可。

### 1.1 配置 schema 2 与命令字段

从 dw 0.6.0 起，新加载的 YAML 使用 `schema_version: 2`。所有命令入口只接受 `command`：`daemon` 生命周期动作、`foreground.run/stop`、执行型检查、维护动作和命令的前后置步骤，以及 `tools`。该字段是必填的非空数组，首项为可执行程序，其余元素分别传递为参数；现有整数参数转文本规则保留，不引入字符串命令或隐式 Shell。

旧 `argv` 在其所属命令对象中作为已移除字段拒绝，并给出包含来源和路径的改名提示。每层结构检查都应用该规则，后层覆盖不得掩盖残留旧字段；同一对象同时出现 `command` 和 `argv` 也拒绝。命令名仍由 `daemon` 的固定键或 `actions` 的自定义键表达，不增加 `supportedExecType` 列表。

用户配置的改名与内部持久格式分别处理。`CommandSpec.argv`、`ToolConfig.argv` 以及历史冻结候选、待重试清理命令的序列化格式保留，避免改变历史候选重算摘要。历史冻结对象按原格式验证和读取，不重新经过新 YAML 的 schema 校验；候选 `format` 和状态格式版本无需随 YAML schema 提升。配置查询通过明确的命令对象位置投影为 `command`，不能递归替换服务 ID、动作 ID、参数名或环境变量中合法的 `argv` 键。迁移步骤见[使用指南](../USAGE.md#从-05-及更早版本升级配置)。

## 2. 加载流程

```mermaid
flowchart LR
  F[显式文件列表] --> R[冻结字节及来源]
  R --> P[节点解析和分层结构检查]
  P --> M[按字段存在性合并]
  M --> E[环境与路径解析]
  E --> V[完整类型及引用校验]
  V --> D[填补合法缺省值]
  D --> C[不可变有效配置]
  C --> Q[脱敏预览]
  C --> S[冻结候选与内容摘要]
```

每层先拒绝重复键、未知字段、错误标量类型及非法显式值，即使后层将覆盖该值也不能掩盖错误。单层允许缺少可由其他层提供的必需字段；完整合并后再检查必需字段、跨服务引用和能力组合。禁用和只观察项仍接受结构/引用校验。

读文件必须有限制：文件数、单文件/总字节、嵌套深度、展开节点数和引用深度均进入配置加载额度。遇到循环别名、无法保留来源的展开或超限明确报错；不通过无限展开消耗协调任务。首版允许标准非循环锚点/别名在额度内展开，别名引用点和定义点均保留来源；自定义 YAML tag、隐式 `<<` 合并及未声明的 include/extends 不进入首版。

校验阶段允许读取已声明文件的元数据与内容；不运行 shell 初始化、不请求业务 HTTP、不执行 inspect/check，不用“试启动一次”判断配置是否有效。解释器/权限元数据检查只说明校验时可访问，执行时仍需处理环境变化。

## 3. 合并与缺省规则

| 基础层 | 覆盖层 | 结果 |
|---|---|---|
| 任意合法值 | 字段未提供 | 保留基础层及其来源 |
| mapping | mapping | 逐键递归；空 mapping 不删除已有键 |
| sequence | sequence | 整体替换，包含空列表 `[]` |
| 标量 | 同类型合法标量 | 替换，false、0、空字符串按各字段是否合法处理 |
| 可空字段 | 显式 null | 使用该字段定义的空语义，不解释成“缺省继承” |
| 非空字段 | null | 错误，不能默默忽略 |
| 不匹配类型 | 任意覆盖 | 错误，不用字符串强制转换掩盖问题 |

列表替换后重新计算位置来源；同名服务 mapping 合并不代表新登记。配置缺省值只补 Missing，不能修正非法 `max_attempts: 0` 或非法空命令。项目 defaults 是最低优先级的字段来源，合并结束后对各服务未提供字段补齐；显式 false/空列表阻止相应缺省继承。

从 dw 0.8.0 起，项目 `defaults` 接受 `mode`、`daemon`、`checks`、`recovery`、`stop_timeout`、`confirmation`。`mode`、`checks`、`recovery` 按服务字段结构补齐；`daemon` 只补入有效模式为 daemon 的服务，显式 foreground 服务不会因项目默认值获得后台配置。默认模板可只声明部分命令字段，先完成文件合并，再应用默认节点，最后在服务的 cwd、环境中解析与完整校验；每层仍校验显式非法值和未知字段，不能由服务覆盖或后续文件掩盖。

原 `defaults.stop_timeout` 映射到 `foreground.stop_timeout`；`defaults.confirmation` 映射到 `daemon.confirmation`，低于 `defaults.daemon.confirmation`，后者又低于服务字段，三者逐字段合并。旧配置 schema 及冻结配置序列化保持不变，默认值只存在于加载节点，候选存储已展开的有效服务配置。

`checks.hang.enabled` 为可选布尔值，缺省 true；false 将该服务的有效 `hang_check` 解析为 None，使周期检查及卡死恢复停止，热加载复用既有检查排空与状态切换。此时 `recovery.on_hang: restart` 允许保留但不生效，进程消失的自动恢复不受影响。关闭项仍做结构和显式值校验，但不要求完整检查命令、URL 或可解析的执行环境；重新开启后做完整校验。没有声明检查、也没有显式关闭的服务继续拒绝 `on_hang: restart`。空 mapping 不关闭继承检查，null 仍按非法类型拒绝。

从 dw 0.10.0 起，`defaults.logs` 作为完整日志列表继承到未声明 logs 的服务，服务列表整体替换，空列表清空；不按日志源 ID 合并列表项。默认列表每项独立校验完整结构及显式非法值，即使所有服务覆盖也不能隐藏错误；服务环境引用在最终有效配置中解析。日志 `path`、`paths`、`exclude` 共用 `${DW_SERVICE_ID}` 绑定规则，然后解析环境与路径/glob，日志源 ID 不插值。分层结构校验使用已知服务 ID，默认模板校验使用合法代表 ID，避免同名用户环境变量影响 glob 校验；最终始终绑定实际服务 ID。路径字段里的 `$${DW_SERVICE_ID}` 保留字面文本，环境值不二次展开。

从 dw 0.11.0 起，未声明 `groups.all` 时，内置 `@all` / `group:all` 默认按当前 services 声明顺序展开全部服务，与其他选择按首次出现去重。显式 `groups.all` 保留既有成员与空组错误，裸 `all` 仍按服务或组 ID 解析。空项目及空选择报错。该逻辑不向 `ProjectConfig.groups` 注入合成分组，不改变冻结格式，不增加组成员嵌套或 after 隐式引用。各操作继续冻结准入时的目标集合并校验管理范围。热加载后下一次选择读取新配置。启动显式范围、控制、等待与退出共享选择器，退出保留原有排序及后台范围验证，TUI 的 `@all` 筛选遵循相同优先级。

dw 1.0.1 在停服时按 `included` 展开内置 `@all`。从 1.0.2 起，服务控制、运行时任务、序列、等待、恢复控制、按目标解除抑制和管理器退出均使用这一规则。先按纳管状态筛选内置选择，再与显式 ID 和自定义组去重。预览和提交遵循相同规则。是否运行、是否启用、是否仅观察均不改变选择范围，操作能力与权限仍单独校验。管理器启动和 `service include` 的内置全选始终覆盖全部配置。静态任务和工具保留声明的目标。

从 dw 0.21.0 起，`configs` 和 `defaults.configs` 沿用日志列表的继承、覆盖和清空规则。每项包含同一服务内唯一的 `id` 和字面 `path`。解析时先绑定服务 ID，再展开服务环境，最后相对服务工作目录定位。校验、启动和配置热加载都只处理声明，浏览的文件不参与配置候选摘要。有效列表非空时冻结候选使用格式 5，空列表在序列化时省略。目录和文件在[浏览请求](07-API-AND-CLIENTS.md#6-查询分页与两类等待)到达时读取。

从 dw 0.12.0 起，服务及 `defaults.hooks` 接受 `on_down`、`on_up`、`on_hang`、`on_recovery_exhausted` 状态通知。按字段继承命令、超时、环境和重复间隔，数组整体替换；每层都校验未知字段和显式非法值。每个有效通知必须有非空 `command`，使用退出码响应，禁止嵌套 before/after_success/after_failure/cleanup。timeout 默认 up 为 10 秒、其他为 30 秒；repeat_interval 仅 down/exhausted 可用且必须为正时长。通知普通参数参与服务 ID 绑定，cwd/env 沿用服务命令规则。公开配置显示平铺 command 数组并脱敏 env，内部冻结保存完整执行对象；空 hooks 在序列化时省略，旧候选摘要与 schema 2 保持兼容。旧服务级 hooks.prepare 等动作步骤仍拒绝。

配置覆盖没有“删除 mapping 键”的隐式操作符。需要移除服务时，在构成最终配置的文件中移除其定义；设置 enabled=false 只禁用自动行为，不等同解除管理。管理方式变更须让最终配置满足目标模式的结构约束，不用残留旧模式配置猜测如何迁移。

示例说明列表整体替换与布尔覆盖，不是可运行服务配置：

```yaml
# 基础片段
services:
  api:
    enabled: true
    recovery:
      enabled: true
    logs:
      - {id: main, type: file, path: logs/api.log}
```

```yaml
# 覆盖片段
services:
  api:
    recovery:
      enabled: false
    logs: []
```

结果为 api.enabled 继承 true，recovery.enabled 变为 false，logs 清空。若合法数值字段显式给 0，则按其含义保留；恢复次数上限要求正整数，给 0 仍报错，不能被缺省值覆盖。

## 4. 来源、路径和环境

### 4.1 来源信息

每个最终字段保留 path、source_file、line/column、layer_index 和来源种类（显式、继承、缺省、环境）。覆盖链只记录有界摘要，包含最终值的来源及被覆盖位置；敏感值不进入诊断文本。列表成员保留覆盖后的序号，不沿用已被替换成员的来源。

源文件只读取一次并按这些字节生成候选；若读取过程中检测到文件发生变化，拒绝本次冻结并要求重新生成候选。源摘要证明读到的内容，不声称多个独立文件在外部编辑时天然拥有原子快照。配置应用始终使用被冻结的候选，不在旧 manager 退出后重新读取源文件。

### 4.2 路径

根目录缺省取首个基础配置文件所在目录；显式 root_dir 相对该目录解析并固定为绝对路径。路径解析的环境可见性固定：root_dir 及项目环境文件定位只读取已选启动环境；服务环境文件定位读取已完成的项目环境；普通命令/cwd/日志路径读取所属动作或服务的最终环境。不得引用正在定位的环境文件内容、同层或后层变量，循环依赖报配置错误。

配置/环境文件相对路径按固定根解析，动作可设置服务/动作工作目录，缺省继承对应上层。`command[0]` 是含路径的程序时按其执行工作目录解析；只有程序名时按该动作冻结的 PATH 查找。环境文件定位本身不依赖尚未解析的动作 cwd。

`command` 其他项是否为文件路径由业务程序决定，dw 不尝试把每个参数转为路径。不得自动加载客户端当前目录中的 `.env`、覆盖文件或登录 shell 设置；CLI 的相对输入路径只在提交加载任务前解析一次，随后传递固定路径和字节。

从 dw 0.13.0 起，`daemon.pid_file.path` 在服务环境展开后识别 glob 元字符，支持 `*`、`?`、字符组及独立路径段 `**`。相对模式使用转义后的字面 cwd 前缀，禁止通配符路径段之后的 `..`，避免归一化擦除匹配条件；显式非法语法及空路径不能被后续覆盖掩盖。默认配置的模式在最终服务环境中解析，配置校验不读取 PID 文件或展开磁盘候选。精确路径继续存为原 `pid_file` inspector，模式使用新增 `pid_glob` inspector；无通配符的旧候选表示与摘要不变，schema 保持 `2`。

从 dw 0.13.1 起，`daemon.pid_file.path` 与命令参数共用加载期 `${DW_SERVICE_ID}` 绑定：在文件与 defaults 合并后、环境和路径/glob 解析前，按当前服务 ID 替换原文引用，保留节点来源。精确路径和通配路径均适用，覆盖文件与服务字段仍优先。`$${DW_SERVICE_ID}` 不绑定，环境展开结果不二次绑定，同名用户环境变量和 display_name 不覆盖服务 ID。候选只保存最终路径，旧候选解码、存储结构与无该引用的摘要不变；此功能不扩展 cwd、env、expect_exe 或项目其他字段的上下文。

从 dw 0.14.0 起，服务上下文进一步覆盖服务 cwd、env_files 路径、env 值，所有服务命令的 cwd/env（含检查、通知和前后置步骤），PID expect_exe、HTTP url/body_contains、display_name 与 resource_key。绑定只访问 schema 中明确的字符串值，不递归替换未知字段、键、依赖引用或枚举。命令 cwd 保持相对服务 cwd 的既有规则；服务 env_files 路径相对项目根，其未加引号/双引号值在环境展开前绑定真实服务 ID，单引号值不处理。项目环境文件与 actions/tools 无唯一服务上下文，不启用此绑定。原来不支持通用环境插值的 expect_exe、body_contains、display_name、resource_key 仅新增服务 ID 模板及 `$${DW_SERVICE_ID}` 转义，其他文本保持原样。

### 4.3 环境与插值

从 dw 0.9.0 起，服务普通命令参数支持 `${DW_SERVICE_ID}`：在所有文件及 defaults 合并后、环境与路径解析前，绑定已校验的服务 ID，来源位置保持不变。后续扩展字段见上节及[使用说明中的支持矩阵](../USAGE.md#服务配置中的-dw_service_id)。display_name 及同名用户环境变量不改变该上下文值。插值字段保留 `$$` 转义及其他 `${...}` 引用交给环境解析器，最终 `literal_args` 指定的参数跳过此阶段和环境插值；因此 Shell 正文仍可在执行期使用 `$DW_SERVICE_ID`。环境展开结果不再次绑定服务名。候选只存储最终配置值，因此有效配置查询、冻结摘要、执行和热加载使用同一结果；存储 schema 不变，没有使用新模板的旧候选序列化保持兼容。

执行环境按低到高层级合成：选定的 manager 启动环境快照 → 项目环境文件 → 项目 env → 服务环境文件 → 服务 env → 动作 env。新加载中的每层 env 值只引用已完成的较低层环境，同层不依赖书写顺序；跨同层引用明确报错，不做递归求值。各层展开完成后，命令/路径等允许插值字段读取最终对应执行环境。

环境文件是 UTF-8 KEY=VALUE 数据，不执行 export/source/命令替换。具体规则如下，不能借 shell 读取使校验产生副作用：

- 支持 LF/CRLF；空行及首个非空白字符为 `#` 的整行注释忽略。不支持跨行续写，行内 `#` 是值的一部分。
- 按第一个 `=` 拆分，key 去除两侧空白后匹配 `[A-Za-z_][A-Za-z0-9_]*`；同一文件重复 key 报错，显式多个环境文件按顺序覆盖。
- 未加引号值去除边界空格，内部空格、等号与 `#` 原样保留；需要边界空格时使用整值引号。空值合法，缺失 `=` 不合法。
- 整值单引号保留内部字面文本，不做 env 插值；整值双引号允许 `\\`、`\"`、`\n`、`\t` 转义，随后按本节做一次 env 插值；未加引号值同样只展开一次。引号必须完整覆盖该值，未知转义/不配对引号报错。
- 禁止 NUL；解析后的换行字符仅来自允许转义，不能成为另一条环境定义。YAML env 字符串按 YAML 本身解析后应用既定插值规则，不把 YAML 引号类型当作 shell 语义。

| 字段类别 | `${VAR}` 行为 |
|---|---|
| cwd/root_dir、env 值、文件路径、明确声明为普通参数的 `command` 项 | 允许一次插值，缺失报错；`$$` 产生字面 `$`，结果不二次展开 |
| service_id、project_id、依赖引用、分组名、枚举和结构键 | 不插值，保证身份及结构不随环境隐式变化 |
| 明确的 shell 脚本正文参数 | 原样交给声明 shell，不做 dw 插值；需要上下文通过环境或独立参数传入 |
| 恢复次数、时长和阈值等类型字段 | 使用 YAML 声明类型，不把插值字符串隐式转换成数字 |

命令对象增加可选 `literal_args` 索引列表，使用 `command` 从 0 起的下标，缺省为空；显式 shell 正文参数必须列入其中，其内容完整保留，既不展开 `${VAR}`，也不折叠 `$$`。索引越界/重复报错。加载器不凭发现 `sh`/`bash` 或 `-c` 就猜哪些字符串需要二次解释；该标注只是配置插值边界，不改变参数数组的 OS 执行方式。

普通 `command` 每项始终为一个参数，不作拆词、通配符、管道或重定向处理。`DW_PROTOCOL`、`DW_REQUEST_FILE` 属执行模块保留变量，业务配置不得覆盖。配置 Schema 将 literal_args 作为命令字段统一登记，不能只在某个动作的宽松解析中偷偷接受。

敏感环境值在私有 FrozenCandidate 中保存，以便配置交接复用同一执行环境；公开查询只返回掩码与来源。脱敏摘要不能用于实际执行，也不能从公开值重算私有配置摘要。仅脱敏命令参数不足以防止业务脚本自行输出秘密，输出访问仍遵守对应配置。

## 5. 类型、能力和引用校验

| 类别 | 关键检查 |
|---|---|
| 项目与身份 | schema_version 支持、project_id 合法、service_id 唯一；展示名不作持久键 |
| mode | Foreground/Daemon 明确；不能以“缺少 run 就猜后台” |
| foreground | 长期 run 命令及停止/清理策略；不套用有限脚本总运行超时，不声明任意 PID 接管 |
| daemon | 可靠 inspect/PID 定位和必需管理能力；response 显式选择 dw-script-v2、dw-script-v1 或适用的 exit_code；inspect/check 必须结构化，未声明的 exec check 仍默认 v1；前后条件依脚本协议 |
| 可选动作 | reload/restart 仅声明后可用；不支持时拒绝，不隐式替代；强组重启另检可拆分能力 |
| 检查 | exec 或 HTTP 类型清楚、有限超时、实例关联、正阈值及合法宽限；不接受 ready 条件 |
| 恢复 | max_attempts 正整数、基本间隔必填、稳定窗口与退避可选且各字段有界（fast_attempts 为正整数、间隔严格递增语义清晰）、开关独立；on_hang 缺省 observe |
| 依赖 | 引用存在、无环、order/after/strong 明确；范围外引用不能在加载时被删除；`after` 仅排先后 |
| 分组/目标 | 引用配置服务与已声明分组；`after` 形成阶段且与依赖合并判环；重复项保留首次出现；空集合不转为全部，不用运行进程反推成员 |
| 状态 hooks | 四个已知通知名、有限超时、合法重复间隔、退出码命令；无嵌套步骤，与命令级步骤独立 |
| 维护/工具 | 命名动作、参数类型、目标/冲突/暂停和截止时间；无任意循环/补偿语言 |
| 日志/终端/访问 | 来源及额度合法、保留敏感输出策略、各自超时；只读入口不能提供控制能力 |

后台受管动作缺强停能力时，接入/计划必须准确标示对应限制，不能承诺可完成受控停止；若某个具体流程必须具备强停能力，则执行前拒绝。只观察服务的检查能力仍可使用，存在管理命令不等于可执行它。disabled 项允许人工已支持动作，不能因为配置 disabled 就跳过其命令结构校验。

静态能力检查不能证明黑盒脚本的真实语义。PID 不存在判据、破坏性动作目标核对、专用 restart 的内部顺序及管道移交需完成 [脚本协议接入验收](../SCRIPT-PROTOCOL.md)，而非通过一次 JSON 反序列化宣告成立。

离线 validate 可以校验任意合法项目，不取得 manager 唯一权、不意味着该项目可同时启动。启动时仍须经过部署域准入：已有 manager 的同项目/同有效配置 `start`，且未指定范围或显式范围与当前纳入范围一致时，只返回 existing，不能借文件、路径或环境变化静默应用新配置。配置不同需显式 reload 或 apply；显式范围不同时提示独立管理操作；项目不同拒绝启动。`run` 遇任何活跃 manager 都拒绝，不作为配置应用入口。

## 6. 配置字段与运行控制的归属

| 改动 | 配置应用后的处理 |
|---|---|
| project_id 改变 | 不允许普通 config apply；必须显式退出旧 manager，处理旧项目状态及残留执行者，再通过同域准入启动新项目 |
| manager 启动方式或部署域入口改变 | 不属于业务配置应用；apply 保持原 detached/foreground 方式和原部署域，不能创建第二个 manager |
| 同一服务显示名或命令升级 | 保留 service_uid、人工意图、暂停、预算和未决限制 |
| enabled=false 或 management=observe | 限制自动/变更资格；旧状态不能把它改回 managed/enabled |
| enabled=true、恢复默认开启 | 不覆盖人工停服、暂停、预算耗尽或 SafetyBlock |
| 调整 max_attempts | 更新 limit，used/reserved 保留；降低上限不截断已用额度 |
| 新配置出现一个服务 | 只是配置候选，不自动纳入；显式选择纳入后才分配登记 UID |
| 后台服务移除 | 解除管理关系并保存历史，不停止其业务 |
| 前台服务移除或管理方式改变 | 先按旧配置、旧实际范围完成旧实例处置，再应用；未清理不遗弃 |
| 已解除服务重新使用同一 ID | 新登记 UID，旧历史不按同名自动继承；不同业务应使用新 ID |

配置加载器不分配 ServiceUid、不修改预算或 intent_revision。相关归并由 coordinator 在 state 快照中完成，引用候选 config_revision；“有效配置”和“当前控制结果”在查询中分栏，避免把运行暂停写回 YAML。

当前项目身份在一次 config apply 中不可改变；CLI 的预期 project_id、候选 project_id 和当前 manager 的身份必须一致。切换项目不等于抹掉旧项目的持久状态、前台清理责任或未决执行者；旧状态如何保存/处置必须在显式退出和后续启动中可见，不能通过新的状态目录绕开。正常退出保留的 daemon 不因换项目被自动停止或冒用原归属。

## 7. 冻结候选与显式应用

### 7.1 FrozenCandidate

候选包含 format/schema 版本、规范化 ProjectConfig、每动作解析后的私有执行环境、原始来源清单及摘要、固定根目录、candidate_digest。config_revision 从规范化有效行为与执行环境计算，candidate_digest 还绑定来源清单；即使有效值相同，也不据此跳过用户通过 apply 明确请求的重启。

摘要编码必须确定：映射键固定排序、列表保序、时长统一整数单位、路径固定、显式缺省展开一致；不包含生成时间等随机字段。摘要变化用来确认“就是被审阅的候选”，首版不将其扩展为全字段 diff。源文件不是被冻结可执行程序的二进制内容，应用前后程序文件仍可能变化；运行时校验不能省略。

ConfigApplyOperation 在候选之外绑定 deployment_id、原 project_id、旧 manager_run_id 和原 launch_mode；这些部署/启动事实不是业务配置摘要的可修改字段。即使候选内容相同，明确受理的 apply 仍执行管理器重启；重复 `start` 的 existing 结果则没有应用或重启副作用，两者不能混用。

### 7.2 内部接口

| 接口 | 输入 | 输出及边界 |
|---|---|---|
| LoadExplicit | 文件顺序、路径、字节额度、环境基线 | ProjectConfig/错误集合；无控制副作用 |
| ExplainEffective | 有效快照、字段路径/服务过滤 | 脱敏值、来源链；不重读磁盘当作当前配置 |
| FreezeCandidate | 校验后配置与来源/环境 | FrozenCandidate，不执行脚本 |
| StageCandidate | 候选、当前部署域/项目/旧 revision、容量额度 | 核对项目不变，通过 StorePort 得到持久 DurableRef；尚未等于 applied |
| PreviewApply | 候选、旧实际范围、控制视图及原 launch_mode | 前台中断/后台保留/移除/模式变化清单及确认摘要；明确保留 manager 启动方式 |
| SubmitApply | 原候选引用、确认摘要、预期旧版本/运行身份 | coordinator 持久 ConfigApplyOperation，绑定部署域及原启动方式；后续交接由生命周期模块执行 |

客户端预览不授予长期执行权。提交时若旧配置、实际范围或影响摘要变化，应返回需要重新预览的冲突；不能沿用旧确认偷偷增加将中断的前台服务。确认覆盖本次实际影响，不替用户纳入新增服务。

### 7.3 生效时序

1. 固定候选，验证，持久发布不可变附属文件。
2. 展示完整实际中断/保留范围，受理 ConfigApplyOperation，将候选引用、原部署域/项目、旧 run、原 launch_mode、交接身份与计划写入同一快照。
3. 旧 manager 依据旧配置和实际管理范围完成退出清理与提交，失败则继续可连接，不进入替换；保留 daemon，确认前台服务、工具和必要执行者已清理。
4. 按原 launch_mode 进入下表的唯一后继路径，始终使用同一冻结候选；客户端断线不改变该操作。
5. 后继逻辑 run 验证候选摘要并加载，在同域/同项目下可查询新 manager_run_id、原候选引用和对应 config_revision 时标 applied；每服务接续/计划启动结果单独展示。

| 原 launch_mode | 交接与完成约束 |
|---|---|
| detached（`dw start`） | 有限交接 helper 在成功回执、旧进程结束及唯一权交接条件满足后启动后台后继；helper 不提供常驻调度，不算第二个 manager |
| foreground（`dw run`） | 清理成功后由原进程受控 exec 替换为新逻辑 run，保留 OS PID、原前台监督关系及跨替换的唯一权；不转后台，不依赖旧 PID 1 退出后由 helper 补启 |

foreground 替换仍是管理器逻辑重启，旧会话和输出游标随 run 更新失效。`config apply --wait` 以新 run 与确认候选可查询判断 applied，不要求 PID 改变；普通 `manager shutdown --wait` 则仍要求被关闭管理器的真实 OS 进程结束。锁不能在受控 exec 边界提前释放，使竞争启动者插入。

交接失败不自动重放旧脚本或回滚业务；新运行加载失败保留候选和诊断，显式恢复原应用仍复用原候选身份。具体运行状态见 [管理器生命周期](04-MANAGER-LIFECYCLE.md)。

### 7.4 当前 run 内热加载

`dw config reload -f dw.yaml --yes --wait` 先调用 `POST /v1/config/reload-preview`，再以 `candidate_digest` 和预览的 `current_config_revision` 调用 `POST /v1/config/reload`。提交字段分别为 `confirm_digest` 和 `expected_config_revision`；候选文件或旧配置版本变化时返回 `stale_plan`，要求重新预览。热加载沿用管理器启动时的环境基线，不吸收调用 CLI 的临时环境。

热加载发布已确认的冻结候选，持久化当前配置引用后在原 run 内生效。成功响应的 `reload` 字段包含生效的 `config_revision`，无需轮询新 run。CLI 始终等待持久化完成，`--wait` 是兼容的显式等待选项，`--wait-timeout` 约束本次等待。客户端等待超时后应查询 `config show-effective` 确认当前配置，不能据超时断言热加载失败。

管理器 PID、manager_run_id、服务实例、前端会话、service_uid 和人工控制状态均保留。新命令、参数与环境用于后续执行；现有业务进程不自动重启。新增服务只进入配置，不自动分配登记或纳入管理。服务查询返回 `config_revision`，TUI 据此刷新配置声明，版本不变时不重复拉取。

已纳入、仍有实例记录或仍存在安全限制／待清理步骤的服务，不允许通过热加载移除或改变 `mode`。须先停止服务（包括 daemon）、解除管理并解决遗留清理，或改用 apply 的退出交接流程。已解除管理且无实例及遗留责任的服务允许变更，历史状态记录保留，后续接续时归并。有效的恢复限额变化保留已用额度，不重新授予预算。

项目 ID、项目根目录、`frontend_sessions` 和 `access` 不支持热改；权限变更需要重启以重新授权已有流式连接。以下 `limits` 字段由长期运行组件持有，修改时须使用 apply：`log_history_bytes`、`log_history_records`、`max_line_bytes`、`max_operations_in_flight`、`max_sessions`、`check_concurrency`、`max_state_bytes`、`manager_log_bytes`、`manager_log_keep`。其他 `limits` 字段可随候选切换。项目身份改变仍要求退出并显式启动新项目，apply 也不能更换项目。

`config apply` 的重启、交接与完成判据保持原有行为。业务 `service reload` 仍只执行该服务声明的命令，`SIGHUP` 仍触发正常退出；两者均不承担管理器配置热加载。

## 8. 错误与诊断

错误结构包含 code、source_id、field_path、line/column、service_id（可空）、阶段和脱敏说明；例如 duplicate_key、unknown_field、invalid_type、missing_env、dependency_cycle、unsupported_capability、candidate_changed、source_unreadable。一次校验可收集有界的独立错误；达到上限明确提示截断，不假报仅有这些错误。

依赖环提供形成环的服务路径；缺失变量列出变量名和字段位置，不显示其他环境值。禁用服务中的非法字段仍返回位置。所有查询区分“运行中的配置”“尚未应用的候选”，不能显示磁盘新文件值却标为当前生效。

## 9. PC 参考与验收

PC 的 [加载分阶段](/Users/zhouyuan/Develop/github/process-compose/src/loader/loader.go:24) 和 [合并实现](/Users/zhouyuan/Develop/github/process-compose/src/loader/merger.go:155) 提供组织参考，源码基线为 `190d0262d156e3727206cbacce38c03adf409450`。dw 使用自己的节点合并契约：不照搬 WithAppendSlice、按零值判断覆盖、隐式配置发现或继承文件扩展。Rust 领域配置与解析节点分离，解析器候选仍需验证重复键、别名与位置保留能力。

| 验收场景 | 必须满足 |
|---|---|
| 多层 false/0/空列表/null/空映射 | 按表生效或明确报错，不回退合法显式值、不隐式删除服务 |
| 非法基础层被合法覆盖、禁用服务字段错误 | 不隐藏错误；缺必需字段在完整合并后判断 |
| 锚点/别名、重复键、超深或循环输入 | 有界解析、来源可追踪、明确拒绝非法结构 |
| 含空格/等号/模板符号、同层 env 引用、shell 正文 | 无隐式执行/拆词/二次插值，无服务间环境污染 |
| 校验期间文件变化、候选冻结后源文件变化 | 不混入后续内容；应用同一已确认候选 |
| 配置应用时新增纳入对象/改变旧实际范围 | 旧确认不能扩大中断范围；要求重新预览 |
| 移除前台/后台、改变 mode、重用 service_id | 旧范围正确处置、UID 归属正确、后台不被擅停 |
| limit 下调、恢复开关与旧暂停冲突 | 不清零 used/reserved，不覆盖人工意图或安全限制 |
| 声明或调整稳定窗口、退避字段，及非法值（0 次、逆序间隔、窗口过短） | 未声明时保持单一固定间隔语义；非法值在加载期明确报错，不做静默截断，不把 0 解释为无限 |
| 不同项目/文件/目录/环境发起启动或 apply | 不创建第二个 manager；同配置 start 无应用副作用；项目变化不能借 apply 偷换 |
| detached 与 foreground 分别应用候选，等待中客户端离开 | 同一候选接续，保持原启动方式；foreground 同 PID 更新 run 且唯一权连续，无后台化或 PID 1 退出后补启 |
| 当前 run 热加载候选 | PID、run、服务实例、会话与人工意图不变，新配置经持久化后可查询，新增服务不自动纳入 |
| 热加载非法候选、预览过期或不兼容字段 | 拒绝且保留旧配置，明确所需处理，不自动退化为重启 |

本模块承接 F01、F02、F05、F11、F14，重点对应 A01、A17—A19、A22—A23、A39、A44、A50、A57、A61、A63—A64、A66—A67。技术门槛是严格解析/合并夹具、确定性候选摘要、并发修改与跨管理器候选一致性验证；不会以成功加载 YAML 代替业务脚本接入验收。

## sequences

`sequences.<名称>` 声明复合操作：一次调用对应一个 operation，`stages` 按声明顺序执行；已经完成阶段的业务效果不自动回滚。

```yaml
sequences:
  clean_start:
    targets_from: runtime
    pause_recovery: true
    on_stage_failure: stop
    timeout: 10m
    stages:
      - task: cleartsm
      - operation: start
```

| 字段 | 默认 | 说明 |
|---|---|---|
| `stages` | — | 必填，1..=8 项；过少为空错误，过多为 `limit_exceeded` |
| `targets_from` | `runtime` | 只接受 `runtime`；静态目标为 `unsupported_capability` |
| `pause_recovery` | `true` | 整个 operation 期间抑制自动恢复 |
| `on_stage_failure` | `stop` | `stop` 跳过其余阶段，`continue` 允许普通失败后继续；取消、整体超时、存储失败和安全阻塞始终停止新阶段 |
| `timeout` | `10m` | 整个 operation 的期限，与各阶段自身命令超时叠加生效 |

阶段对象恰有一个键：

| 写法 | 校验 |
|---|---|
| `task: <名称>` | 必须已声明于 `actions`，否则 `unknown_reference`；不得含必填参数，否则 `unsupported_capability` |
| `operation: start\|restart` | 其他取值为 `invalid_value`；`stop` 不在允许集内 |

声明期还拒绝：序列名与 `actions` 重名、与内置服务动词（`start`/`stop`/`restart`/`reload`/`include`/`exclude`/`list`/`plan`/`deps`/`help`）重名。两者都会让 `dw service <动词>` 产生歧义或不可达的声明。

序列在 `actions` 之后解码，跨引用和必填参数约束只在合并后的配置上检查，各层仍独立检查字段结构。阶段不嵌套，`sequences` 中不能再引用 `sequences`，也不接收调用参数。任务阶段遵守 action 自身的期限，且不会延长序列整体期限。

该字段为纯新增：未声明 `sequences` 的配置行为与 `schema_version: 2` 的既有语义完全一致，`schema_version` 不变。

