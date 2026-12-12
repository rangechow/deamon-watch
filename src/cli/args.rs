use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "dw", version, about = "deamon-watch: resident manager for foreground and daemon services")]
pub struct Cli {
    /// Deployment root (also DW_ROOT); defaults to deployment-root beside the executable, then system settings.
    #[arg(long, global = true, env = "DW_ROOT")]
    pub root: Option<PathBuf>,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Args, Debug, Clone, Default)]
pub struct Common {
    /// Expected project id (verified against the running manager; never selects another one)
    #[arg(long, global = true)]
    pub project: Option<String>,
    /// Output format
    #[arg(long, global = true, value_parser = ["text", "json"], default_value = "text")]
    pub format: String,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Start the manager detached from the terminal
    Start(StartArgs),
    /// Run the manager in the foreground (container entrypoint / systemd / launchd)
    Run(StartArgs),
    /// Validate and inspect configuration
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Service control
    #[command(subcommand)]
    Service(ServiceCmd),
    /// Show services (short for 'service list')
    Status(CommonOnly),
    /// Operation queries
    #[command(subcommand)]
    Operation(OpCmd),
    /// Wait for a condition (alive|stopped) without changing anything
    Wait(WaitArgs),
    /// Recovery controls
    #[command(subcommand)]
    Recovery(RecoveryCmd),
    /// Suppression management
    #[command(subcommand)]
    Suppression(SupCmd),
    /// Read logs
    Logs(LogsArgs),
    /// Manager events
    Events(LogsArgs),
    /// Declared maintenance tasks
    #[command(subcommand)]
    Task(TaskCmd),
    /// Interactive tool terminals
    #[command(subcommand)]
    Tool(ToolCmd),
    /// Frontend sessions
    #[command(subcommand)]
    Session(SessionCmd),
    /// Manager lifecycle
    #[command(subcommand)]
    Manager(ManagerCmd),
    /// Discover the manager of this deployment
    #[command(subcommand)]
    Instances(InstancesCmd),
    /// Deployment root management
    #[command(subcommand)]
    Deployment(DeploymentCmd),
    /// Offline state inspection and explicit repair (no manager may be running)
    #[command(subcommand)]
    State(StateCmd),
    /// Diagnostics
    #[command(subcommand)]
    Diag(DiagCmd),
    /// Print shell completion script (bash, zsh, fish, elvish, powershell)
    Completion {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Terminal UI
    Tui(TuiArgs),
    #[command(name = "__serve", hide = true)]
    Serve(InternalServe),
    #[command(name = "__successor", hide = true)]
    Successor(InternalServe),
    #[command(name = "__handoff", hide = true)]
    Handoff(InternalHandoff),
}

#[derive(Args, Debug)]
pub struct CommonOnly {
    #[command(flatten)]
    pub c: Common,
}

#[derive(Args, Debug)]
pub struct StartArgs {
    #[command(flatten)]
    pub c: Common,
    /// Configuration files, applied in order
    #[arg(short = 'f', long = "file", required = true)]
    pub files: Vec<PathBuf>,
    /// Services/@groups to include on first start; @all selects all configured services (comma separated)
    #[arg(long, value_delimiter = ',')]
    pub services: Option<Vec<String>>,
    /// Startup handshake timeout
    #[arg(long, default_value = "60s")]
    pub timeout: String,
}

#[derive(Args, Debug, Clone)]
pub struct InternalServe {
    #[arg(long)]
    pub project: Option<String>,
    #[arg(short = 'f', long = "file")]
    pub files: Vec<PathBuf>,
    #[arg(long, value_delimiter = ',')]
    pub services: Option<Vec<String>>,
    #[arg(long)]
    pub nonce: Option<String>,
    #[arg(long)]
    pub digest: Option<String>,
    #[arg(long)]
    pub candidate: Option<String>,
    #[arg(long = "apply-op")]
    pub apply_op: Option<String>,
    #[arg(long = "lock-fds")]
    pub lock_fds: Option<String>,
    #[arg(long = "handshake-fd")]
    pub handshake_fd: Option<i32>,
    #[arg(long = "launch-mode")]
    pub launch_mode: Option<String>,
}

#[derive(Args, Debug)]
pub struct InternalHandoff {
    #[arg(long)]
    pub project: String,
    #[arg(long)]
    pub candidate: String,
    #[arg(long = "apply-op")]
    pub apply_op: String,
    #[arg(long)]
    pub nonce: String,
    #[arg(long = "old-pid")]
    pub old_pid: i32,
    #[arg(long = "old-identity")]
    pub old_identity: String,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    /// Validate configuration files (no side effects)
    Validate {
        #[arg(short = 'f', long = "file", required = true)]
        files: Vec<PathBuf>,
        #[command(flatten)]
        c: Common,
    },
    /// Show the effective configuration (from files, or from the running manager when no -f)
    ShowEffective {
        #[arg(short = 'f', long = "file")]
        files: Vec<PathBuf>,
        #[command(flatten)]
        c: Common,
    },
    /// Apply configuration by restarting the manager (keeps start/run mode)
    Apply {
        #[arg(short = 'f', long = "file", required = true)]
        files: Vec<PathBuf>,
        /// Confirm the previewed impact without prompting
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value = "300s")]
        wait_timeout: String,
        #[command(flatten)]
        c: Common,
    },
    /// Reload configuration without restarting the manager or running services
    Reload {
        #[arg(short = 'f', long = "file", required = true)]
        files: Vec<PathBuf>,
        /// Confirm the previewed changes without prompting
        #[arg(long)]
        yes: bool,
        /// Wait for durable completion (reload always waits)
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value = "300s")]
        wait_timeout: String,
        #[command(flatten)]
        c: Common,
    },
}

#[derive(Args, Debug)]
pub struct TargetArgs {
    #[command(flatten)]
    pub c: Common,
    /// Services or @groups (comma separated). Built-in @all selects included services, or all configured services for include
    #[arg(long, short = 's', value_delimiter = ',', required = true)]
    pub services: Vec<String>,
    /// Wait for the operation to finish
    #[arg(long)]
    pub wait: bool,
    #[arg(long, default_value = "300s")]
    pub wait_timeout: String,
    /// Confirm multi-target impact without prompting
    #[arg(long)]
    pub yes: bool,
}

#[derive(Args, Debug)]
pub struct LaunchArgs {
    /// Restore the configured command without saved runtime arguments
    #[arg(long, conflicts_with = "runtime_args")]
    pub reset_args: bool,
    /// Replace saved arguments with these literal arguments (after --)
    #[arg(last = true, num_args = 1.., value_name = "ARG")]
    pub runtime_args: Vec<String>,
}

impl LaunchArgs {
    pub(super) fn values(&self) -> Option<&[String]> {
        (self.reset_args || !self.runtime_args.is_empty()).then_some(self.runtime_args.as_slice())
    }
}

#[derive(Args, Debug)]
pub struct LaunchTarget {
    #[command(flatten)]
    pub target: TargetArgs,
    #[command(flatten)]
    pub args: LaunchArgs,
}

#[derive(Subcommand, Debug)]
pub enum ServiceCmd {
    List {
        #[arg(long)]
        verbs: bool,
        #[command(flatten)]
        c: Common,
    },
    Start(LaunchTarget),
    Stop {
        #[command(flatten)]
        target: TargetArgs,
        /// Stop once, preserving intent and allowing subsequent recovery
        #[arg(long)]
        until_recovery: bool,
    },
    Restart(LaunchTarget),
    Reload(TargetArgs),
    /// Include services into management (first inclusion starts enabled services)
    Include(TargetArgs),
    /// Remove management relationship (daemon keeps running; foreground must be stopped)
    Exclude(TargetArgs),
    /// Show impact plan without changing anything
    Plan {
        action: String,
        #[command(flatten)]
        args: LaunchArgs,
        #[arg(long)]
        until_recovery: bool,
        /// Services or @groups. Built-in @all uses the same scope as the planned command
        #[arg(long, short = 's', value_delimiter = ',', required = true)]
        services: Vec<String>,
        #[command(flatten)]
        c: Common,
    },
    /// Show service dependencies
    Deps(CommonOnly),
    /// A declared `actions.<verb>` or `sequences.<verb>`; `start`/`stop`/`restart`/`reload`
    /// keep their built-in meaning. The verb is resolved against the running manager's effective
    /// configuration, so `dw service cleartsm -s db` and `dw task run cleartsm -s db` submit the
    /// same operation.
    #[command(external_subcommand)]
    Verb(Vec<String>),
}

#[derive(Subcommand, Debug)]
pub enum OpCmd {
    Get {
        id: String,
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value = "300s")]
        wait_timeout: String,
        #[command(flatten)]
        c: Common,
    },
    List {
        #[arg(long)]
        active: bool,
        #[command(flatten)]
        c: Common,
    },
    Cancel {
        id: String,
        #[command(flatten)]
        c: Common,
    },
    /// Look up the result of a request id (after an uncertain submission)
    Request {
        id: String,
        #[command(flatten)]
        c: Common,
    },
}

#[derive(Args, Debug)]
pub struct WaitArgs {
    #[command(flatten)]
    pub c: Common,
    /// Services or @groups. Built-in @all waits for included services
    #[arg(long, short = 's', value_delimiter = ',', required = true)]
    pub services: Vec<String>,
    #[arg(long, value_parser = ["alive", "stopped"])]
    pub condition: String,
    #[arg(long, default_value = "30s")]
    pub timeout: String,
}

#[derive(Subcommand, Debug)]
pub enum RecoveryCmd {
    Pause(TargetArgs),
    Resume(TargetArgs),
    Reset {
        #[command(flatten)]
        target: TargetArgs,
        /// Drain in-flight work before atomically resetting the budget
        #[arg(long)]
        drain: bool,
        /// Server-side drain deadline (independent of --wait-timeout)
        #[arg(long, default_value = "600s", requires = "drain")]
        timeout: String,
    },
    /// Re-verify safety blocks (executors/orphans) and clear those proven resolved
    Reverify(TargetArgs),
    /// Retry declared cleanup for an interrupted or incomplete maintenance task
    RetryCleanup(TargetArgs),
}

#[derive(Subcommand, Debug)]
pub enum SupCmd {
    List(CommonOnly),
    Release {
        id: String,
        /// Services or @groups. Built-in @all selects included services. Omit to release the entire suppression
        #[arg(long, short = 's', value_delimiter = ',')]
        services: Vec<String>,
        #[command(flatten)]
        c: Common,
    },
}

#[derive(Args, Debug)]
pub struct LogsArgs {
    #[command(flatten)]
    pub c: Common,
    /// Service id (business output); combine with --source for declared log files
    #[arg(long)]
    pub service: Option<String>,
    /// Log source id (e.g. svc:api, svc:db:main, op:op-12, events)
    #[arg(long)]
    pub source: Option<String>,
    #[arg(long, default_value_t = 100)]
    pub tail: usize,
    #[arg(long)]
    pub follow: bool,
    /// List sources
    #[arg(long)]
    pub list: bool,
    /// Read the durable on-disk history (survives manager restarts)
    #[arg(long, conflicts_with = "follow")]
    pub persisted: bool,
    /// Start after this sequence number (cursor pagination); implies a page read
    #[arg(long)]
    pub after: Option<u64>,
    /// Maximum records in one page
    #[arg(long)]
    pub limit: Option<usize>,
}

#[derive(Subcommand, Debug)]
pub enum TaskCmd {
    Run {
        name: String,
        /// Confirm the manager's impact preview without prompting
        #[arg(long, short = 'y')]
        yes: bool,
        /// Targets for a task declared with `targets_from: runtime`. Built-in @all selects included services
        #[arg(short = 's', long = "services", value_delimiter = ',')]
        services: Vec<String>,
        #[arg(long = "param", value_parser = parse_kv)]
        params: Vec<(String, String)>,
        #[arg(long = "params-file")]
        params_file: Option<PathBuf>,
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value = "600s")]
        wait_timeout: String,
        #[command(flatten)]
        c: Common,
    },
}

pub(super) fn parse_kv(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .ok_or_else(|| "expected KEY=VALUE".into())
}

#[derive(Subcommand, Debug)]
pub enum ToolCmd {
    List(CommonOnly),
    Start {
        tool: String,
        /// Confirm the manager's impact preview without prompting
        #[arg(long, short = 'y')]
        yes: bool,
        /// Attach after starting
        #[arg(long)]
        attach: bool,
        #[command(flatten)]
        c: Common,
    },
    Attach {
        task_id: String,
        #[arg(long)]
        read_only: bool,
        #[command(flatten)]
        c: Common,
    },
    Stop {
        task_id: String,
        #[command(flatten)]
        c: Common,
    },
}

#[derive(Subcommand, Debug)]
pub enum SessionCmd {
    List(CommonOnly),
    Resume {
        id: String,
        #[command(flatten)]
        c: Common,
    },
    End {
        id: String,
        #[command(flatten)]
        c: Common,
    },
}

#[derive(Subcommand, Debug)]
pub enum ManagerCmd {
    Shutdown {
        /// Stop background services by ID or @group. Built-in @all requires every included service to be a daemon
        #[arg(long = "stop-daemons", value_delimiter = ',', conflicts_with = "all_daemons")]
        stop_daemons: Vec<String>,
        /// Stop every included background service as well (not combinable with --stop-daemons)
        #[arg(long)]
        all_daemons: bool,
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value = "300s")]
        wait_timeout: String,
        #[command(flatten)]
        c: Common,
    },
    Health(CommonOnly),
    /// Retry committing the full in-memory state after a storage failure
    StorageRetry(CommonOnly),
    /// Resume management after a failed exit (releases only that exit's suppressions)
    Recover {
        /// Resume even though unresolved executor/cleanup facts remain
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        c: Common,
    },
}

#[derive(Subcommand, Debug)]
pub enum DiagCmd {
    /// Write a redacted diagnostics bundle (no business logs, no secrets, no state.json)
    Bundle {
        /// Output directory (created); default ./dw-diag-<timestamp>
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
        /// Also include the last N manager events
        #[arg(long, default_value_t = 500)]
        events: usize,
        /// Explicitly include business output of these log sources (repeatable, e.g.
        /// --include-output svc:api). Excluded by default: business output may hold secrets.
        #[arg(long = "include-output", value_name = "SOURCE")]
        include_output: Vec<String>,
        /// How many records to take per included source
        #[arg(long, default_value_t = 200)]
        output_lines: usize,
        #[command(flatten)]
        c: Common,
    },
}

#[derive(Subcommand, Debug)]
pub enum StateCmd {
    /// Validate state.json, list backups and leftover temp files (read-only)
    Check {
        #[arg(long, required = true)]
        project: String,
        #[arg(long, value_parser = ["text", "json"], default_value = "text")]
        format: String,
    },
    /// Promote a validated backup to state.json (the current file is kept aside)
    Restore {
        #[arg(long, required = true)]
        project: String,
        /// Backup file name as shown by 'dw state check'
        #[arg(long, required = true)]
        backup: String,
        #[arg(long)]
        yes: bool,
    },
    /// Discard the project's control state (moved aside); the next start begins empty
    Reinit {
        #[arg(long, required = true)]
        project: String,
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum InstancesCmd {
    List(CommonOnly),
}

#[derive(Subcommand, Debug)]
pub enum DeploymentCmd {
    /// Create the fixed deployment root (requires privileges for the system path)
    Init(CommonOnly),
    /// Show the deployment root and lock status
    Show(CommonOnly),
}

#[derive(Args, Debug)]
pub struct TuiArgs {
    #[command(flatten)]
    pub c: Common,
    #[arg(long)]
    pub read_only: bool,
    /// Reconnect an existing frontend session of this manager
    #[arg(long)]
    pub session: Option<String>,
}
