//! Service-state notification hooks: real observation, suppression, execution and cleanup.
mod common;

use dw::app::lifecycle::{self, BootOpts};
use dw::app::{Core, Live, M, ServeOutcome, ops};
use dw::store::model::{Action, LaunchMode, Source};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TRACE: &str = "printf '%s|%s|%s|%s|%s|%s\\n' \"$DW_HOOK_EVENT\" \"$DW_SERVICE_ID\" \"$DW_HOOK_REPEAT\" \"$DW_ATTEMPT_USED\" \"$DW_ATTEMPT_LIMIT\" \"$DW_INSTANCE_ID\" >> trace";

fn hook(name: &str, body: &str, timeout: &str, repeat: Option<&str>) -> String {
    let mut text = format!(
        "      {name}:\n        command: [/bin/sh, -c, {}]\n        literal_args: [2]\n        timeout: {timeout}\n",
        serde_json::to_string(body).unwrap()
    );
    if let Some(repeat) = repeat {
        text.push_str(&format!("        repeat_interval: {repeat}\n"));
    }
    text
}

fn foreground(hooks: &str, extra: &str) -> String {
    format!(
        "schema_version: 2\nproject_id: state-hooks\nservices:\n  s:\n    mode: foreground\n    foreground:\n      run:\n        command: [/bin/sh, -c, 'echo $$ > business.pid; exec /bin/sleep 3600']\n        literal_args: [2]\n      stop_timeout: 2s\n    recovery: {{enabled: false, max_attempts: 2}}\n    hooks:\n{hooks}{extra}"
    )
}

struct Harness {
    _root: tempfile::TempDir,
    work: tempfile::TempDir,
    m: M,
    rt: tokio::runtime::Runtime,
    serve: tokio::task::JoinHandle<()>,
    _serial: common::SerialGuard,
}

impl Harness {
    fn new(build: impl FnOnce(&Path) -> String) -> Self {
        let serial = common::serial();
        let _ = dw::exec::GATE_EXE.set(PathBuf::from(env!("CARGO_BIN_EXE_dw")));
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let config = work.path().join("c.yaml");
        std::fs::write(&config, build(work.path())).unwrap();
        lifecycle::init_deployment(&lifecycle::Paths::new(root.path())).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let opts = BootOpts {
            expected_project: Some("state-hooks".into()),
            files: vec![config],
            services: None,
            launch_mode: LaunchMode::Detached,
            nonce: dw::util::random_hex128(),
            expected_digest: None,
            candidate: None,
            handoff: None,
            handshake_fd: None,
            origin: "test".into(),
            root: Some(root.path().to_path_buf()),
            ready: Some(tx),
        };
        let serve = rt.spawn(async move {
            lifecycle::serve(opts).await.expect("embedded manager failed");
        });
        let m = rx.recv_timeout(Duration::from_secs(30)).expect("manager did not become ready");
        Self {
            _root: root,
            work,
            m,
            rt,
            serve,
            _serial: serial,
        }
    }

    fn wait(&self, label: &str, mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !predicate() {
            assert!(Instant::now() < deadline, "{label}; trace: {:?}", self.trace());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// An observation window is necessary to prove that a timer or check does not notify.
    fn remains(&self, duration: Duration, mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            assert!(predicate(), "unexpected notification; trace: {:?}", self.trace());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn trace(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.work.path().join("trace"))
            .unwrap_or_default()
            .lines()
            .map(|line| line.split('|').map(str::to_string).collect())
            .collect()
    }

    fn count(&self, event: &str) -> usize {
        self.trace().iter().filter(|fields| fields.first().map(String::as_str) == Some(event)).count()
    }

    fn write(&self, name: &str, contents: &str) {
        std::fs::write(self.work.path().join(name), contents).unwrap();
    }

    fn exists(&self, name: &str) -> bool {
        self.work.path().join(name).exists()
    }

    fn live(&self) -> Live {
        self.m.lock().rt.get("s").map(|r| r.obs.liveness).unwrap_or(Live::NotObserved)
    }

    fn wait_idle(&self) {
        self.wait("operations did not settle", || self.m.lock().state.operations.iter().all(|o| o.is_terminal()));
    }

    fn action(&self, action: Action) {
        let admission = self.rt.block_on(ops::admit(
            &self.m,
            ops::Internal {
                action,
                source: Source::Manual,
                targets: vec!["s".into()],
                attempt: false,
                params: Default::default(),
                extra: Value::Null,
            },
            None,
            None,
            Some(10_000),
        ));
        assert!(matches!(admission, ops::Admission::Accepted { .. }), "{admission:?}");
    }

    fn control(&self, verb: &str) {
        self.rt.block_on(ops::recovery_control(&self.m, verb, &["s".into()])).unwrap();
    }

    fn mutate(&self, mutation: impl FnOnce(&mut Core)) {
        self.rt.block_on(self.m.persist(mutation)).unwrap();
    }

    fn crash(&self) {
        let instance = self.m.lock().state.services["s"].instance.clone().expect("running instance");
        dw::platform::signal_verified(instance.pid, &instance.os_identity, libc::SIGKILL).unwrap();
        self.wait("process exit not observed", || self.live() == Live::Absent);
    }

    fn start(&self) {
        self.action(Action::Start);
        self.wait("process did not become alive", || self.live() == Live::Alive);
        self.wait_idle();
    }

    fn reload(&self, text: &str) {
        let path = self.work.path().join("c.yaml");
        std::fs::write(&path, text).unwrap();
        let (candidate, _) = lifecycle::preview_reload(&self.m, std::slice::from_ref(&path)).unwrap();
        let current = self.m.lock().candidate.config_revision.clone();
        self.rt
            .block_on(lifecycle::submit_reload(&self.m, &[path], &candidate.candidate_digest, &current))
            .unwrap();
    }

    fn shutdown(&mut self) {
        self.wait_idle();
        self.rt.block_on(async {
            lifecycle::begin_exit(&self.m, vec![], false, None, None).await;
            tokio::time::timeout(Duration::from_secs(10), self.m.shutdown.cancelled()).await.unwrap();
            tokio::time::timeout(Duration::from_secs(10), &mut self.serve).await.unwrap().unwrap();
        });
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if self.serve.is_finished() {
            return;
        }
        let stopped = self.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                lifecycle::begin_exit(&self.m, vec![], false, None, None).await;
                self.m.shutdown.cancelled().await;
            })
            .await
            .is_ok()
        });
        if !stopped {
            let instances: Vec<_> = self.m.lock().state.services.values().filter_map(|r| r.instance.clone()).collect();
            for instance in instances {
                let _ = dw::platform::signal_verified(instance.pid, &instance.os_identity, libc::SIGKILL);
            }
            self.m.request_shutdown(ServeOutcome::Exit(0));
        }
        let _ = self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), &mut self.serve).await });
    }
}

#[test]
fn foreground_notifies_up_and_down_and_repeats_without_overlapping() {
    let slow = format!("mkdir hook-running || touch overlap; trap 'rmdir hook-running' EXIT; {TRACE}; sleep 0.25");
    let hooks = hook("on_up", TRACE, "1s", None) + &hook("on_down", &slow, "2s", Some("80ms"));
    let h = Harness::new(|_| foreground(&hooks, ""));
    h.wait("initial up notification missing", || h.count("on_up") == 1);
    h.wait_idle();
    assert_eq!(h.count("on_down"), 0, "initial start must not report a transient down");
    h.crash();
    h.wait("down did not repeat", || h.count("on_down") >= 3);
    assert!(!h.exists("overlap"), "a slow notification must not overlap its repeat");
    let rows: Vec<_> = h.trace().into_iter().filter(|row| row[0] == "on_down").collect();
    assert_eq!(rows[0][1], "s");
    assert_eq!(rows[0][2], "false");
    assert!(rows[1..].iter().all(|row| row[2] == "true"));
    assert_eq!(rows[0][3], "0", "notification does not consume recovery budget");
    h.control("pause");
    h.wait("active hook did not finish", || !h.exists("hook-running"));
    let paused_count = h.count("on_down");
    h.remains(Duration::from_millis(350), || h.count("on_down") == paused_count);
    h.control("resume");
    h.wait("resume did not reevaluate persistent down", || h.count("on_down") > paused_count);
    h.start();
    h.wait("restart up missing", || h.count("on_up") == 2);
    h.wait("old down hook did not finish", || !h.exists("hook-running"));
    let final_down = h.count("on_down");
    h.remains(Duration::from_millis(350), || h.count("on_down") == final_down);
    assert!(!h.exists("overlap"));
}

#[test]
fn maintenance_user_pause_manual_stop_and_manager_exit_suppress_down() {
    let hooks = hook("on_up", TRACE, "1s", None) + &hook("on_down", TRACE, "1s", None);
    let task = "actions:\n  maintenance:\n    targets: [s]\n    pause_recovery: true\n    timeout: 5s\n    steps:\n      - command: [/bin/sh, -c, 'touch maintenance-started; while ! test -f maintenance-release; do sleep 0.05; done']\n";
    let mut h = Harness::new(|_| foreground(&hooks, task));
    h.wait("initial up missing", || h.count("on_up") == 1);
    h.wait_idle();
    h.control("pause");
    h.crash();
    h.remains(Duration::from_millis(350), || h.count("on_down") == 0);
    h.control("resume");
    h.wait("resume did not notify existing down", || h.count("on_down") == 1);
    h.start();
    h.wait("second up missing", || h.count("on_up") == 2);
    h.action(Action::Task("maintenance".into()));
    h.wait("maintenance did not start", || h.exists("maintenance-started"));
    h.crash();
    h.remains(Duration::from_millis(350), || h.count("on_down") == 1);
    // Releasing TaskPause must not release an overlapping user pause.
    h.control("pause");
    h.write("maintenance-release", "ready");
    h.wait_idle();
    h.remains(Duration::from_millis(350), || h.count("on_down") == 1);
    h.control("resume");
    h.wait("task/user pause release did not reevaluate down", || h.count("on_down") == 2);
    h.start();
    h.wait("third up missing", || h.count("on_up") == 3);
    h.action(Action::Stop);
    h.wait_idle();
    h.remains(Duration::from_millis(350), || h.count("on_down") == 2);
    h.start();
    h.wait("fourth up missing", || h.count("on_up") == 4);
    h.action(Action::Restart);
    h.wait_idle();
    h.wait("restart up missing", || h.count("on_up") == 5);
    assert_eq!(h.count("on_down"), 2, "the expected stop inside restart must not notify down");
    h.shutdown();
    assert_eq!(h.count("on_down"), 2, "manager exit is an expected stop");
}

#[test]
fn a_pause_committed_before_hook_gate_release_prevents_the_command_from_running() {
    let hooks = hook("on_up", TRACE, "1s", None) + &hook("on_down", TRACE, "1s", None);
    let h = Harness::new(|_| foreground(&hooks, ""));
    h.wait("initial up missing", || h.count("on_up") == 1);
    h.wait_idle();
    let gate = h.m.test_hooks();
    let point = "state_hook_release:s";
    gate.arm(point);
    h.crash();
    assert!(
        gate.wait_arrived(point, 1, Duration::from_secs(10)),
        "down hook did not reach its execution gate"
    );
    assert_eq!(h.count("on_down"), 0);
    h.control("pause");
    gate.release(point);
    h.wait("prepared notification was not skipped", || {
        h.m.logs.source("events").history(None, None, 1000).records.iter().any(|r| {
            r.text
                .strip_prefix("[hook] ")
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .is_some_and(|event| event["hook"] == "on_down" && event["phase"] == "skipped")
        })
    });
    h.remains(Duration::from_millis(250), || h.count("on_down") == 0);
    h.control("resume");
    h.wait("suppressed notification was not reevaluated on resume", || h.count("on_down") == 1);
}

#[test]
fn confirmed_hang_notifies_once_without_requiring_recovery_and_rearms_after_health() {
    let hooks = hook("on_up", TRACE, "1s", None) + &hook("on_down", TRACE, "1s", None) + &hook("on_hang", TRACE, "1s", None);
    let h = Harness::new(|work| {
        std::fs::write(work.join("check-result"), "0").unwrap();
        std::fs::write(
            work.join("check.sh"),
            "printf x >> check-calls\nprintf '{\"ret_code\":%s,\"message\":\"fixture\",\"pid\":%s}\\n' \"$(cat check-result)\" \"$(cat business.pid)\"\n",
        )
        .unwrap();
        foreground(
            &hooks,
            "    checks:\n      hang:\n        exec: {command: [/bin/sh, check.sh], response: dw-script-v2}\n        interval: 50ms\n        timeout: 1s\n        failure_threshold: 2\n        success_threshold: 2\n        startup_grace: 0s\n",
        )
    });
    h.wait("initial up missing", || h.count("on_up") == 1);
    h.wait_idle();
    h.write("check-result", "1");
    h.wait("confirmed hang did not notify", || h.count("on_hang") == 1);
    let calls = std::fs::metadata(h.work.path().join("check-calls")).unwrap().len();
    h.wait("checks did not continue", || {
        std::fs::metadata(h.work.path().join("check-calls")).unwrap().len() >= calls + 5
    });
    assert_eq!(h.count("on_hang"), 1, "continued failure is one hang episode");
    assert_eq!(h.count("on_down"), 0, "hung is not absent");
    assert_eq!(h.m.lock().state.services["s"].budget.used, 0);
    h.write("check-result", "2");
    h.wait("unknown check not recorded", || {
        h.m.lock().rt["s"].hang.as_ref().unwrap().status == dw::app::HangStatus::Unknown
    });
    h.remains(Duration::from_millis(250), || h.count("on_hang") == 1 && h.count("on_down") == 0);
    h.write("check-result", "0");
    h.wait("healthy threshold not reached", || {
        h.m.lock().rt["s"].hang.as_ref().unwrap().confirmed_hung == Some(false)
    });
    h.write("check-result", "1");
    h.wait("new hang episode did not notify", || h.count("on_hang") == 2);
}

#[test]
fn hang_event_survives_recovery_restart_while_the_previous_hook_is_running() {
    let slow_up = format!("{TRACE}; touch up-hook-started; sleep 1");
    let hooks = hook("on_up", &slow_up, "3s", None)
        + &hook("on_down", TRACE, "1s", None)
        + &hook("on_hang", TRACE, "1s", None)
        + &hook("on_recovery_exhausted", TRACE, "1s", None);
    let h = Harness::new(|work| {
        std::fs::write(
            work.join("run.sh"),
            "count=0; if test -f starts; then count=$(cat starts); fi\ncount=$((count + 1))\necho \"$count\" > starts\necho $$ > business.pid\nexec /bin/sleep 3600\n",
        )
        .unwrap();
        std::fs::write(
            work.join("check.sh"),
            "result=0\nif test -f up-hook-started && test \"$(cat starts)\" = 1; then result=1; fi\nprintf '{\"ret_code\":%s,\"message\":\"fixture\",\"pid\":%s}\\n' \"$result\" \"$(cat business.pid)\"\n",
        )
        .unwrap();
        foreground(
            &hooks,
            // Several passing checks are needed for the replacement: its first pass
            // must not inherit the previous instance's confirmed hang notification.
            "    checks:\n      hang:\n        exec: {command: [/bin/sh, check.sh], response: dw-script-v2}\n        interval: 50ms\n        timeout: 1s\n        failure_threshold: 2\n        success_threshold: 3\n        startup_grace: 0s\n",
        )
        .replace("'echo $$ > business.pid; exec /bin/sleep 3600'", "'exec /bin/sh run.sh'")
        .replace(
            "enabled: false, max_attempts: 2",
            "enabled: true, max_attempts: 1, interval: 100ms, on_hang: restart, confirm_timeout: 2s",
        )
    });
    h.wait("hang recovery never completed", || {
        std::fs::read_to_string(h.work.path().join("starts")).unwrap_or_default().trim() == "2"
            && h.live() == Live::Alive
            && h.m.lock().rt["s"].hang.as_ref().unwrap().confirmed_hung == Some(false)
    });
    h.wait_idle();
    h.wait("queued hang or replacement up was lost", || h.count("on_hang") == 1 && h.count("on_up") == 2);
    let rows = h.trace();
    let events: Vec<_> = rows.iter().map(|row| row[0].as_str()).collect();
    assert_eq!(
        events,
        ["on_up", "on_hang", "on_up"],
        "a confirmed hang remains an event after recovery has cleared it"
    );
    assert_ne!(rows[0][5], rows[2][5], "the up notifications identify different instances");
    assert_eq!(h.m.lock().state.services["s"].budget.used, 1);
    h.remains(Duration::from_millis(350), || h.count("on_down") == 0 && h.count("on_recovery_exhausted") == 0);
}

#[test]
fn only_consumed_budget_exhaustion_notifies_and_reset_stops_repeats() {
    let hooks = hook("on_up", TRACE, "1s", None) + &hook("on_recovery_exhausted", TRACE, "1s", Some("100ms"));
    let h = Harness::new(|_| foreground(&hooks, "").replace("enabled: false, max_attempts: 2", "enabled: true, max_attempts: 1"));
    h.wait("initial up missing", || h.count("on_up") == 1);
    h.wait_idle();
    h.mutate(|c| {
        let b = &mut c.state.services.get_mut("s").unwrap().budget;
        b.reserved.push("pending-attempt-fixture".into());
        b.next_allowed_ms = dw::util::now_ms() + 60_000;
    });
    h.crash();
    h.remains(Duration::from_millis(350), || h.count("on_recovery_exhausted") == 0);
    h.mutate(|c| {
        let b = &mut c.state.services.get_mut("s").unwrap().budget;
        b.reserved.clear();
        b.used = 1;
    });
    h.wait("consumed exhaustion did not notify/repeat", || h.count("on_recovery_exhausted") >= 2);
    let rows: Vec<_> = h.trace().into_iter().filter(|r| r[0] == "on_recovery_exhausted").collect();
    assert_eq!(rows[0][2], "false");
    assert_eq!(rows[1][2], "true");
    assert_eq!(rows[0][3], "1");
    assert_eq!(rows[0][4], "1");
    h.control("reset");
    h.wait("reset did not allow recovery", || h.live() == Live::Alive);
    h.wait_idle();
    let count = h.count("on_recovery_exhausted");
    h.remains(Duration::from_millis(350), || h.count("on_recovery_exhausted") == count);
}

#[test]
fn failed_notifications_do_not_prevent_recovery_or_consume_extra_attempts() {
    let hooks = hook("on_up", &format!("{TRACE}; exit 7"), "1s", None)
        + &hook("on_down", &format!("{TRACE}; exit 8"), "1s", None)
        + &hook("on_recovery_exhausted", TRACE, "1s", None);
    let h = Harness::new(|_| foreground(&hooks, "").replace("enabled: false, max_attempts: 2", "enabled: true, max_attempts: 1, interval: 100ms"));
    h.wait("initial notification did not execute", || h.count("on_up") == 1);
    h.wait_idle();
    let original = h.m.lock().state.services["s"].instance.as_ref().unwrap().instance_id.clone();
    h.crash();
    h.wait("hook failure blocked recovery", || {
        h.live() == Live::Alive && h.m.lock().state.services["s"].instance.as_ref().is_some_and(|i| i.instance_id != original) && h.count("on_up") == 2
    });
    h.wait_idle();
    h.wait("the crash notification was lost during recovery", || h.count("on_down") == 1);
    assert_eq!(h.m.lock().state.services["s"].budget.used, 1);
    h.remains(Duration::from_millis(350), || {
        h.count("on_up") == 2 && h.count("on_down") == 1 && h.count("on_recovery_exhausted") == 0
    });
}

struct External(Child);

impl External {
    fn new() -> Self {
        Self(
            Command::new("/bin/sleep")
                .arg("3600")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
    fn pid(&self) -> u32 {
        self.0.id()
    }
    fn stop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for External {
    fn drop(&mut self) {
        self.stop();
    }
}

#[test]
fn daemon_inspection_unknown_does_not_create_a_false_down_or_up_episode() {
    let mut process = External::new();
    let hooks = hook("on_up", TRACE, "1s", None) + &hook("on_down", TRACE, "1s", None);
    let alive = json!({"ret_code": 0, "message": "external fixture", "pid": process.pid()}).to_string();
    let h = Harness::new(|work| {
        std::fs::write(work.join("inspection.json"), &alive).unwrap();
        format!(
            "schema_version: 2\nproject_id: state-hooks\nservices:\n  s:\n    mode: daemon\n    management: observe\n    recovery: {{enabled: false}}\n    daemon:\n      inspect: {{command: [/bin/cat, inspection.json], response: dw-script-v2}}\n      watch_interval: 50ms\n    hooks:\n{hooks}"
        )
    });
    h.wait("adopted alive instance did not notify", || h.count("on_up") == 1);
    h.write("inspection.json", &json!({"ret_code": 2, "message": "unavailable", "pid": null}).to_string());
    h.wait("unknown was not observed", || h.live() == Live::Unknown);
    h.remains(Duration::from_millis(250), || h.count("on_down") == 0);
    h.write("inspection.json", &alive);
    h.wait("alive was not observed again", || h.live() == Live::Alive);
    h.remains(Duration::from_millis(250), || h.count("on_up") == 1);
    process.stop();
    h.write("inspection.json", &json!({"ret_code": 1, "message": "gone", "pid": null}).to_string());
    h.wait("daemon down missing", || h.count("on_down") == 1);
    h.remains(Duration::from_millis(250), || h.count("on_down") == 1);
    process = External::new();
    h.write(
        "inspection.json",
        &json!({"ret_code": 0, "message": "new instance", "pid": process.pid()}).to_string(),
    );
    h.wait("new daemon up missing", || h.count("on_up") == 2);
}

fn recorded_process(h: &Harness, file: &str) -> dw::platform::OsIdentity {
    let pid: i32 = std::fs::read_to_string(h.work.path().join(file)).unwrap().trim().parse().unwrap();
    match dw::platform::proc_lookup(pid) {
        dw::platform::ProcLookup::Found(p) => p.identity,
        other => panic!("expected running hook {pid}: {other:?}"),
    }
}

#[test]
fn timed_out_hook_is_reaped_and_does_not_block_service_control() {
    let slow = "echo $$ > hook.pid; echo hook-stdout; echo hook-stderr >&2; exec /bin/sleep 30";
    let hooks = hook("on_up", slow, "600ms", None) + &hook("on_down", TRACE, "1s", None);
    let h = Harness::new(|_| foreground(&hooks, ""));
    h.wait("slow hook did not start", || h.exists("hook.pid"));
    let pid: i32 = std::fs::read_to_string(h.work.path().join("hook.pid")).unwrap().trim().parse().unwrap();
    let identity = recorded_process(&h, "hook.pid");
    h.action(Action::Stop);
    h.wait_idle();
    assert_eq!(h.live(), Live::Absent);
    h.wait("timed out hook was not reaped", || {
        matches!(dw::platform::verify(pid, &identity), dw::platform::ProcLookup::Absent)
    });
    assert_eq!(h.count("on_down"), 0);
    assert_eq!(h.m.lock().state.services["s"].budget.used, 0);
    let records = h.m.logs.source("svc:s:hooks").history(None, None, 100).records;
    assert!(
        records
            .iter()
            .any(|r| r.stream == dw::output::StreamKind::Stdout && r.text.contains("hook-stdout"))
    );
    assert!(
        records
            .iter()
            .any(|r| r.stream == dw::output::StreamKind::Stderr && r.text.contains("hook-stderr"))
    );
}

#[test]
fn reload_and_shutdown_drain_running_hook_executors() {
    let slow = "echo $$ > hook.pid; exec /bin/sleep 30";
    let hooks = hook("on_up", slow, "30s", None);
    let mut h = Harness::new(|_| foreground(&hooks, ""));
    h.wait("slow hook did not start", || h.exists("hook.pid"));
    h.wait_idle();
    let pid: i32 = std::fs::read_to_string(h.work.path().join("hook.pid")).unwrap().trim().parse().unwrap();
    let identity = recorded_process(&h, "hook.pid");
    let changed = foreground(&hook("on_up", TRACE, "1s", None), "");
    h.reload(&changed);
    assert!(
        matches!(dw::platform::verify(pid, &identity), dw::platform::ProcLookup::Absent),
        "reload must reap old hook commands before publishing replacements"
    );
    // A fresh startup event uses the reloaded hook command, never the obsolete sleeper.
    h.action(Action::Stop);
    h.wait_idle();
    h.start();
    h.wait("reloaded notification did not run", || h.count("on_up") >= 1);
    let shutdown_hook = "echo $$ > shutdown-hook.pid; exec /bin/sleep 30";
    h.reload(&foreground(&hook("on_down", shutdown_hook, "30s", None), ""));
    h.crash();
    h.wait("shutdown hook did not start", || h.exists("shutdown-hook.pid"));
    let pid: i32 = std::fs::read_to_string(h.work.path().join("shutdown-hook.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let identity = recorded_process(&h, "shutdown-hook.pid");
    h.shutdown();
    assert!(
        matches!(dw::platform::verify(pid, &identity), dw::platform::ProcLookup::Absent),
        "shutdown must reap hook children before ending the manager"
    );
}
