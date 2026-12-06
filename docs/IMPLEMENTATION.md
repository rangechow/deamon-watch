# dw implementation status (v0.1.0)

Baseline: [technical design v0.6](TECHNICAL-DESIGN.md) and the [module designs](design/README.md). PC (process-compose `190d026`) was a behavioural reference only; no PC code is linked or translated.

Platform: developed and verified on **macOS arm64** only. Linux code paths (`/proc` identity, boot_id) exist behind `cfg` but have not been compiled or run yet — see [TODO.md](TODO.md).

## Module layout

| Module | File | Design section |
|---|---|---|
| Config: YAML nodes, presence-aware merge, env/interpolation, strict validation, frozen candidate | `src/config/{yaml,loader,model}.rs` | §5, 05-CONFIGURATION |
| Persistent state: `project.json` / `state.json` envelope (RawValue + sha256), single writer thread, temp file + F_FULLFSYNC/fsync + rename + dir sync, backups, content-addressed configs, receipts, offline check/restore/reinit | `src/store/` | §6, 03-LOCAL-STATE |
| Platform: macOS `proc_pidinfo` / Linux `/proc` birth identity, zombie detection, identity-verified signals, process groups, flock locks (CLOEXEC/adopt), deployment root | `src/platform/` | §7.1, §10.1 |
| Gate runner & finite execution: `dw __gate` waits for one release byte then `exec`s; error pipe separates "exec began" from exec failure; bounded output and cleanup | `src/exec/` | §6.3, 02-EXECUTION |
| Script protocols: strict v2 ret_code/message/pid responses, v1 compatibility; OS enrichment | `src/protocol/script/`, `src/app/svc/simple.rs` | SCRIPT-PROTOCOL |
| Main-process resources: per-second CPU/RSS/uptime/name/UID with identity checks, API/CLI/TUI projection | `src/platform/resources.rs`, `src/app/resources.rs` | SCRIPT-PROTOCOL §9 |
| Core: domain state, observations, fences, `persist` (commit before side effects), storage restriction + retry, snapshot projection, test pause points | `src/app/mod.rs`, `src/app/hooks.rs` | §3–4 |
| Adapters: foreground start/stop/orphan; daemon inspect/start/stop/force_stop/restart/reload; OS cross-check of instances | `src/app/svc/` | §7 |
| Coordination: admission, dedupe, claims, intents, server-side plan confirmation, strong groups/DAG, restart stop barrier, tasks, hooks, cancel, suppressions, budgets | `src/app/ops.rs` | §8, 01-COORDINATION |
| Observation: daemon watch, exec/HTTP hang checks (thresholds as a pure, unit-tested fold), recovery decision, planned-start tickets | `src/app/observe.rs` | §9 |
| Lifecycle: deployment lease → project lease → state → new run → reconcile → API → discovery; exit/receipts; config apply (detached helper / foreground `exec`) | `src/app/lifecycle.rs` | §5.3, §10, 04-LIFECYCLE |
| Frontend sessions | `src/app/sessions.rs` | §12.1 |
| Logs: seq, bounded history, subscriptions with Gap, pipe reader, file tailer, **durable NDJSON persistence with rotation** | `src/output/` | §13, 06-OUTPUT |
| Tool terminal: manager-owned PTY, continuous vt100 parsing, DSR/DA replies, single input lease, snapshot/delta, `retain_output` projection | `src/terminal/` | §12.2–12.3 |
| API: HTTP/JSON over two UDS (read/control), peer-credential capabilities, NDJSON streams, WebSocket terminal | `src/api/` | §11, §14, 07-API |
| Client SDK, CLI (clap + completions), TUI (Ratatui), diagnostics bundle | `src/client`, `src/cli`, `src/tui` | §11–12 |

## Deployment root

Any directory may hold a deployment. Selection order: `--root <dir>` (global flag), `DW_ROOT`,
a `deployment-root` file beside the actual executable, `/etc/deamon-watch/deployment-root`,
then the platform default. Pointer files contain a plain path; missing, unreadable or empty
files are ignored. Relative paths in the executable-local file use the executable's directory
(symlinks resolved); flag, environment and install-file relative paths retain cwd semantics.
Apply handoffs pass the selected root explicitly to their child processes.
Uniqueness is enforced **per root** by `manager.lock` inside it: one
resident manager per root, not per machine (this is the decision taken for this
implementation; see TODO for the machine-wide option). Clients must use the same root as the
manager; `dw instances list` shows which root is in effect.

## Verified behaviour

`cargo test` runs 43 unit tests, 25 end-to-end tests, and 12 deterministic interleaving tests.
`cargo test --release --test latency -- --ignored --nocapture` performs the A46 measurement.

Additional unit tests: the snapshot-budget accounting, the four message pools (per-holder reservation, no cross-release), per-cell output provenance, the `terminal_state_invalid` bound, low-water disk pausing and age pruning.

Unit tests cover: YAML duplicate keys/aliases/merge-key rejection, presence-aware merge, explicit `false`/`0`/`[]`, invalid base values hidden by valid overrides, env-file parsing and interpolation, stable candidate digests, snapshot integrity (payload hash, revision chain, project identity mismatch, missing state), snapshot size limits, `dw-script-v1` strictness (log prefix, two objects, unknown/duplicate keys, identity echo, result rules), log eviction/gap/subscription ordering/overflow, UTF-8 split across reads, file tail follow/rotation/truncation, disk persistence + rotation + loss reporting, hang-threshold folds (failure/success/unknown streaks), exec-lock exclusivity, macOS process identity.

**End-to-end** (`tests/e2e.rs`) — real binary, isolated root:
- `start` started/existing; scope, config and project conflicts; `run` always conflicts; `shutdown --wait` verifies receipt *and* that the process really ended.
- Foreground crash recovery; budget used/exhausted; manual start doesn't refill; persistent stop intent; budget reset doesn't start anything.
- Recovery pause/resume; alive/stopped condition waits reject unknown targets.
- Strong-group start failure: group aborted, independent group continues, `partial` outcome, group-failure suppression recorded.
- Daemon (pid-file inspector): kept on manager exit, re-adopted by the next run, recovered after external kill, explicit stop.
- Config errors carry file:line:column; queries never start a manager.
- Manager `kill -9` → next run marks the live foreground orphan restricted (no duplicate), stopping it requires the verified identity, then it can start again.
- request dedupe; read-only entry 403 on raw mutating requests; empty selection rejected.
- **Storage failure**: injected commit failures restrict the manager, suspend dispatch, keep facts observed but not recovered; explicit/automatic retry clears it and recovery resumes; the rejected stop left no trace (no durable intent change, no stray operation).
- **Offline repair**: `dw state check` refuses while a manager runs; corrupted `state.json` → manager starts restricted and rejects mutations, and is refused by in-process retry; `dw state restore`/`reinit` (explicit, warned, `--yes`) repairs; the next start serves normally.
- **Persisted output**: business output survives a manager restart with both runs distinguishable; `dw events --persisted`.
- **Diagnostics bundle**: contains version/discovery/hello/health/services/operations/suppressions/dependencies/tools/log-sources/redacted config/events, and provably no business output and no environment values.
- **Server-side impact confirmation**: a raw multi-target stop without a plan → 409 `confirmation_required`; a plan for a different target set → 409 `stale_plan`; matching plan → 202; a plan whose impact changed (a target stopped meanwhile) → 409.
- **Arbitrary root**: `--root` and `DW_ROOT` address the same deployment, two roots are two deployments.

**Interleaving** (`tests/interleave.rs`, embedded manager + armed pause points):
- C01: stop arriving between "executor prepared" and "gate released" of a start → the start is not released, no instance is recorded, stop succeeds.
- C03: two identical concurrent submissions → one operation; same id with different content → conflict.
- C07: a crash-induced recovery attempt is charged exactly once and its reservation is converted, not duplicated.
- C10: cancel of a manual start prevents the launch, marks the operation `cancelled`, records a scoped suppression, and a later explicit start releases it and runs.
- One claim per target: a second non-preemptive mutation is refused while the first holds the target.
- Storage failure during admission: intent rolled back precisely, operation removed, fence/restriction kept.
- **Capacity pools**: a saturated ordinary-operation pool never blocks a stop (reserved slots), an exhausted stop budget is reported as `capacity_exceeded`, and maintenance tasks have their own limit.
- **Hook expansion**: a restart expands `prepare`/`after_success`/`cleanup` exactly once per target (not once per stop/start phase), verified both through the run's hook audit trail and through marker files written by the real hook commands; a plain stop does the same; a failing `prepare` short-circuits the action but still runs `on_failure` and `cleanup`, keeping the original error.

**A46 measurement** (12 foreground services at ~20 lines/s each, one daemon with a 200 ms exec hang check, macOS arm64, release build):

| measurement | p50 | p95 | max |
|---|---|---|---|
| acceptance (202, includes the state commit) | ~23 ms | ~37 ms | ~49 ms |
| preview (`POST /v1/plans`) | ~0.2 ms | ~0.4 ms | ~0.5 ms |
| snapshot read (`GET /v1/services`) | ~0.5 ms | ~0.6 ms | ~1.3 ms |

All well under the 1 s targets. The acceptance figure is dominated by the fsync'd snapshot
commit (correctness over speed); the snapshot read is the "observation → display" path.

**Manual runs**: hang fail-streak → restart; detached and foreground `config apply` (the
latter keeps the PID with a new `run_id`); SIGTERM on `dw run` → normal exit; planned start
after exit without budget; PTY tool attach/lease/DSR (with a real PTY).

## Recommended reading order for review

1. `src/app/mod.rs` (`persist`, restriction, retry) — the commit-before-side-effect contract.
2. `src/app/ops.rs` (`admit`, `undo_admission`, `impact`) — admission, fencing, confirmation.
3. `src/app/svc/` (`run_gated`, `start_*`, `stop_*`) — the four result layers.
4. `src/app/lifecycle.rs` (`serve`, `reconcile`, `exit_flow`) — leases, recovery, exit/handoff.
5. `src/exec/mod.rs` — gate runner semantics.

## Known deviations (see [TODO.md](TODO.md) for the backlog)

- Concurrency: one `Mutex<Core>` never held across `.await` instead of a single coordinator task with channels. Interleaving tests cover the critical windows (stop vs. release, dedupe, cancel, claims, storage failure, hooks), but the design's message-budget model is not implemented.
- A failed admission commit restores the pre-admission control records precisely (`undo_admission`); other durable mutations that fail to commit stay in memory and are persisted by the next successful full-snapshot commit. There is no per-candidate `expected_revision` check; ordering comes from the single writer thread and the in-process lock.
- Hooks run once per target per root operation (a restart is not double-expanded any more), but a restart of a *foreground* service is still assembled from stop+start: only a `daemon.restart` command is one atomic step. A declarative multi-step atomic action is listed in [TODO.md](TODO.md) as a future requirement.
- Daemon `members` are verified member-by-member against the OS; an unverifiable member makes the instance `unknown` and blocks mutation of it. Foreground "members" are the dw-created process group plus an ancestry/session scan for escapes.
- `plan_id` TTL is 5 minutes; plans are kept in memory (a manager restart invalidates them).
- Both sockets are mode 0666 and every request decides capability from peer credentials plus `access.read_uids`/`control_uids`; group-based authorisation is not implemented.
- `retain_output=false` now uses a per-cell output-provenance grid (text written before the attach is hidden cell by cell); such handles also never see scrollback.
- TUI: `/` filters log lines, `+`/`-` zoom the log pane, `T` opens a picker over running tool tasks, and scrollback is rendered (muted) above the live screen. A delta base mismatch still only warns.

## Three-field protocol and process metrics (2026-12-05)

Added explicit `response: dw-script-v2` for all script actions. Its entire response is `{ret_code, message, pid}`; the existing private request still supplies expected identity for destructive actions. dw fills UID, birth identity, instance ID and zombie state, validates check identity before and after execution, and preserves v1/exit-code compatibility. The demo now uses v2.

An independent one-second sampler reads main-process CPU counters, RSS, uptime, name and UID. Samples are verified against OS birth identity before and after reading, retained in memory only, projected as `process` in status JSON and displayed in CLI/TUI. CPU starts as null; replaced, stopped, failed or expired samples are hidden. Descendants are not aggregated.

Validation on macOS arm64: `cargo test --offline` (87 passed, one pre-existing capacity/latency test ignored), `cargo clippy --offline --all-targets -- -D warnings`, and `cargo fmt --check`. Tests requiring OS birth identity and local managers run outside the restricted sandbox. New tests cover strict JSON, PID/state combinations, stale identity, business fail vs checker errors, real resource counters, restart replacement and clearing stopped metrics, plus status exit code/stdout/stderr. Linux resource code is present but has not been executed in this environment.
