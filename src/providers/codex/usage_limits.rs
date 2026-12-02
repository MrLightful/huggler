use crate::{
    AgentOutput, ProviderInstance, ProviderUsageLimits, Result, UsageCredits, UsageLimitBucket,
    UsageLimitBucketId, UsageLimitWindow, UsageLimitWindowId, UsageSpendLimit,
    providers::{probe::open_codex_probe, rpc::protocol},
};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    rate_limits: Bucket,
    rate_limits_by_limit_id: Option<BTreeMap<String, Bucket>>,
    ordinary_usage_allowed: Option<bool>,
    rate_limit_reset_credits: Option<ResetCredits>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetCredits {
    available_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bucket {
    limit_id: Option<String>,
    limit_name: Option<String>,
    plan_type: Option<String>,
    credits: Option<Credits>,
    normal_model_slug: Option<String>,
    individual_limit: Option<SpendLimit>,
    spend_control_reached: Option<bool>,
    primary: Option<Window>,
    secondary: Option<Window>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credits {
    has_credits: bool,
    unlimited: bool,
    balance: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpendLimit {
    limit: String,
    used: String,
    remaining_percent: i32,
    resets_at: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    used_percent: f64,
    window_duration_mins: Option<u64>,
    resets_at: Option<i64>,
}

fn bucket(id: String, native: Bucket) -> UsageLimitBucket {
    let windows = [("primary", native.primary), ("secondary", native.secondary)]
        .into_iter()
        .filter_map(|(id, window)| {
            let window = window?;
            Some(UsageLimitWindow {
                id: UsageLimitWindowId(id.into()),
                used_percent: window.used_percent,
                limited: None,
                model_ids: Vec::new(),
                duration_minutes: window.window_duration_mins,
                resets_at_ms: window
                    .resets_at
                    .and_then(|seconds| seconds.checked_mul(1_000)),
            })
        })
        .collect();
    UsageLimitBucket {
        id: UsageLimitBucketId(id),
        name: native.limit_name,
        plan_type: native.plan_type,
        credits: native.credits.map(|credits| UsageCredits {
            has_credits: credits.has_credits,
            unlimited: credits.unlimited,
            balance: credits.balance,
        }),
        normal_model_slug: native.normal_model_slug,
        individual_spend_limit: native.individual_limit.map(|limit| UsageSpendLimit {
            limit: limit.limit,
            used: limit.used,
            remaining_percent: limit.remaining_percent,
            resets_at_ms: limit.resets_at.checked_mul(1_000),
        }),
        spend_control_reached: native.spend_control_reached,
        budget_scope: None,
        budget_coverage: None,
        windows,
    }
}

pub(in crate::providers) async fn read(
    instance: &ProviderInstance,
    output: &AgentOutput,
    cwd: &Path,
) -> Result<Option<ProviderUsageLimits>> {
    let (mut rpc, _) = open_codex_probe(instance, output, cwd).await?;
    let result = rpc
        .request_optional(2, "account/rateLimits/read", Value::Null)
        .await?;
    rpc.finish(Ok(())).await?;
    let Some(result) = result else {
        return Ok(None);
    };
    let response: Response = serde_json::from_value(result)
        .map_err(|error| protocol(format!("invalid account/rateLimits/read response: {error}")))?;
    let mut buckets = response.rate_limits_by_limit_id.unwrap_or_default();
    let legacy_id = response
        .rate_limits
        .limit_id
        .clone()
        .unwrap_or_else(|| "codex".into());
    buckets.entry(legacy_id).or_insert(response.rate_limits);
    Ok(Some(ProviderUsageLimits {
        ordinary_usage_allowed: response.ordinary_usage_allowed,
        available_reset_credits: response
            .rate_limit_reset_credits
            .map(|credits| credits.available_count),
        buckets: buckets
            .into_iter()
            .map(|(id, native)| bucket(id, native))
            .collect(),
    }))
}
