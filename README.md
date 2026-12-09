# deamon-watch (`dw`)

[![Version](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Frangechow%2Fdeamon-watch%2Fmain%2FCargo.toml&query=%24.package.version&label=version&color=blue)](Cargo.toml)
[![Rust edition](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Frangechow%2Fdeamon-watch%2Fmain%2FCargo.toml&query=%24.package.edition&label=Rust%20edition&logo=rust&color=93450a)](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
[![Code style: rustfmt](https://img.shields.io/badge/code%20style-rustfmt-blue)](rustfmt.toml)
[![Lint: Clippy](https://img.shields.io/badge/lint-Clippy-blue)](https://doc.rust-lang.org/clippy/)

**Manage multiple services on one machine or in one container, especially services that run in the background.**

dw is a Rust process supervisor delivered as a single executable. It brings a project's databases, APIs, workers, and existing daemons under one resident manager, with a shared CLI and TUI for control and observation.

[📖 Usage guide (中文)](docs/USAGE.md) · [🧪 Example project](examples/demo/dw.yaml) · [🔌 Script integration](docs/SCRIPT-PROTOCOL.md)

<a id="core-idea"></a>

## 💡 Core idea

- **Manage services together.** Describe services, dependencies, groups, and recovery policies in YAML, then operate them individually or as a group.
- **Work with existing background services.** Connect their start and stop commands, plus a reliable PID file or a read-only inspection script. dw can adopt an instance that is already running.
- **Confirm the actual process state.** dw identifies the business process and checks its state before and after management actions. An unknown state blocks another launch; a successful start requires both a successful command and an observed live process.
- **Keep management independent of the terminal.** The resident manager owns supervision and state. CLI and TUI clients can connect, disconnect, and reconnect while services remain managed.

<a id="architecture"></a>

## 🏗️ Architecture

```mermaid
flowchart TB
  subgraph host["One machine or container"]
    direction TB
    config["Project YAML<br/>Services, dependencies, recovery"]
    clients["dw CLI / TUI"]
    manager["dw manager<br/>One resident control process"]
    adapter["Daemon adapter<br/>Start / stop commands + PID file or inspect"]
    daemons["Background services<br/>Already running or started on demand"]
    foreground["Foreground services<br/>Started directly by dw"]
    deployment["Deployment root<br/>Locks, sockets, saved state and logs"]

    config --> manager
    clients <-->|"Local Unix sockets"| manager
    manager <-->|"Inspect and control"| adapter
    adapter <-->|"Locate, start, stop"| daemons
    manager -->|"Launch and supervise"| foreground
    manager <-->|"State and discovery"| deployment
  end

  classDef control fill:#dbeafe,stroke:#2563eb,color:#172554
  classDef background fill:#dcfce7,stroke:#16a34a,color:#14532d
  class manager control
  class adapter,daemons background
```

Each machine or independent container has at most one resident manager, managing one project with multiple services. A fixed OS lease enforces this across users and deployment directories; clients discover its actual root and connect over local Unix sockets. Select the state directory with `--root`, `DW_ROOT`, or a `deployment-root` file beside the executable (in that order). Changing that directory cannot start a second manager. Relative paths in that file are resolved from the executable's directory. See the [usage guide](docs/USAGE.md#固定程序使用的部署目录) for setup and system defaults.

The arrows show communication and control. Background services retain their own process lifecycle, while dw locates, observes, and manages their instances.

<a id="background-services-come-first"></a>

## 🌙 Background services come first

A background service may already have its own launcher, PID file, and log files. To bring it under management, provide three capabilities:

| Capability | What the service provides | What dw does |
| --- | --- | --- |
| Locate | A reliable main-process PID file or a read-only `inspect` script | Identifies the actual business process and observes whether it is running. |
| Start | A command that launches the service into the background | Adopts an existing live instance, or starts one after confirming it is absent. |
| Stop | A command that stops the intended instance | Checks the command result and confirms the service and its known members have exited. |

Existing start and stop scripts can report results through exit codes. Inspection scripts can use the three-field `dw-script-v2` response (`ret_code`, `message`, `pid`); `dw-script-v1` remains supported. See the [daemon setup guide](docs/USAGE.md#后台服务的最小托管能力) for configuration and process-identity requirements.

When the manager shuts down normally, daemon services keep running unless explicitly selected for stopping. The next manager checks surviving instances and adopts them again. Foreground services are stopped during normal manager shutdown. Services inside a container also remain subject to the container's lifetime.

A live process can still be initializing. Application readiness must be checked with the application's own probes.

<a id="run-on-a-machine-or-in-a-container"></a>

## 🖥️ Run on a machine or in a container

Choose how the **manager** runs independently of whether individual services use `daemon` or `foreground` mode:

| Environment | Manager command | Behaviour |
| --- | --- | --- |
| A machine where management should continue after the terminal closes | `dw start -f dw.yaml` | Starts a detached resident manager. |
| A container entrypoint or an external supervisor such as systemd / launchd | `dw run -f dw.yaml` | Keeps the manager in the foreground. |

Both modes use the same service configuration, control rules, and CLI/TUI clients. Initialize a writable deployment root before starting; use a persistent directory when state must survive restarts. The [usage guide](docs/USAGE.md) covers setup and shutdown, including how to explicitly stop daemon services.

<a id="control-and-visibility-in-one-place"></a>

## 🎛️ Control and visibility in one place

- **Coordinate services:** start, stop, and restart services or groups with dependency ordering.
- **Recover from failures:** configure restart budgets and hang checks, pause recovery for maintenance, and preserve manual stop intent across manager restarts.
- **See what is running:** inspect process state, main-process CPU usage, RSS memory, uptime, live output, declared log files, and persisted log history.
- **Reload configuration:** use `dw config reload -f dw.yaml --wait` to update supported settings while preserving the manager, running services, and frontend sessions. See the [reload boundaries](docs/USAGE.md#修改并应用配置).
- **Operate the project:** run parameterized maintenance tasks and detachable interactive tools through the same manager.

Use the CLI for scripts and the TUI for interactive work. JSON status output and documented [exit codes](docs/USAGE.md#退出码) support automation; asynchronous commands need `--wait` when the caller must know the final result.

<a id="get-started"></a>

## 🚀 Get started

Build from the repository root:

```sh
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"
dw --version
```

The Linux production baseline is **Tencent Linux x86_64, kernel 3.10, glibc 2.17**. Build release binaries against glibc 2.17 and verify them on a VM with the same kernel; a build on a newer Linux distribution is not a substitute. See the [Linux deployment and release guide](docs/LINUX.md) for the build, release checks, and systemd limitations.

Follow the [usage guide](docs/USAGE.md) to run the included database/API/worker example, connect your own services, and inspect their status and logs. The [example configuration](examples/demo/dw.yaml) includes both service modes, dependencies, recovery, a maintenance task, and a terminal tool; its [Python daemon adapter](examples/demo/admin/daemon.py) demonstrates script integration.

Version 0.6 uses `schema_version: 2` and the `command` array for every configured command. Older `argv` configuration fields are rejected; follow the [configuration upgrade steps](docs/USAGE.md#从-05-及更早版本升级配置) before switching an existing deployment.

For implementation details, see the [technical design](docs/TECHNICAL-DESIGN.md), [module designs](docs/design/README.md), and [script protocol](docs/SCRIPT-PROTOCOL.md).

Development checks use `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test`. Tests need an environment that allows OS process inspection, local Unix sockets, and PTYs.
