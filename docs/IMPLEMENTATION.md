# dw implementation status

Current implementation: **dw 0.3.0**, following [PRD 1.6](PRD.md).
The per-scenario evidence and remaining environment-specific checks are recorded in
[PRD acceptance](PRD-ACCEPTANCE.md). Test names below describe coverage, not an assertion
that every platform or every clause of a scenario has passed.

## Implementation map

| Responsibility | Implementation |
|---|---|
| Strict YAML, ordered selection, environment and immutable candidates | `src/config/` |
| Durable snapshots, checksums, revision checks and capacity accounting | `src/store/`, `src/app/manager.rs` |
| Machine/container lease and process birth identity | `src/platform/` |
| Operation admission, claims, plans, dependency ordering and recovery | `src/app/ops/`, `src/app/observe.rs` |
| Foreground/daemon adapters and command-level before/after/cleanup | `src/app/svc/` |
| Startup, reconciliation, shutdown and configuration handoff | `src/app/lifecycle/` |
| Bounded finite execution and permit-before-exec | `src/exec/` |
| Tool PTY permit, continuous parsing, input ownership and cleanup | `src/terminal/` |
| Logs, history, persistence, rotation and gaps | `src/output/` |
| Local UDS authorization, CLI and TUI | `src/api/`, `src/client/`, `src/cli/`, `src/tui/` |

## Control contracts

Observe-only daemons may omit start/stop commands; managed daemons must provide them.
Initial admission reserves its targets before watchers or recovery reconsideration can race it,
and never overrides a manual stop already accepted during bootstrap.

- A fixed machine/container lease precedes the deployment-root and project locks. Changing
  `--root`, `DW_ROOT` or user does not create a second manager. Linux PID namespaces separate
  independent containers. Clients discover the active root through a fixed read-only Unix socket and verify kernel peer PID/UID, including on every subsequent API/stream connection; writable lock contents never route control requests.
  Foreground `config apply` retains all three descriptors across exec.
- Operation and tool ownership use one claim check. A tool is first durably registered and
  paused behind a PTY execution permit; its declared command cannot run before acceptance is
  committed. Unconfirmed cleanup retains its restrictions, including across manager restart.
- Every mutating command executes its own one-level before, success/failure and cleanup lists.
  Maintenance commands, daemon force-stop and manager-exit stop commands use the same contract.
- Failed declared cleanup is persisted separately from executor cleanup. The main action's
  result remains historical; incomplete cleanup cannot produce complete operation success.
  `dw recovery retry-cleanup -s ...` retries only failed frozen cleanup, while `reverify` only
  resolves process facts. Neither silently replays successful business commands.
- Planned foreground startup respects saved stop/pause state, recovery enablement and remaining
  budget. Hang-triggered recovery confirms the configured check's success threshold before
  reporting success; a replacement PID alone is insufficient.
- Snapshot commit acknowledgements carry actual payload bytes. Admission reserves growth against
  the latest committed snapshot, and storage-retry updates the same accounting. Writer enqueue
  revisions are independent of async ACK arrival order; manager-owned ACK tasks complete
  accounting even if a waiter disconnects, and retry waits for prior ACKs to drain.
- Task runtime targets use the same ordered expansion in preview and submission. Different
  parameter values are not merged into one in-flight maintenance operation. High-impact tasks
  and tools participate in server-side plan confirmation; CLI automation can use `--yes`.

## Frontend contracts

TUI `q` detaches while retaining a valid frontend session. `Q` explicitly ends it after
confirmation. `dw tui --session ID` resumes manager-owned context without requiring a writable
preferences directory. Real user activity updates idle expiry; output alone does not.

The TUI offers an operation menu, declared maintenance parameters/targets, tool creation and
existing-tool selection, and explicit tool termination. Tool input is isolated from service
shortcuts. Terminal deltas advance from the exact transmitted revision; a mismatch requests a
fresh snapshot, and initial attachment uses the actual terminal size.

## Platform and verification boundaries

macOS process lookup falls back to `KERN_PROC_PID` when libproc omits an unreaped zombie.
A small C adapter is compiled against the target SDK; the delivered program remains one binary.
Test scripts have matching Darwin identity handling and no longer require Linux `/proc` or an
external `setsid` command on macOS.

Integration tests use the real machine/container lease and serialize through a separate test
lock; there is no production environment variable to bypass manager uniqueness. Real PTY tests
exercise session retention/resume/end, tool focus and observation-to-render timing. The older
`tests/latency.rs` snapshot timing measures API request latency, not TUI display latency.

The concurrency implementation remains `Mutex<Core>` with no lock held across `.await`, a
single snapshot writer and execution fences. It does not become a single actor simply because
the design uses coordinator terminology. Production compatibility with Tencent Linux 3.10,
glibc 2.17 and systemd 219 requires the dedicated checks in [LINUX.md](LINUX.md); a modern
container run is not evidence for that baseline.
