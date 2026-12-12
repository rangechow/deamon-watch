# deamon-watch (`dw`)

[![Version](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Frangechow%2Fdeamon-watch%2Fmain%2FCargo.toml&query=%24.package.version&label=version&color=blue)](Cargo.toml)
[![Rust edition](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Frangechow%2Fdeamon-watch%2Fmain%2FCargo.toml&query=%24.package.edition&label=Rust%20edition&logo=rust&color=93450a)](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
[![Code style: rustfmt](https://img.shields.io/badge/code%20style-rustfmt-blue)](rustfmt.toml)
[![Lint: Clippy](https://img.shields.io/badge/lint-Clippy-blue)](https://doc.rust-lang.org/clippy/)

**Supervise foreground processes and existing daemons from one terminal.**

deamon-watch (`dw`) is a single Rust executable for Linux and macOS. Describe a project in YAML, then use the CLI or terminal UI to start services in dependency order, follow logs, and see why a service stopped. Closing the client leaves the manager running.

[Quick start](#get-started) · [TUI keys](#tui-keys) · [Example YAML](examples/demo/dw.yaml) · [中文使用指南](docs/USAGE.md) · [Changelog](CHANGELOG.md)

<a id="core-idea"></a>

A typical project has a database that starts itself in the background, an API, and a worker. `dw` can adopt a running database through its existing management scripts and supervise the other two processes directly. If the database's identity is uncertain, `dw` reports `unknown` and blocks a duplicate launch.

<a id="get-started"></a>

## Quick start

### Build dw

[Download the source](https://github.com/rangechow/deamon-watch/archive/refs/heads/main.zip) or clone the [GitHub repository](https://github.com/rangechow/deamon-watch). Building requires Rust 1.89 or newer, Cargo, and a system C toolchain. If you already have the source, start at `cargo build` in the repository root.

```sh
git clone https://github.com/rangechow/deamon-watch.git
cd deamon-watch
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"
dw --version
```

The executable is `target/release/dw`. The `PATH` change applies to this shell. The target machine can run the binary without Rust.

### Run the demo

Run `dw instances list` first. **Only one dw manager can run per machine or independent container**, even across users. If a manager is already running, try the demo elsewhere. A temporary `DW_ROOT` isolates the demo files but still uses the same machine-wide lock.

The [demo](examples/demo/dw.yaml) uses `/bin/sh` and `/usr/bin/python3`. Its `db` service simulates a database by writing a log line every second. Run the following from the repository root in the same shell.

```sh
DEMO_DIR=$(mktemp -d /tmp/dw-demo.XXXXXX)
mkdir "$DEMO_DIR/project"
cp -R examples/demo/dw.yaml examples/demo/admin "$DEMO_DIR/project/"
export DW_ROOT="$DEMO_DIR/deploy"
export DEMO_STATE_DIR="$DEMO_DIR/project/run"

dw deployment init
dw config validate -f "$DEMO_DIR/project/dw.yaml"
dw start -f "$DEMO_DIR/project/dw.yaml"
dw wait -s db,api,worker --condition alive --timeout 30s
dw status
```

On a fresh deployment, `dw` starts `db`, then `api`, then `worker`. Look for `project demo` and three rows with `LIVE` set to `alive`. This confirms process liveness. Use an application probe to check readiness.

```sh
dw logs --service api --tail 5
dw logs --service db --source main --tail 5
dw tui --read-only
```

The API writes to stdout. The database writes to `run/db.log`, declared as the `main` log source. If the log is still empty, add `--follow` and press Ctrl-C when finished. In the TUI, press `q` to disconnect.

**Finish the demo** after trying any [CLI examples](#control-and-visibility-in-one-place) below. Run the shutdown command only for the demo you started.

```sh
dw manager shutdown --project demo --stop-daemons db --wait
dw instances list
unset DW_ROOT DEMO_STATE_DIR
```

The manager stops the foreground services automatically. Naming `db` also stops the background process. `--project demo` checks the connected manager's project ID. The demo files remain in `$DEMO_DIR`.

<a id="control-and-visibility-in-one-place"></a>

## Working with services

These commands use the running demo. The `@backend` group contains `api` and `worker`.

| Task | Command |
| --- | --- |
| Inspect dependencies | `dw service deps` |
| List built-in operations, actions, and sequences | `dw service list --verbs` |
| Preview a group restart | `dw service plan restart -s @backend` |
| Restart the reviewed group and wait for the result | `dw service restart -s @backend --yes --wait` |
| Run a parameterized action on `api` | `dw task run hello --param name=world --yes --wait` |
| Run `mark` followed by `restart` in one operation | `dw service restart_marked -s @backend --yes --wait` |
| Inspect recent operations and events | `dw operation list` and `dw events --tail 30` |
| Read service status in scripts | `dw status --format json` |

`--yes` confirms the impact without prompting. Review the targets first. For asynchronous operations, exit code 0 means the manager accepted the request. Add `--wait` when a script depends on the final result. If the client times out, use `dw operation get <ID> --wait` to check the original operation before retrying. See [exit codes](docs/USAGE.md#退出码).

### TUI keys

Run `dw tui` for control or `dw tui --read-only` to inspect a project. The upper table shows process state and resource use. The lower panel follows the selected service.

| Key | In the service list |
| --- | --- |
| `↑` / `↓` or `j` / `k` | Select a service. Press Space to mark or unmark batch targets. |
| `←` / `→` or `v` | Switch between logs and service details. |
| `Tab` / `/` / `f` | In Logs, cycle sources, filter lines, or pause and resume following. |
| `m` | Open the operations menu and see why controls are unavailable. |
| `a` | Browse the project's maintenance actions and enter parameters. |
| `o` | Inspect active operations and the last result. |
| `t` / `T` | Start a declared tool or attach to a running one. Press Ctrl-A, then Esc to detach. |
| `c` | Browse a service's [declared configuration files](docs/USAGE.md#在-tui-查看服务配置文件) read-only. |
| `A` | Open **About dw** for the client version, platform, and GitHub download link. |
| `?` / `q` | Show help or disconnect. Press `Esc` to close a popup. |

The action menu lists **all project actions**. In the demo, `hello` always targets `api`. The `mark` action uses `targets_from: runtime`, so its form starts with the marked services or the current row. Review the expanded targets before pressing `y` to confirm.

<a id="background-services-come-first"></a>

## Connect your own services

Choose the service mode according to how the program starts. Both modes can coexist in one project.

| Mode | What to configure | What dw tracks |
| --- | --- | --- |
| `foreground` | A long-running `foreground.run.command` that stays in the foreground | The launched process, its exit status, stdout, and stderr |
| `daemon` | `daemon.start`, `daemon.stop`, and either `daemon.pid_file` or a read-only `daemon.inspect` command | The actual background instance before and after each operation |

A complete foreground example for `dw.yaml` follows. Run `dw config validate -f dw.yaml` to check it without starting a process.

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

Each `command` is an argument array. Here `literal_args: [2]` passes the third element to the shell without dw interpolation. See [project configuration](docs/USAGE.md#为自己的项目写配置) for working directories, environment files, dependencies, and overrides.

For a daemon, provide a reliable main-process PID file or an [inspection script](examples/demo/admin/daemon.py). A missing PID file defaults to `unknown`. Set `missing_means_absent: true` only when the file exists for the entire lifetime of the service. Existing start and stop scripts can use `response: exit_code`. The [script protocol](docs/SCRIPT-PROTOCOL.md) describes the three-field `dw-script-v2` response and legacy v1 support.

<a id="run-on-a-machine-or-in-a-container"></a>

## Deploy and operate the manager

Choose a persistent, writable local directory. For example, run `export DW_ROOT="$HOME/.dw"` and then `dw deployment init` once. Start the manager in the same shell. An explicit `--root` overrides `DW_ROOT`, which takes precedence over a [deployment-root file](docs/USAGE.md#固定程序使用的部署目录) beside the executable.

| Manager command | When to use it |
| --- | --- |
| `dw start -f dw.yaml` | Run detached so supervision continues after you close the terminal. |
| `dw run -f dw.yaml` | Keep dw in the foreground under systemd, launchd, or a container supervisor. |

- **Recovery.** Configure retry limits, backoff, and hang checks per service. A manual stop persists across manager restarts. Use `dw recovery pause -s db` and `dw recovery resume -s db` to suspend and restore automatic recovery during maintenance.
- **Configuration changes.** `dw config reload -f dw.yaml --wait` previews compatible changes and preserves running instances and sessions. `dw config apply -f dw.yaml --wait` restarts the manager and interrupts foreground services. Review the [reload boundaries](docs/USAGE.md#修改并应用配置) first.
- **Shutdown.** `dw manager shutdown --wait` stops foreground services and leaves daemons running for later adoption. An external supervisor or container shutdown can still terminate them. Use `--stop-daemons` to name daemons to stop or `--all-daemons` to stop all included daemons.

### Architecture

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

The manager owns the project's state and recovery decisions. Clients discover it through a local Unix socket and can reconnect with `dw tui --session <ID>`. Use `dw session list` to find retained sessions.

## Upgrading to 1.0.0

Upgrading from 0.22.0 requires no configuration or state migration. The YAML schema stays at version 2 and the on-disk state format stays at version 4. For older installations, review the [changelog](CHANGELOG.md) before upgrading. Configurations from 0.5 and earlier must [replace `argv` with `command`](docs/USAGE.md#从-05-及更早版本升级配置).

## Development and verification

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo run --locked -- --version
```

Tests exercise real processes, Unix sockets, and pseudo-terminals. Run them on a machine or independent container without another dw manager.

The Linux production target is **Tencent Linux x86_64, kernel 3.10, glibc 2.17**. Verify release binaries on a matching VM. See the [Linux deployment guide](docs/LINUX.md) for build checks, systemd 219, and container limitations.

[Implementation map](docs/IMPLEMENTATION.md) · [Technical design](docs/TECHNICAL-DESIGN.md) · [Module designs](docs/design/README.md) · [Acceptance checks](docs/PRD-ACCEPTANCE.md)
