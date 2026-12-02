use super::{
    workspaces::{WorktreeIntake, WorktreeLaunchMode, WorktreePreparation},
    *,
};
use crate::{
    contracts::agent_commands::{LaunchThread, WorkspaceStrategy},
    workspace::{FirstMessage, WorktreeBranch, WorktreeLaunch},
    worktree::inventory::{self, Checkout},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) struct ProjectToolScope {
    pub project: ProjectId,
    pub thread: ThreadId,
    pub root: PathBuf,
    pub checkout: PathBuf,
    pub archived: bool,
    pub managed: bool,
    pub setup_state: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct LaunchPlan {
    instance: ProviderInstanceId,
    model: Option<String>,
    options: ModelOptions,
    checkout: Option<Checkout>,
    commit: Option<String>,
    shared_checkout: bool,
}

pub(crate) enum AgentWorkspaceLaunch {
    Accepted(Value),
    Prepare(WorktreePreparation),
}

impl Database {
    pub(crate) fn project_tool_scope(&self, token: &str) -> Result<ProjectToolScope> {
        let (thread, _, project) = self.caller(token)?;
        let (root, checkout): (String, String) = self.db.query_row(
            "SELECT p.root,coalesce(t.worktree_path,p.root)
             FROM thread t JOIN project p ON p.id=t.project WHERE t.id=?",
            [&thread.0],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let checkout = PathBuf::from(checkout);
        let archived = self.archived_checkout(&checkout)?;
        let managed = self.manages_checkout(&checkout)?;
        let setup_state = self
            .db
            .query_row(
                "SELECT s.state FROM workspace_setup s JOIN project p ON p.id=s.project WHERE p.root=?",
                [checkout.to_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(ProjectToolScope {
            project,
            thread,
            root: root.into(),
            checkout,
            archived,
            managed,
            setup_state,
        })
    }

    pub(crate) fn manages_checkout(&self, path: &Path) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM worktree WHERE path=?1 AND attachment_only=0)
                 OR EXISTS(SELECT 1 FROM allocated_workspace a JOIN project p ON p.id=a.project WHERE p.root=?1)",
            [path.to_str()],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn launch_agent_workspace(
        &mut self,
        token: &str,
        mut input: LaunchThread,
        policy: &crate::application::AgentPolicy,
        prepared: bool,
    ) -> Result<(AgentWorkspaceLaunch, Vec<RunJob>)> {
        let (caller, caller_run, project) = self.caller(token)?;
        if self.db.query_row(
            "SELECT plan_mode FROM turn_effect WHERE run_id=?",
            [&caller_run.0],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(Error::Forbidden);
        }
        input.title = input.title.trim().to_owned();
        if !crate::conversation_title::is_valid_title(&input.title)
            || input.client_request_id.0.trim().is_empty()
            || input
                .prompt
                .as_ref()
                .is_some_and(|prompt| prompt.trim().is_empty())
        {
            return Err(Error::Invalid(
                "expected a title, clientRequestId and a nonblank prompt when supplied".into(),
            ));
        }

        let intent = serde_json::to_string(&input)?;
        let prior = self
            .db
            .query_row(
                "SELECT intent,command_id,thread_id,plan FROM agent_workspace_launch
             WHERE caller_thread=? AND request_key=?",
                params![caller.0, input.client_request_id.0],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        CommandId(row.get(1)?),
                        ThreadId(row.get(2)?),
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let (command, thread, mut plan) = if let Some((original, command, thread, plan)) = prior {
            if original != intent {
                return Err(Error::Conflict {
                    command,
                    original_thread: thread.clone(),
                    requested_thread: thread,
                });
            }
            (command, thread, serde_json::from_str::<LaunchPlan>(&plan)?)
        } else {
            let root = self.project_root(&project)?;
            let (instance, model, options) = self.db.query_row(
                "SELECT t.provider_instance,e.model,e.model_effort,e.model_service_tier
                 FROM thread t JOIN run r ON r.thread_id=t.id JOIN turn_effect e ON e.run_id=r.id
                 WHERE r.id=?",
                [&caller_run.0],
                |row| {
                    Ok((
                        ProviderInstanceId(row.get(0)?),
                        row.get::<_, Option<String>>(1)?,
                        ModelOptions {
                            effort: row.get(2)?,
                            service_tier: row.get(3)?,
                        },
                    ))
                },
            )?;
            // A new session on another instance may use different sandbox or
            // approval settings. There is no portable ordering between them.
            if input
                .target
                .as_ref()
                .is_some_and(|target| target.provider_instance_id != instance)
            {
                return Err(Error::Forbidden);
            }
            let checkout = match &input.workspace_strategy {
                WorkspaceStrategy::Root if inventory::is_checkout(&root) => {
                    Some(inventory::find_checkout(&root, &root)?)
                }
                WorkspaceStrategy::Root => {
                    if !root.is_dir() {
                        return Err(Error::CheckoutUnavailable(root));
                    }
                    Some(Checkout {
                        path: root.clone(),
                        branch: None,
                        head: None,
                        locked: false,
                        prunable: false,
                    })
                }
                WorkspaceStrategy::ExistingWorktree { worktree_path } => {
                    if !worktree_path.is_absolute() {
                        return Err(Error::Invalid("worktreePath must be absolute".into()));
                    }
                    Some(inventory::find_checkout(&root, worktree_path)?)
                }
                WorkspaceStrategy::Worktree { .. } => None,
            };
            let commit = match &input.workspace_strategy {
                WorkspaceStrategy::Worktree {
                    base_ref,
                    start_from_origin,
                    ..
                } => {
                    inventory::require_repository(&root)?;
                    Some(inventory::resolve_base(
                        &root,
                        base_ref.as_deref().or(policy.workspace_base_ref.as_deref()),
                        start_from_origin
                            .unwrap_or(base_ref.is_none() && policy.workspace_start_from_origin),
                    )?)
                }
                _ => checkout.as_ref().and_then(|checkout| checkout.head.clone()),
            };
            let plan = LaunchPlan {
                instance,
                model,
                options,
                checkout,
                commit,
                shared_checkout: false,
            };
            let command = CommandId(new_id());
            let thread = ThreadId(new_id());
            self.db.execute(
                "INSERT INTO agent_workspace_launch VALUES(?,?,?,?,?,?)",
                params![
                    caller.0,
                    input.client_request_id.0,
                    intent,
                    command.0,
                    thread.0,
                    serde_json::to_string(&plan)?
                ],
            )?;
            (command, thread, plan)
        };

        // Replay before reading a mutable ref, checking a path or starting Git.
        let accepted: Option<String> = self
            .db
            .query_row(
                "SELECT result FROM receipt WHERE command_id=?",
                [&command.0],
                |row| row.get(0),
            )
            .optional()?;
        let (receipt, jobs) = if let Some(accepted) = accepted {
            (serde_json::from_str(&accepted)?, vec![])
        } else if let Some(checkout) = &plan.checkout {
            let root = self.project_root(&project)?;
            let current = match &input.workspace_strategy {
                WorkspaceStrategy::ExistingWorktree { worktree_path } => {
                    Some(inventory::find_checkout(&root, worktree_path)?)
                }
                WorkspaceStrategy::Root if inventory::is_checkout(&root) => {
                    Some(inventory::find_checkout(&root, &root)?)
                }
                _ => None,
            };
            if let Some(current) = current {
                if current.path != checkout.path
                    || current.head != checkout.head
                    || current.branch != checkout.branch
                {
                    return Err(Error::Invalid(
                        "planned checkout changed; use a new clientRequestId".into(),
                    ));
                }
            } else if !checkout.path.is_dir()
                || checkout.head.is_some()
                || checkout.branch.is_some()
            {
                return Err(Error::CheckoutUnavailable(checkout.path.clone()));
            }
            if self.archived_checkout(&checkout.path)? {
                return Err(Error::Forbidden);
            }
            let common_dir = if checkout.path != root {
                Some(crate::worktree::common_dir(&checkout.path)?)
            } else {
                None
            };
            let binding = if let Some(common_dir) = common_dir.as_deref() {
                Some(CheckoutBinding {
                    path: checkout
                        .path
                        .to_str()
                        .ok_or_else(|| Error::Invalid("expected a UTF-8 workspace".into()))?,
                    common_dir,
                    base_commit: checkout.head.as_deref().unwrap_or_default(),
                })
            } else {
                None
            };
            plan.shared_checkout = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM thread t JOIN project p ON p.id=t.project
                 WHERE coalesce(t.worktree_path,p.root)=?)",
                [checkout.path.to_str()],
                |row| row.get(0),
            )?;
            self.db.execute(
                "UPDATE agent_workspace_launch SET plan=? WHERE command_id=?",
                params![serde_json::to_string(&plan)?, command.0],
            )?;
            self.caller(token)?;
            let (receipt, work) = self.dispatch_with_intent(
                &Command {
                    id: command.clone(),
                    thread_id: thread,
                    action: Action::LaunchModelSelection {
                        project: project.clone(),
                        name: input.title,
                        instance: plan.instance,
                        model: plan.model,
                        options: plan.options,
                    },
                },
                &intent,
                input.prompt.as_deref().map(|prompt| (prompt, &[][..])),
                binding,
            )?;
            (receipt, work.start)
        } else {
            let WorkspaceStrategy::Worktree { branch, .. } = &input.workspace_strategy else {
                return Err(Error::Invalid("missing launch checkout".into()));
            };
            let branch = branch.as_deref().map_or(
                WorktreeBranch::FromTitle(&input.title),
                WorktreeBranch::Exact,
            );
            let intake = self.launch_worktree_intake(
                WorktreeLaunch {
                    command: command.clone(),
                    thread,
                    source: project.clone(),
                    revision: plan
                        .commit
                        .as_deref()
                        .ok_or_else(|| Error::Invalid("missing worktree base".into()))?,
                    branch,
                    name: input.title.clone(),
                    instance: plan.instance,
                    model: plan.model,
                    options: plan.options,
                    first_message: input.prompt.map(|text| FirstMessage {
                        text,
                        files: vec![],
                    }),
                },
                if prepared {
                    WorktreeLaunchMode::AgentAccept(token)
                } else {
                    WorktreeLaunchMode::AgentReserve
                },
            )?;
            match intake {
                WorktreeIntake::Accepted(launched, jobs) => (launched.receipt, jobs),
                WorktreeIntake::Prepare(work) => {
                    return Ok((AgentWorkspaceLaunch::Prepare(work), vec![]));
                }
            }
        };

        let (path, branch) = if let Some(checkout) = plan.checkout {
            (checkout.path, checkout.branch)
        } else {
            self.db.query_row(
                "SELECT path,branch FROM workspace_launch WHERE command_id=?",
                [&command.0],
                |row| {
                    Ok((
                        PathBuf::from(row.get::<_, String>(0)?),
                        Some(row.get::<_, String>(1)?),
                    ))
                },
            )?
        };
        Ok((
            AgentWorkspaceLaunch::Accepted(json!({
                "threadId": receipt.thread_id, "projectId": project, "checkoutPath": path,
                "baseCommit": plan.commit, "branch": branch, "runId": receipt.run_id,
                "sharedCheckout": plan.shared_checkout,
            })),
            jobs,
        ))
    }
}
