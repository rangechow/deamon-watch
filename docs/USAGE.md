# dw 使用指南

第一次使用，可先编译 `dw`，运行仓库自带的三个服务，再查看它们的状态和日志。已有自己的服务时，可直接看[项目配置与服务接入](#为自己的项目写配置)。

## 编译

本指南在 macOS arm64、Rust 1.100.1 上验证。锁定依赖中的 `uuid` 要求 Rust 1.89 或更新。当前源码在 Linux ARM64 上会因 `getgrouplist` 参数类型不匹配而无法通过编译检查。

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

`DW_ROOT` 指定管理器的部署目录，用来保存锁、套接字和项目状态。一个部署目录同时只运行一个管理器，管理一个项目。`DEMO_STATE_DIR` 是示例脚本存放 `db.pid` 和 `db.log` 的目录。若另开终端查看，先用 `echo "$DW_ROOT"` 记下部署目录的绝对路径，在新终端设置相同的 `DW_ROOT`，也可以每次使用 `dw --root <部署目录> …`。正式部署请选择持久、可写的目录。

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

**4. 结束演示。** 如果还要试后面的日常操作或配置更新，把这一步留到最后。

```sh
dw manager shutdown --stop-daemons db --wait
dw instances list
```

第一条会停止前台服务、交互工具及点名的 `db`，等待管理器实际退出。此时 `instances list` 应显示 `no manager in deployment`。平时若要保留后台业务，用 `dw manager shutdown --wait`，下次管理器启动时会重新检查仍在运行的 daemon。显式停止 `db` 会保存停服意图。复用该部署做下一次演示时，可在管理器启动后执行 `dw service start -s db --wait`。

## 为自己的项目写配置

### 可以在前台运行的程序

在自己的项目目录新建 `dw.yaml`。下面是完整配置，可直接运行。接入实际服务时，把 `foreground.run.argv` 换成业务程序的前台启动命令，保留 stdout/stderr 用于日志。dw 跟踪这个长期运行的进程，程序本身无需实现脚本协议。若使用启动脚本，可用 `exec` 执行最后的业务命令，保持进程身份。

```yaml
schema_version: 1
project_id: heartbeat-demo
services:
  heartbeat:
    mode: foreground
    foreground:
      run:
        argv: [/bin/sh, -c, 'while true; do echo heartbeat; sleep 2; done']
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
| 业务文件的位置 | YAML 的 `root_dir` 默认是第一个 `-f` 文件所在目录。服务的 `cwd` 相对此目录解析。命令默认在服务的 `cwd` 下执行，日志文件和 PID 文件的相对路径也以这个目录为基准。 |
| 命令与环境 | `argv` 每项是一个参数。需要管道、循环或重定向时显式使用 shell。配置支持 `${VAR}` 插值。如需将 shell 正文原样传入，可在命令的 `argv` 同级设 `literal_args: [2]`，表示跳过第 3 项的插值。项目和服务可通过 `env` 或 `env_files` 提供变量。 |
| 环境差异 | 例如 `dw config validate -f dw.yaml -f production.yaml`。文件按顺序合并，同名映射逐键覆盖，列表整体替换。启动和应用时传同一组 `-f` 参数。`dw config show-effective -f dw.yaml -f production.yaml` 可以在启动前查看合并结果。 |
| 服务依赖与分组 | 示例中的 `api.depends_on` 指向 `db`，`worker` 与 `api` 使用强依赖。同次操作中按依赖顺序启动、反序停止。强依赖组中某一步失败会阻止组内后续步骤。启动时，所选范围外的依赖需要已经存活。`groups.backend: [api, worker]` 让两者可用 `-s @backend` 一起选中。 |

### 已经由脚本启动到后台的程序

#### 后台服务的最小托管能力

选择 `mode: daemon` 时，接入方需要能启动实例、检查实例是否存活，并停止指定实例。已有 `start.sh`、`stop.sh` 和一个可靠记录主业务进程 PID 的文件，就可以接入。也可以由同一个管理脚本提供 `start`、`inspect`、`stop` 三个子命令。

| 能力 | 接入方提供什么 | dw 如何使用和确认 |
| --- | --- | --- |
| 启动 | `daemon.start` 在确认目标不存在后启动一个后台实例，随后返回。 | 启动前先检查，已有可确认的存活实例就直接接续。需要调用脚本时，脚本返回成功且 dw 在确认期限内观察到业务进程存活（`alive`），才算启动成功。此时程序可能仍在初始化。 |
| 存活检查 | 在 `daemon.pid_file` 和只读的 `daemon.inspect` 之间选一种。PID 文件记录实际业务进程的 PID；检查脚本通过 `dw-script-v2` 返回 ret_code、message 和主进程 pid，系统身份由 dw 读取。 | dw 在日常巡检和启停前后都使用同一种定位方式。只有确认服务不存在（`absent`）才允许启动；状态未知（`unknown`）时会保留原因并阻止重复启动。 |
| 停止 | `daemon.stop` 在发送停止信号前核对目标身份。采用 PID 文件时，在受管进程退出后清理文件。 | 已确认停止的服务可直接返回成功。否则，停止脚本要返回成功，dw 还要确认原主进程及已知受管成员均已退出，服务范围内也没有替代实例（`absent`）。 |

使用 PID 文件时，缺文件默认得到 `unknown`。只有当服务运行期间文件始终有效、相关进程退出后才会删除时，才适合配置 `pid_file: {path: run/db.pid, missing_means_absent: true}`。即使启用此选项，文件删除后只要先前确认的进程仍在，dw 就会保留 `unknown`。

仓库示例 `db` 采用只读检查脚本，三个子命令都在项目的 `admin/daemon.py` 中实现，另行声明了可选的业务日志。

```yaml
mode: daemon
daemon:
  inspect: {argv: [/usr/bin/python3, ./admin/daemon.py, inspect], response: dw-script-v2}
  start:   {argv: [/usr/bin/python3, ./admin/daemon.py, start],   response: dw-script-v2}
  stop:    {argv: [/usr/bin/python3, ./admin/daemon.py, stop],    response: dw-script-v2}
logs:
  - {id: main, path: run/db.log}
```

- **后台运行。** 业务进程要脱离启动器的进程组，并另行处理标准输入、输出和错误流。示例使用 Python 的 `start_new_session=True`，将业务日志写入 `db.log`。
- **兼容旧脚本。** 每个 daemon 脚本动作都要声明 `response`。能够自行核对目标的旧启停脚本可用 `exit_code`，默认成功码是 0。需要从 dw 取得预期实例的脚本使用 `dw-script-v2`；已有 v1 继续兼容。
- **按需扩展。** 可另外配置强停（`force_stop`）、专用重启（`restart`）或重载（`reload`）。进程意外消失时，dw 可以按恢复策略复用 `start`。若要识别进程仍在但业务已经卡死的情况，可再声明 `checks.hang`。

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
| 跑维护任务并读输出 | `dw task run hello --param name=world --wait` 返回操作结果。用实际操作 ID 替换 `dw logs --source op:<操作ID>` 中的占位符，可读到 `hello world`。 |
| 打开交互工具 | `dw tool start shell --attach`。依次按 Ctrl-A、Esc 可离开并保留工具。`dw tool list` 显示任务 ID，可用于 `dw tool attach <任务ID>` 或 `dw tool stop <任务ID>`。 |

在脚本里要根据操作结果决定下一步时，加 `--wait`。异步命令不加它时，退出码 0 只表示管理器已受理。用 `dw operation list` 找到操作 ID，再用 `dw operation get <操作ID> --wait` 查看最终结果和各目标的失败原因。`dw status --format json` 适合自动读取状态。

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
dw config apply -f dw.yaml --wait
dw config show-effective
dw status
```

`apply` 会列出影响范围，交互确认后重启管理器，并保留原来的后台或前台运行方式。前台服务在交接时会中断，后台服务继续运行。脚本可加 `--yes` 确认。应用成功表示新管理器已加载候选配置，仍可用 `dw wait` 验证期望运行的服务。新增服务需要执行 `dw service include -s <新服务ID> --wait` 才会纳入管理。

## 遇到问题时

| 现象 | 检查与处理 |
| --- | --- |
| `dw: command not found` 或无法连接管理器 | 前者先确认 `target/release/dw --version` 能在仓库根目录运行，再设置 `PATH`。连不上时运行 `dw deployment show` 和 `dw instances list`，核对 `DW_ROOT`、项目与进程。后台启动握手失败可看部署目录中的 `manager.log`。 |
| 校验通过，启动或等待仍失败 | 校验不会运行业务命令。核对配置中的解释器、命令的 `cwd`、文件权限及依赖状态。先看 `dw operation list`，再查该操作和 `dw events --tail 30`。demo 的 `db` 适配器日志可用 `dw logs --service db --source actions` 查看。 |
| `LIVE` 显示 `unknown` 或服务没有自动拉起 | 对照 `dw status --format json` 中的观测原因、恢复预算及阻塞项，再看 `dw suppression list`。先修复定位、脚本或业务故障。恢复预算耗尽后可用 `dw recovery reset -s <服务ID>` 重置次数。人工停服用 `service start` 恢复。 |
| 需要保留现场或检查磁盘状态 | 管理器在线时运行 `dw diag bundle -o ./dw-diag`，默认收集管理器诊断信息并排除业务日志。管理器已退出后，运行 `dw state check --project demo` 校验该项目的持久状态并列出备份。 |
