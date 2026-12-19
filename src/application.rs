//! Environment preferences, agent tool eligibility and human-mediated secret references.
use crate::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::Path,
    process::{Command, Stdio},
};

#[derive(Default, Clone, Debug)]
pub struct AgentPolicy {
    /// A host-managed ceiling applied both to discovery and invocation.
    pub allowed_tools: Option<BTreeSet<String>>,
    pub defer_tools: bool,
    /// Host preference for agent-created worktrees when the caller omits a base.
    pub workspace_base_ref: Option<String>,
    /// Whether agent-created worktrees default to locally known remote-tracking refs.
    pub workspace_start_from_origin: bool,
    /// Maximum seconds between request and consumption. None disables requests.
    pub secret_ttl_seconds: Option<u32>,
}
/// Saved repositories the host makes discoverable without granting access to their contents.
#[cfg(feature = "application")]
pub trait AgentProjectCatalog: std::fmt::Debug + Send + Sync {
    fn repositories(&self) -> Vec<(std::path::PathBuf, String)>;
}

/// Host-authorized visibility and launch defaults for a registered project.
#[cfg(feature = "application")]
#[derive(Clone, Debug, Default)]
pub struct AgentProjectAccess {
    pub title: String,
    pub can_launch: bool,
    /// Repository bindings visible through this grant. None allows all project bindings.
    pub repository_bindings: Option<Vec<RepositoryBindingId>>,
    pub workspace_base_ref: Option<String>,
    pub workspace_start_from_origin: bool,
}
/// Explicit command selected by the host for a newly provisioned worktree.
#[cfg(feature = "application")]
#[derive(Clone, Debug)]
pub struct AgentWorkspaceSetupCommand {
    pub program: std::path::PathBuf,
    pub args: Vec<String>,
}

/// Select optional setup for an agent-created worktree in a registered project.
#[cfg(feature = "application")]
pub trait AgentWorkspaceSetup: std::fmt::Debug + Send + Sync {
    fn command(
        &self,
        project: &ProjectId,
        checkout: &Path,
    ) -> Result<Option<AgentWorkspaceSetupCommand>>;
}

#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}
#[derive(Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub theme: Theme,
    pub reduce_motion: bool,
}

#[derive(Debug, Serialize)]
pub struct SecretRequest {
    pub id: SecretRequestId,
    pub run: RunId,
    pub label: String,
    pub state: String,
    pub expires: i64,
}
impl Huggler {
    /// Return the registered project root, even when the thread uses a linked checkout.
    #[cfg(feature = "application")]
    pub fn thread_project_root(&self, thread: &ThreadId) -> Result<std::path::PathBuf> {
        self.shared
            .access(|db| db.project_root(&db.repository_thread_project(thread)?))
    }

    /// Grant visibility (and optionally launch permission) to a specific run.
    /// Passing None withdraws access for that run.
    #[cfg(feature = "application")]
    pub fn set_agent_project_access(
        &self,
        run: &RunId,
        project: &ProjectId,
        access: Option<&AgentProjectAccess>,
    ) -> Result<()> {
        self.shared
            .access(|db| db.set_agent_project_access(run, project, access))
    }

    /// Withdraw a source conversation's ability to read and wait on a launched thread.
    #[cfg(feature = "application")]
    pub fn revoke_agent_launch_follow(
        &self,
        source: &ThreadId,
        launched: &ThreadId,
    ) -> Result<bool> {
        let revoked = self
            .shared
            .access(|db| db.revoke_agent_launch_follow(source, launched))?;
        if revoked {
            self.shared.notify_changed();
        }
        Ok(revoked)
    }

    pub fn preferences(&self) -> Result<Preferences> {
        self.shared.access(|db| db.preferences())
    }
    pub fn set_preferences(&self, prefs: &Preferences) -> Result<()> {
        self.shared.access(|db| db.set_preferences(prefs))
    }
    pub fn user_notices(&self, thread: &ThreadId) -> Result<Vec<(RunId, String)>> {
        self.shared.access(|db| db.user_notices(thread))
    }
    pub fn secret_requests(&self, thread: &ThreadId) -> Result<Vec<SecretRequest>> {
        self.shared.access(|db| db.secret_requests(thread))
    }
    /// Approve with exact bytes, or deny with None. Values live only in process memory.
    pub fn answer_secret(
        &self,
        thread: &ThreadId,
        id: &SecretRequestId,
        value: Option<Vec<u8>>,
    ) -> Result<()> {
        self.shared.access(|db| db.answer_secret(thread, id, value))
    }
    /// Read a host-selected 1Password reference using an already authenticated CLI.
    pub fn approve_onepassword(
        &self,
        thread: &ThreadId,
        id: &SecretRequestId,
        executable: &Path,
        reference: &str,
    ) -> Result<()> {
        if !reference.starts_with("op://") || reference.contains(['\n', '\r']) {
            return Err(Error::Invalid(
                "expected a 1Password secret reference".into(),
            ));
        }
        if !self
            .secret_requests(thread)?
            .iter()
            .any(|r| &r.id == id && r.state == "requested")
        {
            return Err(Error::Forbidden);
        }
        let output = Command::new(executable)
            .args(["read", "--no-newline", reference])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()?;
        if !output.status.success() {
            return Err(Error::LoginRequired);
        }
        self.answer_secret(thread, id, Some(output.stdout))
    }
    /// Redeem the agent's opaque reference once in the project that requested it.
    pub fn consume_secret(&self, project: &ProjectId, reference: &str) -> Result<Vec<u8>> {
        self.shared
            .access(|db| db.consume_secret(project, reference))
    }
}
