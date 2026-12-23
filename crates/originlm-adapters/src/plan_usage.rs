//! Plan usage that a provider's own program reports.
//!
//! OriginLM reads no saved login of another program and calls no provider with
//! one: a number comes from the program itself or is not shown. Grok reports
//! its billing over ACP (`_x.ai/billing`), read by the ACP probe.
use originlm_contracts::*;
use serde_json::Value;

fn source(kind: EvidenceKind, adapter: &str, reference: &str) -> EvidenceSource {
    EvidenceSource::new(kind, adapter, reference)
}

fn timestamp(text: &str) -> Option<Timestamp> {
    let parsed = chrono::DateTime::parse_from_rfc3339(text).ok()?;
    Timestamp::try_from(parsed.with_timezone(&chrono::Utc).to_rfc3339()).ok()
}

fn decimal(value: f64) -> Option<DecimalString> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let text = format!("{value:.6}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    DecimalString::try_from(if trimmed.is_empty() { "0" } else { trimmed }.to_owned()).ok()
}

/// A percent-used window. `None` when the provider value is not a percentage.
pub fn percent_window(
    pool_id: &str,
    key: &str,
    label: String,
    used_percent: f64,
    resets_at: Option<Timestamp>,
    duration_seconds: Option<u32>,
    source: &EvidenceSource,
) -> Option<UsageWindow> {
    if !(0.0..=1000.0).contains(&used_percent) {
        return None;
    }
    let reading = UsageReading::try_from(UsageInput {
        unit: "percent".into(),
        used: decimal(used_percent)?,
        limit: Some(DecimalString::try_from("100".to_owned()).ok()?),
    })
    .ok()?;
    Some(UsageWindow {
        id: stable_id("window", &[pool_id, key]),
        label,
        reading: Observation::reported(reading, source.clone()),
        resets_at,
        duration_seconds,
    })
}

fn pool(connection: &str, route: &str, account: Option<String>, key: &str) -> QuotaPool {
    QuotaPool {
        id: stable_id("quota", &[connection, key]),
        account_id: account,
        connection_ids: vec![connection.into()],
        route_ids: vec![route.into()],
        sharing: "unknown".into(),
        windows: vec![],
    }
}

fn plan(label: &str, source: &EvidenceSource) -> Observation<Plan> {
    Observation::reported(
        Plan {
            native_id: label.to_ascii_lowercase().replace(' ', "-"),
            label: label.to_owned(),
        },
        source.clone(),
    )
}

pub fn empty_metadata(
    connection: &str,
    route: &str,
    diagnostics: Vec<String>,
) -> ConnectionMetadata {
    ConnectionMetadata {
        connection_id: connection.into(),
        route_id: route.into(),
        version: Observation::unknown("NOT_PROBED"),
        auth: Observation::unknown("AUTH_NOT_REPORTED"),
        plan: Observation::unknown("PLAN_NOT_REPORTED"),
        billing: Observation::unknown("BILLING_NOT_REPORTED"),
        account: None,
        models: vec![],
        additional_routes: vec![],
        providers: vec![],
        quota_pools: vec![],
        included_usage_allowed: Observation::unknown("NOT_REPORTED"),
        diagnostics,
    }
}

// ---------------------------------------------------------------- Grok

/// Parse Grok's `_x.ai/billing` result: the credit-usage percentage of the
/// current billing period and the subscription tier.
pub fn grok_billing(
    value: &Value,
    connection: &str,
    route: &str,
) -> (Option<QuotaPool>, Option<Observation<Plan>>) {
    let evidence = source(EvidenceKind::OfficialProtocol, "grok", "ACP _x.ai/billing");
    let config = &value["config"];
    let tier = value["subscription_tier"]
        .as_str()
        .filter(|tier| !tier.is_empty() && tier.len() <= 64)
        .map(|tier| plan(tier, &evidence));
    let Some(used) = config["creditUsagePercent"].as_f64() else {
        return (None, tier);
    };
    let period = &config["currentPeriod"];
    let start = period["start"]
        .as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
    let end_text = period["end"]
        .as_str()
        .or_else(|| config["billingPeriodEnd"].as_str());
    let end = end_text.and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
    let duration = match (start, end) {
        (Some(start), Some(end)) => u32::try_from((end - start).num_seconds()).ok(),
        _ => None,
    };
    let label = match period["type"].as_str() {
        Some("USAGE_PERIOD_TYPE_WEEKLY") => "Weekly credits",
        Some("USAGE_PERIOD_TYPE_MONTHLY") => "Monthly credits",
        Some("USAGE_PERIOD_TYPE_DAILY") => "Daily credits",
        _ => "Credits",
    };
    let mut quota = pool(connection, route, None, "grok-billing");
    if let Some(window) = percent_window(
        &quota.id,
        "credits",
        label.into(),
        used,
        end_text.and_then(timestamp),
        duration,
        &evidence,
    ) {
        quota.windows.push(window);
        (Some(quota), tier)
    } else {
        (None, tier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn used(window: &UsageWindow) -> String {
        match &window.reading {
            Observation::Known { value, .. } => value.used.as_str().to_owned(),
            _ => "unknown".into(),
        }
    }

    #[test]
    fn grok_billing_becomes_a_weekly_credit_window_and_plan() {
        let value = json!({"config":{"creditUsagePercent":3,"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY",
            "start":"2026-11-08T18:53:38.284+00:00","end":"2026-11-15T18:53:38.284+00:00"},"prepaidBalance":{"val":0}},
            "subscription_tier":"SuperGrok"});
        let (pool, tier) = grok_billing(&value, "c", "r");
        let pool = pool.unwrap();
        assert_eq!(pool.windows[0].label, "Weekly credits");
        assert_eq!(used(&pool.windows[0]), "3");
        assert_eq!(pool.windows[0].duration_seconds, Some(7 * 86_400));
        assert!(pool.windows[0].resets_at.is_some());
        assert!(
            matches!(tier, Some(Observation::Known { value, .. }) if value.label == "SuperGrok")
        );
        // No percentage: no window, never a zero.
        let (pool, _) = grok_billing(
            &json!({"config":{},"subscription_tier":"SuperGrok"}),
            "c",
            "r",
        );
        assert!(pool.is_none());
    }
}
