//! Run-scoped agent tools on the runtime's loopback listener.
use crate::{
    Error, Result as HostResult, TaskId, ThreadId,
    contracts::agent_commands::{CreateThreads, Delegation},
    runtime::Shared,
};
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION, request::Parts},
    middleware::{self, Next},
    response::Response,
};
use rmcp::{
    ServerHandler,
    handler::server::{tool::Extension, wrapper::Parameters},
    model::CallToolResult,
    schemars::{self, JsonSchema},
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tokio::{net::TcpListener, sync::watch};

#[cfg(feature = "application")]
mod project_tools;
#[cfg(feature = "application")]
mod repository_tools;

fn bearer(headers: &HeaderMap) -> HostResult<&str> {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(Error::Forbidden)
}

async fn authenticate(
    State(runtime): State<Arc<Shared>>,
    request: Request,
    next: Next,
) -> std::result::Result<Response, StatusCode> {
    let token = bearer(request.headers()).map_err(|_| StatusCode::UNAUTHORIZED)?;
    runtime
        .access(|db| db.caller(token))
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    Ok(next.run(request).await)
}

#[derive(Clone)]
struct AgentServer(Arc<Shared>);

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ThreadView {
    #[default]
    Messages,
    Activity,
}

#[derive(Serialize, Deserialize)]
struct ThreadReadCursor {
    view: ThreadView,
    thread: ThreadId,
    history: Option<crate::HistoryCursor>,
    sequence: i64,
    activity_offset: Option<usize>,
}

fn thread_page_fits(page: &serde_json::Value) -> HostResult<bool> {
    // RMCP also puts an escaped text copy in content. Leave room for the
    // JSON-RPC envelope around the serialized tool result.
    const MAX_PAGE_BYTES: usize = 64 * 1024 - 128;
    Ok(serde_json::to_vec(&CallToolResult::structured(page.clone()))?.len() <= MAX_PAGE_BYTES)
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadRead {
    #[schemars(with = "Option<String>")]
    thread_id: Option<ThreadId>,
    #[serde(default)]
    view: ThreadView,
    cursor: Option<String>,
    #[schemars(range(min = 1, max = 100))]
    limit: Option<usize>,
    #[schemars(with = "Option<String>")]
    message_id: Option<crate::MessageId>,
    text_offset: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadSearch {
    query: String,
    #[schemars(range(min = 1, max = 50))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadWait {
    #[schemars(with = "String")]
    thread_id: ThreadId,
    #[schemars(with = "Option<String>")]
    run_id: Option<crate::RunId>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ThreadUpdateAction {
    Rename,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadUpdate {
    action: ThreadUpdateAction,
    #[schemars(with = "Option<String>")]
    thread_id: Option<ThreadId>,
    title: String,
    expected_revision: i64,
    client_request_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PeerSend {
    thread_id: String,
    message: String,
    /// Use the same key and message when retrying a delivery.
    client_request_id: String,
    #[serde(default)]
    mode: DeliveryMode,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum DeliveryMode {
    #[default]
    Auto,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DelegateTask {
    #[serde(flatten)]
    delegation: Delegation,
    #[serde(default)]
    mode: TaskMode,
    /// Maximum time in milliseconds for wait mode. Defaults to 30 seconds, capped at 45 seconds.
    timeout_ms: Option<u64>,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum TaskMode {
    #[default]
    Async,
    Wait,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TaskLookup {
    task_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadInterrupt {
    thread_id: String,
    run_id: String,
    client_request_id: String,
    reason: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TaskCancel {
    task_id: String,
    /// Reuse this key for retries on this task, including from a later run.
    client_request_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum QuestionAction {
    List,
    Read,
    Respond,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PendingRequest {
    action: QuestionAction,
    /// Omit to select the caller's thread.
    thread_id: Option<String>,
    /// Required for read and respond.
    request_id: Option<String>,
    /// Required for respond. Keys are question IDs.
    answers: Option<crate::UserAnswers>,
}

#[derive(Deserialize, JsonSchema)]
struct Search {
    query: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Notice {
    client_request_id: String,
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SecretInput {
    client_request_id: String,
    label: String,
}

impl AgentServer {
    fn request_token<'a>(
        &self,
        ctx: &'a rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<&'a str, rmcp::ErrorData> {
        ctx.extensions
            .get::<Parts>()
            .and_then(|p| bearer(&p.headers).ok())
            .ok_or_else(|| {
                rmcp::ErrorData::invalid_request(self.0.output.text.label("missing caller"), None)
            })
    }

    fn tool_result(&self, value: HostResult<impl Serialize>) -> CallToolResult {
        match value {
            Ok(value) => CallToolResult::structured(json!(value)),
            Err(error) => CallToolResult::structured_error(self.0.output.text.tool_error(&error)),
        }
    }

    fn permitted(&self, name: &str) -> bool {
        let policy = &self.0.agent_policy;
        policy
            .allowed_tools
            .as_ref()
            .is_none_or(|names| names.contains(name))
            && (name != "request_secret" || policy.secret_ttl_seconds.is_some_and(|n| n > 0))
    }
    fn deferred(&self) -> bool {
        self.0.agent_policy.defer_tools && self.permitted("tool_search")
    }

    fn visible(&self, token: &str, name: &str) -> HostResult<bool> {
        if !self.permitted(name) {
            return Ok(false);
        }
        if !self.deferred()
            || matches!(
                name,
                "tool_search" | "orchestrator_capabilities" | "delegate_task" | "task_status"
            )
        {
            return Ok(true);
        }
        self.0.access(|db| db.discovered(token, name, false))
    }
}
#[tool_router]
impl AgentServer {
    #[tool(
        description = "List eligible orchestration tools for this caller. Search for a tool to load its schema."
    )]
    fn orchestrator_capabilities(&self) -> CallToolResult {
        let names: Vec<_> = self
            .0
            .tool_catalog
            .iter()
            .filter(|(key, _)| self.permitted(key))
            .map(|(_, tool)| &tool.name)
            .collect();
        self.tool_result(Ok(json!({"tools":names,"deferred":self.deferred()})))
    }
    #[tool(
        description = "Discover matching tools by name and expose their schemas to the current run."
    )]
    fn tool_search(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<Search>,
    ) -> CallToolResult {
        self.tool_result(bearer(&parts.headers).and_then(|token| {
            let query = input.query.trim().to_lowercase();
            if query.is_empty() {
                return Err(Error::Invalid("expected a tool name or keyword".into()));
            }
            let mut tools = Vec::new();
            for (key, tool) in &self.0.tool_catalog {
                if self.permitted(key) && tool.name.to_ascii_lowercase().contains(&query) {
                    self.0.access(|db| db.discovered(token, key, true))?;
                    tools.push(tool.clone());
                }
            }
            Ok(json!({"tools":tools}))
        }))
    }
    #[tool(description = "Deliver an interim message to the host user in your own thread.")]
    fn send_to_user(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<Notice>,
    ) -> CallToolResult {
        self.tool_result(bearer(&parts.headers).and_then(|token| {
            self.0.schedule(|db| {
                db.notify_user(token, &input.client_request_id, &input.text)?;
                Ok((json!({"delivered":true}), []))
            })
        }))
    }
    #[tool(
        description = "Ask the host user for a secret. Poll with the same key and label for the decision and a one-use project reference."
    )]
    fn request_secret(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<SecretInput>,
    ) -> CallToolResult {
        self.tool_result(bearer(&parts.headers).and_then(|token| {
            self.0.access(|db| {
                let ttl = self
                    .0
                    .agent_policy
                    .secret_ttl_seconds
                    .ok_or(Error::Forbidden)?;
                db.request_secret(token, &input.client_request_id, &input.label, ttl)
            })
        }))
    }
    #[tool(
        description = "List, read or answer pending user questions. Omit threadId for your own thread. Use the question IDs from read as keys in answers. Provider permissions require a human responder."
    )]
    async fn pending_request(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<PendingRequest>,
    ) -> CallToolResult {
        let result: HostResult<_> = async {
            let token = bearer(&parts.headers)?;
            let target = input.thread_id.map(ThreadId);
            let request_id = || {
                input
                    .request_id
                    .map(crate::RequestId)
                    .ok_or_else(|| Error::Invalid("requestId is required".into()))
            };
            match input.action {
                QuestionAction::List => self.0.access(|db| {
                    let (thread, _) = db.question_target(token, target.as_ref())?;
                    let ids: Vec<_> = db
                        .open_questions(&thread)?
                        .into_iter()
                        .map(|q| q.id)
                        .collect();
                    Ok(json!({"requestIds": ids}))
                }),
                QuestionAction::Read => self.0.access(|db| {
                    let (thread, _) = db.question_target(token, target.as_ref())?;
                    let (request, _) = db.question(&thread, &request_id()?, None)?;
                    Ok(json!({"requestId": request.id, "questions": request.questions}))
                }),
                QuestionAction::Respond => {
                    let id = request_id()?;
                    let answers = input
                        .answers
                        .ok_or_else(|| Error::Invalid("answers are required".into()))?;
                    self.0
                        .answer_as_agent(token, target.as_ref(), &id, answers)
                        .await?;
                    Ok(json!({"requestId": id}))
                }
            }
        }
        .await;
        self.tool_result(result)
    }

    #[tool(
        description = "Delegate a task to a new child thread. For each new round of a delegated review, call delegate_task with a fresh clientRequestId and include the original brief, prior findings and fixes to verify. Reuse the key for retries of the same round. Default isolation shared uses your current checkout. Use worktree to start a separate Git checkout at your current commit. Default async completion wakes you when idle. With mode wait, return on completion, a human approval request or timeout."
    )]
    async fn delegate_task(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<DelegateTask>,
    ) -> CallToolResult {
        let result: HostResult<_> = async {
            let token = bearer(&parts.headers)?;
            // Waiting is a property of this call. A retry may observe the same
            // child with a different timeout or return immediately.
            let task = self.0.delegate(token, input.delegation)?;
            match input.mode {
                TaskMode::Async => Ok(json!(task)),
                TaskMode::Wait => {
                    let limit = std::time::Duration::from_millis(
                        input.timeout_ms.unwrap_or(30_000).clamp(1, 45_000),
                    );
                    Ok(json!(
                        self.0.wait_for_task(token, &task.task_id, limit).await?
                    ))
                }
            }
        }
        .await;
        self.tool_result(result)
    }

    #[tool(
        description = "Read your delegated task. Reading a terminal result acknowledges it and suppresses a pending wake."
    )]
    fn task_status(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<TaskLookup>,
    ) -> CallToolResult {
        self.tool_result(
            bearer(&parts.headers)
                .and_then(|token| self.0.task_status(token, &TaskId(input.task_id))),
        )
    }

    #[tool(
        description = "Stop current and queued work in your delegated child's subtree. A settled task keeps its result. Reuse clientRequestId to retry the same stop."
    )]
    fn task_cancel(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<TaskCancel>,
    ) -> CallToolResult {
        self.tool_result(bearer(&parts.headers).and_then(|token| {
            self.0.cancel_task(
                token,
                &TaskId(input.task_id),
                input.client_request_id.as_deref(),
            )
        }))
    }

    #[tool(
        description = "Interrupt one starting or running turn in your project. Specify its threadId and runId. Queued turns can proceed. Reuse clientRequestId for retries. A settled run returns its terminal status."
    )]
    fn thread_interrupt(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<ThreadInterrupt>,
    ) -> CallToolResult {
        self.tool_result(bearer(&parts.headers).and_then(|token| {
            let thread = ThreadId(input.thread_id);
            let run = crate::RunId(input.run_id);
            let terminal = self.0.interrupt_run(
                token,
                &thread,
                &run,
                &input.client_request_id,
                input.reason.as_deref(),
            )?;
            let status = terminal.map_or_else(|| json!("interrupt_requested"), |s| json!(s));
            Ok(json!({"threadId": thread, "runId": run, "status": status}))
        }))
    }

    #[tool(
        description = "Create 1 to 20 independent conversations in your project and checkout. Returns their thread IDs and initial run IDs in input order. Reuse clientRequestId with the same ordered entries to retry or to add a first prompt to an idle peer."
    )]
    fn create_threads(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<CreateThreads>,
    ) -> CallToolResult {
        self.tool_result(bearer(&parts.headers).and_then(|token| {
            let threads = self.0.create_threads(token, input)?;
            Ok(json!({ "threads": threads }))
        }))
    }

    #[tool(
        description = "Read messages or activity in this conversation, a project peer, an authorized launched thread, or a delegated child you own. Use nextCursor for older history. Read a message body with messageId and continue with nextTextOffset."
    )]
    fn thread_read(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<ThreadRead>,
    ) -> CallToolResult {
        self.tool_result(self.0.access(|db| {
            let (thread, _) =
                db.conversation_tool_target(bearer(&parts.headers)?, input.thread_id.as_ref())?;
            let title = db.thread_title(&thread)?;
            let latest = db.latest_conversation_run(&thread)?;
            let title_truncated = title.name.len() > 4096;
            let display_title = if title_truncated {
                crate::output::short_title(&title.name)
            } else {
                title.name
            };
            let mut result = json!({
                "threadId": thread, "title": display_title, "titleRevision": title.revision,
                "titleTruncated": title_truncated,
                "latestRun": latest.map(|run| json!({"runId": run.id, "status": run.status})),
            });
            if let Some(message) = input.message_id {
                if input.cursor.is_some()
                    || input.limit.is_some()
                    || input.view != ThreadView::Messages
                {
                    return Err(Error::Invalid(
                        "messageId cannot be used with paging or activity".into(),
                    ));
                }
                let text = db.read_message_body(&thread, &message)?;
                let start = input.text_offset.unwrap_or_default();
                if !text.is_char_boundary(start) {
                    return Err(Error::Invalid(
                        "textOffset is outside the message or splits a character".into(),
                    ));
                }
                let mut end =
                    text.floor_char_boundary(start.saturating_add(8 * 1024).min(text.len()));
                result["messageId"] = json!(message);
                loop {
                    result["text"] = json!(&text[start..end]);
                    result["nextTextOffset"] = json!((end < text.len()).then_some(end));
                    if thread_page_fits(&result)? {
                        return Ok::<_, Error>(result);
                    }
                    let smaller = text.floor_char_boundary(start + (end - start) / 2);
                    if smaller == start {
                        return Err(Error::Invalid(
                            "message metadata exceeds the response limit".into(),
                        ));
                    }
                    end = smaller;
                }
            }
            if input.text_offset.is_some() {
                return Err(Error::Invalid("textOffset requires messageId".into()));
            }
            let cursor: Option<ThreadReadCursor> = input
                .cursor
                .as_ref()
                .map(|cursor| {
                    serde_json::from_str(cursor)
                        .map_err(|_| Error::Invalid("invalid history cursor".into()))
                })
                .transpose()?;
            if cursor
                .as_ref()
                .is_some_and(|cursor| cursor.view != input.view || cursor.thread != thread)
            {
                return Err(Error::Invalid(
                    "cursor belongs to a different thread or view".into(),
                ));
            }
            let before = cursor.as_ref().and_then(|cursor| cursor.history.as_ref());
            let activity_offset = cursor.as_ref().and_then(|cursor| cursor.activity_offset);
            let offset = activity_offset.unwrap_or_default();
            if activity_offset.is_some() && input.view != ThreadView::Activity {
                return Err(Error::Invalid(
                    "activity cursor requires the activity view".into(),
                ));
            }
            let mut limit = if activity_offset.is_some() {
                1
            } else {
                input.limit.unwrap_or(20).clamp(1, 100)
            };
            loop {
                let mut history = db.history(&thread, before, "", limit)?;
                if cursor
                    .as_ref()
                    .is_some_and(|cursor| cursor.sequence != history.sequence)
                {
                    return Err(Error::HistoryChanged);
                }
                history.messages.reverse();
                let activity = if input.view == ThreadView::Activity {
                    Some(db.conversation_page_activity(&thread, &history.messages)?)
                } else {
                    None
                };
                for message in &mut history.messages {
                    if let Some(files) = &message.files {
                        message.message.text.clone_from(&files.caption);
                        message.truncated = files.truncated;
                    }
                }
                let older = history
                    .older
                    .as_ref()
                    .map(|history| {
                        serde_json::to_string(&ThreadReadCursor {
                            view: input.view,
                            thread: thread.clone(),
                            history: Some(history.clone()),
                            sequence: history.sequence,
                            activity_offset: None,
                        })
                    })
                    .transpose()?;
                result["nextCursor"] = json!(older);
                result["messages"] = json!(history.messages);
                if activity_offset.is_none() {
                    if let Some(activity) = &activity {
                        result["activity"] = json!(activity);
                    }
                    if thread_page_fits(&result)? {
                        return Ok(result);
                    }
                }
                if limit > 1 {
                    limit /= 2;
                    continue;
                }
                // A one-message page can still exceed the budget because its
                // run has many activity items. Continue that run before
                // advancing to the preceding message.
                if activity_offset.is_some() {
                    result["messages"] = json!([]);
                } else if let Some(message) = history.messages.first_mut() {
                    message
                        .message
                        .text
                        .truncate(message.message.text.floor_char_boundary(1024));
                    if let Some(files) = &mut message.files {
                        files
                            .caption
                            .truncate(files.caption.floor_char_boundary(1024));
                        files.truncated = true;
                    }
                    message.truncated = true;
                    result["messages"] = json!(history.messages);
                }
                if let Some(mut run) = activity.and_then(|runs| runs.into_iter().next()) {
                    if activity_offset.is_some() && offset >= run.items.len() {
                        return Err(Error::Invalid("unknown activity cursor".into()));
                    }
                    let items = std::mem::take(&mut run.items);
                    let mut end = items.len();
                    loop {
                        run.items = items[offset..end].to_vec();
                        result["activity"] = json!([run]);
                        result["nextCursor"] = if end < items.len() {
                            json!(serde_json::to_string(&ThreadReadCursor {
                                view: input.view,
                                thread: thread.clone(),
                                history: before.cloned(),
                                sequence: history.sequence,
                                activity_offset: Some(end),
                            })?)
                        } else {
                            json!(older)
                        };
                        if thread_page_fits(&result)? {
                            return Ok(result);
                        }
                        if end == offset || (activity_offset.is_some() && end == offset + 1) {
                            break;
                        }
                        end = offset + (end - offset) / 2;
                    }
                } else if activity_offset.is_none() && thread_page_fits(&result)? {
                    return Ok(result);
                }
                return Err(Error::Invalid(
                    "history metadata exceeds the response limit".into(),
                ));
            }
        }))
    }

    #[tool(
        description = "Find top-level conversations by title or saved message text in your project."
    )]
    fn thread_search(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<ThreadSearch>,
    ) -> CallToolResult {
        self.tool_result(self.0.access(|db| {
            let query = &input.query;
            if query.trim().is_empty() {
                return Err(Error::Invalid(
                    "query must contain a non-whitespace character".into(),
                ));
            }
            let matches = db.search_conversations(
                bearer(&parts.headers)?,
                query,
                input.limit.unwrap_or(20).clamp(1, 50),
            )?;
            Ok(json!({"matches": matches}))
        }))
    }

    #[tool(
        description = "Wait for a run in a project conversation, an authorized launched thread, or a delegated child you own. Omit runId to observe the latest run. Returns when the run finishes, needs human input, or times out."
    )]
    async fn thread_wait(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<ThreadWait>,
    ) -> CallToolResult {
        let result = async {
            let token = bearer(&parts.headers)?;
            let thread = input.thread_id;
            let mut changed = self.0.subscribe_changes();
            let timeout = std::time::Duration::from_millis(input.timeout_ms.unwrap_or(30_000).min(45_000));
            let deadline = tokio::time::Instant::now() + timeout;
            let mut run_id = input.run_id;
            loop {
                let (run, needs_input) = self.0.access(|db| {
                    let (_, caller_run) = db.conversation_tool_target(token, Some(&thread))?;
                    let run = match &run_id {
                        Some(id) => Some(db.find_run(&thread, id)?),
                        None => db.latest_conversation_run(&thread)?,
                    };
                    let Some(run) = run else { return Ok((None, false)); };
                    if run.id == caller_run {
                        return Err(Error::Invalid("cannot wait on the calling run".into()));
                    }
                    let needs_input = !run.status.terminal()
                        && db.conversation_run_needs_input(&run.id)?;
                    Ok((Some(run), needs_input))
                })?;
                let Some(run) = run else {
                    return Ok(json!({"threadId": thread, "outcome": "idle", "runId": null, "status": null}));
                };
                let outcome = if run.status.terminal() {
                    Some("terminal")
                } else if needs_input {
                    Some("needs_input")
                } else if tokio::time::Instant::now() >= deadline {
                    Some("timed_out")
                } else {
                    None
                };
                if let Some(outcome) = outcome {
                    return Ok(json!({
                        "threadId": thread, "runId": run.id, "status": run.status, "outcome": outcome,
                    }));
                }
                run_id = Some(run.id);
                if let Ok(change) = tokio::time::timeout_at(deadline, changed.changed()).await {
                    change.map_err(|_| Error::Closed)?;
                }
            }
        }.await;
        self.tool_result(result)
    }

    #[tool(
        description = "Rename your current top-level conversation. Read its titleRevision first and reuse clientRequestId when retrying."
    )]
    fn thread_update(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<ThreadUpdate>,
    ) -> CallToolResult {
        let ThreadUpdateAction::Rename = input.action;
        let result = self.0.access(|db| {
            db.rename_conversation(
                bearer(&parts.headers)?,
                input.thread_id.as_ref(),
                input.title.trim(),
                input.expected_revision,
                &input.client_request_id,
            )
        });
        self.tool_result(result.map(|(title, changed)| {
            if changed {
                self.0.notify_changed();
            }
            json!({"threadId": title.thread, "title": title.name, "titleRevision": title.revision})
        }))
    }

    #[tool(description = "List other Huggler threads in your project and their addresses.")]
    fn thread_list(&self, Extension(parts): Extension<Parts>) -> CallToolResult {
        self.tool_result(
            self.0
                .access(|db| Ok(json!({"threads":db.peers(bearer(&parts.headers)?)?}))),
        )
    }

    #[tool(
        description = "Send a message to an existing Huggler thread, including a reply to the independent peer identified in a message's origin. An idle recipient starts a run. A busy recipient queues it. For a follow-up addressed to a specific delegated child after its task settles, sending returns a new taskId. Reuse clientRequestId for an identical retry."
    )]
    fn thread_send(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(input): Parameters<PeerSend>,
    ) -> CallToolResult {
        let DeliveryMode::Auto = input.mode;
        self.tool_result(bearer(&parts.headers).and_then(|token| {
            self.0.send_peer(
                token,
                ThreadId(input.thread_id),
                &input.client_request_id,
                &input.message,
            )
        }))
    }
}

/// Build the wire catalog once. Policy and stored discoveries use the original key.
pub(crate) type ToolCatalog = Vec<(String, rmcp::model::Tool)>;

pub(crate) fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

impl AgentServer {
    fn all_tools() -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        let tools = Self::tool_router();
        #[cfg(feature = "application")]
        let tools = tools + Self::workspace_tool_router() + Self::repository_tool_router();
        tools
    }
}

pub(crate) fn catalog(output: &crate::AgentOutput) -> HostResult<ToolCatalog> {
    if !valid_name(&output.name) {
        return Err(Error::Invalid("invalid agent server name".into()));
    }
    let router = AgentServer::all_tools();
    for key in output.tools.keys() {
        if router.get(key).is_none() {
            return Err(Error::Invalid(format!("unknown orchestration tool {key}")));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut catalog = Vec::new();
    for mut tool in router.list_all() {
        let key = tool.name.to_string();
        let name = output.tool_name(&key);
        if !valid_name(name) || !seen.insert(name.to_owned()) {
            return Err(Error::Invalid(format!(
                "invalid or duplicate agent tool name {name}"
            )));
        }
        tool.name = name.to_owned().into();
        let custom = output.tools.get(&key);
        if let Some(title) = custom.and_then(|t| t.title.as_ref()) {
            tool.title = Some(title.clone());
        }
        tool.description = match custom.and_then(|t| t.description.as_ref()) {
            Some(text) => Some(text.clone().into()),
            None => tool.description.map(|text| {
                if key == "delegate_task" {
                    text.replace("delegate_task", name).into()
                } else {
                    text.replace("Huggler", &output.title).into()
                }
            }),
        };
        schema_labels(Arc::make_mut(&mut tool.input_schema), &*output.text);
        catalog.push((key, tool));
    }
    Ok(catalog)
}

// Only visit schema nodes. Property names and enum values are wire data.
fn schema_labels(schema: &mut rmcp::model::JsonObject, text: &dyn crate::AgentText) {
    use serde_json::Value;
    for (key, value) in schema {
        match (key.as_str(), value) {
            ("title" | "description", Value::String(label)) => *label = text.label(label),
            ("properties" | "$defs", Value::Object(nodes)) => {
                for node in nodes.values_mut().filter_map(Value::as_object_mut) {
                    schema_labels(node, text);
                }
            }
            ("items" | "additionalProperties", Value::Object(node)) => schema_labels(node, text),
            ("oneOf" | "anyOf" | "allOf", Value::Array(nodes)) => {
                for node in nodes.iter_mut().filter_map(Value::as_object_mut) {
                    schema_labels(node, text);
                }
            }
            _ => {}
        }
    }
}

#[tool_handler]
impl ServerHandler for AgentServer {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
        let output = &self.0.output;
        let mut config = ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new(&output.name, &output.version).with_title(&output.title),
            );
        if let Some(instructions) = &output.instructions {
            config = config.with_instructions(instructions.clone());
        }
        config
    }

    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.0
            .tool_catalog
            .iter()
            .find(|(key, tool)| self.permitted(key) && tool.name == name)
            .map(|(_, tool)| tool.clone())
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        let token = self.request_token(&context)?;
        let mut tools = Vec::new();
        for (key, tool) in &self.0.tool_catalog {
            if self.visible(token, key).unwrap_or(false) {
                tools.push(tool.clone());
            }
        }
        Ok(rmcp::model::ListToolsResult::with_all_items(tools))
    }
    async fn call_tool(
        &self,
        mut request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let token = self.request_token(&context)?;
        let entry = self
            .0
            .tool_catalog
            .iter()
            .find(|(_, tool)| tool.name == request.name);
        let Some((key, _)) = entry.filter(|(key, _)| self.visible(token, key).unwrap_or(false))
        else {
            return Ok(self
                .tool_result(HostResult::<()>::Err(Error::Forbidden))
                .into());
        };
        request.name = key.clone().into();
        Self::all_tools()
            .call(rmcp::handler::server::tool::ToolCallContext::new(
                self, request, context,
            ))
            .await
    }
}

pub(crate) async fn serve(
    listener: TcpListener,
    runtime: Arc<Shared>,
    mut stop: watch::Receiver<bool>,
) {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .enforce_origin_validation();
    let cancel = config.cancellation_token.clone();
    let server = AgentServer(runtime.clone());
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let router = Router::new()
        .route_service("/mcp", service)
        .layer(middleware::from_fn_with_state(runtime, authenticate));
    let _ = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = stop.wait_for(|closed| *closed).await;
            cancel.cancel();
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegation_schema_and_parser_expose_the_same_flat_command() {
        let schema = serde_json::to_value(schemars::schema_for!(DelegateTask)).unwrap();
        let properties = schema["properties"].as_object().unwrap();
        for field in [
            "task",
            "clientRequestId",
            "target",
            "title",
            "role",
            "isolation",
            "mode",
            "timeoutMs",
        ] {
            assert!(properties.contains_key(field), "missing {field}");
        }
        assert_eq!(schema["additionalProperties"], false);
        let mut args =
            json!({"task":"review", "clientRequestId":"key", "mode":"wait", "timeoutMs":100});
        assert!(serde_json::from_value::<DelegateTask>(args.clone()).is_ok());
        args["typo"] = json!(true);
        assert!(serde_json::from_value::<DelegateTask>(args).is_err());
    }
}
