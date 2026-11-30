//! Trusted-host checkout preparation. Git checkout operations are blocking.
use crate::*;
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Serialize)]
pub enum SetupStatus {
    Running,
    Failed(String),
    Ready,
}

/// How to name the local branch of a new managed worktree.
#[derive(Clone, Copy, Debug)]
pub enum WorktreeBranch<'a> {
    /// Create this literal Git branch name. An existing branch is an error.
    Exact(&'a str),
    /// Derive a branch name from a descriptive title and disambiguate it if needed.
    FromTitle(&'a str),
}

/// A first message accepted together with the new conversation.
pub struct FirstMessage {
    pub text: String,
    pub files: Vec<Attachment>,
}

/// Launch a conversation in a new managed worktree on a local branch.
pub struct WorktreeLaunch<'a> {
    pub command: CommandId,
    pub thread: ThreadId,
    pub source: ProjectId,
    pub revision: &'a str,
    pub branch: WorktreeBranch<'a>,
    pub name: String,
    pub instance: ProviderInstanceId,
    pub model: Option<String>,
    pub options: ModelOptions,
    pub first_message: Option<FirstMessage>,
}

/// The accepted launch and its reserved checkout.
#[derive(Debug)]
pub struct WorktreeLaunchReceipt {
    pub receipt: Receipt,
    pub checkout: PathBuf,
}

/// Result of inspecting or cleaning one unreferenced managed checkout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum OrphanedWorktreeOutcome {
    /// Inspection found that cleanup can safely remove this checkout.
    Removable,
    /// Cleanup removed the checkout and its Huggler reservation.
    Removed,
    /// Cleanup retained the checkout because it could contain work.
    Kept,
    /// Cleanup attempted removal but the filesystem, Git or database rejected it.
    Failed,
}

/// One unreferenced checkout and the reason it was removed or retained.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OrphanedWorktreeEntry {
    pub path: PathBuf,
    pub outcome: OrphanedWorktreeOutcome,
    pub reason: String,
    /// Best-effort logical file size. Shared and sparse blocks can consume less disk space.
    pub bytes: Option<u64>,
}

/// Inspection or cleanup results for all currently unreferenced managed checkouts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct OrphanedWorktreeReport {
    pub entries: Vec<OrphanedWorktreeEntry>,
    /// Best-effort logical bytes belonging to successfully removed directories.
    pub bytes_freed: u64,
}

impl Huggler {
    /// Clone into a new directory. The caller owns the clone.
    pub fn clone_project(&self, source: &str, destination: &Path) -> Result<Project> {
        self.shared.access(|_| Ok(()))?;
        let target = destination
            .to_str()
            .ok_or_else(|| Error::Invalid("expected UTF-8 path".into()))?;
        fs::create_dir(destination)?;
        if let Err(error) = crate::worktree::git(Path::new("."), &["clone", "--", source, target]) {
            // Remove only an empty directory created by this call.
            let _ = fs::remove_dir(destination);
            return Err(error);
        }
        self.open_project(destination)
    }
    /// Register a newly created scratch directory. Promotion preserves its path and identity.
    pub fn create_scratch(&self, path: &Path) -> Result<Project> {
        self.shared.access(|db| {
            fs::create_dir(path)?;
            let result = path
                .canonicalize()
                .map_err(Error::from)
                .and_then(|root| db.project(&root));
            if result.is_err() {
                let _ = fs::remove_dir(path);
            }
            result
        })
    }
    pub fn promote_scratch(&self, project: &ProjectId) -> Result<Project> {
        let path = self.shared.access(|db| db.project_root(project))?;
        crate::worktree::git(&path, &["init", "-q"])?;
        self.open_project(path)
    }
    /// Allocate a detached checkout of the project's current HEAD.
    pub fn allocate_workspace(&self, source: &ProjectId) -> Result<Project> {
        self.allocate_workspace_at(source, "HEAD")
    }
    /// Resolve a Git revision in the source repository and allocate a detached checkout of its commit.
    pub fn allocate_workspace_at(&self, source: &ProjectId, revision: &str) -> Result<Project> {
        self.shared
            .access(|db| db.allocate_workspace(source, revision, None, None))
    }
    /// Create a managed checkout and a new local branch at the resolved Git revision.
    /// The checkout directory uses a random dictionary word of 4–8 letters.
    pub fn allocate_workspace_on_branch(
        &self,
        source: &ProjectId,
        revision: &str,
        branch: WorktreeBranch<'_>,
    ) -> Result<Project> {
        self.shared
            .access(|db| db.allocate_workspace(source, revision, Some(branch), None))
    }
    /// Allocate a checkout with an exact directory name, bypassing the naming template.
    /// The name must be a single path component; occupied or reserved names are errors.
    /// Pass a branch to create a new local branch, or None for a detached checkout.
    pub fn allocate_workspace_named(
        &self,
        source: &ProjectId,
        revision: &str,
        name: &str,
        branch: Option<WorktreeBranch<'_>>,
    ) -> Result<Project> {
        self.shared
            .access(|db| db.allocate_workspace(source, revision, branch, Some(name)))
    }
    /// Prepare a worktree and atomically accept the conversation and optional first message.
    /// Retry the same request with the same command ID to recover its checkout and receipt.
    /// A Git checkout whose partial state cannot be verified is retained for inspection.
    /// Before acceptance, an abandoned reservation can be found with
    /// [Self::allocated_workspaces] and explicitly released if its checkout is unchanged.
    /// Run this blocking Git operation off the UI or async executor thread.
    pub fn launch_worktree(&self, request: WorktreeLaunch<'_>) -> Result<WorktreeLaunchReceipt> {
        self.shared.schedule(|db| db.launch_worktree(request))
    }

    /// Whether an unaccepted launch still owns a checkout reservation.
    pub fn has_pending_worktree_launch(&self, thread: &ThreadId) -> Result<bool> {
        self.shared
            .access(|db| db.has_pending_worktree_launch(thread))
    }

    /// Whether this conversation was launched with a managed worktree.
    pub fn launched_in_worktree(&self, thread: &ThreadId) -> Result<bool> {
        self.shared.access(|db| db.launched_in_worktree(thread))
    }

    /// Enumerate managed checkout reservations in the same Git repository as the source.
    pub fn allocated_workspaces(&self, source: &ProjectId) -> Result<Vec<Project>> {
        self.shared.access(|db| db.allocated_workspaces(source))
    }
    /// Release a managed checkout only after its last thread is removed.
    pub fn release_workspace(&self, project: &ProjectId) -> Result<()> {
        self.shared.access(|db| db.release_workspace(project))
    }
    /// Inspect unreferenced Huggler-managed checkouts without changing them.
    ///
    /// Only a checkout at its recorded base commit with no tracked, untracked or
    /// ignored files is removable. Run this blocking filesystem and Git operation
    /// off the host's UI or async executor thread.
    pub fn inspect_orphaned_worktrees(&self) -> Result<OrphanedWorktreeReport> {
        #[cfg(feature = "application")]
        let _services = self.shared.services.lock().unwrap();
        self.shared.access(|db| db.inspect_orphaned_worktrees())
    }
    /// Remove only unreferenced Huggler-managed checkouts proven unchanged.
    ///
    /// The host owns cleanup policy and scheduling. A typical host calls this at
    /// startup, after deleting a thread, periodically for retries, or on explicit
    /// user request. Changed and uncertain checkouts are retained and reported.
    pub fn cleanup_orphaned_worktrees(&self) -> Result<OrphanedWorktreeReport> {
        #[cfg(feature = "application")]
        let _services = self.shared.services.lock().unwrap();
        self.shared.access(|db| db.cleanup_orphaned_worktrees())
    }
    pub fn workspace_setup_status(&self, project: &ProjectId) -> Result<Option<SetupStatus>> {
        self.shared.access(|db| db.setup_status(project))
    }
}
