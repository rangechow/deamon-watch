# dw implementation status

This map covers **dw 1.0.3** and the [PRD](PRD.md).
The per-scenario evidence and remaining environment-specific checks are recorded in
[PRD acceptance](PRD-ACCEPTANCE.md). Test names below describe coverage, not an assertion
that every platform or every clause of a scenario has passed.

## Implementation map

| Responsibility | Implementation |
|---|---|
| Strict YAML, ordered selection, environment and immutable candidates | `src/config/` |
| Durable snapshots, checksums, revision checks and capacity accounting | `src/store/`, `src/app/commits.rs` |
| Machine/container lease and process birth identity | `src/platform/` |
| Operation admission, claims, plans, dependency ordering and recovery | `src/app/ops/`, `src/app/observe/` |
| Foreground/daemon adapters and command-level before/after/cleanup | `src/app/svc/` |
| Startup, reconciliation, shutdown and configuration handoff | `src/app/lifecycle/` |
| Bounded finite execution and permit-before-exec | `src/exec/` |
| Tool PTY permit, continuous parsing, input ownership and cleanup | `src/terminal/` |
| Logs, history, persistence, rotation and gaps | `src/output/` |
| Local UDS authorization, CLI and TUI | `src/api/`, `src/client/`, `src/cli/`, `src/tui/` |

## From submission to execution

1. `ops/submission.rs` resolves a request against a configuration revision. Under pressure,
   an ordinary public request can wait up to 400 ms for a shared commit slot. Waiting is
   bounded by the control pool. A stop or cancellation changing a target epoch invalidates
   a waiting launch.
2. `ops/admission.rs` validates the request under the Core lock. `ops/reservation.rs`
   applies reservations and queues the matching snapshot in that same critical section.
   `ops/acceptance.rs` owns the decision until the writer replies. A disconnected caller
   cannot cancel this work. Retries and merges wait for the same decision. A request
   lookup while confirmation is pending returns `busy`.
3. A confirmed admission starts one worker. A rejected write unwinds only the affected
   records, retaining safety fences. An unknown write keeps a queryable outcome and
   prevents new dispatch until storage reconciliation. A manual stop retains its intent.
   `ops/history.rs` identifies operations protected by active work or recovery references.
4. A strong component failure revokes unreleased business steps. The execution gate
   checks the operation and the original fence again after waits. Independent restart
   components share the same forward semaphore. Cleanup can still run.
5. Hang-triggered recovery carries the checked instance and generation through admission
   to the stop permit. Inconclusive results break failure streaks. Historical diagnoses
   remain available for display.

## State, visibility and pressure

At most four snapshots await writer acknowledgement. Two shared permits, one stop/exit
permit and one progress permit bound the number of complete state copies. The persistent
writer receives requests directly through a bounded channel. New work can receive
`capacity_exceeded`. Control facts and cleanup wait for capacity outside Core.
A saturated writer coalesces recovery rechecks into one wakeup when a shared permit
becomes available. Exit signals retry on transient writer saturation or a reload race.
`/v1/health` includes commit counts, an estimated byte count and recent wait/ACK times.

File log collection follows service inclusion. Glob scans record an initial EOF cursor
without opening historical files. The process shares reader and writer quotas derived
from its descriptor soft limit, reported as `log_fds` in health. Startup and reload
estimate peak log demand before installing watchers. The discovery listener retries
transient descriptor exhaustion with bounded backoff.

The store verifies the identity and digest of an uncertain replacement before rebasing
a new full-state retry. A successful retry must also cover any facts that arrived while
it synced. The successor of a configuration apply publishes success only after the
snapshot and matching receipt are durable. An interrupted publication is reconciled
against its receipt at startup.

`app/views.rs` captures the current services, observations and active operations before
projecting the response outside Core. Metrics-only updates wake readers without replaying
the hook dispatcher. Configuration parsing and candidate publication use bounded blocking
workers. Reload rechecks ownership and the expected revision after publication.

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
- Runtime commands expand built-in `@all` and `group:all` to included services before
  deduplication. Manager startup and `service include` use all configured services.
  Explicit service IDs and configured groups retain their full scope.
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

Press `A` to open **About dw**. The popup shows the client build and repository URL
from Cargo metadata. Its keyboard focus keeps service shortcuts inactive until it closes.

Press `c` to browse a service’s [declared config sources](USAGE.md#在-tui-查看服务配置文件).
`api/config_files.rs` checks the peer and configuration revision. `api/config_reader.rs`
opens each path component relative to the preceding directory descriptor. The TUI
discards late replies and keeps file names and contents out of session context.

The TUI inbox coalesces snapshots, preserves ordered replies and terminal frames, and
reports evicted log ranges. Each render pass handles up to 32 ordered events and 128 log
frames. Completed operation log sources are reclaimed together with their rotations.
See [the usage guide](USAGE.md#日志分页和操作日志保留) for retention and cursor semantics.

## Platform and verification boundaries

Linux creates gate and exec-error pipes with `pipe2(O_CLOEXEC)`. On macOS, descriptor
setup is exclusive with child creation in dw, while independent spawns may run together.
This keeps an unrelated long-running child from holding a startup pipe open.

macOS process lookup falls back to `KERN_PROC_PID` when libproc omits an unreaped zombie.
A small C adapter is compiled against the target SDK; the delivered program remains one binary.
Test scripts have matching Darwin identity handling and no longer require Linux `/proc` or an
external `setsid` command on macOS.

Integration tests use the real machine/container lease and serialize through a separate test
lock; there is no production environment variable to bypass manager uniqueness. Real PTY tests
exercise session retention/resume/end, tool focus and observation-to-render timing. The snapshot
timing in `tests/latency.rs` measures API request latency. Run the release load check with
`cargo test --locked --release --test latency -- --ignored --nocapture`. It uses a temporary
deployment and the same OS lease. Set `DW_LATENCY_ROUNDS` to a positive integer to extend
the default 40 submissions. Compare admission and rejection counts as well as latency.
The test samples RSS, output file counts, output bytes and Linux file descriptors,
then checks that commit and completion accounting drain. A short run cannot establish
resource stability over long periods.

The concurrency implementation remains `Mutex<Core>` with no lock held across `.await`, a
single snapshot writer and execution fences. It does not become a single actor simply because
the design uses coordinator terminology. Production compatibility with Tencent Linux 3.10,
glibc 2.17 and systemd 219 requires the dedicated checks in [LINUX.md](LINUX.md); a modern
container run is not evidence for that baseline.
