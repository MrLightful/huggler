//! Account and workspace quotas read from provider APIs.
use crate::{
    AgentOutput, Provider, ProviderInstance, Result, UsageLimitBucketId, UsageLimitWindowId,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ProviderUsageLimits {
    pub buckets: Vec<UsageLimitBucket>,
    /// Whether the provider permits ordinary included usage, when reported.
    pub ordinary_usage_allowed: Option<bool>,
    /// Available credits that can reset an exhausted rate limit.
    pub available_reset_credits: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct UsageLimitBucket {
    pub id: UsageLimitBucketId,
    pub name: Option<String>,
    pub plan_type: Option<String>,
    pub credits: Option<UsageCredits>,
    /// Model associated with a provider quota alias.
    pub normal_model_slug: Option<String>,
    pub individual_spend_limit: Option<UsageSpendLimit>,
    pub spend_control_reached: Option<bool>,
    pub budget_scope: Option<UsageBudgetScope>,
    pub budget_coverage: Option<UsageBudgetCoverage>,
    pub windows: Vec<UsageLimitWindow>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct UsageCredits {
    pub has_credits: bool,
    pub unlimited: bool,
    pub balance: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct UsageSpendLimit {
    pub limit: String,
    pub used: String,
    pub remaining_percent: i32,
    /// Unix timestamp in milliseconds.
    pub resets_at_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UsageBudgetScope {
    Individual,
    Shared,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UsageBudgetCoverage {
    All,
    Models,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct UsageLimitWindow {
    pub id: UsageLimitWindowId,
    /// Provider-reported or spend-derived percentage. Overages may exceed 100.
    pub used_percent: f64,
    /// Whether this specific window is limited, when explicitly reported.
    pub limited: Option<bool>,
    /// Fully qualified model IDs for model-scoped windows.
    pub model_ids: Vec<String>,
    pub duration_minutes: Option<u64>,
    /// Unix timestamp in milliseconds.
    pub resets_at_ms: Option<i64>,
}

pub(crate) async fn read(
    instance: &ProviderInstance,
    output: &AgentOutput,
    cwd: &Path,
) -> Result<Option<ProviderUsageLimits>> {
    match instance.driver {
        Provider::Codex => super::codex::usage_limits::read(instance, output, cwd).await,
        Provider::OpenCode => super::opencode::usage_limits::read(instance, output, cwd).await,
        _ => Ok(None),
    }
}
