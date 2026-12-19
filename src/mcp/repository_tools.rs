use super::*;
use crate::{
    GitCommit, ProjectId, RepositoryBindingId,
    repository::{
        Binding, Driver, RepositoryClient,
        agent_reads::{IssueNumber, IssueState, PullRequests},
        github::PullRequestNumber,
    },
};
use serde_json::Value;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PullRequestRead {
    #[schemars(with = "Option<String>")]
    project_id: Option<ProjectId>,
    #[schemars(with = "Option<String>")]
    binding_id: Option<RepositoryBindingId>,
    number: PullRequestNumber,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IssueRead {
    #[schemars(with = "Option<String>")]
    project_id: Option<ProjectId>,
    #[schemars(with = "Option<String>")]
    binding_id: Option<RepositoryBindingId>,
    number: IssueNumber,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IssueList {
    #[serde(flatten)]
    page: RepositoryPage,
    #[serde(default)]
    state: IssueState,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PullRequestList {
    #[serde(flatten)]
    page: RepositoryPage,
    #[serde(flatten)]
    filters: PullRequests,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Checks {
    #[serde(flatten)]
    page: RepositoryPage,
    number: PullRequestNumber,
    #[schemars(with = "Option<String>")]
    expected_head_commit: Option<GitCommit>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct RepositoryPage {
    #[schemars(with = "Option<String>")]
    project_id: Option<ProjectId>,
    #[schemars(with = "Option<String>")]
    binding_id: Option<RepositoryBindingId>,
    cursor: Option<String>,
    #[schemars(range(min = 1, max = 50))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RepositoryTarget {
    #[schemars(with = "Option<String>")]
    project_id: Option<ProjectId>,
}

#[derive(Deserialize, Serialize)]
struct RepositoryCursor {
    binding: RepositoryBindingId,
    query: Value,
    page: u32,
    limit: usize,
    head: Option<GitCommit>,
}

impl RepositoryCursor {
    fn resolve(
        input: RepositoryPage,
        binding: RepositoryBindingId,
        query: Value,
        head: Option<GitCommit>,
    ) -> HostResult<Self> {
        if let Some(cursor) = input.cursor {
            let cursor: Self = serde_json::from_str(&cursor)
                .map_err(|_| Error::Invalid("invalid repository cursor".into()))?;
            if cursor.binding != binding
                || cursor.query != query
                || !(1..=50).contains(&cursor.limit)
                || cursor.page < 2
                || cursor.page == u32::MAX
                || input.limit.is_some_and(|limit| limit != cursor.limit)
            {
                return Err(Error::Invalid(
                    "cursor belongs to a different repository query".into(),
                ));
            }
            if cursor.head != head
                && let Some(head) = head
            {
                return Err(Error::RepositoryHeadChanged(head));
            }
            Ok(cursor)
        } else {
            Ok(Self {
                binding,
                query,
                head,
                page: 1,
                limit: input.limit.unwrap_or(20).clamp(1, 50),
            })
        }
    }

    fn result(mut self, label: &str, items: Vec<Value>, next: bool) -> HostResult<Value> {
        self.page += 1;
        let next = next.then(|| serde_json::to_string(&self)).transpose()?;
        Ok(json!({"bindingId": self.binding, label: items, "nextCursor": next}))
    }
}

fn repository_project(
    db: &crate::store::Database,
    token: &str,
    target: Option<&ProjectId>,
) -> HostResult<ProjectId> {
    if let Some(project) = target {
        db.agent_project_access(token, project, false)?;
        Ok(project.clone())
    } else {
        let (_, _, project) = db.caller(token)?;
        Ok(project)
    }
}

fn project_bindings(
    db: &crate::store::Database,
    token: &str,
    project: &ProjectId,
) -> HostResult<Vec<Binding>> {
    let scope = db.agent_project_access(token, project, false)?;
    match scope.and_then(|access| access.repository_bindings) {
        Some(ids) => ids
            .iter()
            .map(|id| db.repository_binding(project, id))
            .collect(),
        None => db.repository_bindings(project),
    }
}

fn authorized_binding(
    db: &crate::store::Database,
    token: &str,
    project: &ProjectId,
    id: &RepositoryBindingId,
) -> HostResult<Binding> {
    let scope = db.agent_project_access(token, project, false)?;
    if scope
        .and_then(|access| access.repository_bindings)
        .is_some_and(|ids| !ids.contains(id))
    {
        return Err(Error::Forbidden);
    }
    db.repository_binding(project, id)
}

impl AgentServer {
    async fn github_binding(
        &self,
        token: &str,
        target: Option<&ProjectId>,
        requested: Option<&RepositoryBindingId>,
    ) -> HostResult<Binding> {
        let (project, bindings) = self.0.access(|db| {
            let project = repository_project(db, token, target)?;
            let bindings = if let Some(requested) = requested {
                vec![authorized_binding(db, token, &project, requested)?]
            } else {
                project_bindings(db, token, &project)?
            };
            Ok((project, bindings))
        })?;
        match bindings.as_slice() {
            [] => Err(Error::NotFound("project repository binding".into())),
            [binding] => Ok(binding.clone()),
            _ => {
                let preferred = self.github_default_binding(project).await?;
                if let Some(binding) = bindings
                    .iter()
                    .find(|binding| Some(&binding.id) == preferred.as_ref())
                {
                    return Ok(binding.clone());
                }
                let mut github = bindings
                    .into_iter()
                    .filter(|binding| binding.driver == Driver::GitHub);
                let first = github.next().ok_or_else(|| {
                    Error::Unsupported("agent repository reads require GitHub".into())
                })?;
                if github.next().is_none() {
                    return Ok(first);
                }
                Err(Error::Invalid(
                    "multiple repository bindings; use repository_list and supply bindingId".into(),
                ))
            }
        }
    }

    async fn github_default_binding(
        &self,
        project: ProjectId,
    ) -> HostResult<Option<RepositoryBindingId>> {
        let access = self.0.agent_repository_access.clone();
        tokio::task::spawn_blocking(move || {
            access.and_then(|access| access.default_binding(&project))
        })
        .await
        .map_err(|error| Error::Worker(error.to_string()))
    }

    async fn github_client(&self, token: &str, binding: &Binding) -> HostResult<RepositoryClient> {
        if binding.driver != Driver::GitHub {
            return Err(Error::Unsupported(
                "agent repository reads require GitHub".into(),
            ));
        }
        self.0
            .access(|db| authorized_binding(db, token, &binding.project, &binding.id))?;
        let access = self
            .0
            .agent_repository_access
            .clone()
            .ok_or(Error::LoginRequired)?;
        let credential_binding = binding.clone();
        let name = self.0.output.name.clone();
        let result = tokio::task::spawn_blocking(move || {
            let credential =
                access
                    .authorization(&credential_binding)
                    .map_err(|error| match error {
                        Error::LoginRequired | Error::Forbidden => error,
                        _ => Error::Integration(
                            "host could not resolve repository credentials".into(),
                        ),
                    })?;
            RepositoryClient::new(credential_binding, credential.as_deref(), &name)
        })
        .await
        .map_err(|error| Error::Worker(error.to_string()))?;
        self.0
            .access(|db| authorized_binding(db, token, &binding.project, &binding.id))?;
        result
    }

    fn repository_result(
        &self,
        token: &str,
        project: Option<&ProjectId>,
        result: HostResult<Value>,
    ) -> CallToolResult {
        self.tool_result(
            self.0
                .access(|db| {
                    let project = repository_project(db, token, project)?;
                    if let Some(id) = result
                        .as_ref()
                        .ok()
                        .and_then(|value| value["bindingId"].as_str())
                    {
                        authorized_binding(
                            db,
                            token,
                            &project,
                            &RepositoryBindingId(id.to_owned()),
                        )?;
                    }
                    Ok(())
                })
                .and(result),
        )
    }

    async fn read_checks(&self, token: &str, input: Checks) -> HostResult<Value> {
        let binding = self
            .github_binding(
                token,
                input.page.project_id.as_ref(),
                input.page.binding_id.as_ref(),
            )
            .await?;
        let client = self.github_client(token, &binding).await?;
        let pull = client.read_agent_pull_request(&input.number).await?;
        let unavailable = |reason: &str| {
            json!({
                "bindingId": binding.id, "number": input.number, "headCommit": pull.head,
                "headRepository": pull.head_repository, "availability": "unavailable",
                "reason": reason, "checks": [], "nextCursor": null,
            })
        };
        let Some(head) = &pull.head else {
            return Ok(unavailable("missing_head_commit"));
        };
        if let Some(expected) = &input.expected_head_commit
            && GitCommit::parse(&expected.0)? != *head
        {
            return Err(Error::RepositoryHeadChanged(head.clone()));
        }
        let cursor = RepositoryCursor::resolve(
            input.page,
            binding.id.clone(),
            json!(["pull_request_checks", input.number, pull.head_repository]),
            Some(head.clone()),
        )?;
        let Some(repository) = &pull.head_repository else {
            return Ok(unavailable("missing_head_repository"));
        };
        let client = if repository.eq_ignore_ascii_case(&binding.repository) {
            client
        } else {
            let fork = self.0.access(|db| {
                Ok(project_bindings(db, token, &binding.project)?
                    .into_iter()
                    .find(|candidate| {
                        candidate.driver == Driver::GitHub
                            && candidate.origin == binding.origin
                            && candidate.repository.eq_ignore_ascii_case(repository)
                    }))
            })?;
            let Some(fork) = fork else {
                return Ok(unavailable("fork_binding_required"));
            };
            match self.github_client(token, &fork).await {
                Ok(client) => client,
                Err(Error::LoginRequired | Error::Forbidden) => {
                    return Ok(unavailable("fork_access_unavailable"));
                }
                Err(error) => return Err(error),
            }
        };
        let (checks, next) = match client
            .list_agent_checks(head, cursor.page, cursor.limit)
            .await
        {
            Ok(page) => page,
            Err(Error::Forbidden | Error::NotFound(_) | Error::LoginRequired) => {
                return Ok(unavailable("checks_access_unavailable"));
            }
            Err(error) => return Err(error),
        };
        let mut result = cursor.result("checks", checks, next)?;
        result["headCommit"] = json!(head);
        result["number"] = json!(input.number);
        result["headRepository"] = json!(repository);
        result["availability"] = json!("available");
        Ok(result)
    }
}

#[tool_router(router = repository_tool_router, vis = "pub(super)")]
impl AgentServer {
    #[tool(
        description = "List repository bindings in an accessible project. Omit projectId for the caller's project."
    )]
    fn repository_list(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<RepositoryTarget>,
    ) -> CallToolResult {
        self.tool_result(self.0.access(|db| {
            let token = bearer(&parts.headers)?;
            let project = repository_project(db, token, input.project_id.as_ref())?;
            let repositories: Vec<_> = project_bindings(db, token, &project)?.into_iter().map(|binding| {
                json!({"bindingId": binding.id, "driver": binding.driver, "repository": binding.repository})
            }).collect();
            Ok(json!({"repositories": repositories}))
        }))
    }

    #[tool(
        description = "Read a GitHub pull request by its exact number, including its head commit."
    )]
    async fn pull_request_read(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<PullRequestRead>,
    ) -> CallToolResult {
        let token = match bearer(&parts.headers) {
            Ok(token) => token,
            Err(error) => return self.tool_result(Err::<Value, _>(error)),
        };
        let result = async {
            let binding = self
                .github_binding(token, input.project_id.as_ref(), input.binding_id.as_ref())
                .await?;
            let client = self.github_client(token, &binding).await?;
            let item = client.read_agent_pull_request(&input.number).await?.data;
            Ok(json!({"bindingId": binding.id, "pullRequest": item}))
        }
        .await;
        self.repository_result(token, input.project_id.as_ref(), result)
    }

    #[tool(
        description = "List GitHub pull requests, optionally filtered by state, branch and fork owner. Continue with nextCursor."
    )]
    async fn pull_request_list(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<PullRequestList>,
    ) -> CallToolResult {
        let token = match bearer(&parts.headers) {
            Ok(token) => token,
            Err(error) => return self.tool_result(Err::<Value, _>(error)),
        };
        let project = input.page.project_id.clone();
        let result = async {
            let binding = self
                .github_binding(
                    token,
                    input.page.project_id.as_ref(),
                    input.page.binding_id.as_ref(),
                )
                .await?;
            let cursor = RepositoryCursor::resolve(
                input.page,
                binding.id.clone(),
                json!(["pull_request_list", input.filters]),
                None,
            )?;
            let client = self.github_client(token, &binding).await?;
            let (items, next) = client
                .list_agent_pull_requests(&input.filters, cursor.page, cursor.limit)
                .await?;
            cursor.result("pullRequests", items, next)
        }
        .await;
        self.repository_result(token, project.as_ref(), result)
    }

    #[tool(
        description = "Read GitHub check runs for the exact head commit of a pull request. Continue with nextCursor."
    )]
    async fn pull_request_checks(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<Checks>,
    ) -> CallToolResult {
        let token = match bearer(&parts.headers) {
            Ok(token) => token,
            Err(error) => return self.tool_result(Err::<Value, _>(error)),
        };
        let project = input.page.project_id.clone();
        let result = self.read_checks(token, input).await;
        self.repository_result(token, project.as_ref(), result)
    }

    #[tool(description = "Read a GitHub issue by its exact number.")]
    async fn issue_read(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<IssueRead>,
    ) -> CallToolResult {
        let token = match bearer(&parts.headers) {
            Ok(token) => token,
            Err(error) => return self.tool_result(Err::<Value, _>(error)),
        };
        let result = async {
            let binding = self
                .github_binding(token, input.project_id.as_ref(), input.binding_id.as_ref())
                .await?;
            let client = self.github_client(token, &binding).await?;
            let item = client.read_agent_issue(&input.number).await?;
            Ok(json!({"bindingId": binding.id, "issue": item}))
        }
        .await;
        self.repository_result(token, input.project_id.as_ref(), result)
    }

    #[tool(
        description = "List GitHub issues by state. Continue with nextCursor even if a page is empty."
    )]
    async fn issue_list(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<IssueList>,
    ) -> CallToolResult {
        let token = match bearer(&parts.headers) {
            Ok(token) => token,
            Err(error) => return self.tool_result(Err::<Value, _>(error)),
        };
        let project = input.page.project_id.clone();
        let result = async {
            let binding = self
                .github_binding(
                    token,
                    input.page.project_id.as_ref(),
                    input.page.binding_id.as_ref(),
                )
                .await?;
            let cursor = RepositoryCursor::resolve(
                input.page,
                binding.id.clone(),
                json!(["issue_list", input.state]),
                None,
            )?;
            let client = self.github_client(token, &binding).await?;
            let (items, next) = client
                .list_agent_issues(input.state, cursor.page, cursor.limit)
                .await?;
            cursor.result("issues", items, next)
        }
        .await;
        self.repository_result(token, project.as_ref(), result)
    }
}
