//! The local agent's loop runs in Pi (pi-agent-core), as the `wiqo-pi` program shipped next to Wiqo (desktop/pi-agent). This side starts it for one
//! run and speaks its JSON lines (see pi-agent/main.ts): Pi asks for tool calls and the account session, and tells the transcript as it grows; every
//! tool still runs here, with this app's approvals, permissions and ledger.

use std::path::PathBuf;
use std::process::Stdio;

use anyhow::{anyhow, Result};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub(super) struct Pi {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

/// `WIQO_PI`, else the program shipped next to Wiqo.
fn locate() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "wiqo-pi.exe"
    } else {
        "wiqo-pi"
    };
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)));
    std::env::var_os("WIQO_PI")
        .map(PathBuf::from)
        .into_iter()
        .chain(beside)
        .find(|candidate| candidate.is_file())
}

impl Pi {
    pub(super) fn start() -> Result<Pi> {
        let path = locate().ok_or_else(|| anyhow!("wiqo-pi bulunamadı"))?;
        let mut command = Command::new(path);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            // With the system's certificates asked for, the runtime reads the whole keychain before its first request: 6 to 9 s on every message
            // (measured on a Mac that had NODE_USE_SYSTEM_CA=1 in its environment). The gateway's certificate is a public one.
            .env("NODE_USE_SYSTEM_CA", "0");
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command.spawn()?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("wiqo-pi girişi yok"))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("wiqo-pi çıkışı yok"))?;
        Ok(Pi {
            child,
            input,
            output: BufReader::new(output).lines(),
        })
    }

    pub(super) async fn send(&mut self, event: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(event)?;
        line.push(b'\n');
        self.input.write_all(&line).await?;
        self.input.flush().await?;
        Ok(())
    }

    /// The next event; None when the program has ended.
    pub(super) async fn next(&mut self) -> Option<Value> {
        loop {
            let line = self.output.next_line().await.ok()??;
            if let Ok(event) = serde_json::from_str::<Value>(&line) {
                return Some(event);
            }
        }
    }

    pub(super) async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }
}
