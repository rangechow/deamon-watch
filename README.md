# deamon-watch (`dw`)

[中文使用指南](docs/USAGE.md) · 从源码编译，跑通示例，接入自己的服务并查看运行结果。

A Rust process supervisor that runs as a single binary. Each deployment root has at most one resident manager, which manages one project:

- **Foreground services:** dw starts long-running commands and supervises them directly.
- **Daemon services:** dw can take over a running background service or start it on demand.
- **Clients:** any number of CLI/TUI clients connect to the manager over local Unix sockets.

The design is in [docs/TECHNICAL-DESIGN.md](docs/TECHNICAL-DESIGN.md), the [detailed design](docs/design/README.md) and the [script protocol](docs/SCRIPT-PROTOCOL.md). Implementation status and differences from the design are in [docs/IMPLEMENTATION.md](docs/IMPLEMENTATION.md).

## Minimum requirements for a daemon service

Provide a `start` command, a `stop` command, and one way to locate the running service. If your service maintains a reliable PID file for its main process, use `pid_file`. You can also supply a read-only `inspect` script that reports the instance through the three-field `dw-script-v2` response (`ret_code`, `message`, `pid`); existing `dw-script-v1` adapters remain supported. Existing start and stop scripts can report their results through exit codes or the same protocol.

Before starting a daemon, dw checks for a running instance and adopts it if found. When dw runs a start or stop command, it checks both the command result and the actual service state. Start succeeds once the command succeeds and dw observes the process alive. The application may still be initializing. Stop succeeds once the command succeeds and dw confirms the service and its known members have exited. [Daemon setup guide (中文)](docs/USAGE.md#后台服务的最小托管能力)

## Deployment root

Any directory can host a deployment: pass `--root <dir>` (global flag) or set `DW_ROOT`.
Uniqueness is enforced **per root** by `manager.lock` inside it. Without either, the
install-level `/etc/deamon-watch/deployment-root` and then the platform default
(`/var/lib/deamon-watch`, `/Library/Application Support/deamon-watch`) are used. Clients must
use the same root as the manager.

## Build

The guide uses macOS arm64. The current Linux arm64 build fails a type check in the call to `getgrouplist`.

```sh
cargo build --release --locked # produces target/release/dw
export PATH="$PWD/target/release:$PATH"
cargo test                     # unit tests + end-to-end tests (tests/e2e.rs)
```

The PTY tests (`cargo test terminal`) need an environment where `openpty` is allowed.

## Quick start

```sh
# 1. Prepare the fixed deployment root once (default: /var/lib/deamon-watch on Linux,
#    /Library/Application Support/deamon-watch on macOS; needs privileges).
#    For local trials, relocate it for the whole deployment:
export DW_ROOT="$HOME/.dw-deploy"           # use the same value in every client shell
dw deployment init

# 2. Validate and start (detached) — or `dw run` for container/systemd/launchd use
dw config validate -f examples/demo/dw.yaml
dw start -f examples/demo/dw.yaml
dw wait -s db,api,worker --condition alive --timeout 30s

# 3. Observe and control
dw status
dw service restart -s @backend --yes --wait
dw logs --service api --follow
dw logs --service db --source main          # declared log file
dw recovery pause -s db
dw recovery resume -s db
dw task run hello --param name=world --wait
dw tool start shell --attach                # Ctrl-A Esc detaches; the tool keeps running
dw tui                                      # or: dw tui --read-only

# 4. Apply new configuration (restarts the manager, keeps start/run mode, daemons keep running)
dw config apply -f examples/demo/dw.yaml --yes --wait

# 5. Inspect a running deployment
dw diag bundle -o ./diag              # excludes business output by default
dw logs --service api --persisted     # durable history across manager restarts
# If a state commit failed, fix the storage issue and run: dw manager storage-retry

# 6. Finish the demo. Omit --stop-daemons db to leave the daemon running.
dw manager shutdown --stop-daemons db --wait
dw state check --project demo         # offline: validate state.json, list backups
# To restore a chosen backup: dw state restore --project demo --backup <file>
dw completion zsh                     # shell completions
```

## CLI exit codes

| code | meaning |
|---|---|
| 0 | success / accepted / `started` / `existing` |
| 1 | business failure |
| 2 | usage or configuration error |
| 3 | partial failure |
| 4 | wait or operation timeout |
| 5 | cancelled |
| 6 | result unknown |
| 7 | connection, identity or compatibility problem (including "no manager") |
| 8 | permission or coordination conflict (including `run` while a manager exists) |

Without `--wait`, an exit code of 0 on an asynchronous command only means *accepted*. Use `dw status --format json` for a machine-readable service snapshot.

## Configuration example

`dw status` also displays main-process CPU%, RSS memory and uptime, sampled by dw directly from the OS. Unknown or expired samples display `-`; worker processes are not included.

See [examples/demo/dw.yaml](examples/demo/dw.yaml). It contains a daemon service with a Python `dw-script-v2` adapter in [examples/demo/admin/daemon.py](examples/demo/admin/daemon.py), with an exec hang check and `on_hang: restart`. It also contains two foreground services with order/strong dependencies, a group, a PTY tool and a parameterised maintenance task.
