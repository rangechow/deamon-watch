use super::args::{Cli, Cmd, ConfigCmd, ServiceCmd};
use super::dispatch::dispatch;
use super::local::{cmd_deployment, cmd_state, cmd_validate};
use super::startup::{cmd_internal_serve, cmd_run, cmd_start};
use crate::app::lifecycle;
use clap::Parser;
use std::time::Duration;

pub(super) fn dur(s: &str) -> Duration {
    crate::util::parse_duration(s).unwrap_or(Duration::from_secs(300))
}

pub(super) fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime")
}

pub fn main(args: Vec<String>) -> i32 {
    let mut cli = match Cli::try_parse_from(&args) {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() { 2 } else { 0 };
        }
    };
    let service_verb = if let Cmd::Service(ServiceCmd::Verb(argv)) = &cli.cmd {
        match super::service_verb::parse(argv) {
            Ok(invocation) => {
                if invocation.root.is_some() {
                    cli.root.clone_from(&invocation.root);
                }
                Some(invocation)
            }
            Err(e) => {
                let _ = e.print();
                return if e.use_stderr() { 2 } else { 0 };
            }
        }
    } else {
        None
    };
    if let Some(r) = &cli.root {
        let abs = if r.is_absolute() {
            r.clone()
        } else {
            std::env::current_dir().map(|d| d.join(r)).unwrap_or(r.clone())
        };
        // Single-threaded at this point: safe to set; inherited by spawned helpers/managers.
        unsafe { std::env::set_var("DW_ROOT", &abs) };
    }
    if let Some(invocation) = service_verb {
        return rt().block_on(super::service_verb::run(invocation));
    }
    match cli.cmd {
        Cmd::Run(a) => cmd_run(a),
        Cmd::Serve(a) => cmd_internal_serve(a, false),
        Cmd::Successor(a) => cmd_internal_serve(a, true),
        Cmd::Handoff(h) => lifecycle::handoff_helper_main(&h.project, &h.candidate, &h.apply_op, &h.nonce, h.old_pid, &h.old_identity),
        Cmd::Start(a) => cmd_start(a),
        Cmd::Config(ConfigCmd::Validate { files, c }) => cmd_validate(&files, &c),
        Cmd::Deployment(d) => cmd_deployment(d),
        Cmd::State(s) => cmd_state(s),
        Cmd::Completion { shell } => {
            use clap::CommandFactory;
            let mut cmd = Cli::command();
            clap_complete::generate(shell, &mut cmd, "dw", &mut std::io::stdout());
            0
        }
        Cmd::Tui(a) => crate::tui::run_with_session(a.c.project.clone(), a.read_only, a.session),
        other => rt().block_on(dispatch(other)),
    }
}
