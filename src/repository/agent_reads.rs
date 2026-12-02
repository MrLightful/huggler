//! Read-only GitHub projections for the caller-scoped MCP surface.
use super::{Driver, RepositoryClient, github::PullRequestNumber, malformed};
use crate::{Error, GitCommit, Result};
use reqwest::Method;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

macro_rules! repository_id {
    ($name:ident, $inner:ty) => {
        #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
        #[serde(transparent)]
        pub(crate) struct $name(pub $inner);
    };
}
repository_id!(IssueNumber, u64);

impl GitCommit {
    pub(crate) fn parse(sha: &str) -> Result<Self> {
        if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::Invalid("expected a full GitHub commit SHA".into()));
        }
        Ok(Self(sha.to_ascii_lowercase()))
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IssueState {
    #[default]
    Open,
    Closed,
    All,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PullRequestFilter {
    #[default]
    Open,
    Closed,
    Merged,
    All,
}

#[derive(Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PullRequests {
    #[serde(default)]
    pub state: PullRequestFilter,
    pub head_branch: Option<String>,
    pub head_owner: Option<String>,
    pub base_branch: Option<String>,
}

pub(crate) struct PullRequestDetails {
    pub data: Value,
    pub head: Option<GitCommit>,
    pub head_repository: Option<String>,
}

fn text(value: &Value, limit: usize) -> (Option<&str>, bool) {
    let Some(text) = value.as_str() else {
        return (None, false);
    };
    let end = text.floor_char_boundary(limit.min(text.len()));
    (Some(&text[..end]), end < text.len())
}

fn validate_number(number: u64) -> Result<()> {
    if number == 0 || number > i32::MAX as u64 {
        return Err(Error::Invalid(
            "expected a positive GitHub item number".into(),
        ));
    }
    Ok(())
}

fn pull_request_state(row: &Value) -> &str {
    if row.get("merged_at").is_some_and(|value| !value.is_null()) {
        return "merged";
    }
    match row["state"].as_str() {
        Some("open") => "open",
        Some("closed") => "closed",
        _ => "unknown",
    }
}

fn item_summary(row: &Value, state: &str) -> Result<Value> {
    let number = row["number"].as_u64().ok_or_else(malformed)?;
    let (title, truncated) = text(&row["title"], 512);
    Ok(json!({
        "number": number, "title": title, "titleTruncated": truncated,
        "url": row["html_url"], "state": state, "author": row["user"]["login"],
    }))
}

impl RepositoryClient {
    async fn github_page(
        &self,
        endpoint: &str,
        page: u32,
        limit: usize,
        mut query: Vec<(&str, String)>,
    ) -> Result<(Value, bool)> {
        if self.binding.driver != Driver::GitHub {
            return Err(Error::Unsupported(
                "agent repository reads require GitHub".into(),
            ));
        }
        query.extend([("page", page.to_string()), ("per_page", limit.to_string())]);
        let path = format!("/repos/{}/{}", self.binding.repository, endpoint);
        self.request_page(Method::GET, &path, None, &query).await
    }

    pub(crate) async fn read_agent_pull_request(
        &self,
        number: &PullRequestNumber,
    ) -> Result<PullRequestDetails> {
        let (row, summary) = self.github_exact_pull_request(*number).await?;
        let (title, title_truncated) = text(&row["title"], 512);
        let (body, body_truncated) = text(&row["body"], 8192);
        let head = row["headRefOid"]
            .as_str()
            .map(GitCommit::parse)
            .transpose()?;
        let head_repository = row["headRepository"]["nameWithOwner"]
            .as_str()
            .map(str::to_owned);
        let data = json!({
            "number": summary.number, "url": summary.url, "title": title, "titleTruncated": title_truncated,
            "state": summary.state, "createdAt": summary.created_at,
            "author": row["author"]["login"], "body": body, "bodyTruncated": body_truncated,
            "draft": row["isDraft"], "baseBranch": row["baseRefName"], "headBranch": row["headRefName"],
            "headCommit": head, "headRepository": head_repository, "reviewDecision": row["reviewDecision"],
            "mergeable": row["mergeable"], "mergeState": row["mergeStateStatus"],
        });
        Ok(PullRequestDetails {
            data,
            head,
            head_repository,
        })
    }

    pub(crate) async fn list_agent_pull_requests(
        &self,
        filters: &PullRequests,
        page: u32,
        limit: usize,
    ) -> Result<(Vec<Value>, bool)> {
        let state = match filters.state {
            PullRequestFilter::Open => "open",
            PullRequestFilter::Closed | PullRequestFilter::Merged => "closed",
            PullRequestFilter::All => "all",
        };
        let mut query = vec![("state", state.into())];
        if let (Some(owner), Some(branch)) = (&filters.head_owner, &filters.head_branch) {
            query.push(("head", format!("{owner}:{branch}")));
        }
        if let Some(base) = &filters.base_branch {
            query.push(("base", base.clone()));
        }
        let (rows, next) = self.github_page("pulls", page, limit, query).await?;
        let items = rows
            .as_array()
            .ok_or_else(malformed)?
            .iter()
            .filter_map(|row| {
                let state = pull_request_state(row);
                if matches!(filters.state, PullRequestFilter::Merged) && state != "merged"
                    || matches!(filters.state, PullRequestFilter::Closed) && state != "closed"
                    || filters
                        .head_branch
                        .as_ref()
                        .is_some_and(|branch| row["head"]["ref"].as_str() != Some(branch))
                    || filters.head_owner.as_ref().is_some_and(|owner| {
                        !row["head"]["repo"]["owner"]["login"]
                            .as_str()
                            .is_some_and(|actual| actual.eq_ignore_ascii_case(owner))
                    })
                    || filters
                        .base_branch
                        .as_ref()
                        .is_some_and(|branch| row["base"]["ref"].as_str() != Some(branch))
                {
                    return None;
                }
                Some(item_summary(row, state).map(|mut item| {
                    item["headBranch"] = row["head"]["ref"].clone();
                    item["headRepository"] = row["head"]["repo"]["full_name"].clone();
                    item["headCommit"] = row["head"]["sha"].clone();
                    item["baseBranch"] = row["base"]["ref"].clone();
                    item["draft"] = row["draft"].clone();
                    item
                }))
            })
            .collect::<Result<_>>()?;
        Ok((items, next))
    }

    pub(crate) async fn read_agent_issue(&self, number: &IssueNumber) -> Result<Value> {
        validate_number(number.0)?;
        if self.binding.driver != Driver::GitHub {
            return Err(Error::Unsupported(
                "agent repository reads require GitHub".into(),
            ));
        }
        let (row, _) = self
            .request_page(
                Method::GET,
                &format!("/repos/{}/issues/{}", self.binding.repository, number.0),
                None,
                &[],
            )
            .await?;
        if row.get("pull_request").is_some() {
            return Err(Error::NotFound("GitHub issue".into()));
        }
        if row["number"].as_u64() != Some(number.0) {
            return Err(malformed());
        }
        let mut result = item_summary(&row, row["state"].as_str().unwrap_or("unknown"))?;
        let (body, truncated) = text(&row["body"], 8192);
        result["body"] = json!(body);
        result["bodyTruncated"] = json!(truncated);
        result["labels"] = json!(
            row["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .take(50)
                .filter_map(|label| text(&label["name"], 128).0)
                .collect::<Vec<_>>()
        );
        Ok(result)
    }

    pub(crate) async fn list_agent_issues(
        &self,
        state: IssueState,
        page: u32,
        limit: usize,
    ) -> Result<(Vec<Value>, bool)> {
        let state = match state {
            IssueState::Open => "open",
            IssueState::Closed => "closed",
            IssueState::All => "all",
        };
        let (rows, next) = self
            .github_page("issues", page, limit, vec![("state", state.into())])
            .await?;
        let items = rows
            .as_array()
            .ok_or_else(malformed)?
            .iter()
            .filter(|row| row.get("pull_request").is_none())
            .map(|row| item_summary(row, row["state"].as_str().unwrap_or("unknown")))
            .collect::<Result<_>>()?;
        Ok((items, next))
    }

    pub(crate) async fn list_agent_checks(
        &self,
        head: &GitCommit,
        page: u32,
        limit: usize,
    ) -> Result<(Vec<Value>, bool)> {
        let (rows, next) = self
            .github_page(
                &format!("commits/{}/check-runs", head.0),
                page,
                limit,
                vec![("filter", "all".into())],
            )
            .await?;
        let items = rows["check_runs"].as_array().ok_or_else(malformed)?.iter().map(|check| {
            let (name, truncated) = text(&check["name"], 512);
            let state = match (check["status"].as_str(), check["conclusion"].as_str()) {
                (_, Some("success")) => "successful",
                (_, Some("skipped" | "neutral")) => "skipped",
                (_, Some("failure" | "cancelled" | "timed_out" | "action_required" | "startup_failure" | "stale")) => "failed",
                (Some("queued" | "in_progress" | "waiting" | "requested" | "pending"), None) => "pending",
                _ => "unknown",
            };
            json!({"name": name, "nameTruncated": truncated, "state": state,
                "status": check["status"], "conclusion": check["conclusion"], "detailsUrl": check["details_url"]})
        }).collect();
        Ok((items, next))
    }
}
