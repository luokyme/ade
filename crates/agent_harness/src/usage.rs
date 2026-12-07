//! Never refresh or write credentials: the running CLI owns its single-use refresh token.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use i18n::t;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::HarnessId;

pub const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const FIVE_HOUR_WINDOW_SECONDS: i64 = 5 * 60 * 60;
const WEEKLY_WINDOW_SECONDS: i64 = 7 * 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    pub label: String,
    pub used_fraction: f32,
    pub resets_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_seconds: Option<i64>,
}

impl UsageWindow {
    /// Usage reported by the agent can be hours old, and a window that has reset since is empty.
    pub fn current_fraction(&self, now: DateTime<Utc>) -> f32 {
        if self.resets_at.is_some_and(|resets_at| resets_at <= now) {
            0.0
        } else {
            self.used_fraction.clamp(0.0, 1.0)
        }
    }

    pub fn elapsed_fraction(&self, now: DateTime<Utc>) -> Option<f32> {
        let window_seconds = self.window_seconds?;
        if !matches!(
            window_seconds,
            FIVE_HOUR_WINDOW_SECONDS | WEEKLY_WINDOW_SECONDS
        ) {
            return None;
        }
        let remaining = self.resets_at? - now;
        if remaining <= chrono::Duration::zero() {
            return None;
        }
        Some((1.0 - remaining.as_seconds_f64() / window_seconds as f64).max(0.0) as f32)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanUsage {
    pub windows: Vec<UsageWindow>,
    pub plan_label: Option<String>,
}

pub struct UsageRequest {
    pub url: &'static str,
    pub headers: Vec<(&'static str, String)>,
    plan_label: Option<String>,
}

impl UsageRequest {
    pub fn parse(&self, harness: HarnessId, body: &Value) -> Option<PlanUsage> {
        let mut usage = match harness {
            HarnessId::Codex => codex_usage_snapshot(body),
            HarnessId::ClaudeCode
            | HarnessId::Opencode
            | HarnessId::Antigravity
            | HarnessId::MinimaxCode => None,
        }?;
        if usage.plan_label.is_none() {
            usage.plan_label = self.plan_label.clone();
        }
        Some(usage)
    }
}

pub async fn usage_request(harness: HarnessId) -> Result<UsageRequest, String> {
    match harness {
        HarnessId::ClaudeCode => Err(i18n::translate(CLAUDE_REPORTED_USAGE).to_string()),
        HarnessId::Codex => {
            let auth = read_json(&codex_home().join("auth.json"))
                .ok_or_else(|| t!("Sign in to Codex to see usage").to_string())?;
            codex_usage_request(&auth)
        }
        HarnessId::Opencode => Err(i18n::translate(OPENCODE_NO_USAGE).to_string()),
        HarnessId::Antigravity => Err(i18n::translate(ANTIGRAVITY_NO_USAGE).to_string()),
        HarnessId::MinimaxCode => Err(i18n::translate(MINIMAX_CODE_NO_USAGE).to_string()),
    }
}

pub const CLAUDE_REPORTED_USAGE: &str = i18n::n!("Usage shows up after Claude's next reply.");
pub const OPENCODE_NO_USAGE: &str = i18n::n!("OpenCode doesn't report plan usage");
pub const ANTIGRAVITY_NO_USAGE: &str = i18n::n!("Antigravity doesn't report plan usage");
pub const MINIMAX_CODE_NO_USAGE: &str = i18n::n!("MiniMax Code doesn't report plan usage");

fn codex_usage_request(auth: &Value) -> Result<UsageRequest, String> {
    let Some(tokens) = auth.get("tokens") else {
        return Err(if str_field(auth, "OPENAI_API_KEY").is_some() {
            t!("Usage isn't reported for API keys").to_string()
        } else {
            t!("Sign in to Codex to see usage").to_string()
        });
    };
    let access_token = str_field(tokens, "access_token")
        .ok_or_else(|| t!("Sign in to Codex to see usage").to_string())?;
    Ok(UsageRequest {
        url: CODEX_USAGE_URL,
        headers: vec![
            ("Authorization", format!("Bearer {access_token}")),
            (
                "chatgpt-account-id",
                str_field(tokens, "account_id").unwrap_or_default(),
            ),
        ],
        plan_label: None,
    })
}

pub fn status_message(status: u16) -> String {
    match status {
        401 | 403 => t!("Sign in again to see usage").to_string(),
        429 => t!("Usage is rate limited, try again soon").to_string(),
        _ => t!("Usage unavailable (HTTP {status})", status = status).to_string(),
    }
}

fn env_dir(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn codex_home() -> PathBuf {
    env_dir("CODEX_HOME").unwrap_or_else(|| crate::executable::home_or_current_dir().join(".codex"))
}

fn read_json(file: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn parse_when(value: Option<&Value>) -> Option<DateTime<Utc>> {
    match value? {
        Value::Number(n) => DateTime::<Utc>::from_timestamp(n.as_i64()?, 0),
        Value::String(s) => DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|t| t.with_timezone(&Utc)),
        _ => None,
    }
}

fn codex_plan(plan: Option<&str>) -> Option<String> {
    let plan = plan?;
    let mut chars = plan.chars();
    let first = chars.next()?;
    Some(format!(
        "ChatGPT {}{}",
        first.to_uppercase(),
        chars.as_str()
    ))
}

fn codex_window_label(span_seconds: i64) -> i18n::SharedString {
    const DAY: i64 = 86_400;
    if span_seconds >= 28 * DAY {
        t!("Month")
    } else if span_seconds >= 5 * DAY {
        t!("Week")
    } else {
        t!("Session")
    }
}

fn codex_usage_snapshot(body: &Value) -> Option<PlanUsage> {
    let rl = body.get("rate_limit")?;
    let mut windows = Vec::new();
    for key in ["primary_window", "secondary_window"] {
        if let Some(w) = rl.get(key)
            && let Some(used) = w.get("used_percent").and_then(|v| v.as_f64())
        {
            let span = w
                .get("limit_window_seconds")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            windows.push(UsageWindow {
                label: codex_window_label(span).to_string(),
                used_fraction: (used / 100.0) as f32,
                resets_at: parse_when(w.get("reset_at")),
                window_seconds: (span > 0).then_some(span),
            });
        }
    }
    if windows.is_empty() {
        return None;
    }
    Some(PlanUsage {
        windows,
        plan_label: codex_plan(str_field(body, "plan_type").as_deref()),
    })
}

/// Reads the `unifiedWindows` of Claude Code's `rate_limit_event`, whose utilization is a fraction.
pub(crate) fn claude_reported_usage(windows: &Value) -> Option<PlanUsage> {
    let windows: Vec<UsageWindow> = [
        ("five_hour", t!("Session"), FIVE_HOUR_WINDOW_SECONDS),
        ("seven_day", t!("Week"), WEEKLY_WINDOW_SECONDS),
    ]
    .into_iter()
    .filter_map(|(key, label, window_seconds)| {
        let window = windows.get(key)?;
        let utilization = window.get("utilization")?.as_f64()?;
        Some(UsageWindow {
            label: label.to_string(),
            used_fraction: utilization as f32,
            resets_at: parse_when(window.get("resetsAt")),
            window_seconds: Some(window_seconds),
        })
    })
    .collect();
    (!windows.is_empty()).then_some(PlanUsage {
        windows,
        plan_label: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reported_windows_that_have_reset_count_as_empty() {
        let now = Utc::now();
        let window = |resets_at| UsageWindow {
            label: "Session".into(),
            used_fraction: 0.6,
            resets_at,
            window_seconds: Some(FIVE_HOUR_WINDOW_SECONDS),
        };
        let reset = window(Some(now - chrono::Duration::minutes(1)));
        let pending = window(Some(now + chrono::Duration::hours(1)));
        assert_eq!(reset.current_fraction(now), 0.0);
        assert!((pending.current_fraction(now) - 0.6).abs() < 1e-6);
    }

    #[test]
    fn codex_windows_label_by_span_and_carry_the_plan() {
        let usage = codex_usage_snapshot(&json!({
            "plan_type": "plus",
            "rate_limit": {
                "primary_window": {"used_percent": 12, "limit_window_seconds": 18000, "reset_at": 1790000000},
                "secondary_window": {"used_percent": 80, "limit_window_seconds": 604800}
            }
        }))
        .unwrap();
        assert_eq!(usage.plan_label.as_deref(), Some("ChatGPT Plus"));
        assert_eq!(usage.windows[0].label, "Session");
        assert_eq!(usage.windows[1].label, "Week");
        assert_eq!(
            usage.windows[0].window_seconds,
            Some(FIVE_HOUR_WINDOW_SECONDS)
        );
        assert_eq!(usage.windows[1].window_seconds, Some(WEEKLY_WINDOW_SECONDS));
        assert!((usage.windows[1].used_fraction - 0.8).abs() < 1e-6);
        assert_eq!(codex_window_label(2_592_000), "Month");
    }

    #[test]
    fn elapsed_fraction_tracks_only_active_session_and_weekly_windows() {
        let now = DateTime::UNIX_EPOCH;
        for window_seconds in [FIVE_HOUR_WINDOW_SECONDS, WEEKLY_WINDOW_SECONDS] {
            let mut window = UsageWindow {
                label: String::new(),
                used_fraction: 0.0,
                resets_at: Some(now),
                window_seconds: Some(window_seconds),
            };
            let duration = chrono::Duration::seconds(window_seconds);
            assert_eq!(window.elapsed_fraction(now - duration), Some(0.0));
            assert_eq!(window.elapsed_fraction(now - duration / 2), Some(0.5));
            assert_eq!(window.elapsed_fraction(now), None);
            window.window_seconds = Some(30 * 24 * 60 * 60);
            assert_eq!(window.elapsed_fraction(now - duration), None);
            window.window_seconds = Some(window_seconds);
            window.resets_at = None;
            assert_eq!(window.elapsed_fraction(now - duration), None);
        }
    }
}
