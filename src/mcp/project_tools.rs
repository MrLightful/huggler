use super::*;
use crate::{ProjectId, worktree::inventory};
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Copy, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum RefKind {
    Local,
    Remote,
    #[default]
    All,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InventoryPage {
    pub query: Option<String>,
    pub cursor: Option<String>,
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorktreePage {
    #[schemars(with = "Option<String>")]
    project_id: Option<ProjectId>,
    pub query: Option<String>,
    pub cursor: Option<String>,
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RefPage {
    #[schemars(with = "Option<String>")]
    pub project_id: Option<ProjectId>,
    pub query: Option<String>,
    pub cursor: Option<String>,
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<usize>,
    #[serde(default)]
    pub kind: RefKind,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectTarget {
    #[schemars(with = "Option<String>")]
    project_id: Option<ProjectId>,
}

enum ProjectRead {
    Project(Option<ProjectId>),
    Status,
    Worktrees(WorktreePage),
    Refs(RefPage),
}

#[derive(Deserialize, Serialize)]
struct InventoryCursor {
    project: ProjectId,
    selector: String,
    query: String,
    after: String,
}

fn page(
    project: &ProjectId,
    selector: &str,
    input: InventoryPage,
    mut items: Vec<(String, Value)>,
    label: &str,
) -> HostResult<Value> {
    let query = input.query.as_deref().unwrap_or_default();
    let cursor: Option<InventoryCursor> = input
        .cursor
        .as_deref()
        .map(|cursor| {
            serde_json::from_str(cursor)
                .map_err(|_| Error::Invalid("invalid inventory cursor".into()))
        })
        .transpose()?;
    if cursor.as_ref().is_some_and(|cursor| {
        &cursor.project != project || cursor.selector != selector || cursor.query != query
    }) {
        return Err(Error::Invalid(
            "cursor belongs to a different inventory query".into(),
        ));
    }
    let limit = input.limit.unwrap_or(20).clamp(1, 100);
    items.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    let mut items: Vec<_> = items
        .into_iter()
        .filter(|(key, _)| cursor.as_ref().is_none_or(|cursor| key > &cursor.after))
        .take(limit + 1)
        .collect();
    let next = if items.len() > limit {
        items.pop();
        Some(serde_json::to_string(&InventoryCursor {
            project: project.clone(),
            selector: selector.into(),
            query: query.into(),
            after: items[limit - 1].0.clone(),
        })?)
    } else {
        None
    };
    Ok(json!({
        "projectId": project,
        label: items.into_iter().map(|(_, value)| value).collect::<Vec<_>>(),
        "nextCursor": next,
    }))
}

fn worktree_details(
    mut checkout: Value,
    root: &Path,
    current: &Path,
    managed: bool,
    is_caller_project: bool,
) -> Value {
    checkout["isRoot"] = json!(checkout["path"] == json!(root));
    checkout["isCurrent"] = json!(is_caller_project && checkout["path"] == json!(current));
    checkout["managed"] = json!(managed);
    checkout
}

impl AgentServer {
    async fn inspect_project(&self, parts: Parts, read: ProjectRead) -> CallToolResult {
        let runtime = self.0.clone();
        let result = tokio::task::spawn_blocking(move || {
            let token = bearer(&parts.headers)?;
            let target = match &read {
                ProjectRead::Project(project) => project.as_ref(),
                ProjectRead::Status => None,
                ProjectRead::Worktrees(input) => input.project_id.as_ref(),
                ProjectRead::Refs(input) => input.project_id.as_ref(),
            };
            let scope = runtime.access(|db| db.project_tool_scope(token, target))?;
            let result = match read {
                ProjectRead::Project(_) => {
                    let has_git = inventory::is_checkout(&scope.root);
                    let (branch, remote) = if has_git {
                        inventory::default_branch(&scope.root)
                    } else {
                        (None, None)
                    };
                    Ok(json!({
                        "projectId": scope.project, "root": scope.root,
                        "repositoryKind": if has_git { "git" } else { "unavailable" },
                        "defaultBranch": branch, "defaultRemote": remote,
                    }))
                }
                ProjectRead::Status => {
                    let state = if scope.archived { "archived" }
                        else if !scope.checkout.is_dir() { "missing" }
                        else { "available" };
                    let (branch, head) = if state == "available" && inventory::is_checkout(&scope.checkout) {
                        let checkout = inventory::find_checkout(&scope.root, &scope.checkout)?;
                        (checkout.branch, checkout.head)
                    } else {
                        (None, None)
                    };
                    let kind = if scope.root == scope.checkout { "root" }
                        else if scope.managed { "managed_worktree" }
                        else { "linked_worktree" };
                    Ok(json!({
                        "projectId": scope.project, "threadId": scope.thread, "root": scope.root,
                        "checkoutPath": scope.checkout, "checkoutKind": kind, "state": state,
                        "detached": branch.is_none() && head.is_some(), "branch": branch, "head": head,
                        "setupState": scope.setup_state, "startFromOrigin": runtime.agent_policy.workspace_start_from_origin,
                    }))
                }
                ProjectRead::Worktrees(input) => {
                    let query = input.query.as_deref().unwrap_or_default().to_ascii_lowercase();
                    let checkouts = inventory::checkouts(&scope.root)?;
                    let entries = runtime.access(|db| {
                        db.agent_project_access(token, &scope.project, false)?;
                        checkouts.into_iter().filter_map(|entry| {
                            let key = entry.path.to_string_lossy().into_owned();
                            (key.to_ascii_lowercase().contains(&query)
                                || entry.branch.as_ref().is_some_and(|branch| branch.to_ascii_lowercase().contains(&query)))
                                .then_some((key, entry))
                        }).map(|(key, entry)| {
                            let managed = db.manages_checkout(&entry.path)?;
                            let value = worktree_details(json!(entry), &scope.root, &scope.checkout, managed, scope.is_caller_project);
                            Ok((key, value))
                        }).collect::<HostResult<Vec<_>>>()
                    })?;
                    page(&scope.project, "worktrees", InventoryPage {
                        query: input.query, cursor: input.cursor, limit: input.limit,
                    }, entries, "worktrees")
                }
                ProjectRead::Refs(input) => {
                    let (selector, namespaces): (&str, &[&str]) = match input.kind {
                        RefKind::Local => ("local_refs", &["refs/heads"]),
                        RefKind::Remote => ("remote_refs", &["refs/remotes"]),
                        RefKind::All => ("all_refs", &["refs/heads", "refs/remotes"]),
                    };
                    let query = input.query.as_deref().unwrap_or_default().to_ascii_lowercase();
                    let entries = inventory::refs(&scope.root, namespaces)?.into_iter()
                        .filter(|entry| entry.name.to_ascii_lowercase().contains(&query))
                        .map(|entry| (entry.name.clone(), json!(entry)))
                        .collect();
                    page(&scope.project, selector, InventoryPage {
                        query: input.query, cursor: input.cursor, limit: input.limit,
                    }, entries, "refs")
                }
            };
            runtime.access(|db| db.agent_project_access(token, &scope.project, false))?;
            result
        }).await.unwrap_or_else(|error| Err(Error::Worker(error.to_string())));
        self.tool_result(result)
    }
}

#[tool_router(router = workspace_tool_router, vis = "pub(super)")]
impl AgentServer {
    #[tool(
        description = "List discoverable projects and whether this run can launch there. Follow nextCursor for additional results."
    )]
    async fn project_list(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<InventoryPage>,
    ) -> CallToolResult {
        let runtime = self.0.clone();
        let result = tokio::task::spawn_blocking(move || {
            let token = bearer(&parts.headers)?;
            runtime.access(|db| db.caller(token))?;
            #[cfg(feature = "application")]
            let catalog = runtime
                .agent_project_catalog
                .as_ref()
                .map_or_else(Vec::new, |catalog| catalog.repositories());
            runtime.access(|db| {
                let (project, mut entries) = db.agent_projects(token)?;
                #[cfg(feature = "application")]
                for (root, title) in catalog {
                    let id = db.project(&root)?.id.0;
                    let repository = root.file_name().and_then(|name| name.to_str());
                    if let Some((_, entry)) = entries.iter_mut().find(|(key, _)| key == &id) {
                        entry["title"] = json!(title);
                        entry["repositoryName"] = json!(repository);
                    } else {
                        entries.push((
                            id.clone(),
                            json!({
                                "projectId": id, "title": title, "repositoryName": repository,
                                "canLaunch": false,
                            }),
                        ));
                    }
                }
                if let Some(query) = &input.query {
                    let query = query.to_ascii_lowercase();
                    entries.retain(|(id, entry)| {
                        id.to_ascii_lowercase().contains(&query)
                            || ["title", "repositoryName"].iter().any(|field| {
                                entry[field]
                                    .as_str()
                                    .is_some_and(|text| text.to_ascii_lowercase().contains(&query))
                            })
                    });
                }
                page(&project, "projects", input, entries, "projects")
            })
        })
        .await
        .unwrap_or_else(|error| Err(Error::Worker(error.to_string())));
        self.tool_result(result)
    }

    #[tool(
        description = "Read the root and Git defaults of an accessible project. Omit projectId for your project."
    )]
    async fn project_read(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<ProjectTarget>,
    ) -> CallToolResult {
        self.inspect_project(parts, ProjectRead::Project(input.project_id))
            .await
    }

    #[tool(
        description = "Read the current conversation's bound checkout, branch, HEAD, and setup state."
    )]
    async fn worktree_status(&self, Extension(parts): Extension<Parts>) -> CallToolResult {
        self.inspect_project(parts, ProjectRead::Status).await
    }

    #[tool(
        description = "List Git-registered checkouts in an accessible project, including detached worktrees."
    )]
    async fn worktree_list(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<WorktreePage>,
    ) -> CallToolResult {
        self.inspect_project(parts, ProjectRead::Worktrees(input))
            .await
    }

    #[tool(
        description = "List local and locally known remote-tracking branches in an accessible project. This does not fetch."
    )]
    async fn project_refs(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<RefPage>,
    ) -> CallToolResult {
        self.inspect_project(parts, ProjectRead::Refs(input)).await
    }

    #[tool(
        description = "Start an independent top-level conversation only when the user asks for a separate conversation. Omit projectId for your project or select an authorized destination. Select the project root, an existing worktree, or a new worktree. Reuse clientRequestId for retries. For a delegated child use delegate_task."
    )]
    async fn thread_launch(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<crate::contracts::agent_commands::LaunchThread>,
    ) -> CallToolResult {
        let runtime = self.0.clone();
        let result = tokio::task::spawn_blocking(move || {
            let token = bearer(&parts.headers)?;
            runtime.launch_agent_workspace(token, input)
        })
        .await
        .unwrap_or_else(|error| Err(Error::Worker(error.to_string())));
        self.tool_result(result)
    }
}
