use super::{Server, protocol};
use crate::{
    AgentOutput, ProviderInstance, ProviderUsageLimits, Result, UsageBudgetCoverage,
    UsageBudgetScope, UsageLimitBucket, UsageLimitBucketId, UsageLimitWindow, UsageLimitWindowId,
};
use reqwest::{Method, StatusCode, header::CONTENT_TYPE};
use serde::Deserialize;
use std::path::Path;

pub(super) const PATH: &str = "/api/experimental/usage/limits";

#[derive(Deserialize)]
struct Response {
    #[serde(deserialize_with = "Option::deserialize")]
    data: Option<WorkspaceUsage>,
}

#[derive(Deserialize)]
struct WorkspaceUsage {
    go: Option<GoUsage>,
    budgets: Vec<Budget>,
}

#[derive(Deserialize)]
struct GoUsage {
    rolling: Meter,
    weekly: Meter,
    monthly: Meter,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meter {
    percent: f64,
    limited: bool,
    resets_at: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Budget {
    id: String,
    limit: f64,
    spent: f64,
    resets_at: i64,
    per: BudgetUnit,
    coverage: UsageBudgetCoverage,
    scope: BudgetScope,
    shared: bool,
    #[serde(default)]
    models: Vec<BudgetModel>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum BudgetUnit {
    Set,
    Model,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum BudgetScope {
    Each,
    Combined,
}

#[derive(Deserialize)]
struct BudgetModel {
    #[serde(rename = "providerID")]
    provider_id: String,
    #[serde(rename = "modelID")]
    model_id: String,
    spent: Option<f64>,
}

impl Budget {
    fn window(&self, id: String, spent: f64, model_ids: Vec<String>) -> UsageLimitWindow {
        UsageLimitWindow {
            id: UsageLimitWindowId(id),
            used_percent: if self.limit > 0.0 {
                100.0 * (spent / self.limit)
            } else {
                100.0
            },
            limited: None,
            model_ids,
            duration_minutes: None,
            resets_at_ms: Some(self.resets_at),
        }
    }

    fn bucket(self) -> UsageLimitBucket {
        let windows = match self.per {
            BudgetUnit::Set => vec![self.window(
                "spend".into(),
                self.spent,
                match self.coverage {
                    UsageBudgetCoverage::All => Vec::new(),
                    UsageBudgetCoverage::Models => {
                        self.models.iter().map(BudgetModel::qualified_id).collect()
                    }
                },
            )],
            BudgetUnit::Model if self.coverage == UsageBudgetCoverage::Models => {
                let windows: Option<Vec<_>> = self
                    .models
                    .iter()
                    .map(|model| {
                        let id = model.qualified_id();
                        Some(self.window(id.clone(), model.spent?, vec![id]))
                    })
                    .collect();
                windows
                    .filter(|windows| !windows.is_empty())
                    .unwrap_or_else(|| {
                        vec![self.window("most_used_model".into(), self.spent, Vec::new())]
                    })
            }
            BudgetUnit::Model => {
                vec![self.window("most_used_model".into(), self.spent, Vec::new())]
            }
        };
        UsageLimitBucket {
            id: UsageLimitBucketId(format!("budget_{}", self.id)),
            name: None,
            plan_type: None,
            credits: None,
            normal_model_slug: None,
            individual_spend_limit: None,
            spend_control_reached: None,
            budget_scope: Some(
                if self.shared || matches!(self.scope, BudgetScope::Combined) {
                    UsageBudgetScope::Shared
                } else {
                    UsageBudgetScope::Individual
                },
            ),
            budget_coverage: Some(self.coverage),
            windows,
        }
    }
}

impl BudgetModel {
    fn qualified_id(&self) -> String {
        format!("{}/{}", self.provider_id, self.model_id)
    }
}

pub(in crate::providers) async fn read(
    instance: &ProviderInstance,
    output: &AgentOutput,
    cwd: &Path,
) -> Result<Option<ProviderUsageLimits>> {
    let server = Server::connect(instance, output, cwd).await?;
    if !server.v2 {
        return Ok(None);
    }
    let response = server.request(Method::GET, PATH, None).await?;
    if matches!(
        response.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ) || (response.status().is_success()
        && response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(';')
                    .next()
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"))
            }))
    {
        return Ok(None);
    }
    let response: Response = Server::check_status(PATH, response)?
        .json()
        .await
        .map_err(|_| protocol("OpenCode returned an invalid usage limits response"))?;
    let Some(usage) = response.data else {
        return Ok(None);
    };
    let mut buckets = Vec::new();
    if let Some(go) = usage.go {
        buckets.push(UsageLimitBucket {
            id: UsageLimitBucketId("go".into()),
            name: Some("OpenCode Go".into()),
            plan_type: None,
            credits: None,
            normal_model_slug: None,
            individual_spend_limit: None,
            spend_control_reached: None,
            budget_scope: None,
            budget_coverage: None,
            windows: [
                ("rolling", go.rolling, Some(300)),
                ("weekly", go.weekly, Some(10_080)),
                ("monthly", go.monthly, None),
            ]
            .into_iter()
            .map(|(id, meter, duration_minutes)| UsageLimitWindow {
                id: UsageLimitWindowId(id.into()),
                used_percent: meter.percent,
                limited: Some(meter.limited),
                model_ids: Vec::new(),
                duration_minutes,
                resets_at_ms: Some(meter.resets_at),
            })
            .collect(),
        });
    }
    buckets.extend(usage.budgets.into_iter().map(Budget::bucket));
    Ok((!buckets.is_empty()).then_some(ProviderUsageLimits {
        buckets,
        ordinary_usage_allowed: None,
        available_reset_credits: None,
    }))
}
