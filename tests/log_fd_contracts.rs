//! A large first scan must leave the manager reachable on a small FD allowance.
mod common;

use dw::platform::{self, ProcInfo, ProcLookup};
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

struct Manager {
    child: Child,
    service: Option<ProcInfo>,
}

impl Drop for Manager {
    fn drop(&mut self) {
        // Discovery itself may have failed. Signal only our unreaped child and
        // clean up the test sleeper by verified birth identity if necessary.
        if let Ok(None) = self.child.try_wait() {
            unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while Instant::now() < until && matches!(self.child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(50));
            }
            if let Ok(None) = self.child.try_wait() {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
        if let Some(p) = &self.service {
            let _ = platform::signal_verified(p.pid, &p.identity, libc::SIGKILL);
        }
    }
}

fn wait(label: &str, mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < until, "timeout waiting for {label}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn reload_large_log_sets_keeps_new_clients_and_running_service_alive() {
    let _serial = common::serial();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("deploy");
    let command = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dw"));
        cmd.current_dir(dir.path())
            .env("DW_ROOT", &root)
            .args(args)
            .args(["--project", "fd-test", "--format", "json"]);
        cmd
    };
    let cli = |args: &[&str]| {
        let out = command(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    let json = |args: &[&str]| serde_json::from_str::<Value>(&cli(args)).unwrap();

    cli(&["deployment", "init"]);
    let config = dir.path().join("dw.yaml");
    let base = r#"schema_version: 2
project_id: fd-test
services:
  app:
    mode: foreground
    foreground: {run: {command: [/bin/sleep, "120"]}, stop_timeout: 2s}
"#;
    fs::write(&config, base).unwrap();
    let mut limits = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) }, 0);
    let cap = limits.rlim_max.min(256);
    let mut cmd = command(&["run", "-f", "dw.yaml"]);
    // Only change the child. The test runner and all CLI clients retain their limits.
    unsafe {
        cmd.pre_exec(move || {
            let limit = libc::rlimit { rlim_cur: cap, rlim_max: cap };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut manager = Manager {
        child: cmd.spawn().unwrap(),
        service: None,
    };
    wait("manager discovery", || {
        assert_eq!(manager.child.try_wait().unwrap(), None);
        root.join("run/discovery.json").exists()
    });
    wait("foreground startup", || {
        let status = json(&["status"]);
        status["items"][0]["observed_liveness"] == "alive" && status["active_operations"].as_array().unwrap().is_empty()
    });
    let before = json(&["status"]);
    let pid = before["items"][0]["instance"]["pid"].as_i64().unwrap() as i32;
    let ProcLookup::Found(service) = platform::proc_lookup(pid) else {
        panic!("missing test service")
    };
    manager.service = Some(service);

    let sources = ["access", "error"];
    let mut updated = format!("{base}    logs:\n");
    for name in sources {
        updated.push_str(&format!("      - {{id: {name}, paths: ['{name}-*.log']}}\n"));
        for i in 0..160 {
            fs::write(dir.path().join(format!("{name}-{i:03}.log")), "historical\n").unwrap();
        }
    }
    fs::write(config, updated).unwrap();
    let reload = json(&["config", "reload", "-f", "dw.yaml", "--yes", "--wait"]);
    assert_eq!(reload["reload"]["pid"], manager.child.id());
    assert!(
        reload["reload"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| { warning.as_str().is_some_and(|text| text.contains("RLIMIT_NOFILE")) })
    );
    let check = |burst: bool| {
        let status = json(&["status"]);
        assert_eq!(status["manager_run_id"], before["manager_run_id"]);
        assert_eq!(status["items"][0]["instance"], before["items"][0]["instance"]);
        assert_eq!(status["items"][0]["observed_liveness"], "alive");
        let health = json(&["manager", "health"]);
        assert_eq!(health["ok"], true, "{health}");
        let fds = &health["log_fds"];
        assert_eq!(fds["soft_limit"], cap, "{fds}");
        assert!(fds["readers"].as_u64().unwrap() <= fds["reader_limit"].as_u64().unwrap(), "{fds}");
        assert!(fds["writers"].as_u64().unwrap() <= fds["writer_limit"].as_u64().unwrap(), "{fds}");
        if !burst {
            assert_eq!(fds["pressure"], false, "{fds}");
        }
        let logs = json(&["logs", "--list"]);
        assert_eq!(logs["persistence"]["dropped"], 0, "{logs}");
        logs
    };
    wait("first scan of both globs", || {
        let logs = check(false);
        sources.iter().all(|name| {
            logs["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["source_id"] == format!("svc:app:{name}") && s["status"] == "open" && s["records"] == 0)
        })
    });
    assert_eq!(json(&["manager", "health"])["log_fds"]["readers"], 0);
    let append = |name: &str, index: usize, text: &str| {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(format!("{name}-{index:03}.log")))
            .unwrap();
        writeln!(file, "{name} {text}").unwrap();
    };
    let received = |name: &str, burst: usize, persisted: bool| {
        let mut args = vec!["logs", "--service", "app", "--source", name, "--tail", "1000"];
        if persisted {
            args.push("--persisted");
        }
        let output = cli(&args);
        let mut texts: Vec<_> = output
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .filter(|v| v["type"] == "record" && v["record"]["stream"] == "file")
            .map(|v| v["record"]["text"].as_str().unwrap().to_owned())
            .collect();
        let mut expected = vec![format!("{name} appended"), format!("{name} created")];
        expected.extend((0..burst).map(|i| format!("{name} burst-{i}")));
        if texts.len() < expected.len() {
            return false;
        }
        texts.sort();
        expected.sort();
        assert_eq!(texts, expected, "no historical or duplicate lines");
        true
    };
    for name in sources {
        append(name, 159, "appended");
        fs::write(dir.path().join(format!("{name}-new.log")), format!("{name} created\n")).unwrap();
    }
    wait("new and appended records", || sources.iter().all(|name| received(name, 0, false)));
    check(false);

    // Both sources now have more modified files than fit in the shared reader cache.
    for i in 0..128 {
        for name in sources {
            append(name, i, &format!("burst-{i}"));
        }
    }
    wait("all 256 appends while serving fresh CLI connections", || {
        check(true);
        sources.iter().all(|name| received(name, 128, false))
    });
    wait("persistence catches up and descriptor pressure clears", || {
        let fds = &json(&["manager", "health"])["log_fds"];
        fds["pressure"] == false && sources.iter().all(|name| received(name, 128, true))
    });
    check(false);
    assert!(sources.iter().all(|name| received(name, 128, false)));
}
