//! Caller-scoped thread creation and delegation commands shared by the runtime and store.
#[cfg(feature = "application")]
use super::ProjectId;
use super::{ProviderInstanceId, RunId, ThreadId};
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Delegation {
    pub task: String,
    pub client_request_id: String,
    /// Omit to use the parent's configured provider.
    pub target: Option<ProviderTarget>,
    pub title: Option<String>,
    pub role: Option<String>,
    #[serde(default)]
    pub isolation: Isolation,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProviderTarget {
    #[schemars(with = "String")]
    pub provider_instance_id: ProviderInstanceId,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CreateThreads {
    pub client_request_id: String,
    #[schemars(length(min = 1, max = 20))]
    pub threads: Vec<CreatePeer>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CreatePeer {
    pub title: Option<String>,
    /// Omit to inherit the caller's provider.
    pub target: Option<ProviderTarget>,
    /// Omit to create an idle peer.
    pub prompt: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreatedPeer {
    pub thread_id: ThreadId,
    pub run_id: Option<RunId>,
}

#[derive(Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Isolation {
    #[default]
    Shared,
    Worktree,
}

#[cfg(feature = "application")]
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
pub(crate) struct WorkspaceLaunchRequestId(pub String);

#[cfg(feature = "application")]
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LaunchThread {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub project_id: Option<ProjectId>,
    pub title: String,
    pub workspace_strategy: WorkspaceStrategy,
    pub client_request_id: WorkspaceLaunchRequestId,
    pub prompt: Option<String>,
    pub target: Option<ProviderTarget>,
}

#[cfg(feature = "application")]
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum WorkspaceStrategy {
    Root,
    ExistingWorktree {
        worktree_path: std::path::PathBuf,
    },
    Worktree {
        base_ref: Option<String>,
        start_from_origin: Option<bool>,
        branch: Option<String>,
    },
}
