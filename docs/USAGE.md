# dw 使用指南

第一次使用，可先编译 `dw`，运行仓库自带的三个服务，再查看它们的状态和日志。已有自己的服务时，可直接看[项目配置与服务接入](#为自己的项目写配置)。

## 编译

源码构建需要 Rust 1.89 或更新；运行发布版 `dw` 不需要安装 Rust。Tencent Linux x86_64（内核 3.10、glibc 2.17）的构建、发布验证、跨用户授权及 systemd 219 注意事项见 [Linux 部署与发布](LINUX.md)。

先准备稳定版 Rust、Cargo 和系统 C 链接器。首次安装可使用 rustup，已有工具链过旧时可运行 `rustup update stable`。macOS 缺少编译工具时，可用 `xcode-select --install` 安装 Command Line Tools。[Rust 安装说明](https://rust-lang.org/learn/get-started/) · [Apple 命令行工具安装说明](https://developer.apple.com/documentation/xcode/installing-the-command-line-tools/)

从仓库根目录构建并确认二进制可用。

```sh
cargo +stable build --release --locked
export PATH="$PWD/target/release:$PATH"
dw --version
```

产物是 `target/release/dw`，`dw --version` 显示当前版本号。上面的 `PATH` 只在当前 shell 及其子进程生效。若要在其他终端长期使用，可以把这个二进制安装到自己的 `PATH` 目录中。要运行仓库测试，执行 `cargo +stable test --locked`，端到端和终端测试需要环境允许创建本地 Unix 套接字和 PTY。

## 固定程序使用的部署目录

可以在 `dw` 可执行文件旁放一个名为 `deployment-root` 的纯文本文件，内容为部署目录路径。路径可以是绝对路径，也可以相对 `dw` 所在目录；切换终端的工作目录不影响它。例如程序位于 `income_runtime/scripts/dw`，管理器部署在 `income_runtime/.dw-collection`，在 `scripts` 目录中设置一次：

```sh
printf '%s\n' '../.dw-collection' > deployment-root
./dw deployment show
./dw status
```

已有管理器可直接查询，无需重启。首次创建新部署时，再执行 `./dw deployment init` 和 `./dw start -f <服务配置.yaml>`。

部署目录按以下优先级选择：

1. `--root <目录>`。
2. 非空的 `DW_ROOT` 环境变量。
3. 可执行文件旁的 `deployment-root` 文件。
4. `/etc/deamon-watch/deployment-root` 文件。
5. 平台默认目录：macOS 为 `/Library/Application Support/deamon-watch`，Linux 为 `/var/lib/deamon-watch`。

路径文件缺失、无法读取或内容为空时继续使用下一项。`dw deployment show` 的 `source` 字段会显示来源，程序旁配置为 `exe:deployment-root`。通过符号链接调用时，读取实际二进制所在目录的配置。`--root`、`DW_ROOT` 和系统配置中的相对路径仍以当前工作目录为基准。服务 YAML 继续由 `-f` 显式指定。

同一机器或独立容器只允许一个管理器。`--root` 选择状态存储位置，不创建新的管理域；客户端从固定发现套接字取得实际管理器位置，并核验内核提供的对端 PID／UID；共享锁文件的内容只作诊断，不用于路由控制请求。macOS 的锁位于 `/tmp/deamon-watch-manager.lock`；Linux 锁名带 PID namespace 标识，以区分独立容器；同目录下对应的 `.discover.sock` 提供只读发现。不使用用户的 `TMPDIR`，也不能删除锁文件来解锁。异常退出若留下其他用户拥有的发现套接字，会明确拒绝启动，须由其所有者确认失效后清理；不会绕过它另开管理器。前台配置交接连续保留域、目录和项目三把锁。

升级到 0.3.0 前，应先明确退出仍运行的旧版管理器；旧二进制没有新的域锁，无法通过升级文件追溯限制它。状态格式保留原字段，新清理记录有兼容缺省值。`DW_ROOT` 是 dw 的路由选项，不再默认继承为业务环境或配置插值来源；业务路径使用独立环境变量，或在 YAML／env_files 中显式声明。

## 跑通仓库示例

示例中，前台服务 `api` 依赖后台服务 `db`，前台服务 `worker` 又依赖 `api`。配置使用 `/usr/bin/python3` 和 `/bin/sh`。如果 Python 安装在其他位置，将下方示例副本的 `dw.yaml` 中所有 `/usr/bin/python3` 改为实际解释器的绝对路径。参见[示例配置](../examples/demo/dw.yaml)。

**1. 在独立目录准备示例。** 从仓库根目录运行下面这组命令，后续示例命令沿用同一个终端。这样每次演练都有自己的数据库 PID 文件、日志和管理器状态。

```sh
DEMO_DIR=$(mktemp -d /tmp/dw-demo.XXXXXX)
mkdir "$DEMO_DIR/project"
cp -R examples/demo/dw.yaml examples/demo/admin "$DEMO_DIR/project/"
cd "$DEMO_DIR/project"
export DW_ROOT="$DEMO_DIR/deploy"
export DEMO_STATE_DIR="$DEMO_DIR/project/run"
dw deployment init
```

`DW_ROOT` 指定管理器的部署目录，用来保存锁、套接字和项目状态。一个部署目录同时只运行一个管理器，管理一个项目。`DEMO_STATE_DIR` 是示例脚本存放 `db.pid`、`db.identity.json` 和 `db.log` 的目录。旧版示例如仍有只记录 PID 的在运行实例，先用原脚本正常停止，再切换示例；新版不会仅凭 PID 认领旧实例。若另开终端查看，先用 `echo "$DW_ROOT"` 记下部署目录的绝对路径，在新终端设置相同的 `DW_ROOT`，也可以每次使用 `dw --root <部署目录> …`。正式部署请选择持久、可写的目录。

**2. 校验配置并启动。** 校验会解析 YAML、检查字段和依赖关系。看到 `valid: project demo (3 services)` 后，启动管理器，再等待三个业务进程。

```sh
dw config validate -f dw.yaml
dw start -f dw.yaml
dw wait -s db,api,worker --condition alive --timeout 30s
dw status
```

`start` 以后台方式启动管理器，首次使用这个部署时，默认纳入配置中的所有服务并启动其中启用且允许管理的服务。`status` 应显示三行，`db` 的 `MODE` 为 `daemon`，其余两行为 `foreground`，三者的 `LIVE` 均为 `alive` 且有 PID。`wait` 检查的是进程存活，应用能否对外提供服务还要用业务自身的探针确认。

**3. 读取两种业务日志。** `api` 的标准输出由 dw 直接采集。`db` 写入自己的 `run/db.log`，在配置中为这个文件声明的日志源名是 `main`。

```sh
dw logs --service api --tail 5
dw logs --service db --source main --tail 5
```

分别可看到 `api tick` 和 `db tick`。刚启动时文件日志可能还没有新行，可在对应命令末尾加 `--follow` 等下一条，按 Ctrl-C 退出跟随。要浏览服务列表和日志，可运行 `dw tui --read-only`，用方向键选服务、`?` 查看帮助、`q` 退出主界面。

`main` 是配置给日志来源起的名字。服务有多个轮转文件时，也可以把它们归入同一个来源，见[持续读取轮转日志](#持续读取轮转日志)。

**4. 结束演示。** 如果还要试后面的日常操作或配置更新，把这一步留到最后。

```sh
dw manager shutdown --stop-daemons db --wait
dw instances list
```

第一条会停止前台服务、交互工具及点名的 `db`，等待管理器实际退出。`--stop-daemons` 可写稳定 ID，也可写 `@分组`（例如 `--stop-daemons @backend`），还可逗号组合；`--all-daemons` 表示一并停止全部已纳入的后台服务。两者互斥；分组为空、未知或展开结果与当前纳入范围不一致时直接报错，不会退化成“停掉全部后台”。此时 `instances list` 应显示 `no manager in deployment`。平时若要保留后台业务，用 `dw manager shutdown --wait`，下次管理器启动时会重新检查仍在运行的 daemon。显式停止 `db` 会保存停服意图。复用该部署做下一次演示时，可在管理器启动后执行 `dw service start -s db --wait`。

## 为自己的项目写配置

配置使用 `schema_version: 2`。所有可执行命令统一声明为 `command` 数组，包括前后台服务、执行型检查、维护步骤、前后置步骤和交互工具。`daemon` 保留固定生命周期动作，`actions.<名称>` 声明自定义维护操作。

### 从 0.5 及更早版本升级配置

0.6.0 删除 YAML 命令对象的 `argv` 字段，不提供别名兼容。升级时，逐一检查所有 `-f` 输入文件：

1. 将命令对象的 `argv` 键改为 `command`，保留原数组元素和顺序。不要替换脚本正文、环境变量或业务参数中的同名文本。
2. 将已声明的顶层 `schema_version: 1` 改为 `schema_version: 2`；只补充部分字段的覆盖文件仍可省略此字段。
3. 使用新版本执行 `dw config validate -f dw.yaml` 和 `dw config show-effective -f dw.yaml`，多文件部署传入完整且顺序一致的 `-f` 列表。
4. 明确退出旧版管理器后，用新版本和迁移后的配置重新启动。旧管理器不能通过配置热加载获得新字段支持。

每个配置层都校验旧字段；即使后续文件提供了 `command`，残留的 `argv` 仍会报错并指出字段路径。`show-effective` 和配置 API 的命令字段统一输出 `command`。版本升级保留历史冻结配置和待重试清理任务的读取能力；无需手工替换状态文件中的字段。

### 可以在前台运行的程序

在自己的项目目录新建 `dw.yaml`。下面是完整配置，可直接运行。接入实际服务时，把 `foreground.run.command` 换成业务程序的前台启动命令，保留 stdout/stderr 用于日志。dw 跟踪这个长期运行的进程，程序本身无需实现脚本协议。若使用启动脚本，可用 `exec` 执行最后的业务命令，保持进程身份。

```yaml
schema_version: 2
project_id: heartbeat-demo
services:
  heartbeat:
    mode: foreground
    foreground:
      run:
        command: [/bin/sh, -c, 'while true; do echo heartbeat; sleep 2; done']
        literal_args: [2]
      stop_timeout: 5s
```

在放置这个文件的目录运行以下命令。这个项目使用单独的部署目录。`dw run` 会占用当前终端，适合用作容器入口或交给外部服务管理器托管。交互试用时按 Ctrl-C 触发正常停机。

```sh
dw config validate -f dw.yaml
dw --root "$HOME/.dw-heartbeat" deployment init
dw --root "$HOME/.dw-heartbeat" run -f dw.yaml
```

在另一个能找到 `dw` 的终端运行 `dw --root "$HOME/.dw-heartbeat" logs --service heartbeat --follow`，每两秒应看到一行 `heartbeat`。前台服务的默认停止信号为 `SIGTERM`，应允许程序在 `stop_timeout` 内完成清理。

### 路径、参数和多文件配置

| 要配置什么 | 写法与解析规则 |
| --- | --- |
| 项目与服务的身份 | `project_id` 标识项目，`services` 下的键是 `-s` 使用的服务 ID。为同一个项目保留稳定的 ID。 |
| 业务文件的位置 | YAML 的 `root_dir` 默认是第一个 `-f` 文件所在目录。服务的 `cwd` 相对此目录解析。命令默认在服务的 `cwd` 下执行，日志文件、配置源和 PID 文件的相对路径也以这个目录为基准。 |
| 命令与环境 | `command` 是必填的非空数组，第一项是可执行程序，后续项是独立参数；不接受单个命令字符串。整数参数沿用转为文本的规则。需要管道、循环或重定向时显式使用 shell。配置支持 `${VAR}` 插值；Shell 正文用 `literal_args: [2]` 原样传入，表示跳过第 3 项的插值并保留 `$$`。项目和服务可通过 `env` 或 `env_files` 提供变量。 |
| 环境差异 | 例如 `dw config validate -f dw.yaml -f production.yaml`。文件按顺序合并，同名映射逐键覆盖，列表整体替换。启动和应用时传同一组 `-f` 参数。`dw config show-effective -f dw.yaml -f production.yaml` 可以在启动前查看合并结果。 |
| 服务依赖与分组 | 示例中的 `api.depends_on` 指向 `db`，`worker` 与 `api` 使用强依赖。同次操作中按依赖顺序启动、反序停止。强依赖组中某一步失败会阻止组内后续步骤。启动时，所选范围外的依赖需要已经存活。`groups.backend: [api, worker]` 让两者可用 `-s @backend` 一起选中。三种耦合与分组阶段的差别见[依赖耦合与分组阶段](#依赖耦合与分组阶段)。 |

### 在 start 和 restart 时传递启动参数

从 0.18.0 起，可在服务上设置 `allow_runtime_args: true`，允许有控制权限的调用方给启动程序追加参数。默认关闭。也可在 `defaults` 中设置，单个服务显式设置 `false` 可覆盖默认值。

```yaml
schema_version: 2
project_id: example
services:
  svc:
    mode: foreground
    allow_runtime_args: true
    foreground:
      run:
        command: [./server, --config, server.yaml]
```

服务已纳入管理且处于停止状态时，下面的 start 会执行 `./server --config server.yaml --port 9000`。服务已在运行时，需要改变参数请用 restart。

```sh
dw service start -s svc -- --port 9000
dw service plan restart -s svc -- --port 9001 --name "hello world"
dw service restart -s svc --wait -- --port 9001 --name "hello world"
dw service restart -s svc --wait
dw service restart -s svc --reset-args --wait
```

第一个 `--` 分隔 dw 选项和程序参数。`--wait`、`--yes`、`--format json` 等 dw 选项要放在分隔符之前。之后每项都是独立参数，保留空字符串、重复项、空格和其他 `--`。dw 不做二次拆词、环境变量插值或通配符展开。所在终端的 Shell 仍会先处理引号和变量，传递字面量可使用单引号。最多 128 项，合计最多 16 KiB UTF-8 文本，不能包含 NUL。

| 操作 | 已保存的启动参数 |
| --- | --- |
| start / restart 带 `--` 和新参数 | 整体替换之前的动态参数，追加到 YAML 的固定命令之后 |
| start / restart 省略动态参数 | 沿用每个目标各自的参数 |
| start / restart 加 `--reset-args` | 清空动态参数，只使用 YAML 命令。不能同时提供新参数 |
| 普通 stop、exclude | 清空该服务的动态参数 |
| `stop --until-recovery`、恢复暂停／解除／预算重置 | 保留 |
| 故障拉起、卡死重启、manager 重新启动、sidecar 启动、配置 reload / apply | 保留，下一次启动时追加到当时有效的基础命令 |

动态参数不会删除 YAML 中的同名选项。建议将可变的端口等选项留给调用方传入。已运行实例收到相同动态参数的 start 会返回 noop。参数不同，或现有 daemon 为外部接管、无法核实参数时，带参数的 start 返回冲突（退出码 8），需要使用 restart。无参数 start 沿用已有的幂等行为。

`dw service restart -s @backend --yes --wait -- --debug` 会将同一组参数传给所有目标。任一目标未授权时整组请求拒绝，已运行服务不会因此停止。参数只交给前台 run、后台 start 或单目标专用 restart。组合重启只在启动阶段传参。stop、force_stop、检查、通知和命令前后步骤都不会收到额外参数。daemon 管理脚本需要自行将收到的参数传给业务程序，例如 Bash 中先用 `shift` 消费动词，再将 `"$@"` 转交给程序。

新参数与启动意图同时保存，受理后即使本次启动失败，后续故障恢复仍沿用新值。关闭 `allow_runtime_args` 前先用 `dw service restart -s svc --reset-args --wait` 或普通 stop 清空参数。如果关闭授权的配置导致 manager 拒绝启动，先恢复原授权配置启动 manager，清除参数后再切换配置。

`dw status --format json` 的 `runtime_arg_count` 显示当前保存的参数数量。操作查询通过 `runtime_arg_counts` 按服务显示数量。运行参数不改写 YAML 和有效配置摘要。实际参数保存在私有状态及操作记录中，也可能出现在系统进程列表或业务程序自己的输出里，不宜用来传递密钥。

接口 `POST /v1/plans`、`POST /v1/operations` 对 start/restart 接受相同的 `runtime_args` 字符串数组。省略字段表示沿用，空数组表示清除，非空数组表示替换。例如 `{"action":"restart","targets":["svc"],"runtime_args":["--port","9000"]}`。预览和提交须使用一致的参数与顺序。动作的 `--param` 和序列声明维持原有规则。

升级到 0.18.0 首次接续会备份并迁移状态至格式 4。旧二进制无法直接读取新状态。YAML schema 保持 2，开启授权的冻结候选使用格式 4，未开启授权的配置保留原来的序列化和摘要。

### 项目默认配置与服务覆盖

从 0.8.0 起，`defaults` 支持 `mode`、`daemon`、`checks`，并保留原有的 `recovery`、`stop_timeout`、`confirmation`；0.10.0 增加了 `logs`，0.21.0 增加了 `configs`。先按 `-f` 顺序合并文件，再把项目默认值补入各服务：**服务显式字段 > 项目默认字段 > 内置默认值**。后一个文件中的项目默认值也不会覆盖服务已经声明的字段。

```yaml
schema_version: 2
project_id: example

env:
  LANG: C.UTF-8

defaults:
  mode: daemon
  daemon:
    inspect: {response: dw-script-v2, timeout: 10s}
    start: {response: exit_code, timeout: 150s}
    stop: {response: exit_code, timeout: 45s}
    confirmation: {interval: 250ms, timeout: 30s}
    watch_interval: 800ms
  checks:
    hang:
      exec: {response: dw-script-v2}
      interval: 20s
      timeout: 25s
      failure_threshold: 3
  recovery:
    max_attempts: 10
    on_hang: restart

services:
  dbproxy:
    daemon:
      inspect: {command: [/path/admin.sh, dbproxy, inspect]}
      start: {command: [/path/admin.sh, dbproxy, start]}
      stop: {command: [/path/admin.sh, dbproxy, stop]}
    checks:
      hang:
        exec: {command: [/path/check.sh, dbproxy]}
  tconnd:
    daemon:
      inspect: {command: [/path/admin.sh, tconnd, inspect]}
      start: {command: [/path/admin.sh, tconnd, start], timeout: 60s}
      stop: {command: [/path/admin.sh, tconnd, stop]}
    checks:
      hang: {enabled: false}
```

示例中的脚本路径需替换为实际路径。`daemon` 可以提供完整命令或只提供超时、响应格式及前后步骤；最终服务必须满足对应模式的完整性约束。默认命令在继承服务的 `cwd` 和最终环境中解析，`${VAR}` 仍按既有规则加载期展开。服务上下文插值见下文 `${DW_SERVICE_ID}`，参数数组仍不做隐式 Shell 展开。

嵌套对象逐字段合并，列表整体替换。例如服务只写 `daemon.start.timeout` 时仍继承默认的响应格式和前置步骤；写 `daemon.start.before: []` 会清空默认前置步骤。空对象 `{}` 保留已有默认字段，`null` 不能作为通用的关闭或清空方式。显式选择 `mode: foreground` 的服务不继承 `defaults.daemon`，需要声明自己的 `foreground.run`。

当 `recovery.on_hang: restart` 生效时，只有同一实例的有效连续失败达到阈值，且已过启动宽限期，才允许重启。探针返回未知或检查失败无法判定时会打断连续计数。界面可保留上次确认的卡死结论供诊断。解除恢复暂停后，若最新检查为未知，需要重新积累有效失败次数。

`checks.hang.enabled` 缺省为 `true`。设为 `false` 会关闭检查及对应的卡死恢复，即使继承了 `recovery.on_hang: restart`；进程退出后的普通自动恢复仍由 `recovery.enabled` 控制。关闭的检查仍校验已声明字段的结构和合法值，但不要求完整命令、URL 或执行环境；可在单服务或后续文件中用 `enabled: true` 重新开启，届时必须具备完整检查配置。`config reload` 支持关闭或重新开启检查。

原 `defaults.confirmation` 仍映射到 `daemon.confirmation`，逐字段优先级为服务 `daemon.confirmation` > `defaults.daemon.confirmation` > `defaults.confirmation`。原 `defaults.stop_timeout` 仍映射到 `foreground.stop_timeout`。公共环境变量继续放顶层 `env`，服务 `env` 按变量覆盖；顶层环境也会传给维护动作和工具。

### 服务配置中的 `${DW_SERVICE_ID}`

从 0.9.0 起，服务普通 `command` 参数中的 `${DW_SERVICE_ID}` 在加载时绑定为 `services` 下的服务 ID。它复用运行时上下文名称，相同目录布局的服务可以共用完整命令：

```yaml
defaults:
  mode: daemon
  daemon:
    start:
      command: [bash, "/data/home/user00/next/${DW_SERVICE_ID}/script/admin.sh", start]
      cwd: "/data/home/user00/next/${DW_SERVICE_ID}/script"  # 0.14.0 起支持
      response: exit_code
      timeout: 150s

services:
  teamsvr: {}
  zonesvr:
    daemon:
      start: {timeout: 260s}
```

这是 start 配置片段，完整配置还需声明 inspect 和 stop。展开后 `teamsvr` 使用 `/data/home/user00/next/teamsvr/script/admin.sh`，`zonesvr` 使用 `/data/home/user00/next/zonesvr/script/admin.sh`，两者分别保留 150s、260s 超时。花括号出现在 YAML 行内数组中时，参数要加引号。

从 0.14.0 起，服务 `cwd` 和服务命令的 `cwd` 字段也使用同一套展开规则。所有 `-f` 文件与 defaults 合并后，先按最终服务 ID 绑定原文引用，再进行既有环境插值与路径解析；服务 ID 始终取 `services` 下的键，不受 `display_name` 或同名用户环境变量影响。相对路径保留原来的基准：服务 cwd 相对项目根目录，命令 cwd 相对服务 cwd，服务 env_files 路径相对项目根目录。

| 配置位置 | `${DW_SERVICE_ID}` 支持情况 |
| --- | --- |
| 服务 `cwd`、`env_files` 文件名列表、`env` 值 | 支持；环境变量名保持原文 |
| 服务命令的普通 `command` 参数、`cwd`、`env` 值 | 支持；覆盖 daemon 的 inspect/start/stop/force_stop/restart/reload、foreground.run/stop、checks.hang.exec、四类状态 hook 及 before/after_success/after_failure/cleanup 步骤 |
| `daemon.pid_file.path`、`logs.path/paths/exclude` | 支持精确路径和通配符路径 |
| `configs[].path` | 支持服务 ID 和环境变量，按目录或文件的字面路径解析 |
| `daemon.pid_file.expect_exe` | 支持服务 ID，其他文本保持字面值 |
| `checks.hang.http.url` | 支持服务 ID及既有环境插值 |
| `checks.hang.http.body_contains`、服务 `display_name`、`resource_key` | 支持服务 ID，其他 `${VAR}` 继续作为字面文本 |
| 服务环境文件的值 | 未加引号、双引号值支持；单引号值原样保留 |
| `literal_args` 指定的命令参数 | 原样保留，由脚本自身处理变量 |
| 配置键、服务、日志源和配置源的 ID、depends_on、分组成员、枚举和类型字段 | 不作为服务模板展开 |
| actions 步骤的 command/cwd/env 及其前后步骤、cleanup | 从 0.16.0 起按当前目标在执行时绑定，见下文 |
| 项目 `root_dir/env/env_files`、tools、sequences | 没有唯一的加载期服务上下文，不自动绑定服务 ID |

公共模板仍按各字段既有的 defaults 支持范围声明，例如 `defaults.daemon.start.cwd`、`defaults.checks.hang.exec.cwd`、`defaults.hooks.on_down.cwd`。服务级 `cwd`、`env`、`env_files` 放在具体服务下；本次不新增对应的 defaults 字段。命令对象本身只支持 `env`，不支持 `env_files`。

| 位置与写法 | 含义 |
| --- | --- |
| 普通 command 参数中的 `${DW_SERVICE_ID}` | 加载时绑定为当前服务 ID，例如 `zonesvr` |
| 普通 command 参数中的 `$${DW_SERVICE_ID}` | 原有 `$$` 转义，产生字面文本 `${DW_SERVICE_ID}` |
| 普通 command 参数中的 `$DW_SERVICE_ID` | 原样传入；dw 的环境插值需要花括号 |
| `literal_args` 指定的 Shell 正文 | 原样交给 Shell，执行时由 Shell 展开 `$DW_SERVICE_ID` 或 `${DW_SERVICE_ID}` |

其他 `${VAR}` 保持所在字段既有的环境插值或字面语义；环境变量展开结果不再次替换服务 ID。所有支持字段中，`$${DW_SERVICE_ID}` 产生字面文本 `${DW_SERVICE_ID}`。展示名、资源键、进程名约束和 HTTP 匹配内容只解释这个服务 ID 引用及其转义，保留其他美元文本。服务环境文件的单引号值完全原样保留，与 YAML 字符串外层引号的含义不同。

维护动作从 0.16.0 起支持普通 command/cwd/env 中的 `${DW_SERVICE_ID}`，也可以继续使用显式 Shell 中的 `$DW_SERVICE_ID` 或脚本请求上下文。Shell 正文可继续用 `literal_args: [2]` 保持原样，并通过独立参数 `"${DW_SERVICE_ID}"` 传入服务名。新支持字段中原来依赖用户自定义 `DW_SERVICE_ID` 的配置，升级后改用真实服务 ID；若需要用户值，请改用自定义变量名。

用 `dw config show-effective -f dw.yaml --format json` 可查看各服务已经展开的命令、cwd 和路径；环境值继续脱敏。候选存储最终值，热加载后用于后续命令，不自动重启已有实例。不引入 `{SERVER}` 等额外模板语法。

### 公共日志规则与服务 ID

从 0.10.0 起，`logs` 的 `path`、`paths`、`exclude` 支持 `${DW_SERVICE_ID}`，可将相同目录布局提取到 `defaults.logs`：

```yaml
defaults:
  logs:
    - id: stderr
      paths: ["/data/home/user00/next_running/log/${DW_SERVICE_ID}/others/*stdoutput*.log"]
    - id: admin
      path: "/data/home/user00/next/${DW_SERVICE_ID}/script/${DW_SERVICE_ID}_admin.log"

services:
  battlesvr: {}  # 命令等配置已由其他 defaults 字段提供
  zonesvr: {}
```

这是日志配置片段。`battlesvr` 展开后读取 `/data/home/user00/next_running/log/battlesvr/others/*stdoutput*.log` 以及 `/data/home/user00/next/battlesvr/script/battlesvr_admin.log`；`zonesvr` 自动使用自己的目录与文件名。日志源 `id`（例如 stderr、admin）保持原文。

服务省略 `logs` 就继承整个默认列表；显式 `logs` 整体替换默认列表，`logs: []` 关闭该服务的文件日志采集。列表不按日志源 ID 合并，因此只改一项时也要写出该服务想保留的全部日志源。多文件先按文件顺序合并列表，再应用 defaults；默认列表中的每项须完整声明 id 和 path/paths，并校验错误，不会因服务覆盖而被忽略。

先绑定真实服务 ID，再做其他 `${VAR}` 环境插值和路径/glob 校验。同名用户环境变量不能改变绑定结果，环境展开结果不二次替换；`$${DW_SERVICE_ID}` 可保留字面文本 `${DW_SERVICE_ID}`。`path` 仍表示单个字面文件，`paths`/`exclude` 仍表示 glob；相对路径以各服务 cwd 为基准，文件轮转与采集规则不变。

### 多行 Shell 命令

下面是 `daemon.reload` 片段，路径和服务名需替换为实际值，完整服务仍需原有的定位、启动和停止配置：

```yaml
daemon:
  reload:
    command:
      - /bin/sh
      - -c
      - |
        /path/oper.sh proc-oper sync_bin_only server01 >> /path/oper.log &&
        /path/oper.sh proc-oper reload server01 >> /path/oper.log
    literal_args: [2]
    response: exit_code
    timeout: 60s
```

`|` 把多行正文作为一个数组元素，Shell 语义来自显式的 `/bin/sh -c`。这里的 `&&` 表示同步成功后才执行 reload；使用 `;` 则会在同步失败后继续执行。需要 Bash 扩展语法时显式使用 `/bin/bash`。

`response` 与命令写法独立：传统脚本可用 `exit_code` 并输出普通日志；`dw-script-v2` 必须在 stdout 输出一个合法 JSON 响应，诊断写 stderr，不能把协议 stdout 全部重定向走。`inspect` 仍须返回结构化响应，或者使用 `pid_file` 定位进程。只需表达“先同步再 reload”时，也可以将同步命令放到 reload 的 `before`，分别配置超时并记录结果，见[命令级前后置步骤](#命令级前后置步骤)。

### 内置全量选择 `@all`

`@all` 和 `group:all` 含义相同。自 1.0.2 起，**对已有服务执行操作时，内置全选只选择已纳管的服务**。用 `dw status` 查看纳管范围，`INTENT` 为 `excluded` 的服务不会被选中。

| 命令 | 内置 `@all` 的选择范围 |
|---|---|
| `dw start` / `dw run` 的 `--services`、`dw service include` | 配置中的全部服务，允许纳入新服务 |
| `dw service start/stop/restart/reload/exclude`、运行时指定目标的任务和序列 | 已纳管服务。对应的 `service plan` 使用相同范围 |
| `dw wait`、`dw recovery` 各子命令、`dw suppression release -s @all` | 已纳管服务。省略 `suppression release` 的 `-s` 仍会解除整条抑制 |
| `dw manager shutdown --stop-daemons @all` | 已纳管服务，要求选中的每一项都是后台服务。前后台混合时请用 `--all-daemons`，它只选已纳管的后台服务作为额外停止目标 |

假设项目配置了 a、b、c，首次启动只纳管 a、b。以下命令都不会启动或等待 c。

```bash
dw start -f dw.yaml --services a,b
dw wait -s @all --condition alive
dw service plan restart -s @all
dw service restart -s @all --yes --wait
dw service stop -s @all --yes --wait
dw wait -s @all --condition stopped
dw service start -s @all --wait
```

已纳管但停止或禁用的服务仍在范围内，`wait --condition alive` 也会等待它们。权限、仅观察模式、`reload` 能力及依赖检查继续生效。要加入 c，可执行 `dw service include -s c --wait`。热加载新增的普通服务也需要先纳管。若没有已纳管服务，运行时内置全选会提示目标为空。

选择按合并后的服务声明顺序展开，与其他 ID 或组混用时按首次出现去重。显式指定的目标保留原有校验。例如 c 未纳管时，`dw service restart -s @all,c --yes --wait` 仍会整批拒绝。静态任务使用配置中声明的目标。

显式声明的 `groups.all` 优先，保留其成员、顺序和空组错误。裸 `all` 仍按服务或组名处理。内置选择器不写入有效配置的 groups，也不能用作组成员或 `groups.after` 的隐式引用。TUI 筛选框里的内置 `@all` 仍显示全部配置，方便查看未纳管服务。`logs --service` 只接受单个服务 ID。

### 依赖耦合与分组阶段

`depends_on` 的取值决定前置的**结果**能影响本目标多少：

| 写法 | 启动时前置失败 | 停止时下游失败 | 范围外前置 | 自动恢复时前置存活 |
| --- | --- | --- | --- | --- |
| `db: null` 或 `db: {coupling: order}` | 跳过本目标 | 不中止 | 必须存活 | 要求 |
| `db: {coupling: after}` | **不跳过，只等它结束** | 不中止 | 不查询 | 不要求 |
| `db: {coupling: strong}` | 跳过本目标 | 中止 | 必须存活 | 要求 |

`after` 用来表达“先后”而不是“门禁”：脚本驱动的冷启动按名单顺序拉起几十个服务时，一个服务起不来不能让后面的服务不再启动。它仍然参与环检测与重启的停止逆序，只是不传递失败。

分组可以声明阶段，得到“组内并行、组间串行”：

```yaml
groups:
  db: [dbproxy, dbproxypp]
  scene: [scenesvr, dungeonsvr]
  front: {members: [zonesvr, httpsvr], after: [db, scene]}
```

`front` 的每个成员都要等到 `db` 与 `scene` 的每个成员（且在同一次操作的目标范围内）结束本次尝试后才开始；`front` 内部成员之间没有额外约束，因此并行。阶段同样是只排先后：`db` 里某成员失败不会阻止 `front`，需要硬门禁时改用 `strong` 边。阶段与 `depends_on` 约束同一个启动顺序，两者矛盾（形成环）会在 `config validate` 时拒绝并给出声明位置，不做“谁优先”的隐式裁决。停止方向按阶段逆序。`groups` 的列表写法等价于只声明成员、不声明阶段。

一次启动几十个服务时可以用 `limits.max_parallel_starts` 限制同时运行的命令数：

```yaml
limits:
  max_parallel_starts: 8   # 缺省不限制；只作用于启动方向，停止与强停不排队
```

同一次多目标启动或重启的各个依赖分量共享这些名额。一次操作中即使有多个互相独立的服务，它们的并发启动数也受同一上限约束。强依赖组失败后，正在等待名额或前置步骤的组员不会再开始新的启动命令，必要的清理仍会执行。改这个值可用 `dw config reload` 热加载，下次操作使用新值；也可用 `dw config apply` 重启管理器应用。

### 已经由脚本启动到后台的程序

#### 后台服务的最小托管能力

选择 `mode: daemon` 时，接入方需要能启动实例、检查实例是否存活，并停止指定实例。已有 `start.sh`、`stop.sh` 和一个可靠记录主业务进程 PID 的文件，就可以接入。也可以由同一个管理脚本提供 `start`、`inspect`、`stop` 三个子命令。

| 能力 | 接入方提供什么 | dw 如何使用和确认 |
| --- | --- | --- |
| 启动 | `daemon.start` 在确认目标不存在后启动一个后台实例，随后返回。 | 启动前先检查，已有可确认的存活实例就直接接续。需要调用脚本时，脚本返回成功且 dw 在确认期限内观察到业务进程存活（`alive`），才算启动成功。此时程序可能仍在初始化。 |
| 存活检查 | 在 `daemon.pid_file` 和只读的 `daemon.inspect` 之间选一种。PID 文件记录实际业务进程的 PID；检查脚本通过 `dw-script-v2` 返回 ret_code、message 和主进程 pid，系统身份由 dw 读取。 | dw 在日常巡检和启停前后都使用同一种定位方式。只有确认服务不存在（`absent`）才允许启动；状态未知（`unknown`）时会保留原因并阻止重复启动。 |
| 停止 | `daemon.stop` 在发送停止信号前核对目标身份。采用 PID 文件时，在受管进程退出后清理文件。 | 已确认停止的服务可直接返回成功。否则，停止脚本要返回成功，dw 还要确认原主进程及已知受管成员均已退出，服务范围内也没有替代实例（`absent`）。 |

使用 PID 文件时，缺文件默认得到 `unknown`。只有当服务运行期间文件始终有效、相关进程退出后才会删除时，才适合配置 `pid_file: {path: run/db.pid, missing_means_absent: true}`。即使启用此选项，文件删除后只要先前确认的进程仍在，dw 就会保留 `unknown`。

从 dw 0.13.0 起，`pid_file.path` 可以使用通配符，YAML 中建议给模式加引号：

```yaml
daemon:
  pid_file:
    path: '/data/home/user00/bin/pid/scenesvr*.pid'
    missing_means_absent: true
```

支持 `*`（路径段内任意字符）、`?`（单字符）、`[0-9]` 等字符组，以及独立路径段 `**`（递归目录）。相对模式以服务的 `cwd` 为基准，也支持既有环境变量展开；`cwd` 本身始终按字面目录处理。配置校验不会扫描磁盘，运行时每次 inspect 重新匹配，因此 PID 文件改名或重建后不需要重载配置。

从 0.13.1 起，精确路径与通配符路径均支持 `${DW_SERVICE_ID}`，可通过默认配置复用：

```yaml
defaults:
  daemon:
    pid_file:
      path: '/data/home/user00/bin/pid/${DW_SERVICE_ID}*.pid'
      missing_means_absent: true

services:
  scenesvr: {}  # mode、start、stop 等由其他配置提供
  zonesvr: {}
```

`scenesvr` 使用 `/data/home/user00/bin/pid/scenesvr*.pid`，`zonesvr` 使用 `/data/home/user00/bin/pid/zonesvr*.pid`。不需要设置同名环境变量；服务 ID 取 `services` 下的键名，不受 `display_name`、项目或服务环境中的 `DW_SERVICE_ID` 影响。所有文件与 defaults 合并后先绑定服务 ID，再展开其他 `${VAR}` 环境变量，最后解析路径及 glob。`$${DW_SERVICE_ID}` 保留字面文本 `${DW_SERVICE_ID}`，环境变量的展开结果不再次绑定服务 ID。已有冻结配置仍保存解析后的路径，修改磁盘配置后用 `dw config reload` 生效。

| 匹配结果 | 行为 |
| --- | --- |
| 没有匹配 | 遵循 `missing_means_absent`；先前已知实例仍存活或无法核实时，继续保留 `unknown`。 |
| 唯一匹配 | 读取该 PID 文件，沿用 `expect_exe`、可选出生证据及 OS 身份核对。 |
| 多个匹配 | `unknown` 并报告冲突，即使文件内写着同一个 PID，也不任选一个。请收窄模式，保证每个服务只定位一个 PID 文件。 |
| 遍历或读取失败、匹配目录或其他非普通文件、扫描超限 | `unknown` 并报告定位冲突，阻止启停；不会因 `missing_means_absent: true` 而放开自动启动，也不回退到旧实例执行停止。 |

非法通配符在加载配置时拒绝；`..` 只允许出现在第一个通配符路径段之前。字面文件名中的 `*`、`?`、`[` 可分别写为 `[*]`、`[?]`、`[[]`。没有通配符的普通路径保持原来的精确文件定位行为。

模式扫描最多同时执行 8 个；单次最多检查 16,384 项、保留 4,096 个待检查路径，模式最多 128 个路径段，并在扫描过程中检查 2 秒时间预算。通配展开中的目录符号链接不会继续遍历并报告 `unknown`；匹配到符号链接文件也返回 `unknown`，字面目录前缀中的目录符号链接仍可使用。通配符选中的 PID 文件最多读取 4 KiB；扫描后文件消失或读取失败均为 `unknown`，不会视为“无匹配”。

PID 文件可只写 `<pid>`，也可写成 `<pid> <starttime>` 附带身份证据。第二个字段取 `/proc/<pid>/stat` 第 22 字段（Linux）或进程启动秒（macOS），与 dw 自身的出生身份同源。证据一致时按既有规则判定；**证据矛盾说明该 PID 已被无关进程复用，原实例判定为已结束**，允许恢复或启动；证据不可解析、进程身份读不出、或状态记录的 OS 启动代际与当前不同时保持 `unknown`，不会据此启动新副本。未附带证据的老写法行为不变。

仓库示例 `db` 采用只读检查脚本，三个子命令都在项目的 `admin/daemon.py` 中实现，另行声明了可选的业务日志。

```yaml
mode: daemon
daemon:
  inspect: {command: [/usr/bin/python3, ./admin/daemon.py, inspect], response: dw-script-v2}
  start:   {command: [/usr/bin/python3, ./admin/daemon.py, start],   response: dw-script-v2}
  stop:    {command: [/usr/bin/python3, ./admin/daemon.py, stop],    response: dw-script-v2}
logs:
  - {id: main, path: run/db.log}
```

- **后台运行。** 业务进程要脱离启动器的进程组，并另行处理标准输入、输出和错误流。示例使用 Python 的 `start_new_session=True`，将业务日志写入 `db.log`。
- **兼容旧脚本。** 每个 daemon 脚本动作都要声明 `response`。能够自行核对目标的旧启停脚本可用 `exit_code`，默认成功码是 0。需要从 dw 取得预期实例的脚本使用 `dw-script-v2`；已有 v1 继续兼容。
- **按需扩展。** 可另外配置强停（`force_stop`）、专用重启（`restart`）或重载（`reload`）。进程意外消失时，dw 可以按恢复策略复用 `start`。若要识别进程仍在但业务已经卡死的情况，可再声明 `checks.hang`。
- **恢复节奏。** `recovery` 可按服务声明 `stable_reset`（持续存活多久算恢复稳定，届时清零已用次数与下次允许时间）和 `backoff`（前若干次用短间隔、其后用长间隔）：

```yaml
recovery:
  enabled: true
  max_attempts: 5
  interval: 5s
  stable_reset: 30s
  backoff: {fast_attempts: 3, fast_interval: 1s, slow_interval: 30s}
```

`backoff` 的三个字段必须同时给出；`slow_interval` 不得短于 `fast_interval`。人工启动与重启不会改写已经排好的下次尝试时间，次数上限仍然优先。未声明这两项时保持原来的单一固定间隔，且只有显式 `dw recovery reset` 会重置次数。

`dw status --format json` 的 `recovery` 会一并给出 `stable_reset`、`backoff`、`last_reset_source`（`explicit` 或 `stable_window`）与 `last_reset_ms`，可直接判断当前次数是被谁清零的。

### 在 TUI 查看服务配置文件

从 0.21.0 起，在服务的 `logs` 同级添加 `configs`，每项用 `id` 命名一个目录或单个文件。假设现有服务 `api` 的 `cwd` 是 `/srv/api`，以下片段允许浏览 `/srv/api/conf`，也能切换到 `/etc/shared/client.ini`。

```yaml
services:
  api:
    configs:
      - {id: main, path: conf}
      - {id: shared, path: /etc/shared/client.ini}
```

这是可叠加到已有 `api` 服务的片段。若保存为 `browse.yaml`，用 `dw config reload -f dw.yaml -f browse.yaml` 更新运行中管理器的声明。只修改业务配置文件内容时，直接在预览中按 `R` 重新读取即可。浏览和刷新都不会修改文件或触发业务重载。

1. 运行 `dw tui` 或 `dw tui --read-only`，选中服务，按 `c` 打开下方的 Config 面板。首次显示第一项，按 `Tab` 按声明顺序切换来源。
2. 用 `↑` / `↓` 或 `j` / `k` 移动，按 `Enter` 进入子目录或打开文件，按 `Backspace` 返回上级。目录排在文件前面，两者分别按名称排序。
3. 预览按行号显示并自动折行。用方向键逐行滚动、`PgUp` / `PgDn` 翻页、`Home` / `End` 跳到首尾、`+` / `-` 调整面板高度。按 `Esc` 或 `c` 回到原日志或详情，日志在浏览期间继续接收。

多服务可用相同的目录布局。例如项目根下有 `conf/api`、`conf/worker`，各服务的 `cwd` 都是项目根，可将以下声明放在项目顶层。

```yaml
defaults:
  configs:
    - {id: main, path: 'conf/${DW_SERVICE_ID}'}
```

- 服务省略 `configs` 时继承整个默认列表，显式列表整体替换，`configs: []` 禁用。每个来源必须有同一服务内唯一的 `id` 和非空 `path`。ID 以英文字母或数字开头，最多 64 个字符，可含英文字母、数字、点、下划线和连字符。
- 相对路径以服务的 `cwd` 为基准，支持 `${DW_SERVICE_ID}` 和环境变量。路径按字面值使用，不展开通配符。校验和启动只解析声明，打开来源时才会提示目录或文件不存在。配置版本变化或断线会关闭预览，按 `c` 可重新打开。
- **预览会显示原文，包括密码等敏感字段。** 仅管理器所属用户和 root 可查看，允许使用只读连接。其他获授权的本地账户不会因共享状态或日志而取得预览权限。只声明必要的目录，目录内的隐藏文件也可能被列出。浏览器不会将预览内容写入 dw 日志、会话上下文或冻结候选。
- 每层最多扫描 1024 项，最多进入 128 级，文件预览最多读取前 256 KiB，达到截断条件会标记 `[truncated]`。只列出 UTF-8 文件名，预览要求 UTF-8 文本且不能含 NUL 字节。设备、管道等特殊文件不会被打开。配置源本身及其下级不跟随符号链接，无法通过 `..` 离开声明的目录。

### 持续读取轮转日志

业务始终写同一个路径时，继续使用 `path`。dw 会跟随该路径的文件替换，并检测文件缩短：

```yaml
logs:
  - {id: main, path: run/db.log}
```

业务按日期或编号创建新文件时，使用 `paths` 声明匹配规则，把这些文件归入同一个日志源。下面配置同时匹配 `db.log`、`db.log.1` 和 `db-2026-12-09.log` 等文件：

```yaml
logs:
  - id: main
    paths:
      - "run/db.log"
      - "run/db.log.*"
      - "run/db-*.log"
    exclude:
      - "**/*.gz"
      - "**/*.zip"
```

`path` 与 `paths` 二选一；`paths` 必须是非空列表，`exclude` 仅搭配 `paths` 使用。相对路径和匹配规则以服务的 `cwd` 为基准，支持环境变量插值。`*` 匹配单级目录内的名称，`?` 匹配一个字符，`[0-9]` 匹配字符范围，独立的 `**` 路径段匹配多级目录；建议给模式加引号。允许模式开头的 `../`，但通配目录之后不能再出现 `..`。压缩归档不作解压读取，请通过 `exclude` 排除。

查看方式保持不变：

```sh
dw logs --service db --source main --tail 5 --follow
```

- dw 通常每 500 毫秒扫描一次。`paths` 首次扫描只记录已有文件的身份、时间及末尾位置，不打开这些文件。之后发现的新文件从头读取，已有文件发生追加时从原位置续读。`--tail` 只显示 dw 已采集的记录。
- 同一日志源中，重叠规则、硬链接或改名后的同一个文件按文件身份去重，各文件分别保留读取位置和未完成的半行。新旧文件可以同时追加，合并结果按采集顺序显示，不保证跨文件的业务时间顺序。
- 文件集合中的文件读到末尾并静默 5 秒后释放句柄。固定 `path` 通常保留当前文件的句柄，轮转后的旧文件在静默宽限期后关闭。额度紧张时仍匹配的文件可能提前关闭，后续按需重开。若需接收轮转后的迟到写入，应让 `paths` 覆盖旧文件的新名称。
- 仅采集已纳管服务声明的文件日志。`service exclude` 停止采集并保留已有记录，`service include` 重新从当前文件末尾开始，期间的旧内容不回填。热加载时未变更的日志源保留读取进度。管理器重启后不恢复原始文件的读取位置。`--persisted` 读取的是已经留存的记录。
- 每个源最多同时打开 128 个文件，最多维护 1024 个活跃读取器。每轮扫描最多检查 16384 个条目、收集 4096 个候选文件。历史文件只占用轻量的进度记录。扫描支持文件符号链接及固定目录前缀中的符号链接，不递归进入通配扫描途中发现的符号链接目录。

业务轮转优先采用“旧文件改名，再打开新文件写入”。复制后清空原文件的 `copytruncate` 存在复制与清空之间的丢失窗口；清空后快速写入也可能使截断无法被扫描发现。文件在被发现或读完前就被删除，同样无法保证补读。文件集合的采集不提供严格无丢失或恰好一次交付保证。

### 文件描述符额度

从 1.0.3 起，管理器按自身的 `RLIMIT_NOFILE` 软上限为采集与留存分配额度，不修改系统限制。两类长期持有的文件句柄合计最多占软上限的一半。留存写入最多取软上限的八分之一，封顶 64 个。读取占余下的日志额度，封顶 1024 个。软上限为 256 时，所有服务共享 96 个读取名额，另有 32 个留存写入名额。目录扫描最多 4 个并发。

启动和热加载时，管理器按固定路径数量和通配源每源最多 128 个文件估算需求。估算超过额度会提示可能延迟读取，仍允许加载。热加载预览中的 `log_fds` 会列出估算依据。查看实时状态可用以下命令。

```sh
dw manager health --format json
dw logs --list --format json
```

在 `log_fds` 中查看软上限 `soft_limit`、读取占用 `readers` 和额度 `reader_limit`、留存占用 `writers` 和额度 `writer_limit`。`pressure` 表示最近 2 秒内全局读取额度或系统资源是否紧张。触限的日志源显示 `resource_limit`，会让出句柄并重试。若持续出现，请缩小 `paths` 匹配范围或通过 `exclude` 排除归档。检查留存丢弃时，结合第二条命令中的 `persistence.dropped`、`errors`、`low_space_skips` 和 `last_error` 判断原因。

### 日志分页和操作日志保留

按顺序查看当前运行的服务日志，可从 `dw logs --service api --after 0 --limit 100 --format json` 开始。后续页的 `--after` 使用上一页结束帧的 `last_seq`，它表示已交付的最后一条记录，空页保留传入的游标。内存页的 `high_water` 表示读取时这个来源已分配的最大序号。内存页上限 5000 条，落盘页上限 100000 条。指定 `--limit` 时按时间顺序读页，查看最新记录用 `--tail`。跨管理器运行时序号可能重新开始，读取持久日志时请同时核对 `run`。

管理器约每分钟检查一次项目内的操作输出日志。默认保留目标为 7 天、4096 个文件（含轮转文件）和 512 MiB，超出后按来源整体回收较旧的已结束操作日志。活动操作、仍有待清理记录、安全阻塞、暂停或恢复票据引用的日志受到保护，实际占用可能暂时超出目标。需长期保留的操作输出请另行归档。原始业务日志文件不受此回收策略影响。

### 控制状态与写入压力

`dw manager health --format json` 的 `commits` 给出同时待确认的快照数、容量、运行期峰值、最近提交大小和估算在途字节数。`last_progress_wait_us` 是最近一次状态更新等待写入名额的微秒数，`last_ack_us` 是最近一份快照从入队准备到收到提交确认的微秒数。四个名额中，两个可用于普通准入，一个留给停止和退出，一个留给在途工作与清理。普通控制请求遇到写入压力时最多等待 400 毫秒获取名额，超时或等待名额已满时返回 `capacity_exceeded`。等待期间的停止和取消会使旧启动请求失效。写入名额暂满时，前台服务意外退出引起的恢复会在名额释放后重新评估。已收到的退出信号也会保留，直到可以重新申请退出。已提交但确认尚未返回时，查询原请求可能返回 `busy`，可稍后使用原请求 ID 再查。

当状态主文件和项目标记同时缺失，但仍有历史备份等记录时，管理器进入受限诊断模式。保存诊断信息并关闭受限管理器后，用 `dw state check --project demo` 检查项目（将 `demo` 替换为实际项目 ID），确认备份归属和恢复范围后再离线修复。配置交接需要后继管理器提交状态并发布匹配的回执。若 `config apply --wait` 未确认成功，应查询原操作及当前配置摘要。

### 管理器自身诊断日志的容量

管理器把运行、调度、状态保存与控制连接诊断写入部署目录的 `manager.log`。该文件有界，达到上限时由管理器自己轮转，只保留最近内容：

```yaml
limits:
  manager_log_bytes: 8388608   # 单文件上限，默认 8 MiB
  manager_log_keep: 1          # 保留的历史份数，默认 1
  max_parallel_starts: 8       # 同一批调度内并发执行的启动命令数，缺省不限制
```

轮转会在文件中留下含时间、原因与被丢弃范围的标记行，客户端读取时按轮转处理，不会显示为断流或管理器故障。查询、重开界面、反复重连与服务启停都不会触发截断。路径不可写、磁盘满或改名失败时保留现有文件、只标注诊断受限并按分钟级退避重试，管理与服务控制不受影响。

### 三字段脚本响应

dw 设置 `DW_PROTOCOL=dw-script-v2`，把请求写入 `DW_REQUEST_FILE` 指向的 JSON 文件。脚本读取 action 和必要的 expected_instance，stdout 只返回一个 JSON 对象，日志写 stderr：

```json
{"ret_code": 0, "message": "running", "pid": 1234}
```

| 调用 | ret_code=0 | ret_code=1 | ret_code=2 |
| --- | --- | --- | --- |
| inspect | 定位到主进程，pid 为正整数 | 确认未运行，pid=null | 无法确认，pid=null |
| check | 通过，pid 为请求目标 PID | 业务异常，pid 为请求目标 PID | 无法确认，pid 为目标 PID 或 null |
| 启停/重载 | 动作成功报告 | 动作失败 | 动作结果未知 |

管理动作成功时，start/restart 返回新业务 PID，reload 返回原 PID，stop/force_stop 返回 null。检查正常完成时退出码仍为 0，业务状态通过 ret_code 表达；非零退出、超时或非法 JSON 被视为检查器异常，不算业务死亡/卡死。message 只用于诊断，允许空字符串。

dw 根据 PID 读取 UID、进程名和 OS 出生身份，生成内部实例 ID；脚本无需回传这些字段。停止等变更前仍要核对请求中的 expected_instance，避免操作替换实例。只管理主进程的示例见 [Python 适配器](../examples/demo/admin/daemon.py)；需要显式成员边界的接入继续使用完整 v1。

每秒由 dw 采集主进程 CPU 使用率、RSS 内存和运行时长。`dw status` 展示 CPU%、RSS MiB 和 UPTIME s，JSON 的 process 字段还提供进程名、UID 和采样时间；TUI 详情也显示这些指标。首次采样 CPU、采样失败或超过 3 秒的样本显示 `-`，不把未知伪造为 0；不合并子进程资源，也不据此判定业务卡死。

已有 `response: dw-script-v1` 和退出码启停脚本继续可用；exec 检查未写 response 时保留默认 v1，新接入请显式声明 `response: dw-script-v2`。完整规则见[脚本协议](SCRIPT-PROTOCOL.md)。

### 服务状态通知 hooks

从 dw 0.12.0 起，可在 `services.<服务>.hooks` 声明状态通知，或通过 `defaults.hooks` 为多个服务提供公共通知脚本。它们由服务状态事件触发，与管理命令的前后置步骤独立：

```yaml
defaults:
  hooks:
    on_down:
      command: [bash, /opt/app/dw_hook.sh, down]
      timeout: 30s
      repeat_interval: 30s
    on_up:
      command: [bash, /opt/app/dw_hook.sh, up]
      timeout: 10s
    on_hang:
      command: [bash, /opt/app/dw_hook.sh, hang]
      timeout: 30s
    on_recovery_exhausted:
      command: [bash, /opt/app/dw_hook.sh, exhausted]
      timeout: 30s
      repeat_interval: 300s
```

| hook | 触发时机 |
| --- | --- |
| `on_down` | 首次确认服务异常离线（Absent 或 Zombie），以及后续新的离线周期。前台由退出监听发现，后台由 inspect 发现。人工停止、受控重启和启动过程的预期空窗不告警。 |
| `on_up` | 首次确认实例存活（含启动、接管），以及离线后重新上线或实例更换；同一实例持续存活不重复通知。 |
| `on_hang` | 存活实例达到卡死失败阈值，且已过启动宽限期，每个确认卡死周期通知一次；不依赖 `recovery.on_hang` 是否配置为 `restart`。 |
| `on_recovery_exhausted` | 恢复开启、服务仍需恢复，最后一次恢复操作已结束且实际消耗的次数达到上限。仅预留最后一次尝试、或最后一次尝试成功恢复服务，都不触发。 |

检查器失败、超时或结果不明得到 Unknown，不等于服务下线；Unknown 后再次确认同一存活实例也不产生额外的上线通知。进程存活和业务卡死分别判断，`on_up` 不表示业务健康检查已经通过。

`repeat_interval` 只允许用于 `on_down` 和 `on_recovery_exhausted`；缺省时每个异常周期只通知一次。声明后，只在对应异常仍持续且允许通知时重复，间隔从上次脚本执行完成起计算，不补发错过的次数。同一服务的通知串行执行，不因脚本运行时间长于间隔而重叠；不同服务最多同时执行 8 个通知。`timeout` 和 `repeat_interval` 都必须为正时长，超时默认 `on_up` 为 10 秒、其余为 30 秒。

四类通知在目标受 `UserPause`／`TaskPause` 抑制、人工持续停服或管理器退出时均不新发。状态观测继续更新，暂停不会撤回已经开始执行的通知；解除暂停后仍然异常会重新评估并通知，已通知上线且实例未变不会再发 `on_up`。`recovery reset` 解除当前耗尽通知周期，但不会解除暂停或人工停服。

通知脚本继承服务的 cwd 和环境，可覆盖命令级 `cwd`／`env`，普通参数支持 `${DW_SERVICE_ID}`。脚本通过退出码报告执行结果，无需输出脚本协议 JSON；不接受命令前后置步骤或 `dw-script-v1/v2` 响应协议。执行时提供以下环境变量，服务上下文不必自行从日志中解析：

| 变量 | 内容 |
| --- | --- |
| `DW_SERVICE_ID` / `DW_PROJECT_ID` | 服务 ID / 项目 ID |
| `DW_HOOK_EVENT` | `on_down`、`on_up`、`on_hang` 或 `on_recovery_exhausted` |
| `DW_HOOK_EVENT_ID` | 本次通知的标识（含管理器运行 ID），可用于关联事件日志 |
| `DW_HOOK_REPEAT` | 首次为 `false`，周期重报为 `true` |
| `DW_HOOK_REASON` | 产生通知的状态原因 |
| `DW_INSTANCE_ID` | 关联实例 ID，无法取得时为空 |
| `DW_ATTEMPT_USED` / `DW_ATTEMPT_LIMIT` | 事件对应的恢复已用次数 / 上限 |

通知失败或超时只记录结果，不改变服务状态、操作结果和恢复预算，也不阻塞巡检或自动恢复。stdout/stderr 写入独立通知日志，状态事件与执行结果写入事件日志：

```sh
dw logs --service <服务ID> --source hooks --follow
dw logs --source events --follow
```

通知队列和去重状态属于当前管理器运行，不持久化或承诺恰好一次交付；管理器重启后重新确认当前状态。队列有界，溢出会记录丢弃诊断。配置热加载会取消并回收旧通知脚本，再使用新配置；正常退出也会等待通知脚本清理。如果事件报告 `cleanup_incomplete`，该服务在本次管理器运行中停止派发后续通知，以避免执行器重叠；确认遗留脚本已清理后，重启管理器恢复通知，业务控制不受该通知限制影响。

对标原 fauto 的维护流程时，可在暂停后显式重置预算：

```sh
dw recovery pause -s @all &&
dw recovery reset -s @all
# 维护结束
dw recovery resume -s @all
```

如果暂停时已有恢复操作在途，应等其收尾后做最终重置，避免收尾再次写入计数或退避时间。`pause` 本身不清零预算，且仍执行符合条件的巡检；它抑制自动恢复及状态通知，不等价于完全停止检查脚本。

### 命令级前后置步骤

前后置步骤写在具体命令内部，不设服务级集合。旧 `hooks.prepare/after_success/on_failure/cleanup` 仍会被拒绝；新的服务级 `hooks` 只接受上节列出的四类状态通知。

```yaml
daemon:
  alive_overrides_command: strict       # strict（默认）/ lax / error
  start:
    command: [/opt/app/admin.sh, start]
    response: exit_code
    before:
      - {command: [/opt/app/prepare.sh], timeout: 30s}
    after_success:
      - {command: [/opt/app/notify.sh, ok]}
    after_failure:
      - {command: [/opt/app/notify.sh, fail]}
    cleanup:
      - {command: [/opt/app/release.sh], timeout: 5s}
```

| 字段 | 时机 | 失败影响 |
| --- | --- | --- |
| `before` | 主命令之前 | 主命令不执行，该目标判失败；`cleanup` 仍执行 |
| `after_success` | 主命令成功且后置条件满足后 | 记入结果，不改写主命令结论 |
| `after_failure` | 主命令失败、超时或取消后 | 同上 |
| `cleanup` | 无论成败，最后执行 | 标记收尾未完成，不掩盖原始失败 |

步骤只跟随所声明的命令。声明了 `daemon.restart` 时，重启只跑该命令的步骤，不跑 `stop`/`start` 的步骤。`daemon.inspect` 与 `checks.hang.exec` 是只读观测命令，声明前后置步骤会按配置错误拒绝。

`alive_overrides_command` 决定"命令失败但实例已存活"如何归类：`strict` 判失败并阻塞依赖（默认），`lax` 判成功并继续依赖，`error` 判失败但放行下游。三种取值都要求实例已经过身份核实为存活且非僵尸，也都保留原始退出码。

### 统一的 `dw service <动词>` 写法

内置生命周期动作（`start`、`stop`、`restart`、`reload`、`include`、`exclude`）之外的维护操作，也可以用 `dw service` 调用。写法和启停一致：

```sh
dw service start -s db            # 内置：生命周期动作
dw service cleartsm -s db --wait  # actions.cleartsm
dw service clean_start -s db --yes --wait   # sequences.clean_start
dw task run cleartsm -s db --wait # 等价别名，行为完全相同
```

动词按管理器的**有效配置**解析：先看内置动作，再看 `sequences`，最后看 `actions`。序列不得与维护动作或原有内置动词重名，配置校验会直接拒绝这类声明。历史维护动作若与内置动词重名，配置校验会警告，裸名仍指内置；通过 `task run <名称>` 或显式 `task:<名称>` 调用该维护动作。名字写错时命令会列出可用的动作与序列，并以退出码 2 结束；连不上管理器时也直接报错，不会猜测命名空间。

查询动词 `list`、`plan`、`deps` 和帮助入口 `help` 也属于序列保留名。自定义动词支持全局 `--root` 放在动词前后，`--help` 输出到标准输出并返回 0。维护动作可使用与 `dw task run` 相同的 `--param name=value` 和 `--params-file params.json`；同名参数按既有规则由参数文件覆盖命令行值。

### 复合操作：一个操作里的多个阶段

一次调用只做一件事时，用 `actions`。需要在同一批服务上**按顺序**做几件事——例如先清共享内存再启动——用 `sequences` 声明。序列是**一个**操作：一次准入、一次占用、一次取消、一条审计记录，`pause_recovery` 覆盖从准入到终态的全程。

```yaml
sequences:
  clean_start:
    targets_from: runtime
    pause_recovery: true
    on_stage_failure: stop
    stages:
      - task: cleartsm
      - operation: start
```

```sh
dw service clean_start -s @database --yes --wait
```

| 阶段写法 | 含义 |
| --- | --- |
| `task: <名称>` | 复用 `actions.<名称>` 的步骤、参数校验、动作期限和清理语义；采用序列目标，不传阶段参数 |
| `operation: start` | 执行启动生命周期（正向依赖 DAG） |
| `operation: restart` | 执行重启生命周期 |

`stop` 不能作为阶段：停止顺序由 `depends_on` 的反向 DAG 与分组阶段推导，扁平的阶段列表无法在不与那套模型冲突的前提下表达它，需要停服时单独调用 `dw service stop`。

**阶段共用同一批目标。** 序列只接受 `targets_from: runtime`，`tasks` 与 `operation` 阶段作用于调用时传入的同一目标列表。需要不同目标时拆成多次调用——这比允许"部分阶段作用于子集"更安全，因为 `cleartsm -s a,b` 之后只 `start -s a` 会留下已清干净却没起来的服务。

序列目前不接收参数，配置也不能引用含必填参数的维护动作；需要参数时直接使用 `dw task run` 或 `dw service <动作名>`。引用在全部配置层合并后校验，允许基础文件声明动作、覆盖文件声明序列。序列统一操作边界，但不提供事务回滚：已经完成的阶段不会因后续失败而撤销。

**失败后的行为由 `on_stage_failure` 决定：**

| 取值 | 行为 |
| --- | --- |
| `stop`（默认） | 跳过其余阶段并标记 `skipped`，操作整体为 `failed` |
| `continue` | 普通阶段失败后继续执行；有成功有失败时整体为 `partial`。取消和超时仍保留各自的整体结果 |

默认取 `stop` 是刻意与早期脚本"失败继续"不同：一个阶段失败时，后续阶段大概率也会失败，而短路能让 `dw operation get` 直接显示卡在哪一段。确实需要继续时显式声明。

每个新阶段都检查取消、整体期限、存储状态及安全阻塞。即使设置 `continue`，整体期限耗尽、执行器状态未知或必要清理未完成时，也会跳过剩余阶段；已经开始的停止和必要清理仍可收尾。任务阶段还受对应 action 的 `timeout` 限制（包含 `before`），局部超时不会缩短后续阶段可使用的整体期限。

`start`／`restart` 阶段进入时才写入 `desired=running` 并解除对应的取消、组失败和管理器退出抑制；前置任务失败不改变运行意图。取消已经进入生命周期阶段的序列后，未运行目标保留取消抑制，避免自动恢复立即抵消取消；之后可显式启动恢复管理。

`pause_recovery`（默认 `true`）从准入到终态抑制自动恢复，与操作受理和终态分别原子保存。管理器若在执行中被杀，重启后会把中断操作判为未知终态，并释放没有安全阻塞的目标暂停，**不需要**手动 `dw recovery resume`。仍存活的遗留执行器、孤立前台实例或待重试清理会保留相应目标的暂停，需通过 `recovery reverify` 或 `recovery retry-cleanup` 解决。

每阶段完成即持久保存进度，执行下一阶段时同时展示历史结果和当前阶段；异常重启保留已完成结果，将当时运行的阶段标为 `unknown`。`dw operation get <操作ID>` 会额外展示：

```
  stages:
    [0] task      cleartsm     success
    [1] operation start        success
```

### 维护动作指定运行时目标

静态目标写在 YAML 里；需要在调用时指定目标时声明 `targets_from: runtime`：

```yaml
actions:
  cleartsm:
    targets_from: runtime
    pause_recovery: true
    continue_on_failure: false
    steps:
      - command: [/opt/app/admin.sh, cleartsm]
```

```sh
dw task run cleartsm -s @database,@cache --yes --wait
```

执行时按目标顺序逐个运行全部步骤与收尾步骤，每次以当前目标作为目标标识。某个目标失败后其余目标标记为未执行，除非声明 `continue_on_failure: true`。`targets_from: runtime` 时不能再声明静态 `targets`，调用时也必须给出目标，两者都按错误拒绝而不是退化为全部服务。

目标展开保留声明顺序与传入顺序，重复项按首次出现去重；依赖调度仍按 `depends_on` 决定，顺序不替代依赖。

### 卡死检查的写法要求

卡死检查只做判定、告警与诊断采集，**不要在检查脚本里杀进程**。dw 在收到结果后会用捕获的身份重新核验实例；进程已被脚本杀掉时会变成"无法确认"，反而不会触发处置。正确做法是返回 `ret_code=1` 与当前业务 PID，由 dw 执行停止与重启。

启动期是否跳过判定由检查脚本自行决定（可读进程启动时刻或业务自身的时间标记），跳过时返回 `ret_code=0` 而不是 2。目标正被手动操作占用时 dw 不会派发检查。

## 日常操作

以下沿用正在运行的仓库示例。在准备 demo 的终端执行 `cd "$DEMO_DIR/project"` 和 `export DW_ROOT="$DEMO_DIR/deploy"`，确认 `dw status` 首行是 `project demo`。

`INTENT` 列显示期望状态，`LIVE` 显示最近观测的进程状态，星号表示观测已过期。`HANG` 给出卡死检查结果，`RECOVERY` 显示自动恢复状态和已用次数。出现异常时，最后一列会显示进行中的操作或阻碍恢复的原因。

| 要做什么 | 在示例中执行 |
| --- | --- |
| 看管理器健康、依赖和事件 | `dw manager health`、`dw service deps`、`dw events --tail 30` |
| 预览并重启一组服务 | 先用 `dw service plan restart -s @backend` 核对范围，再执行 `dw service restart -s @backend --yes --wait` |
| 人工停服并重新启动 | `dw service stop -s worker --wait`，用 `dw wait -s worker --condition stopped` 核实。需要恢复时运行 `dw service start -s worker --wait`。人工停服意图会跨管理器重启保留。 |
| 在维护期间暂停自动恢复 | `dw recovery pause -s db`，完成后用 `dw recovery resume -s db`。暂停期间可继续查看服务。 |
| 找日志源、查跨重启的日志 | 用 `dw logs --list` 列出来源。管理器运行时用 `dw logs --service api --persisted --tail 20` 读取留存的历史 |
| 跑维护任务并读输出 | 确认目标为 `api` 后，运行 `dw task run hello --param name=world --yes --wait`。用返回的操作 ID 替换 `dw logs --source op:<操作ID>` 中的占位符，可读到 `hello world`。 |
| 打开交互工具 | `dw tool start shell --attach`。依次按 Ctrl-A、Esc 可离开并保留工具。`dw tool list` 显示任务 ID，可用于 `dw tool attach <任务ID>` 或 `dw tool stop <任务ID>`。 |

在脚本里要根据操作结果决定下一步时，加 `--wait`。异步命令不加它时，退出码 0 只表示管理器已受理。用 `dw operation list` 找到操作 ID，再用 `dw operation get <操作ID> --wait` 查看最终结果和各目标的失败原因。`dw status --format json` 适合自动读取状态。

### TUI、会话与维护清理

- 上方是全宽服务表格，下方默认显示所选服务的日志。按 `→` 切换到详情，`←` 返回日志，或按 `v` 来回切换。当前面板在边框上高亮显示。新会话从日志开始，重连原会话会恢复上次选择。
- 按大写 `A` 打开 **About dw** 弹窗，查看项目简介、客户端版本、操作系统和架构。复制弹窗中的 [GitHub 项目地址](https://github.com/rangechow/deamon-watch) 到浏览器即可前往下载。按 `A`、`Esc`、`Enter` 或 `q` 关闭弹窗，返回原来的日志、详情或配置浏览面板。小写 `a` 仍打开自定义维护操作菜单。
- `↑` / `↓` 或 `j` / `k` 在表格中选择服务，下方内容随选择更新。查看详情时可用 `PgUp` / `PgDn` 翻页，`Home` / `End` 跳到开头或末尾。切换服务从新服务的详情顶部开始。只切换面板会保留日志源、筛选、折行和暂停位置，后台继续接收日志。
- 已声明 `configs` 的服务会显示 `c Config`。按 `c` [查看服务配置文件](#在-tui-查看服务配置文件)，`Esc` 返回。会话重连恢复原来的日志或详情，不会自动打开文件。
- 服务按最近观测排序。运行中的普通服务排在最前，随后是运行中的 sidecar（`◆`），最后是其余服务。已停止或尚未观测到的行置灰，包含未运行的 sidecar。状态未知为黄色，僵尸和卡死为红色，过期观测带 `*`。按 `S` 在各组内切换配置顺序、名称和状态排序。按 `g` 输入 `sidecar` 可筛选伴随服务。刷新和排序按服务 ID 保持选择，空格标记的批量目标仍按配置顺序执行。
- 常规 80 列窗口显示服务名、存活状态、PID、CPU、内存（主进程 RSS）、运行时长和检查结果。宽屏增加运行意图、恢复状态和当前操作。窄屏按可用宽度隐藏部分列，完整信息仍可在详情中查看。未知指标显示 `-`。
- `Enter` 或 `d` 打开独立详情弹窗，`o` 打开活动操作与最后结果。弹窗支持方向键、`PgUp` / `PgDn`、`Home` / `End` 滚动，`Esc` 或 `Enter` 关闭，回到原面板。操作回执只在底部提示结果。
- `+` / `-` 调整上下区域比例，最高档只显示当前下方面板。详情中 `Esc` 先复位缩放，默认比例下返回日志。日志中 `Esc` 复位缩放并清除筛选。`Tab` 在日志中切换来源，在详情中返回原日志。`f` 暂停或恢复跟随，`w` 切换折行，`/` 进入日志筛选。
- `q` 只退出客户端，保留仍有效的前端会话；`dw session list` 查询 ID，`dw tui --session <ID>` 恢复该会话的选择和显示上下文。`Q` 经确认结束前端会话，业务与已受理任务继续。
- TUI 合并积压的状态快照，日志积压超过 512 帧或 4 MiB 文本时提示缺失区间。操作回执和终端增量按序处理。工具写入持续阻塞 5 秒会提示输入未确认并断开工具连接，重新连接后请先核实工具状态。
- `m` 打开可浏览的操作菜单，显示不可用原因；维护动作表单接受声明参数和运行时目标，提交前显示实际展开目标及影响。CLI 的高影响任务使用 `--yes` 明确确认，非交互调用不会停下来等待输入。
- `t` 选择声明工具，`T` 选择已有工具重连，`E` 选择并结束工具。工具焦点内的控制键属于工具；Ctrl-A 后按 Esc 返回列表，Ctrl-A 连按两次输入该字符本身。
- `cleanup=incomplete` 表示必要清理未完成，目标继续受限，不能因执行器退出就解除。修复清理原因后执行 `dw recovery retry-cleanup -s <目标>`，只重试失败的已冻结清理命令，不重放成功的主命令。原操作结果保持历史事实，可通过操作 ID 查询重试阶段和清理结果。
- 进程组或旧工具身份无法确认的限制先使用 `dw recovery reverify -s <目标>` 核实；该命令不会把应用清理脚本的失败当成已完成。
- 正常退出管理器也必须完成必要清理。清理失败时管理器保持可连接，处理后显式重试退出。

### 退出码

| 退出码 | 含义 |
| --- | --- |
| 0 | 成功、已受理，或启动结果为 `started` / `existing` |
| 1 | 业务操作失败 |
| 2 | 用法或配置错误 |
| 3 | 部分失败 |
| 4 | 等待或操作超时 |
| 5 | 已取消 |
| 6 | 结果未知 |
| 7 | 连接、身份或兼容性问题，包括管理器未运行 |
| 8 | 权限或协调冲突，包括已有管理器时执行 `run` |

## 修改并应用配置

修改示例副本的 `dw.yaml` 后，在刚才的示例目录、同一部署中执行下列命令。带 `-f` 的 `show-effective` 读取磁盘文件，省略 `-f` 则读取管理器当前使用的配置。

```sh
dw config validate -f dw.yaml
dw config show-effective -f dw.yaml
dw config reload -f dw.yaml --wait
dw config show-effective
dw status
```

`reload` 会预览并确认候选配置，在当前管理器内持久化后生效。管理器 PID、run ID、正在运行的服务实例和前端会话都保留，人工停服、暂停和已用恢复预算也不会清空。它始终等待持久化完成，`--wait` 可显式保留，`--wait-timeout` 默认 `300s`。脚本中使用 `dw config reload -f dw.yaml --yes --wait`。

启停、维护操作或工具尚未结束时，热加载会拒绝并提示稍后重试。切换期间会等待旧检查完成，并暂时拒绝新的执行请求；客户端超时不会取消后台切换，可用 `dw config show-effective` 核对结果。

命令、参数、工作目录和环境的变化用于后续命令执行，已经启动的业务进程不会因此重启或改变环境；需要立即更新业务进程时，另行执行 `dw service restart` 或服务声明的 `dw service reload`。后者调用业务 reload 命令，不会读取 `dw.yaml`。普通新增服务仍需执行 `dw service include -s <新服务ID> --wait` 才会纳入管理；0.17.0 起新增的 sidecar 会在热加载时自动纳入并启动。

热加载会拒绝移除仍已纳入、仍有实例记录或存在安全限制／待清理步骤的服务，也拒绝改变这些服务的 `mode`。应先按旧配置停止服务（daemon 也需要停止）、解除管理并解决遗留清理，或改用 `config apply`。已解除管理且无实例及遗留责任的服务允许移除或改模式。

项目 ID、项目根目录、`frontend_sessions` 和 `access` 不能热改。权限变更需要重启以重新授权已有流式连接。以下 `limits` 项在启动时固定，修改后需使用 `config apply`：`log_history_bytes`、`log_history_records`、`max_line_bytes`、`max_operations_in_flight`、`max_sessions`、`check_concurrency`、`max_state_bytes`、`manager_log_bytes`、`manager_log_keep`。其他额度可热加载。切换项目仍需显式退出后启动，不能通过 apply 偷换项目。非法配置、预览后文件变化或旧配置版本变化均不会被静默应用。

TUI 会在配置版本变化后刷新服务、维护命令和工具声明，保留当前会话。需要重启管理器应用时，仍使用 `dw config apply -f dw.yaml --wait`。`apply` 会列出影响范围，交互确认后重启管理器，并保留原来的后台或前台运行方式。前台服务在交接时会中断，后台服务继续运行；脚本可加 `--yes`。应用成功表示新管理器已加载候选配置，仍可用 `dw wait` 验证期望运行的服务。修改磁盘文件不会自动生效，`SIGHUP` 保持正常退出语义。

## 遇到问题时

| 现象 | 检查与处理 |
| --- | --- |
| `dw: command not found` 或无法连接管理器 | 前者先确认 `target/release/dw --version` 能在仓库根目录运行，再设置 `PATH`。连不上时运行 `dw deployment show` 和 `dw instances list`，核对 `DW_ROOT`、项目与进程。后台启动握手失败可看部署目录中的 `manager.log`。 |
| 校验通过，启动或等待仍失败 | 校验不会运行业务命令。核对配置中的解释器、命令的 `cwd`、文件权限及依赖状态。先看 `dw operation list`，再查该操作和 `dw events --tail 30`。demo 的 `db` 适配器日志可用 `dw logs --service db --source actions` 查看。 |
| `LIVE` 显示 `unknown` 或服务没有自动拉起 | 对照 `dw status --format json` 中的观测原因、恢复预算及阻塞项，再看 `dw suppression list`。先修复定位、脚本或业务故障。恢复预算耗尽后可用 `dw recovery reset -s <服务ID>` 重置次数；若该服务声明了 `recovery.stable_reset`，持续存活达到窗口也会自动重置，`last_reset_source` 区分是 `explicit` 还是 `stable_window`。人工停服用 `service start` 恢复。 |
| 需要保留现场或检查磁盘状态 | 管理器在线时运行 `dw diag bundle -o ./dw-diag`，默认收集管理器诊断信息并排除业务日志。管理器已退出后，运行 `dw state check --project demo` 校验该项目的持久状态并列出备份。 |


## 0.16.0：声明式维护与恢复控制

维护动作每个目标的 `cwd`、普通 `command` 参数及 `env` 值均支持 `${DW_SERVICE_ID}`，包括 action cleanup 和命令前后步骤。静态 targets 与 targets_from: runtime 使用同一规则：

```yaml
actions:
  cleartsm:
    targets_from: runtime
    pause_recovery: true
    steps:
      - command: [./admin.sh, cleartsm, '${DW_SERVICE_ID}']
        cwd: '/opt/app/${DW_SERVICE_ID}/script'
sequences:
  clean_start:
    targets_from: runtime
    stages:
      - task: cleartsm
      - operation: start
```

执行 `dw service clean_start -s svc --wait` 即可。普通环境变量仍在加载期解析，缺失时报 missing_env；原文服务 ID 引用在执行时按真实目标绑定，同名用户环境变量不能覆盖。`$${DW_SERVICE_ID}` 是字面文本，literal_args 原样传参，普通环境展开结果不二次扫描。相对 cwd 和未声明 cwd 的步骤仍以项目根目录为基准；相对 executable 根据该命令的最终 cwd 定位。失败清理保存已绑定的具体命令，后续配置变化不改写它。

`dw service plan cleartsm -s svc`、`dw service cleartsm -s svc` 与 API 使用同一解析。`dw service list --verbs` 列出类型、显式名称、目标来源及参数。API `/v1/plans` 和 `/v1/operations` 接受裸自定义动词，仍接受 task:/sequence:；预览和提交可以混用同一动作的别名，配置切换后旧计划失效。序列中的 task/operation 仍分别表示维护脚本与生命周期阶段。

```sh
# 持续停服，之后用 service start 恢复运行意图
dw service stop -s svc --wait
# 仅执行本次停止，保留原运行意图，随后允许按既有策略恢复
dw service stop -s svc --until-recovery --wait
dw service plan stop -s svc --until-recovery
```

`--until-recovery` 不保证停服窗口，`--wait` 只确认本次停止；恢复可能在返回前后已经发生。从 0.16.1 起，成功且确认 absent 的目标获得一次不消耗故障恢复预算的启动资格，操作来源为 resume。资格在拉起操作受理时持久消费；这次启动失败后的重试以及后续真实故障仍按普通预算处理。它不解除原有暂停，不清预算或已有退避，也不把原先 stopped 的目标改成 running；这一次显式拉起可以越过已用预算和故障退避，旧额度与退避值保持不变。API 可提交 `action: stop, stop_mode: until_recovery`（缺省 persistent），计划接口使用同样字段；标准动作身份为 stop_until_recovery。

维护期间可先 recovery pause，再 stop --until-recovery，完成后 recovery resume。业务脚本直接启动服务后，原运行意图仍有效。`service start` 不解除 UserPause，`recovery resume` 不改写持续停服意图。

```sh
# 即时清历史计数，保留在途预留；返回 accounts/pending_operations
dw recovery reset -s svc
# 先排空旧操作，再原子重置所有目标
dw recovery reset -s svc --drain --wait --timeout 60s --wait-timeout 90s
```

`--drain` 创建可通过 operation get/cancel 查询或取消的持久操作。受理时阻止目标的新恢复和冲突控制，旧操作自然收尾；检查和查询继续。全部目标的旧操作、reserved、执行器核实及必要清理均完成后才同次清零 used/退避并推进 epoch，保留既有 UserPause 等其他暂停。新的普通 stop 保持优先，可中止尚未提交的排空；原有维护任务的独占规则仍适用。

`--wait` 只控制客户端等待，不改变即时 reset 的业务含义。客户端等待超时退出 4，后台排空继续，输出操作 ID；`--timeout` 控制服务端排空期限（默认 600s），到期不执行 reset、释放自身屏障并报告阻塞对象。取消或未知执行不会强清 reserved。排空成功保证的是提交时刻的账目边界，之后新的恢复仍会正常记次。管理器中断未完成排空时记录 unknown，不自动重放重置。

API 既可提交标准动作 recovery_reset，也可 POST `/v1/recovery/reset`，传 `targets`、`drain: true` 和可选 timeout_ms/request_id。成功结果在操作 extra 中包含 reset_applied、drained、accounts、blocked_by。

`deployment init` 可以重复执行，会补目录并读取已有部署记录。`start` 仅在项目、有效配置与显式管理范围一致时返回 existing；配置变化使用 config reload，需替换管理器的变更使用 config apply。start 冲突仍退出 8，JSON error.code 分别为 config_mismatch/project_mismatch/scope_mismatch。start、reload、apply 均过滤继承的路由变量 DW_ROOT；YAML/env_files 显式声明仍有效，其他继承环境仍参与配置摘要。reload/apply 使用 manager 启动时捕获的基础环境。

升级到 0.16.0 时状态格式升为 2，首次启动会备份并迁移旧状态，旧二进制拒绝读取新格式。含 action 动态模板的冻结候选使用格式 2；旧候选不重新解释，无动态模板的候选保持原格式和摘要。启用后不要用旧二进制直接接续新状态。


### 0.16.1 临时停服预算修复

连续执行 `service stop --until-recovery` 不再消耗故障恢复额度。每次成功停止只授权一次启动，status 的 recovery.resume 展示待消费资格；恢复关闭、用户暂停、依赖未满足或安全阻塞仍会阻止派发。暂停期间资格可以跨 manager 重启保留。显式 start/restart/普通 stop 或观测到业务侧启动的新实例时，旧资格作废。一次拉起失败后不会反复使用同一资格。

本修复将状态格式升级为 3，启动时自动备份并迁移格式 0/1/2，旧二进制不能直接接续。已有被 0.16.0 误计的 used 不自动回退；确认无在途工作后，可使用 `dw recovery reset -s svc --drain --wait` 显式清零。


## Sidecar：加载配置时自动启动的伴随服务

从 0.17.0 起，在服务上设置 `sidecar: true`，即可随 manager 启动自动纳入并启动，无需单独执行 `dw service start`：

```yaml
schema_version: 2
project_id: example
services:
  app:
    mode: foreground
    foreground:
      run: {command: [./bin/app]}
  log_agent:
    sidecar: true
    mode: foreground
    foreground:
      run: {command: [./bin/log-agent]}
```

```sh
dw run -f dw.yaml --services app
# 或后台启动 manager：
dw start -f dw.yaml --services app
```

两种入口都会把 log_agent 补入启动范围。原有不指定 --services 的首次启动规则保持不变；普通 `service start/stop/restart` 和分组选择不会因为 sidecar 自动扩大范围。若 app 需要等待 log_agent，再通过 depends_on 声明，启动顺序继续由依赖 DAG 决定。

sidecar 缺省为 false，仅支持服务级布尔字段，支持 foreground 和 daemon，要求 management: managed。`enabled: false` 阻止自动启动；`recovery.enabled: false` 只关闭故障恢复，不阻止配置加载时的初始启动。初始启动来源为 initial，不占恢复预留或递增故障计数；之后崩溃按该服务原有 recovery 配置处理。

配置热加载新增 sidecar、把普通服务首次标记为 sidecar，或重新启用已禁用的 sidecar 时，会自动纳入并尝试初始启动：

```sh
dw config reload -f dw.yaml --yes
```

预览的 sidecars_to_activate 列出受影响的服务；JSON 结果的 reload.sidecar_startup.operation_id 可用于 operation get --wait。reload 等待配置持久化和启动受理，业务就绪仍可用 `dw wait -s log_agent --condition alive` 核实。普通新增服务不自动纳入；不变的 sidecar 不因重复 reload 重启或反复获得初始尝试。

已有人工持续停服、UserPause、取消及安全阻塞保留，配置加载不会强行启动这些目标。解除暂停后继续遵循恢复配置；若恢复已关闭，可显式 service start。manager 正常退出后重新启动时，期望 running 的 sidecar 会再次执行初始启动，即使故障恢复关闭；已有 daemon 实例通过 inspect 接管，避免重复进程。foreground sidecar 随 manager 退出停止；daemon 保持既有退出规则，需要退出时也停止可使用 manager shutdown --all-daemons。

把 sidecar 改为 false 不会自动停服或解除管理。service exclude 解除当前管理关系；保留 sidecar: true 时，下一次 manager 启动或配置热加载会重新纳入。需要长期停服可使用 service stop；取消伴随角色可先改为 sidecar: false，再按需 stop/exclude。

config validate/show-effective 仍为只读。重复 dw start 校验显式范围时会同时计算 sidecar；给已有 manager 增加标识或服务请使用 config reload，而配置不一致的 start 仍按原约定退出 8。有效配置和 status JSON 展示 sidecar 标识。

YAML schema 保持 2，状态格式保持 3；启用 sidecar 的冻结候选使用格式 3，旧二进制不能接续。没有启用或显式写 false 的配置保留原有效摘要，历史冻结候选仍可读取。
