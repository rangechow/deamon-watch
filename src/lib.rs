//! deamon-watch (`dw`) library: everything except the process entry point.

pub mod api;
pub mod app;
pub mod cli;
pub mod client;
pub mod config;
pub mod exec;
pub mod output;
pub mod platform;
pub mod protocol;
pub mod store;
pub mod terminal;
pub mod tui;
pub mod util;

/// Process entry point shared by the binary.
pub fn entry() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(terminal::TOOL_GATE_SUBCOMMAND) {
        terminal::tool_gate_main(&args[2..]);
    }
    // The gate runner must not initialise anything (no Tokio, no allocations of note).
    if args.get(1).map(|s| s == exec::GATE_SUBCOMMAND).unwrap_or(false) {
        let rest: Vec<String> = args.iter().skip(2).skip_while(|a| *a == "--").cloned().collect();
        exec::gate_main(&rest);
    }
    cli::main(args)
}
