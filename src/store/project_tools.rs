use super::{
    workspaces::{WorktreeIntake, WorktreeLaunchMode, WorktreePreparation},
    *,
};
use crate::{
    application::AgentProjectAccess,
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
    pub is_caller_project: bool,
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
    pub(crate) fn set_agent_project_access(
        &self,
        run: &RunId,
        project: &ProjectId,
        access: Option<&AgentProjectAccess>,
    ) -> Result<()> {
        if let Some(access) = access {
            self.db.execute(
                "INSERT INTO agent_project_access VALUES(?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(run_id,project_id) DO UPDATE SET title=excluded.title,
                    can_launch=excluded.can_launch,base_ref=excluded.base_ref,
                    start_from_origin=excluded.start_from_origin,repository_bindings=excluded.repository_bindings",
                params![
                    run.0,
                    project.0,
                    access.title,
                    access.can_launch,
                    access.workspace_base_ref,
                    access.workspace_start_from_origin,
                    access.repository_bindings.as_ref().map(serde_json::to_string).transpose()?,
                ],
            )?;
        } else {
            self.db.execute(
                "DELETE FROM agent_project_access WHERE run_id=? AND project_id=?",
                params![run.0, project.0],
            )?;
        }
        Ok(())
    }

    pub(crate) fn revoke_agent_launch_follow(
        &self,
        source: &ThreadId,
        launched: &ThreadId,
    ) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE agent_workspace_launch SET follow_revoked=1
             WHERE caller_thread=?1 AND thread_id=?2 AND follow_revoked=0",
            params![source.0, launched.0],
        )? != 0)
    }

    pub(crate) fn agent_projects(&self, token: &str) -> Result<(ProjectId, Vec<(String, Value)>)> {
        let (_, run, current) = self.caller(token)?;
        let mut stmt = self.db.prepare(
            "SELECT p.id,p.root,a.title,a.can_launch FROM project p
             LEFT JOIN agent_project_access a ON a.project_id=p.id AND a.run_id=?1
             WHERE p.id=?2 OR a.project_id IS NOT NULL",
        )?;
        let entries = stmt
            .query_map(params![run.0, current.0], |row| {
                let id: String = row.get(0)?;
                let root: String = row.get(1)?;
                let title: Option<String> = row.get(2)?;
                let title = title.unwrap_or_else(|| {
                    Path::new(&root)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(&root)
                        .to_owned()
                });
                let can_launch = id == current.0 || row.get::<_, Option<bool>>(3)?.unwrap_or(false);
                Ok((
                    id.clone(),
                    json!({"projectId": id, "title": title, "canLaunch": can_launch}),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((current, entries))
    }

    pub(crate) fn agent_project_access(
        &self,
        token: &str,
        project: &ProjectId,
        launch: bool,
    ) -> Result<Option<AgentProjectAccess>> {
        let (_, run, current) = self.caller(token)?;
        if current == *project {
            return Ok(None);
        }
        self.db
            .query_row(
                "SELECT title,can_launch,base_ref,start_from_origin,repository_bindings FROM agent_project_access
             WHERE run_id=?1 AND project_id=?2 AND (?3=0 OR can_launch=1)",
                params![run.0, project.0, launch],
                |row| {
                    let bindings: Option<String> = row.get(4)?;
                    Ok((AgentProjectAccess {
                        title: row.get(0)?,
                        can_launch: row.get(1)?,
                        workspace_base_ref: row.get(2)?,
                        workspace_start_from_origin: row.get(3)?,
                        repository_bindings: None,
                    }, bindings))
                },
            )
            .optional()?
            .ok_or(Error::Forbidden)
            .and_then(|(mut access, bindings)| {
                access.repository_bindings = bindings.as_deref().map(serde_json::from_str).transpose()?;
                Ok(Some(access))
            })
    }

    pub(crate) fn project_tool_scope(
        &self,
        token: &str,
        target: Option<&ProjectId>,
    ) -> Result<ProjectToolScope> {
        let (thread, _, current) = self.caller(token)?;
        let project = target.cloned().unwrap_or_else(|| current.clone());
        if project != current {
            self.agent_project_access(token, &project, false)?;
            let root = self.project_root(&project)?;
            return Ok(ProjectToolScope {
                project,
                thread,
                checkout: root.clone(),
                root,
                archived: false,
                managed: false,
                setup_state: None,
                is_caller_project: false,
            });
        }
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
            is_caller_project: true,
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
        let (caller, caller_run, current_project) = self.caller(token)?;
        if input.project_id.as_ref() == Some(&current_project) {
            input.project_id = None;
        }
        let project = input.project_id.clone().unwrap_or(current_project);
        let access = self.agent_project_access(token, &project, true)?;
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
                        base_ref.as_deref().or(match &access {
                            Some(access) => access.workspace_base_ref.as_deref(),
                            None => policy.workspace_base_ref.as_deref(),
                        }),
                        start_from_origin.unwrap_or(
                            base_ref.is_none()
                                && match &access {
                                    Some(access) => access.workspace_start_from_origin,
                                    None => policy.workspace_start_from_origin,
                                },
                        ),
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
                "INSERT INTO agent_workspace_launch(caller_thread,request_key,intent,command_id,thread_id,plan) VALUES(?,?,?,?,?,?)",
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
            self.agent_project_access(token, &project, true)?;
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
