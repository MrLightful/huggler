//! Connect to an existing Railway Cloud Agent using the Railway CLI's SSH command.
//! Install Railway CLI and sign in locally. Use [list_agents] to discover
//! existing Cloud Agents. On the VM, install a matching build of
//! `hugglerd` with the `machine` feature, put it on the SSH session's PATH, and
//! keep `hugglerd serve` running under the same account. Set up provider
//! credentials and check out the project on the VM.
//!
//! Deserialize a [machine target](super::Target) using
//! `{"type":"railway_cloud_agent","agent":"your-agent-id"}` and pass it to
//! [Connection::open](super::Connection::open). A connection can wake the VM
//! through Railway. Each request opens a non-interactive SSH session. Railway
//! remembers the selected agent for its environment and may leave a woken VM
//! running even if the daemon could not answer. Start the daemon again if sleep
//! stopped it.
//! This SSH command transport was checked against Railway CLI 5.71.0's
//! command contract and exercised with a local CLI fixture.

use super::{BODY_LIMIT, BODY_LIMIT_MESSAGE, Call, ClientError, Machine, Reply, Request};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command};

/// Stable Railway identifier for a Cloud Agent VM.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CloudAgentId(pub String);

/// Railway project containing a Cloud Agent.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RailwayProjectId(pub String);

/// Railway environment containing a Cloud Agent.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RailwayEnvironmentId(pub String);

/// An inventory entry reported by Railway. Keep IDs when display names are unavailable.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudAgent {
    pub id: CloudAgentId,
    pub name: String,
    pub project_id: RailwayProjectId,
    pub project: Option<String>,
    pub environment_id: RailwayEnvironmentId,
    pub environment: Option<String>,
    /// Railway's status label, including labels introduced by newer CLI versions.
    pub status: String,
}

impl CloudAgent {
    pub fn target(&self, executable: Option<PathBuf>) -> Target {
        Target {
            agent: self.id.0.clone(),
            executable,
        }
    }
}

/// List the signed-in user's existing agents across projects, without waking any VMs.
/// Pass a trusted executable path to override `railway` on PATH.
pub async fn list_agents(executable: Option<&Path>) -> Result<Vec<CloudAgent>, ClientError> {
    let output = run_cli(
        executable,
        "list",
        &["--json"],
        None,
        Duration::from_secs(30),
    )
    .await?;
    serde_json::from_slice(&output.stdout)
        .map_err(|_| cli_error("The CLI returned an incompatible Cloud Agent list."))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// An existing Cloud Agent's ID (preferred) or unambiguous name.
    pub agent: String,
    /// Override the local Railway CLI executable using a trusted path. Defaults to `railway` on PATH.
    pub executable: Option<PathBuf>,
}

impl Target {
    /// Check whether the target can answer Huggler requests and return its identity and version.
    /// This opens an SSH session and can wake a sleeping agent, even when the
    /// daemon is unavailable. Use [list_agents] to inspect VM state without waking it.
    pub async fn check_readiness(&self) -> Result<Machine, ClientError> {
        match self
            .request(&Call {
                environment: None,
                request: Request::Identify,
            })
            .await?
        {
            Reply::Machine(machine) => Ok(machine),
            _ => Err(ClientError::Protocol),
        }
    }

    pub(super) async fn request(&self, call: &Call) -> Result<Reply, ClientError> {
        if !self
            .agent
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            || !self
                .agent
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        {
            return Err(cli_error("Enter an existing Cloud Agent name or ID."));
        }
        let body = serde_json::to_vec(call).map_err(|_| ClientError::Protocol)?;
        if body.len() > BODY_LIMIT {
            return Err(ClientError::Rejected(BODY_LIMIT_MESSAGE.into()));
        }
        let output = run_cli(
            self.executable.as_deref(),
            "ssh",
            &[&self.agent, "--", "hugglerd", "request"],
            Some(body),
            Duration::from_secs(90),
        )
        .await?;
        let reply: Result<Reply, String> = serde_json::from_slice(
            output
                .stdout
                .split(|byte| *byte == b'\n')
                .rev()
                .find_map(|line| line.strip_prefix(b"huggler: "))
                .ok_or(ClientError::Protocol)?,
        )
        .map_err(|_| ClientError::Protocol)?;
        reply.map_err(ClientError::Rejected)
    }
}

async fn run_cli(
    executable: Option<&Path>,
    operation: &str,
    args: &[&str],
    body: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<Output, ClientError> {
    let mut command = Command::new(executable.unwrap_or_else(|| Path::new("railway")));
    command
        .args(["ca", operation])
        .args(args)
        .stdin(if body.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // The CLI launches OpenSSH as a child. Cancelling a request closes both processes.
    command.process_group(0);
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            cli_error("Install the Railway CLI or configure its executable path.")
        } else {
            cli_error(error)
        }
    })?;
    let mut process_group = ProcessGroup(child.id());
    let stdin = child.stdin.take();
    let (written, output) = tokio::time::timeout(timeout, async move {
        tokio::join!(
            async move {
                if let (Some(mut stdin), Some(body)) = (stdin, body) {
                    stdin.write_all(&body).await?;
                }
                Ok::<(), io::Error>(())
            },
            child.wait_with_output()
        )
    })
    .await
    .map_err(|_| cli_error(format!("Timed out running railway ca {operation}.")))?;

    let output = output.map_err(cli_error)?;
    process_group.0 = None;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail: String = stderr.trim().chars().take(500).collect();
        return Err(cli_error(if detail.is_empty() {
            let hint = if operation == "ssh" {
                " Check that hugglerd is installed and serving on the Cloud Agent."
            } else {
                ""
            };
            format!("{} from railway ca {operation}.{hint}", output.status)
        } else {
            detail
        }));
    }
    written.map_err(cli_error)?;
    Ok(output)
}

fn cli_error(detail: impl std::fmt::Display) -> ClientError {
    ClientError::Rejected(format!("Railway Cloud Agent: {detail}"))
}

struct ProcessGroup(Option<u32>);

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // A negative PID addresses the process group created for this CLI call.
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
    }
}
