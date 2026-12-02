use super::*;
use crate::{
    workspace::{
        OrphanedWorktreeEntry, OrphanedWorktreeOutcome, OrphanedWorktreeReport, SetupStatus,
        WorktreeBranch, WorktreeLaunch, WorktreeLaunchReceipt,
    },
    worktree::{self, git},
};
use std::fs::OpenOptions;

mod archive;
mod build_cache;
pub(super) use archive::{request_archive, restore_thread_checkout};

#[derive(Clone)]
struct ManagedCheckout {
    path: PathBuf,
    common_dir: String,
    base_commit: String,
    project: Option<String>,
}

struct WorktreeMutationGuard {
    locks: Vec<PathBuf>,
}

impl WorktreeMutationGuard {
    fn acquire(worktree: &ManagedCheckout) -> Result<Self> {
        let mut guard = Self { locks: Vec::new() };
        for name in ["index", "HEAD"] {
            let path = git(
                &worktree.path,
                &["rev-parse", "--path-format=absolute", "--git-path", name],
            )?;
            let mut lock = PathBuf::from(path).into_os_string();
            lock.push(".lock");
            let lock = PathBuf::from(lock);
            match OpenOptions::new().write(true).create_new(true).open(&lock) {
                Ok(_) => guard.locks.push(lock),
                Err(error) => {
                    return Err(if error.kind() == std::io::ErrorKind::AlreadyExists {
                        Error::Busy
                    } else {
                        error.into()
                    });
                }
            }
        }
        Ok(guard)
    }
}

impl Drop for WorktreeMutationGuard {
    fn drop(&mut self) {
        for lock in &self.locks {
            let _ = std::fs::remove_file(lock);
        }
    }
}

fn directory_bytes(root: &Path) -> Option<u64> {
    let mut total = 0u64;
    let mut pending = vec![root.to_owned()];
    while let Some(path) = pending.pop() {
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_file() {
            total = total.checked_add(metadata.len())?;
            continue;
        }
        if metadata.is_dir() {
            for entry in std::fs::read_dir(path).ok()? {
                pending.push(entry.ok()?.path());
            }
        }
    }
    Some(total)
}

fn inspect_orphaned_worktree(worktree: &ManagedCheckout) -> OrphanedWorktreeEntry {
    inspect_checkout(worktree, &worktree.base_commit)
}

fn inspect_checkout(worktree: &ManagedCheckout, expected_commit: &str) -> OrphanedWorktreeEntry {
    let entry = |outcome, reason: &str| OrphanedWorktreeEntry {
        path: worktree.path.clone(),
        outcome,
        reason: reason.into(),
        bytes: None,
    };
    let metadata = match std::fs::symlink_metadata(&worktree.path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return entry(
                OrphanedWorktreeOutcome::Removable,
                "managed checkout is already missing",
            );
        }
        Err(error) => {
            return entry(
                OrphanedWorktreeOutcome::Kept,
                &format!("checkout could not be inspected: {error}"),
            );
        }
    };
    if metadata.file_type().is_symlink() {
        return entry(OrphanedWorktreeOutcome::Kept, "checkout is a symbolic link");
    }
    if !metadata.is_dir() {
        return entry(OrphanedWorktreeOutcome::Kept, "checkout is not a directory");
    }
    let canonical = match worktree.path.canonicalize() {
        Ok(path) => path,
        Err(error) => {
            return entry(
                OrphanedWorktreeOutcome::Kept,
                &format!("checkout could not be resolved: {error}"),
            );
        }
    };
    if canonical != worktree.path {
        return entry(
            OrphanedWorktreeOutcome::Kept,
            "checkout path changed since reservation",
        );
    }
    if !std::fs::symlink_metadata(worktree.path.join(".git")).is_ok_and(|m| m.is_file()) {
        return entry(
            OrphanedWorktreeOutcome::Kept,
            "checkout is not a linked worktree",
        );
    }
    let current_common_dir = match worktree::common_dir(&worktree.path) {
        Ok(path) => path,
        Err(error) => {
            return entry(
                OrphanedWorktreeOutcome::Kept,
                &format!("Git repository could not be inspected: {error}"),
            );
        }
    };
    if current_common_dir != worktree.common_dir {
        return entry(
            OrphanedWorktreeOutcome::Kept,
            "Git repository changed since reservation",
        );
    }
    let head = match git(&worktree.path, &["rev-parse", "--verify", "HEAD^{commit}"]) {
        Ok(head) => head,
        Err(error) => {
            return entry(
                OrphanedWorktreeOutcome::Kept,
                &format!("Git commit could not be inspected: {error}"),
            );
        }
    };
    if head != expected_commit {
        return entry(
            OrphanedWorktreeOutcome::Kept,
            "checkout has commits beyond its recorded base",
        );
    }
    let tracked_flags = match git(&worktree.path, &["ls-files", "-v", "-z"]) {
        Ok(flags) => flags,
        Err(error) => {
            return entry(
                OrphanedWorktreeOutcome::Kept,
                &format!("Git index flags could not be inspected: {error}"),
            );
        }
    };
    if tracked_flags.split('\0').any(|record| {
        record
            .as_bytes()
            .first()
            .is_some_and(|flag| flag.is_ascii_lowercase() || *flag == b'S')
    }) {
        return entry(
            OrphanedWorktreeOutcome::Kept,
            "checkout has tracked files hidden from Git status",
        );
    }
    let status = match git(
        &worktree.path,
        &[
            "status",
            "--porcelain",
            "--ignored",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    ) {
        Ok(status) => status,
        Err(error) => {
            return entry(
                OrphanedWorktreeOutcome::Kept,
                &format!("Git status could not be inspected: {error}"),
            );
        }
    };
    if !status.is_empty() {
        return entry(
            OrphanedWorktreeOutcome::Kept,
            "checkout has tracked, untracked or ignored files",
        );
    }
    entry(
        OrphanedWorktreeOutcome::Removable,
        "checkout is unchanged and unreferenced",
    )
}

fn reserve_allocation(tx: &Transaction, checkout: &Worktree) -> Result<ProjectId> {
    let project = ProjectId(new_id());
    tx.execute(
        "INSERT INTO project(id,root) VALUES(?,?)",
        params![project.0, checkout.path],
    )?;
    tx.execute(
        "INSERT INTO allocated_workspace(project,common_dir,base_commit,launch_until)
         VALUES(?,?,?,unixepoch()+900)",
        params![project.0, checkout.common_dir, checkout.base_commit],
    )?;
    Ok(project)
}

pub(crate) struct WorktreePreparation {
    pub project: ProjectId,
    pub checkout: Worktree,
    pub branch: String,
    pub command: CommandId,
}

pub(super) enum WorktreeIntake {
    Accepted(WorktreeLaunchReceipt, Vec<RunJob>),
    Prepare(WorktreePreparation),
}

#[derive(Clone, Copy)]
pub(super) enum WorktreeLaunchMode<'a> {
    Host,
    AgentReserve,
    AgentAccept(&'a str),
}

impl Database {
    fn orphaned_worktrees(&self, terminals: &[PathBuf]) -> Result<Vec<ManagedCheckout>> {
        let mut worktrees = self.db.prepare(
            "SELECT w.path,w.common_dir,w.base_commit,NULL FROM worktree w
             WHERE w.attachment_only=0 AND NOT EXISTS(SELECT 1 FROM thread t WHERE t.worktree_path=w.path)
             AND NOT EXISTS(SELECT 1 FROM project p WHERE p.root=w.path)
             UNION ALL
             SELECT p.root,a.common_dir,a.base_commit,p.id
             FROM allocated_workspace a JOIN project p ON p.id=a.project
             WHERE coalesce(a.launch_until,0)<=unixepoch()
             AND NOT EXISTS(SELECT 1 FROM thread t WHERE t.project=p.id OR t.worktree_path=p.root)
             AND NOT EXISTS(SELECT 1 FROM workspace_setup s WHERE s.project=p.id AND s.state='running')
             ORDER BY 1",
        )?;
        let rows = worktrees.query_map([], |row| {
            Ok(ManagedCheckout {
                path: PathBuf::from(row.get::<_, String>(0)?),
                common_dir: row.get(1)?,
                base_commit: row.get(2)?,
                project: row.get(3)?,
            })
        })?;
        let mut checkouts = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        checkouts.retain(|checkout| {
            !terminals
                .iter()
                .any(|path| path.starts_with(&checkout.path))
        });
        Ok(checkouts)
    }

    pub fn inspect_orphaned_worktrees(
        &self,
        terminals: &[PathBuf],
    ) -> Result<OrphanedWorktreeReport> {
        Ok(OrphanedWorktreeReport {
            entries: self
                .orphaned_worktrees(terminals)?
                .iter()
                .map(|checkout| OrphanedWorktreeEntry {
                    bytes: directory_bytes(&checkout.path),
                    ..inspect_orphaned_worktree(checkout)
                })
                .collect(),
            ..Default::default()
        })
    }

    pub fn cleanup_orphaned_worktrees(
        &mut self,
        terminals: &[PathBuf],
    ) -> Result<OrphanedWorktreeReport> {
        let mut report = OrphanedWorktreeReport::default();
        for worktree in self.orphaned_worktrees(terminals)? {
            let inspected = inspect_orphaned_worktree(&worktree);
            if inspected.outcome != OrphanedWorktreeOutcome::Removable {
                report.entries.push(OrphanedWorktreeEntry {
                    bytes: directory_bytes(&worktree.path),
                    ..inspected
                });
                continue;
            }
            let result = self.remove_orphan(&worktree, true);
            match result {
                Ok((existed, bytes)) => {
                    report.bytes_freed = report.bytes_freed.saturating_add(bytes.unwrap_or(0));
                    report.entries.push(OrphanedWorktreeEntry {
                        outcome: OrphanedWorktreeOutcome::Removed,
                        reason: if existed {
                            "removed unchanged managed checkout".into()
                        } else {
                            "removed stale managed checkout reservation".into()
                        },
                        bytes,
                        ..inspected
                    });
                }
                Err(error) => report.entries.push(OrphanedWorktreeEntry {
                    outcome: OrphanedWorktreeOutcome::Failed,
                    reason: error.to_string(),
                    ..inspected
                }),
            }
        }
        Ok(report)
    }

    fn remove_orphan(
        &mut self,
        checkout: &ManagedCheckout,
        honor_launch: bool,
    ) -> Result<(bool, Option<u64>)> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let path = checkout
            .path
            .to_str()
            .ok_or_else(|| Error::Invalid("managed worktree path requires UTF-8".into()))?;
        if let Some(project) = &checkout.project
            && tx
                .prepare_cached("SELECT 1 FROM preparing_agent_workspace WHERE project=?")?
                .exists([project])?
        {
            return Err(Error::Busy);
        }
        if let Some(project) = &checkout.project
            && !honor_launch
        {
            // Explicit release cancels an unaccepted launch. An expired launch
            // keeps its record so a stale retry cannot create another checkout.
            tx.execute(
                "DELETE FROM workspace_launch WHERE project=?
                 AND NOT EXISTS(SELECT 1 FROM receipt WHERE command_id=workspace_launch.command_id)
                 AND NOT EXISTS(SELECT 1 FROM agent_workspace_launch WHERE command_id=workspace_launch.command_id)",
                [project],
            )?;
        }
        let removed = match &checkout.project {
            Some(project) => tx.execute(
                "DELETE FROM project WHERE id=?1 AND root=?2 AND EXISTS(
                    SELECT 1 FROM allocated_workspace WHERE project=?1
                    AND (NOT ?3 OR coalesce(launch_until,0)<=unixepoch())
                 ) AND NOT EXISTS(SELECT 1 FROM thread WHERE project=?1 OR worktree_path=?2)
                   AND NOT EXISTS(SELECT 1 FROM workspace_setup WHERE project=?1 AND state='running')",
                params![project, path, honor_launch],
            )?,
            None => tx.execute(
                "DELETE FROM worktree WHERE path=?1 AND attachment_only=0
                 AND NOT EXISTS(SELECT 1 FROM thread WHERE worktree_path=?1)
                 AND NOT EXISTS(SELECT 1 FROM project WHERE root=?1)",
                [path],
            )?,
        };
        if removed != 1 {
            return Err(Error::Busy);
        }
        let existed = checkout.path.try_exists()?;
        let _guard = existed
            .then(|| WorktreeMutationGuard::acquire(checkout))
            .transpose()?;
        let bytes = if existed {
            directory_bytes(&checkout.path)
        } else {
            Some(0)
        };
        let rechecked = inspect_orphaned_worktree(checkout);
        if rechecked.outcome != OrphanedWorktreeOutcome::Removable {
            return Err(Error::Invalid(rechecked.reason));
        }
        if existed {
            git(
                Path::new(&checkout.common_dir),
                &["worktree", "remove", "--", path],
            )?;
        }
        tx.execute("DELETE FROM archived_checkout WHERE path=?", [path])?;
        tx.execute("DELETE FROM archive_request WHERE path=?", [path])?;
        tx.execute(
            "DELETE FROM build_cache WHERE checkout=? AND external=0",
            [path],
        )?;
        tx.execute(
            "UPDATE build_cache SET checkout=NULL WHERE checkout=? AND external=1",
            [path],
        )?;
        tx.commit()?;
        Ok((existed, bytes))
    }

    pub fn allocate_workspace(
        &mut self,
        source: &ProjectId,
        revision: &str,
        branch: Option<WorktreeBranch<'_>>,
        name: Option<&str>,
    ) -> Result<Project> {
        let root = self.project_root(source)?;
        let (common_dir, base_commit) = worktree::base_at(&root, revision)?;
        let named_branch = branch
            .map(|naming| worktree::resolve_new_branch(&root, naming).map(|name| (naming, name)))
            .transpose()?;
        let path = match name {
            Some(name) => {
                let path = self.storage.checkout_named(&self.state_dir, &root, name)?;
                if checkout_reserved(&self.db, &path)? {
                    return Err(Error::Invalid("worktree name is already reserved".into()));
                }
                path
            }
            None => checkout_path(&self.db, &self.storage, &self.state_dir, &root)?,
        };
        let checkout = Worktree {
            path: path
                .to_str()
                .ok_or_else(|| Error::Invalid("expected UTF-8 workspace".into()))?
                .into(),
            common_dir,
            base_commit,
            ready: false,
        };
        // Reserve the path before Git touches the filesystem. After a crash the host can
        // enumerate the reservation and explicitly release a missing or clean checkout.
        let tx = self.db.transaction()?;
        let project = Project {
            id: reserve_allocation(&tx, &checkout)?,
            root: path,
        };
        tx.commit()?;
        if let Err(error) = checkout.prepare() {
            if !project.root.try_exists()? {
                self.db
                    .execute("DELETE FROM project WHERE id=?", [&project.id.0])?;
            }
            return Err(error);
        }
        if let Some((naming, name)) = named_branch
            && let Err(error) = worktree::attach_new_branch(&project.root, naming, &name)
        {
            return match self.release_workspace(&project.id) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(Error::Invalid(format!(
                    "{error}. Could not release {}. {cleanup}",
                    project.root.display()
                ))),
            };
        }
        self.refresh_launch_reservation(&project.id)?;
        Ok(project)
    }

    fn refresh_launch_reservation(&self, project: &ProjectId) -> Result<()> {
        self.db.execute(
            "UPDATE allocated_workspace SET launch_until=unixepoch()+900
             WHERE project=? AND launch_until IS NOT NULL",
            [&project.0],
        )?;
        Ok(())
    }

    pub(crate) fn launch_worktree(
        &mut self,
        request: WorktreeLaunch<'_>,
    ) -> Result<(WorktreeLaunchReceipt, Vec<(ThreadId, RunId)>)> {
        match self.launch_worktree_intake(request, WorktreeLaunchMode::Host)? {
            WorktreeIntake::Accepted(receipt, jobs) => Ok((receipt, jobs)),
            WorktreeIntake::Prepare(_) => unreachable!("host launch prepares its checkout inline"),
        }
    }

    pub(super) fn launch_worktree_intake(
        &mut self,
        request: WorktreeLaunch<'_>,
        mode: WorktreeLaunchMode<'_>,
    ) -> Result<WorktreeIntake> {
        let WorktreeLaunch {
            command,
            thread,
            source,
            revision,
            branch,
            name,
            instance,
            model,
            options,
            first_message,
        } = request;
        if command.0.trim().is_empty() || thread.0.trim().is_empty() || name.trim().is_empty() {
            return Err(Error::Invalid("empty thread ID, command ID or name".into()));
        }
        let first = first_message
            .as_ref()
            .map(|message| (message.text.as_str(), message.files.as_slice()));
        let message_intent = match first {
            Some((text, [])) => {
                if text.trim().is_empty() {
                    return Err(Error::Invalid("empty message".into()));
                }
                Some(serde_json::to_string(text)?)
            }
            Some((text, files)) => Some(uploads::receipt_files(text, files)?),
            None => None,
        };
        let branch_intent = match branch {
            WorktreeBranch::Exact(name) => ("exact", name),
            WorktreeBranch::FromTitle(title) => ("from_title", title),
        };
        let intent = serde_json::to_string(&(
            "workspace_launch",
            &source,
            revision,
            branch_intent,
            &name,
            &instance,
            &model,
            &options,
            message_intent,
        ))?;
        let conflict = |original_thread| Error::Conflict {
            command: command.clone(),
            original_thread,
            requested_thread: thread.clone(),
        };
        let prior = self
            .db
            .query_row(
                "SELECT action,result FROM receipt WHERE command_id=?",
                [&command.0],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((original, result)) = prior {
            let receipt: Receipt = serde_json::from_str(&result)?;
            if original != intent || receipt.thread_id != thread {
                return Err(conflict(receipt.thread_id));
            }
            let path: String = self.db.query_row(
                "SELECT path FROM workspace_launch WHERE command_id=?",
                [&command.0],
                |row| row.get(0),
            )?;
            return Ok(WorktreeIntake::Accepted(
                WorktreeLaunchReceipt {
                    receipt,
                    checkout: path.into(),
                },
                vec![],
            ));
        }
        if self
            .db
            .prepare("SELECT 1 FROM thread WHERE id=?")?
            .exists([&thread.0])?
        {
            return Err(Error::Invalid("thread already exists".into()));
        }
        validate_model_options(
            &creation::instance_driver(&self.db, instance.as_str())?,
            &options,
        )?;

        let pending = self
            .db
            .query_row(
                "SELECT l.command_id,l.thread_id,l.intent,l.project,l.path,l.branch,
                    a.common_dir,a.base_commit
             FROM workspace_launch l LEFT JOIN allocated_workspace a ON a.project=l.project
             WHERE l.command_id=?1 OR l.thread_id=?2 ORDER BY l.command_id=?1 DESC",
                params![command.0, thread.0],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        ThreadId(row.get(1)?),
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                    ))
                },
            )
            .optional()?;
        let (project, checkout, branch_name) = if let Some((
            key,
            original_thread,
            original,
            project,
            path,
            branch,
            common_dir,
            base_commit,
        )) = pending
        {
            if key != command.0 || original_thread != thread || original != intent {
                return Err(conflict(original_thread));
            }
            let (Some(project), Some(common_dir), Some(base_commit)) =
                (project, common_dir, base_commit)
            else {
                return Err(Error::Invalid("launch checkout was released".into()));
            };
            (
                ProjectId(project),
                Worktree {
                    path,
                    common_dir,
                    base_commit,
                    ready: false,
                },
                branch,
            )
        } else {
            if matches!(mode, WorktreeLaunchMode::AgentAccept(_)) {
                return Err(Error::Invalid("launch reservation is missing".into()));
            }
            let root = self.project_root(&source)?;
            let (common_dir, base_commit) = worktree::base_at(&root, revision)?;
            let branch_name = worktree::resolve_new_branch(&root, branch)?;
            let path = checkout_path(&self.db, &self.storage, &self.state_dir, &root)?;
            let checkout = Worktree {
                path: path
                    .into_os_string()
                    .into_string()
                    .map_err(|_| Error::Invalid("expected UTF-8 workspace".into()))?,
                common_dir,
                base_commit,
                ready: false,
            };
            // Commit the reservation before Git runs. A retry resumes the same checkout
            // and pinned commit even if the caller's base ref has moved.
            let tx = self.db.transaction()?;
            let project = reserve_allocation(&tx, &checkout)?;
            tx.execute(
                "INSERT INTO workspace_launch(command_id,thread_id,intent,project,path,branch)
                 VALUES(?,?,?,?,?,?)",
                params![
                    command.0,
                    thread.0,
                    intent,
                    project.0,
                    checkout.path,
                    branch_name
                ],
            )?;
            tx.commit()?;
            (project, checkout, branch_name)
        };
        let path = PathBuf::from(&checkout.path);
        self.refresh_launch_reservation(&project)?;
        match mode {
            WorktreeLaunchMode::AgentReserve => {
                self.db.execute(
                    "INSERT INTO preparing_agent_workspace VALUES(?)",
                    [&project.0],
                )?;
                return Ok(WorktreeIntake::Prepare(WorktreePreparation {
                    project,
                    checkout,
                    branch: branch_name,
                    command,
                }));
            }
            WorktreeLaunchMode::Host => {
                checkout.prepare()?;
                worktree::ensure_launch_branch(&path, branch, &branch_name, |replacement| {
                    self.record_launch_branch(&command, replacement)
                })?;
            }
            WorktreeLaunchMode::AgentAccept(_) => {
                if !worktree::is_checkout(&path)
                    || worktree::common_dir(&path)? != checkout.common_dir
                    || git(&path, &["branch", "--show-current"])? != branch_name
                    || git(&path, &["rev-parse", "--verify", "HEAD"])? != checkout.base_commit
                {
                    return Err(Error::Invalid("prepared launch checkout changed".into()));
                }
            }
        }
        // Agent launches stay in the source project. Recheck the grant
        // after preparing Git and before accepting the conversation.
        let (thread_project, checkout_path) = if let WorktreeLaunchMode::AgentAccept(token) = mode {
            let (_, _, caller_project) = self.caller(token)?;
            if caller_project != source {
                return Err(Error::Forbidden);
            }
            (
                source,
                Some(CheckoutBinding {
                    path: &checkout.path,
                    common_dir: &checkout.common_dir,
                    base_commit: &checkout.base_commit,
                }),
            )
        } else {
            (project, None)
        };
        let (receipt, work) = self.dispatch_with_intent(
            &Command {
                id: command,
                thread_id: thread,
                action: Action::LaunchModelSelection {
                    project: thread_project,
                    name,
                    instance,
                    model,
                    options,
                },
            },
            &intent,
            first,
            checkout_path,
        )?;
        Ok(WorktreeIntake::Accepted(
            WorktreeLaunchReceipt {
                receipt,
                checkout: path,
            },
            work.start,
        ))
    }

    pub(crate) fn finish_agent_workspace_preparation(&self, project: &ProjectId) -> Result<()> {
        self.db.execute(
            "DELETE FROM preparing_agent_workspace WHERE project=?",
            [&project.0],
        )?;
        Ok(())
    }

    pub(crate) fn record_launch_branch(&self, command: &CommandId, branch: &str) -> Result<()> {
        if self.db.execute(
            "UPDATE workspace_launch SET branch=? WHERE command_id=? AND project IS NOT NULL",
            params![branch, command.0],
        )? != 1
        {
            return Err(Error::Invalid("launch reservation is missing".into()));
        }
        Ok(())
    }

    pub(crate) fn has_pending_worktree_launch(&self, thread: &ThreadId) -> Result<bool> {
        Ok(self
            .db
            .prepare(
                "SELECT 1 FROM workspace_launch l
             WHERE l.thread_id=? AND l.project IS NOT NULL
             AND NOT EXISTS(SELECT 1 FROM receipt WHERE command_id=l.command_id)",
            )?
            .exists([&thread.0])?)
    }

    pub(crate) fn launched_in_worktree(&self, thread: &ThreadId) -> Result<bool> {
        Ok(self
            .db
            .prepare(
                "SELECT 1 FROM workspace_launch l JOIN receipt r USING(command_id)
             JOIN thread t ON t.id=l.thread_id
             WHERE t.id=? AND l.project IS NOT NULL
               AND (t.project=l.project OR t.worktree_path=l.path)",
            )?
            .exists([&thread.0])?)
    }

    pub fn allocated_workspaces(&self, source: &ProjectId) -> Result<Vec<Project>> {
        let repository = worktree::repository(&self.project_root(source)?)?;
        let mut stmt = self.db.prepare("SELECT p.id,p.root FROM allocated_workspace a JOIN project p ON p.id=a.project WHERE a.common_dir=? ORDER BY p.root")?;
        Ok(stmt
            .query_map([repository], |r| {
                Ok(Project {
                    id: ProjectId(r.get(0)?),
                    root: PathBuf::from(r.get::<_, String>(1)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn release_workspace(&mut self, project: &ProjectId) -> Result<()> {
        let root = self.project_root(project)?;
        let (repository, commit): (String, String) = self
            .db
            .query_row(
                "SELECT common_dir,base_commit FROM allocated_workspace WHERE project=?",
                [&project.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or(Error::Forbidden)?;
        self.remove_orphan(
            &ManagedCheckout {
                path: root,
                common_dir: repository,
                base_commit: commit,
                project: Some(project.0.clone()),
            },
            false,
        )?;
        Ok(())
    }
    pub fn begin_setup(&self, project: &ProjectId) -> Result<PathBuf> {
        let path = self.project_root(project)?;
        if self.archived_checkout(&path)? {
            return Err(Error::Invalid(
                "reopen the archived workspace before setup".into(),
            ));
        }
        let has_runs = self
            .db
            .prepare(
                "SELECT 1 FROM run r JOIN thread t ON t.id=r.thread_id JOIN project p ON p.id=t.project
                 WHERE coalesce(t.worktree_path,p.root)=? AND r.status IN ('queued','starting','running','waiting')",
            )?
            .exists([path.to_str()])?;
        if has_runs {
            return Err(Error::Busy);
        }
        let started = self.db.execute(
            "INSERT INTO workspace_setup(project,state) VALUES(?,'running')
             ON CONFLICT(project) DO UPDATE SET state='running', detail=NULL WHERE state!='running'",
            [&project.0],
        )?;
        if started == 0 {
            return Err(Error::Busy);
        }
        Ok(path)
    }
    pub fn end_setup(&self, project: &ProjectId, failure: Option<String>) -> Result<SetupStatus> {
        self.db.execute(
            "UPDATE workspace_setup SET state=?, detail=? WHERE project=?",
            params![
                if failure.is_some() { "failed" } else { "ready" },
                failure,
                project.0
            ],
        )?;
        self.refresh_launch_reservation(project)?;
        Ok(failure.map_or(SetupStatus::Ready, SetupStatus::Failed))
    }
    pub fn setup_status(&self, project: &ProjectId) -> Result<Option<SetupStatus>> {
        self.project_root(project)?;
        Ok(self
            .db
            .query_row(
                "SELECT state,detail FROM workspace_setup WHERE project=?",
                [&project.0],
                |r| match r.get::<_, String>(0)?.as_str() {
                    "ready" => Ok(SetupStatus::Ready),
                    "failed" => Ok(SetupStatus::Failed(r.get(1)?)),
                    _ => Ok(SetupStatus::Running),
                },
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repository(root: &Path) -> Result<(String, String)> {
        fs::create_dir(root)?;
        git(root, &["init", "-q"])?;
        fs::write(root.join(".gitignore"), ".env\n")?;
        fs::write(root.join("tracked"), "base")?;
        git(root, &["add", ".gitignore", "tracked"])?;
        git(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "fixture",
            ],
        )?;
        worktree::base(root)
    }

    fn reserve_orphan(
        db: &Database,
        common_dir: &str,
        base_commit: &str,
        name: &str,
    ) -> Result<PathBuf> {
        let path = db.state_dir.join("worktrees").join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        git(
            Path::new(common_dir),
            &[
                "worktree",
                "add",
                "--detach",
                path.to_str().unwrap(),
                base_commit,
            ],
        )?;
        db.db.execute(
            "INSERT INTO worktree(path,common_dir,base_commit,ready) VALUES(?,?,?,1)",
            params![path.to_str(), common_dir, base_commit],
        )?;
        Ok(path)
    }

    #[test]
    fn expired_allocations_are_swept_but_setup_and_shared_references_protect_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().canonicalize()?.join("repo");
        repository(&repo)?;
        let mut db = Database::open(&dir.path().join("state"))?;
        let source = db.project(&repo)?;
        let abandoned = db.allocate_workspace(&source.id, "HEAD", None, Some("abandoned"))?;
        let dirty = db.allocate_workspace(&source.id, "HEAD", None, Some("dirty"))?;
        let setup = db.allocate_workspace(&source.id, "HEAD", None, Some("setup"))?;
        let shared = db.allocate_workspace(&source.id, "HEAD", None, Some("shared"))?;
        fs::write(dirty.root.join(".env"), "local data")?;
        assert!(db.cleanup_orphaned_worktrees(&[])?.entries.is_empty());

        db.begin_setup(&setup.id)?;
        db.db
            .execute("UPDATE allocated_workspace SET launch_until=0", [])?;
        let thread = ThreadId("thread".into());
        db.dispatch(&Command {
            id: CommandId("launch".into()),
            thread_id: thread.clone(),
            action: Action::Launch {
                project: shared.id.clone(),
                name: "Thread".into(),
                model: None,
            },
        })?;
        let lease: Option<i64> = db.db.query_row(
            "SELECT launch_until FROM allocated_workspace WHERE project=?",
            [&shared.id.0],
            |row| row.get(0),
        )?;
        assert_eq!(lease, None);

        let report = db.cleanup_orphaned_worktrees(&[])?;
        assert_eq!(report.entries.len(), 2);
        assert!(!abandoned.root.exists());
        assert!(dirty.root.join(".env").exists());
        assert!(setup.root.exists());
        assert!(shared.root.exists());
        Ok(())
    }

    #[test]
    fn cleanup_removes_only_unchanged_orphaned_thread_worktrees() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().join("repo");
        let (common_dir, base_commit) = repository(&repo)?;
        let mut db = Database::open(&dir.path().join("state"))?;
        let clean = reserve_orphan(&db, &common_dir, &base_commit, "clean")?;
        let changed = reserve_orphan(&db, &common_dir, &base_commit, "changed")?;
        let committed = reserve_orphan(&db, &common_dir, &base_commit, "committed")?;
        let ignored = reserve_orphan(&db, &common_dir, &base_commit, "ignored")?;
        let hidden = reserve_orphan(&db, &common_dir, &base_commit, "hidden")?;
        fs::write(changed.join("local"), "keep")?;
        fs::write(committed.join("tracked"), "commit")?;
        git(&committed, &["add", "tracked"])?;
        git(
            &committed,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "work",
            ],
        )?;
        fs::write(ignored.join(".env"), "secret")?;
        git(&hidden, &["update-index", "--assume-unchanged", "tracked"])?;
        fs::write(hidden.join("tracked"), "hidden edit")?;

        let inspected = db.inspect_orphaned_worktrees(&[])?;
        assert_eq!(inspected.entries.len(), 5);
        assert_eq!(
            inspected
                .entries
                .iter()
                .find(|entry| entry.path == clean)
                .unwrap()
                .outcome,
            OrphanedWorktreeOutcome::Removable
        );
        assert!(
            inspected
                .entries
                .iter()
                .filter(|entry| {
                    entry.path != clean && entry.outcome == OrphanedWorktreeOutcome::Kept
                })
                .count()
                == 4
        );
        assert_eq!(
            inspected
                .entries
                .iter()
                .find(|entry| entry.path == hidden)
                .unwrap()
                .reason,
            "checkout has tracked files hidden from Git status"
        );

        let report = db.cleanup_orphaned_worktrees(&[])?;
        assert_eq!(report.entries.len(), 5);
        assert!(report.bytes_freed > 0);
        assert!(!clean.exists());
        assert!(changed.exists());
        assert!(committed.exists());
        assert!(ignored.exists());
        assert!(hidden.exists());
        let stored: i64 = db
            .db
            .query_row("SELECT count(*) FROM worktree", [], |row| row.get(0))?;
        assert_eq!(stored, 4);
        Ok(())
    }

    #[test]
    fn cleanup_removes_missing_reservations() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().join("repo");
        let (common_dir, base_commit) = repository(&repo)?;
        let mut db = Database::open(&dir.path().join("state"))?;
        let missing = db.state_dir.join("worktrees/missing");
        db.db.execute(
            "INSERT INTO worktree(path,common_dir,base_commit) VALUES(?,?,?)",
            params![missing.to_str(), common_dir, base_commit],
        )?;

        let report = db.cleanup_orphaned_worktrees(&[])?;
        assert_eq!(report.entries.len(), 1);
        assert!(
            report
                .entries
                .iter()
                .all(|entry| entry.outcome == OrphanedWorktreeOutcome::Removed)
        );
        assert!(!missing.exists());
        assert_eq!(
            db.db
                .query_row("SELECT count(*) FROM worktree", [], |row| row
                    .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }

    #[test]
    fn cleanup_defers_while_git_is_changing_a_worktree() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().join("repo");
        let (common_dir, base_commit) = repository(&repo)?;
        let mut db = Database::open(&dir.path().join("state"))?;
        let path = reserve_orphan(&db, &common_dir, &base_commit, "locked")?;
        let index = git(
            &path,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?;
        let lock = PathBuf::from(format!("{index}.lock"));
        fs::write(&lock, "in progress")?;

        let report = db.cleanup_orphaned_worktrees(&[])?;
        assert_eq!(report.entries[0].outcome, OrphanedWorktreeOutcome::Failed);
        assert!(path.exists());

        fs::remove_file(lock)?;
        let report = db.cleanup_orphaned_worktrees(&[])?;
        assert_eq!(report.entries[0].outcome, OrphanedWorktreeOutcome::Removed);
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn inspection_excludes_worktrees_still_referenced_by_a_thread() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().join("repo");
        let (common_dir, base_commit) = repository(&repo)?;
        let mut db = Database::open(&dir.path().join("state"))?;
        let path = reserve_orphan(&db, &common_dir, &base_commit, "referenced")?;
        let project = db.project(&repo)?;
        let thread = ThreadId("thread".into());
        db.dispatch(&Command {
            id: CommandId("launch".into()),
            thread_id: thread.clone(),
            action: Action::Launch {
                project: project.id,
                name: "Thread".into(),
                model: None,
            },
        })?;
        db.db.execute(
            "UPDATE thread SET worktree_path=? WHERE id=?",
            params![path.to_str(), thread.0],
        )?;

        assert!(db.inspect_orphaned_worktrees(&[])?.entries.is_empty());
        assert!(db.cleanup_orphaned_worktrees(&[])?.entries.is_empty());
        assert!(path.exists());
        Ok(())
    }
}
