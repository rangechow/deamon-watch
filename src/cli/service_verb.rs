//! Parsing and dispatch for configured `dw service <verb>` operations.

use super::args::{TargetArgs, parse_kv};
use super::request::{connect, submit_op};
use clap::{CommandFactory, FromArgMatches, Parser};
use std::path::PathBuf;

/// Parse before creating the runtime so a trailing global `--root` can use the same
/// single-threaded deployment routing as a built-in command.
#[derive(Parser, Debug)]
#[command(name = "dw service")]
pub(super) struct Invocation {
    /// Deployment root (also DW_ROOT).
    #[arg(long)]
    pub(super) root: Option<PathBuf>,
    #[command(flatten)]
    target: TargetArgs,
    #[arg(long = "param", value_parser = parse_kv)]
    params: Vec<(String, String)>,
    #[arg(long = "params-file")]
    params_file: Option<PathBuf>,
    #[arg(skip)]
    verb: String,
}

pub(super) fn parse(argv: &[String]) -> Result<Invocation, clap::Error> {
    let Some((verb, rest)) = argv.split_first() else {
        return Err(clap::Error::raw(clap::error::ErrorKind::MissingSubcommand, "'service' needs a verb"));
    };
    // Static actions obtain their targets from configuration, just like `task run`. Runtime
    // actions and sequences still require a selection, which the manager validates.
    let matches = Invocation::command()
        .mut_arg("services", |arg| arg.required(false))
        .try_get_matches_from(std::iter::once(format!("dw service {verb}")).chain(rest.iter().cloned()))?;
    let mut invocation = Invocation::from_arg_matches(&matches)?;
    invocation.verb.clone_from(verb);
    Ok(invocation)
}

pub(super) async fn run(invocation: Invocation) -> i32 {
    let Invocation {
        verb,
        target: t,
        params,
        params_file,
        ..
    } = invocation;
    let params = match super::task_params::load(params, params_file.as_deref()) {
        Ok(params) => params,
        Err(error) => {
            eprintln!("dw: {error}");
            return 2;
        }
    };
    // Names are resolved from the manager's effective configuration, never guessed from a
    // local file. Built-in commands are already handled by clap before reaching this entry.
    let cl = match connect(&t.c, true).await {
        Ok(cl) => cl,
        Err(e) => {
            eprintln!("dw: cannot resolve verb '{verb}': {e}");
            return 2;
        }
    };
    let cfg = match cl.get("/v1/config").await {
        Ok(v) => v["config"].clone(),
        Err(e) => {
            eprintln!("dw: cannot read the effective configuration: {e}");
            return 2;
        }
    };
    let names_of = |key: &str| -> Vec<String> {
        cfg.get(key)
            .and_then(|v| v.as_object())
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default()
    };
    let sequences = names_of("sequences");
    let actions = names_of("actions");
    let action = if sequences.contains(&verb) {
        if !params.is_empty() {
            eprintln!("dw: sequence '{verb}' does not accept parameters");
            return 2;
        }
        format!("sequence:{verb}")
    } else if actions.contains(&verb) {
        format!("task:{verb}")
    } else {
        let mut available = actions;
        available.extend(sequences);
        available.sort();
        if available.is_empty() {
            eprintln!("dw: unknown verb '{verb}'; this project declares no actions or sequences");
        } else {
            eprintln!("dw: unknown verb '{verb}'; available: {}", available.join(", "));
        }
        return 2;
    };
    submit_op(&action, &t.services, params, &t.c, t.wait, &t.wait_timeout, t.yes).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Cmd, ServiceCmd};

    #[test]
    fn custom_root_precedence_matches_builtin_commands() {
        let args = ["dw", "--root", "/outer", "service", "start", "--root", "/inner", "-s", "svc"];
        let builtin = Cli::try_parse_from(args).unwrap();
        let mut custom_args = args;
        custom_args[4] = "configured";
        let custom = Cli::try_parse_from(custom_args).unwrap();
        let Cmd::Service(ServiceCmd::Verb(argv)) = custom.cmd else {
            panic!("custom verb")
        };
        let tail = parse(&argv).unwrap();
        assert_eq!(tail.root.or(custom.root), builtin.root);
    }
}
