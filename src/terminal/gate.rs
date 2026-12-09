//! PTY preparation without releasing the declared tool before its durable record.

use super::{TerminalTask, ToolSpec, spawn_tool};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub const TOOL_GATE_SUBCOMMAND: &str = "__tool_gate";

pub struct PreparedTool {
    pub task: Arc<TerminalTask>,
    permit: Option<UnixStream>,
}

impl PreparedTool {
    /// Called under the coordinator lock after the PID and intent have committed.
    pub fn release(&mut self) -> std::io::Result<()> {
        let mut stream = self.permit.take().ok_or_else(|| std::io::Error::other("tool gate already consumed"))?;
        stream.write_all(b"G")
    }
}

struct SocketPath(PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub async fn prepare_tool(task_id: &str, mut spec: ToolSpec) -> Result<PreparedTool, String> {
    // Unix socket paths are short even when the configured deployment root is long.
    let path = SocketPath(PathBuf::from("/tmp").join(format!("dw-tool-{}.sock", crate::util::random_hex128())));
    let listener = UnixListener::bind(&path.0).map_err(|e| format!("tool gate: {e}"))?;
    std::fs::set_permissions(&path.0, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let listener = tokio::net::UnixListener::from_std(listener).map_err(|e| e.to_string())?;
    let mut argv = vec![
        crate::exec::self_exe().display().to_string(),
        TOOL_GATE_SUBCOMMAND.into(),
        path.0.display().to_string(),
    ];
    argv.append(&mut spec.argv);
    spec.argv = argv;
    let task = spawn_tool(task_id, spec)?;
    match tokio::time::timeout(Duration::from_secs(5), listener.accept()).await {
        Ok(Ok((stream, _))) => {
            let permit = stream.into_std().map_err(|e| e.to_string())?;
            Ok(PreparedTool { task, permit: Some(permit) })
        }
        other => {
            let _ = task.terminate(Duration::from_millis(100)).await;
            Err(format!("tool gate handshake failed: {other:?}"))
        }
    }
}

pub fn tool_gate_main(args: &[String]) -> ! {
    let Some((socket, argv)) = args.split_first().filter(|(_, argv)| !argv.is_empty()) else {
        std::process::exit(125);
    };
    let permitted = UnixStream::connect(socket).and_then(|mut stream| {
        let mut permit = [0];
        stream.read_exact(&mut permit)?;
        if permit == *b"G" {
            Ok(())
        } else {
            Err(std::io::Error::other("invalid tool permit"))
        }
    });
    if permitted.is_err() {
        std::process::exit(125);
    }
    use std::os::unix::process::CommandExt;
    let error = std::process::Command::new(&argv[0]).args(&argv[1..]).exec();
    eprintln!("tool exec failed: {error}");
    std::process::exit(127);
}
