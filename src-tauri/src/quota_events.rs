use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::config::{
    config_path_for_app, NOTIFICATION_EVENT_APP_STARTED, NOTIFICATION_EVENT_APP_UPDATE_APPLIED,
    NOTIFICATION_EVENT_PROVIDER_ERROR, NOTIFICATION_EVENT_PROVIDER_RECOVERED,
    NOTIFICATION_EVENT_QUOTA_EXHAUSTED, NOTIFICATION_EVENT_QUOTA_LOW,
    NOTIFICATION_EVENT_QUOTA_RECOVERED_UNEXPECTED, NOTIFICATION_EVENT_QUOTA_RESET,
    NOTIFICATION_EVENT_QUOTA_RESET_TIME_CHANGED,
};
use crate::quota::{ProviderSnapshot, QuotaWindow};

const EVENT_HISTORY_FILE_NAME: &str = "events.quotaBarWin.json";
const EVENT_HISTORY_SCHEMA_VERSION: u8 = 1;
const EVENT_HISTORY_LIMIT: usize = 200;
// Mirrors the snapshot verification tolerance: a reset time that only drifts
// within this window is the same cycle, not a new one.
const RESET_ADVANCE_TOLERANCE_SECONDS: i64 = 2 * 60;
// Matches the optimistic-jump verification threshold in quota.rs: only a
// rebound this large is worth reporting as an unexpected recovery.
const UNEXPECTED_RECOVERY_DROP_PERCENT: f64 = 20.0;
const EXHAUSTED_REMAINING_PERCENT: f64 = 0.5;
const ERROR_DETAIL_LIMIT: usize = 400;

pub const SEVERITY_INFO: &str = "info";
pub const SEVERITY_POSITIVE: &str = "positive";
pub const SEVERITY_WARNING: &str = "warning";
pub const SEVERITY_ERROR: &str = "error";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaEvent {
    pub id: u64,
    pub occurred_at: String,
    pub event_type: String,
    pub severity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// An event detected by callers but not yet stored; `append_events` assigns
/// the id, timestamp, and history slot.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingQuotaEvent {
    pub event_type: String,
    pub severity: String,
    pub provider_id: Option<String>,
    pub provider_name: Option<String>,
    pub window_id: Option<String>,
    pub window_label: Option<String>,
    pub details: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct EventHistoryFile {
    #[serde(default)]
    schema_version: u8,
    #[serde(default)]
    next_id: u64,
    // Stored oldest-first; the reader returns newest-first.
    events: Vec<QuotaEvent>,
}

// The cached history remembers the config path it belongs to: toggling
// portable mode switches the active path within the same process (the app
// does not restart), and history cached from the previous location must
// never be served from or written to the new one.
static EVENT_HISTORY_CACHE: OnceLock<Mutex<Option<(PathBuf, EventHistoryFile)>>> = OnceLock::new();

fn event_history_cache() -> &'static Mutex<Option<(PathBuf, EventHistoryFile)>> {
    EVENT_HISTORY_CACHE.get_or_init(|| Mutex::new(None))
}

fn history_path_for_config_path(path: &Path) -> PathBuf {
    path.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(EVENT_HISTORY_FILE_NAME)
}

fn parse_rfc3339(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

fn truncate_detail(value: &str) -> String {
    if value.chars().count() <= ERROR_DETAIL_LIMIT {
        return value.to_string();
    }
    let truncated: String = value.chars().take(ERROR_DETAIL_LIMIT).collect();
    format!("{truncated}…")
}

fn provider_healthy(status: &str) -> bool {
    status == "ok" || status == "warning"
}

fn provider_failing(status: &str) -> bool {
    status == "error" || status == "stale"
}

fn pending_event(
    event_type: &str,
    severity: &str,
    provider: &ProviderSnapshot,
    window: Option<&QuotaWindow>,
    details: serde_json::Value,
) -> PendingQuotaEvent {
    PendingQuotaEvent {
        event_type: event_type.to_string(),
        severity: severity.to_string(),
        provider_id: Some(provider.id.clone()),
        provider_name: Some(provider.name.clone()),
        window_id: window.map(|window| window.id.clone()),
        window_label: window.map(|window| window.label.clone()),
        details: Some(details),
    }
}

/// Diffs a previous refresh result against the accepted current result. Events
/// are edge-triggered: each transition is reported once, and callers should
/// compare the snapshot that was current before the refresh with the snapshot
/// the refresh accepted (post-verification), so transient provider spikes that
/// the stabilization pipeline rejects never produce events.
pub fn detect_provider_events(
    previous: &[ProviderSnapshot],
    current: &[ProviderSnapshot],
    now: DateTime<Utc>,
    low_quota_threshold: f64,
) -> Vec<PendingQuotaEvent> {
    let mut events = Vec::new();
    for current_provider in current {
        let Some(previous_provider) = previous.iter().find(|p| p.id == current_provider.id) else {
            continue;
        };

        let previous_failing = provider_failing(&previous_provider.status);
        let current_failing = provider_failing(&current_provider.status);
        let previous_healthy = provider_healthy(&previous_provider.status);
        let current_healthy = provider_healthy(&current_provider.status);

        // "unknown" counts as not-yet-failing so a first observed failure
        // still notifies, but only a genuinely healthy result counts as a
        // recovery.
        if !previous_failing && current_failing {
            let mut details = serde_json::json!({ "status": current_provider.status });
            if let Some(error) = current_provider.error.as_deref() {
                details["error"] = serde_json::json!(truncate_detail(error));
            }
            events.push(pending_event(
                NOTIFICATION_EVENT_PROVIDER_ERROR,
                SEVERITY_ERROR,
                current_provider,
                None,
                details,
            ));
        } else if previous_failing && current_healthy {
            events.push(pending_event(
                NOTIFICATION_EVENT_PROVIDER_RECOVERED,
                SEVERITY_INFO,
                current_provider,
                None,
                serde_json::json!({ "previousStatus": previous_provider.status }),
            ));
        }

        if !(previous_healthy && current_healthy) {
            continue;
        }

        for current_window in &current_provider.windows {
            let Some(previous_window) = previous_provider
                .windows
                .iter()
                .find(|window| window.id == current_window.id)
            else {
                continue;
            };
            detect_window_events(
                previous_window,
                current_provider,
                current_window,
                now,
                low_quota_threshold,
                &mut events,
            );
        }
    }
    events
}

fn detect_window_events(
    previous_window: &QuotaWindow,
    current_provider: &ProviderSnapshot,
    current_window: &QuotaWindow,
    now: DateTime<Utc>,
    low_quota_threshold: f64,
    events: &mut Vec<PendingQuotaEvent>,
) {
    let previous_used = previous_window.used_percent;
    let current_used = current_window.used_percent;
    let current_remaining = current_window.remaining_percent;

    let previous_reset = previous_window.reset_at.as_deref().and_then(parse_rfc3339);
    let current_reset = current_window.reset_at.as_deref().and_then(parse_rfc3339);
    // A window whose previous cycle consumed nothing has no quota to give
    // back, so its cycle roll is only an expiry-time change, not a reset.
    let previous_cycle_unused = matches!(previous_used, Some(used) if used <= 0.0);
    if let (Some(previous_reset), Some(current_reset)) = (previous_reset, current_reset) {
        let advanced = current_reset.timestamp()
            > previous_reset.timestamp() + RESET_ADVANCE_TOLERANCE_SECONDS;
        if advanced && previous_reset <= now {
            // The previous cycle's boundary has passed, so the window rolled
            // into a new cycle.
            let mut details = serde_json::json!({
                "resetAt": current_window.reset_at,
            });
            if let (Some(previous_used), Some(current_used)) = (previous_used, current_used) {
                details["usedPercentBefore"] = serde_json::json!(previous_used);
                details["usedPercentAfter"] = serde_json::json!(current_used);
            }
            if let Some(current_remaining) = current_remaining {
                details["remainingPercent"] = serde_json::json!(current_remaining);
            }
            let (event_type, severity) = if previous_cycle_unused {
                details["resetAtBefore"] = serde_json::json!(previous_window.reset_at);
                (NOTIFICATION_EVENT_QUOTA_RESET_TIME_CHANGED, SEVERITY_INFO)
            } else {
                (NOTIFICATION_EVENT_QUOTA_RESET, SEVERITY_POSITIVE)
            };
            events.push(pending_event(
                event_type,
                severity,
                current_provider,
                Some(current_window),
                details,
            ));
        } else if let (Some(previous_used), Some(current_used)) = (previous_used, current_used) {
            // A rebound this large has already been confirmed by the snapshot
            // stabilization pipeline before it can reach this diff. Whether it
            // is a reset or an unexpected recovery depends on the window
            // identity: a reset time that moved to a new cycle (or an old
            // boundary that already passed while the provider lags the field)
            // means the window rolled — possibly earlier than previously
            // announced. Only quota coming back while the provider still
            // promises the very same cycle is an unexpected recovery.
            if previous_used.is_finite()
                && current_used.is_finite()
                && previous_used - current_used >= UNEXPECTED_RECOVERY_DROP_PERCENT
            {
                let mut details = serde_json::json!({
                    "usedPercentBefore": previous_used,
                    "usedPercentAfter": current_used,
                    "resetAt": current_window.reset_at,
                });
                if let Some(current_remaining) = current_remaining {
                    details["remainingPercent"] = serde_json::json!(current_remaining);
                }
                if advanced || previous_reset <= now {
                    events.push(pending_event(
                        NOTIFICATION_EVENT_QUOTA_RESET,
                        SEVERITY_POSITIVE,
                        current_provider,
                        Some(current_window),
                        details,
                    ));
                } else {
                    events.push(pending_event(
                        NOTIFICATION_EVENT_QUOTA_RECOVERED_UNEXPECTED,
                        SEVERITY_WARNING,
                        current_provider,
                        Some(current_window),
                        details,
                    ));
                }
            }
        }
    } else if previous_reset.is_some_and(|previous_reset| previous_reset <= now)
        && current_reset.is_none()
    {
        // Some providers report no reset time right after the boundary passes
        // and only populate the next one once the new window is used. The
        // passed boundary is still a cycle roll: usage dropping to a fresh
        // cycle is a reset, and an unused window is an expiry-time change;
        // without this branch the edge would be lost while the field is null.
        let usage_dropped_to_fresh_cycle = matches!((previous_used, current_used), (Some(previous_used), Some(current_used)) if current_used < previous_used);
        if previous_cycle_unused || usage_dropped_to_fresh_cycle {
            let mut details = serde_json::json!({
                "resetAt": current_window.reset_at,
            });
            if let (Some(previous_used), Some(current_used)) = (previous_used, current_used) {
                details["usedPercentBefore"] = serde_json::json!(previous_used);
                details["usedPercentAfter"] = serde_json::json!(current_used);
            }
            if let Some(current_remaining) = current_remaining {
                details["remainingPercent"] = serde_json::json!(current_remaining);
            }
            let (event_type, severity) = if previous_cycle_unused {
                details["resetAtBefore"] = serde_json::json!(previous_window.reset_at);
                (NOTIFICATION_EVENT_QUOTA_RESET_TIME_CHANGED, SEVERITY_INFO)
            } else {
                (NOTIFICATION_EVENT_QUOTA_RESET, SEVERITY_POSITIVE)
            };
            events.push(pending_event(
                event_type,
                severity,
                current_provider,
                Some(current_window),
                details,
            ));
        }
    }

    let previous_remaining = previous_window.remaining_percent;
    if let (Some(previous_remaining), Some(current_remaining)) =
        (previous_remaining, current_remaining)
    {
        let exhausted_now = current_remaining <= EXHAUSTED_REMAINING_PERCENT;
        let was_exhausted = previous_remaining <= EXHAUSTED_REMAINING_PERCENT;
        if !was_exhausted && exhausted_now {
            let mut details = serde_json::json!({ "remainingPercent": current_remaining });
            if let Some(current_used) = current_used {
                details["usedPercent"] = serde_json::json!(current_used);
            }
            events.push(pending_event(
                NOTIFICATION_EVENT_QUOTA_EXHAUSTED,
                SEVERITY_ERROR,
                current_provider,
                Some(current_window),
                details,
            ));
        } else if low_quota_threshold > 0.0
            && previous_remaining > low_quota_threshold
            && current_remaining <= low_quota_threshold
            && !exhausted_now
        {
            events.push(pending_event(
                NOTIFICATION_EVENT_QUOTA_LOW,
                SEVERITY_WARNING,
                current_provider,
                Some(current_window),
                serde_json::json!({
                    "threshold": low_quota_threshold,
                    "remainingPercent": current_remaining,
                }),
            ));
        }
    }
}

pub fn pending_app_started(started_hidden: bool) -> PendingQuotaEvent {
    PendingQuotaEvent {
        event_type: NOTIFICATION_EVENT_APP_STARTED.to_string(),
        severity: SEVERITY_INFO.to_string(),
        provider_id: None,
        provider_name: None,
        window_id: None,
        window_label: None,
        details: Some(serde_json::json!({
            "startedHidden": started_hidden,
            // Display version already embeds the short commit hash, e.g.
            // "1.6.0(a1b2c3d)", so the history entry can show both.
            "version": crate::app_info::app_display_version(),
        })),
    }
}

pub fn pending_app_update_applied(version: &str) -> PendingQuotaEvent {
    PendingQuotaEvent {
        event_type: NOTIFICATION_EVENT_APP_UPDATE_APPLIED.to_string(),
        severity: SEVERITY_POSITIVE.to_string(),
        provider_id: None,
        provider_name: None,
        window_id: None,
        window_label: None,
        details: Some(serde_json::json!({ "version": version })),
    }
}

fn load_history_from_disk(path: &Path) -> EventHistoryFile {
    let history_path = history_path_for_config_path(path);
    let Ok(contents) = fs::read_to_string(&history_path) else {
        return EventHistoryFile::default();
    };
    match serde_json::from_str::<EventHistoryFile>(&contents) {
        Ok(history) if history.schema_version == EVENT_HISTORY_SCHEMA_VERSION => history,
        _ => EventHistoryFile::default(),
    }
}

fn persist_history(path: &Path, history: &EventHistoryFile) -> Result<(), String> {
    let history_path = history_path_for_config_path(path);
    if let Some(parent) = history_path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let temporary_path = history_path.with_file_name(format!(".{EVENT_HISTORY_FILE_NAME}.tmp"));
    let contents = serde_json::to_string_pretty(history).map_err(|error| error.to_string())?;
    fs::write(&temporary_path, contents).map_err(|error| error.to_string())?;
    // rename replaces an existing destination on both Unix and Windows (std
    // uses MOVEFILE_REPLACE_EXISTING there); deleting the destination first
    // would only open a crash window in which the whole history is lost.
    fs::rename(&temporary_path, &history_path).map_err(|error| {
        let _ = fs::remove_file(&temporary_path);
        error.to_string()
    })
}

/// Assigns ids and timestamps, appends to the in-memory + on-disk history,
/// prunes the oldest entries beyond the cap, and returns what was recorded.
pub fn append_events(
    path: &Path,
    pending: Vec<PendingQuotaEvent>,
) -> Result<Vec<QuotaEvent>, String> {
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let mut guard = event_history_cache()
        .lock()
        .map_err(|_| "Event history lock poisoned".to_string())?;
    let mut history = match guard.as_ref() {
        Some((cached_path, history)) if cached_path == path => history.clone(),
        // No cache for this location yet (fresh process, or the active config
        // path switched in-session via the portable-mode toggle): the disk
        // file at this path is the only source of truth.
        _ => load_history_from_disk(path),
    };
    if history.next_id == 0 {
        history.next_id = 1;
    }
    history.schema_version = EVENT_HISTORY_SCHEMA_VERSION;
    let now = Utc::now().to_rfc3339();
    let recorded = pending
        .into_iter()
        .map(|pending| QuotaEvent {
            id: {
                let id = history.next_id;
                history.next_id += 1;
                id
            },
            occurred_at: now.clone(),
            event_type: pending.event_type,
            severity: pending.severity,
            provider_id: pending.provider_id,
            provider_name: pending.provider_name,
            window_id: pending.window_id,
            window_label: pending.window_label,
            details: pending.details,
        })
        .collect::<Vec<_>>();
    history.events.extend(recorded.iter().cloned());
    if history.events.len() > EVENT_HISTORY_LIMIT {
        let overflow = history.events.len() - EVENT_HISTORY_LIMIT;
        history.events.drain(0..overflow);
    }
    persist_history(path, &history)?;
    *guard = Some((path.to_path_buf(), history));
    Ok(recorded)
}

/// Returns the recorded events newest-first.
pub fn read_events(path: &Path) -> Result<Vec<QuotaEvent>, String> {
    let guard = event_history_cache()
        .lock()
        .map_err(|_| "Event history lock poisoned".to_string())?;
    if let Some((cached_path, history)) = guard.as_ref() {
        if cached_path == path {
            return Ok(history.events.iter().rev().cloned().collect());
        }
    }
    drop(guard);
    let history = load_history_from_disk(path);
    let events: Vec<QuotaEvent> = history.events.iter().rev().cloned().collect();
    Ok(events)
}

pub fn clear_events(path: &Path) -> Result<(), String> {
    let mut guard = event_history_cache()
        .lock()
        .map_err(|_| "Event history lock poisoned".to_string())?;
    let mut next_id = match guard.as_ref() {
        Some((cached_path, history)) if cached_path == path => history.next_id,
        // The cache belongs to another location; continue the target file's
        // id sequence instead of restarting from 1 after a portable-mode
        // toggle cleared this location.
        _ => load_history_from_disk(path).next_id,
    };
    if next_id == 0 {
        next_id = 1;
    }
    let history = EventHistoryFile {
        schema_version: EVENT_HISTORY_SCHEMA_VERSION,
        next_id,
        events: Vec::new(),
    };
    persist_history(path, &history)?;
    *guard = Some((path.to_path_buf(), history));
    Ok(())
}

#[tauri::command]
pub fn get_quota_event_history(app: AppHandle) -> Result<Vec<QuotaEvent>, String> {
    let path = config_path_for_app(&app)?;
    read_events(&path)
}

#[tauri::command]
pub fn clear_quota_event_history(app: AppHandle) -> Result<(), String> {
    let path = config_path_for_app(&app)?;
    clear_events(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::ProviderDiagnostics;
    use std::sync::{Mutex, MutexGuard};

    static TEST_HISTORY_LOCK: Mutex<()> = Mutex::new(());

    fn isolate_history() -> MutexGuard<'static, ()> {
        let guard = TEST_HISTORY_LOCK.lock().expect("test history lock");
        *event_history_cache().lock().expect("lock") = None;
        guard
    }

    fn window(id: &str, used_percent: f64, reset_at: Option<&str>) -> QuotaWindow {
        QuotaWindow {
            id: id.to_string(),
            label: format!("{id} window"),
            remaining: None,
            used: None,
            limit: None,
            unit: Some("percent".to_string()),
            used_percent: Some(used_percent),
            remaining_percent: Some(100.0 - used_percent),
            warning_remaining: None,
            reset_at: reset_at.map(str::to_string),
            reset_text: None,
            confidence: "exact".to_string(),
        }
    }

    fn provider(id: &str, status: &str, windows: Vec<QuotaWindow>) -> ProviderSnapshot {
        ProviderSnapshot {
            id: id.to_string(),
            name: format!("Provider {id}"),
            status: status.to_string(),
            source: "remote".to_string(),
            updated_at: Some("2026-10-05T10:00:00Z".to_string()),
            windows,
            error: None,
            diagnostics: None,
            metadata: None,
        }
    }

    fn detect_simple(
        previous: &ProviderSnapshot,
        current: &ProviderSnapshot,
    ) -> Vec<PendingQuotaEvent> {
        detect_provider_events(
            &[previous.clone()],
            &[current.clone()],
            DateTime::parse_from_rfc3339("2026-10-05T12:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
            20.0,
        )
    }

    #[test]
    fn steady_state_detects_nothing() {
        let previous = provider(
            "a",
            "ok",
            vec![window("5h", 40.0, Some("2026-10-05T16:00:00Z"))],
        );
        let current = provider(
            "a",
            "ok",
            vec![window("5h", 42.0, Some("2026-10-05T16:00:00Z"))],
        );
        assert!(detect_simple(&previous, &current).is_empty());
    }

    #[test]
    fn passed_boundary_with_later_reset_records_quota_reset() {
        let previous = provider(
            "a",
            "ok",
            vec![window("5h", 80.0, Some("2026-10-05T11:00:00Z"))],
        );
        let current = provider(
            "a",
            "ok",
            vec![window("5h", 5.0, Some("2026-10-05T16:00:00Z"))],
        );
        let events = detect_simple(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, NOTIFICATION_EVENT_QUOTA_RESET);
        assert_eq!(events[0].severity, SEVERITY_POSITIVE);
        assert_eq!(events[0].window_id.as_deref(), Some("5h"));
        assert_eq!(events[0].provider_name.as_deref(), Some("Provider a"));
    }

    #[test]
    fn reset_time_revision_without_rebound_records_nothing() {
        let previous = provider(
            "a",
            "ok",
            vec![window("5h", 40.0, Some("2026-10-05T16:00:00Z"))],
        );
        let current = provider(
            "a",
            "ok",
            vec![window("5h", 42.0, Some("2026-10-05T16:30:00Z"))],
        );
        assert!(detect_simple(&previous, &current).is_empty());
    }

    #[test]
    fn mid_cycle_confirmed_rebound_records_unexpected_recovery() {
        // Same cycle (reset time unchanged, boundary still in the future), but
        // the accepted snapshot rebounded by more than the verification
        // threshold: quota came back without the window ending.
        let previous = provider(
            "a",
            "ok",
            vec![window("5h", 80.0, Some("2026-10-05T16:00:00Z"))],
        );
        let current = provider(
            "a",
            "ok",
            vec![window("5h", 5.0, Some("2026-10-05T16:00:00Z"))],
        );
        let events = detect_simple(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].event_type,
            NOTIFICATION_EVENT_QUOTA_RECOVERED_UNEXPECTED
        );
        assert_eq!(events[0].severity, SEVERITY_WARNING);
    }

    #[test]
    fn early_window_roll_records_quota_reset() {
        // The provider rolls the window before the boundary it previously
        // announced (e.g. an idle rolling window reporting used=0 with the
        // next boundary now+N): that is a reset, not an unexpected recovery.
        let previous = provider(
            "a",
            "ok",
            vec![window("weekly", 95.0, Some("2026-10-09T16:00:00Z"))],
        );
        let current = provider(
            "a",
            "ok",
            vec![window("weekly", 0.0, Some("2026-10-12T16:00:00Z"))],
        );
        let events = detect_simple(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, NOTIFICATION_EVENT_QUOTA_RESET);
        assert_eq!(events[0].severity, SEVERITY_POSITIVE);
        let details = events[0].details.as_ref().unwrap();
        assert_eq!(details["usedPercentBefore"], serde_json::json!(95.0));
        assert_eq!(details["usedPercentAfter"], serde_json::json!(0.0));
    }

    #[test]
    fn lagging_reset_time_after_boundary_records_quota_reset() {
        // The old boundary has passed and the quota came back, but the
        // provider has not moved its reset time yet: still a reset, not an
        // unexpected recovery.
        let previous = provider(
            "a",
            "ok",
            vec![window("5h", 80.0, Some("2026-10-05T11:00:00Z"))],
        );
        let current = provider(
            "a",
            "ok",
            vec![window("5h", 5.0, Some("2026-10-05T11:00:30Z"))],
        );
        let events = detect_simple(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, NOTIFICATION_EVENT_QUOTA_RESET);
    }

    #[test]
    fn boundary_passed_with_unmoved_reset_time_is_not_a_reset_yet() {
        // The old boundary has passed but the provider has not rolled its
        // reset time yet and usage barely moved: no event until either the
        // reset time advances or the quota actually rebounds.
        let previous = provider(
            "a",
            "ok",
            vec![window("5h", 80.0, Some("2026-10-05T11:00:00Z"))],
        );
        let current = provider(
            "a",
            "ok",
            vec![window("5h", 82.0, Some("2026-10-05T11:00:30Z"))],
        );
        assert!(detect_simple(&previous, &current).is_empty());
    }

    #[test]
    fn boundary_roll_without_usage_records_reset_time_change() {
        // A rolling window that never consumed anything is not a quota reset,
        // but the expiry time still moved to a new cycle: record it as a
        // low-severity time-change event instead of staying silent.
        let previous = provider(
            "a",
            "ok",
            vec![window("5h", 0.0, Some("2026-10-05T11:00:00Z"))],
        );
        let current = provider(
            "a",
            "ok",
            vec![window("5h", 0.0, Some("2026-10-05T16:00:00Z"))],
        );
        let events = detect_simple(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].event_type,
            NOTIFICATION_EVENT_QUOTA_RESET_TIME_CHANGED
        );
        assert_eq!(events[0].severity, SEVERITY_INFO);
        let details = events[0].details.as_ref().unwrap();
        assert_eq!(
            details["resetAtBefore"],
            serde_json::json!("2026-10-05T11:00:00Z")
        );
        assert_eq!(
            details["resetAt"],
            serde_json::json!("2026-10-05T16:00:00Z")
        );
    }

    #[test]
    fn vanished_reset_time_for_unused_window_records_reset_time_change() {
        // The vanished-boundary path classifies the same way: an unused
        // window rolling over is a time change, not a reset.
        let previous = provider(
            "a",
            "ok",
            vec![window("5h", 0.0, Some("2026-10-05T11:00:00Z"))],
        );
        let current = provider("a", "ok", vec![window("5h", 0.0, None)]);
        let events = detect_simple(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].event_type,
            NOTIFICATION_EVENT_QUOTA_RESET_TIME_CHANGED
        );
    }

    #[test]
    fn boundary_passed_with_vanished_reset_time_records_quota_reset() {
        // Some providers report resetAt=null right after the boundary passes
        // and usage drops; the reset edge must not be lost while the field is
        // missing.
        let previous = provider(
            "a",
            "ok",
            vec![window("5h", 37.0, Some("2026-10-05T11:00:00Z"))],
        );
        let current = provider("a", "ok", vec![window("5h", 0.0, None)]);
        let events = detect_simple(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, NOTIFICATION_EVENT_QUOTA_RESET);
        let details = events[0].details.as_ref().unwrap();
        assert_eq!(details["usedPercentBefore"], serde_json::json!(37.0));
        assert_eq!(details["usedPercentAfter"], serde_json::json!(0.0));
    }

    #[test]
    fn vanished_reset_time_with_unchanged_usage_records_nothing() {
        // A provider that merely stops reporting its reset time (data loss,
        // not a cycle roll) must not produce a reset event.
        let previous = provider(
            "a",
            "ok",
            vec![window("5h", 37.0, Some("2026-10-05T11:00:00Z"))],
        );
        let current = provider("a", "ok", vec![window("5h", 37.0, None)]);
        assert!(detect_simple(&previous, &current).is_empty());
    }

    #[test]
    fn repopulated_reset_time_after_vanished_boundary_records_nothing() {
        // After the vanished-boundary reset fired, the provider later reports
        // the next reset time; that repopulation must not fire a second
        // event for the same cycle roll.
        let previous = provider("a", "ok", vec![window("5h", 0.0, None)]);
        let current = provider(
            "a",
            "ok",
            vec![window("5h", 1.0, Some("2026-10-05T16:00:00Z"))],
        );
        assert!(detect_simple(&previous, &current).is_empty());
    }

    #[test]
    fn exhausted_crossing_records_exhausted_without_low() {
        let previous = provider(
            "a",
            "ok",
            vec![window("weekly", 95.0, Some("2026-10-06T00:00:00Z"))],
        );
        let current = provider(
            "a",
            "ok",
            vec![window("weekly", 100.0, Some("2026-10-06T00:00:00Z"))],
        );
        let events = detect_simple(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, NOTIFICATION_EVENT_QUOTA_EXHAUSTED);
        assert_eq!(events[0].severity, SEVERITY_ERROR);
    }

    #[test]
    fn threshold_crossing_records_low_quota() {
        let previous = provider(
            "a",
            "ok",
            vec![window("weekly", 70.0, Some("2026-10-06T00:00:00Z"))],
        );
        let current = provider(
            "a",
            "ok",
            vec![window("weekly", 85.0, Some("2026-10-06T00:00:00Z"))],
        );
        let events = detect_simple(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, NOTIFICATION_EVENT_QUOTA_LOW);
        assert_eq!(
            events[0].details.as_ref().unwrap()["threshold"],
            serde_json::json!(20.0)
        );
    }

    #[test]
    fn provider_failure_and_recovery_are_edge_triggered() {
        let healthy = provider(
            "a",
            "ok",
            vec![window("5h", 40.0, Some("2026-10-05T16:00:00Z"))],
        );

        let mut failing = healthy.clone();
        failing.status = "error".to_string();
        failing.error = Some("Remote provider timed out".to_string());
        failing.diagnostics = Some(ProviderDiagnostics {
            checked_at: "2026-10-05T12:00:00Z".to_string(),
            messages: vec![],
            command_path: Some("node".to_string()),
            exit_code: Some(1),
            duration_ms: Some(100),
            timed_out: Some(false),
            stderr: None,
        });

        let first = detect_simple(&healthy, &failing);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].event_type, NOTIFICATION_EVENT_PROVIDER_ERROR);
        assert_eq!(
            first[0].details.as_ref().unwrap()["error"],
            serde_json::json!("Remote provider timed out")
        );

        // Still failing on the next refresh: no repeat event.
        assert!(detect_simple(&failing, &failing).is_empty());

        let recovered = detect_simple(&failing, &healthy);
        assert_eq!(recovered.len(), 1);
        assert_eq!(
            recovered[0].event_type,
            NOTIFICATION_EVENT_PROVIDER_RECOVERED
        );
    }

    #[test]
    fn new_providers_without_history_produce_no_events() {
        let current = provider("fresh", "ok", vec![window("5h", 40.0, None)]);
        assert!(detect_provider_events(&[], &[current], Utc::now(), 20.0).is_empty());
    }

    #[test]
    fn append_assigns_ids_persists_and_reads_newest_first() {
        let _guard = isolate_history();
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("config.json");

        let recorded = append_events(
            &path,
            vec![
                pending_app_started(false),
                pending_app_update_applied("1.6.0"),
            ],
        )
        .expect("append");
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].id, 1);
        assert_eq!(recorded[1].id, 2);
        assert!(!recorded[0].occurred_at.is_empty());

        let events = read_events(&path).expect("read");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, 2, "newest first");

        // A cold process re-reads the same history from disk.
        *event_history_cache().lock().unwrap() = None;
        let events = read_events(&path).expect("read from disk");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, 2);

        clear_events(&path).expect("clear");
        assert!(read_events(&path).expect("read after clear").is_empty());
    }

    #[test]
    fn history_does_not_leak_across_config_paths() {
        // Toggling portable mode switches the active config path without a
        // restart; the cache from the old location must never surface in or
        // be written to the new location's history.
        let _guard = isolate_history();
        let temp = tempfile::tempdir().expect("temp dir");
        let app_data_path = temp.path().join("appdata").join("config.json");
        let portable_path = temp.path().join("portable").join("config.json");

        append_events(&app_data_path, vec![pending_app_started(false)]).expect("append appdata");

        let recorded = append_events(&portable_path, vec![pending_app_started(true)])
            .expect("append portable");
        assert_eq!(recorded[0].id, 1, "ids restart for the new location");
        assert_eq!(read_events(&portable_path).expect("read portable").len(), 1);
        assert_eq!(
            read_events(&app_data_path).expect("read appdata").len(),
            1,
            "old location keeps only its own events"
        );

        // Clearing one location leaves the other's file untouched.
        clear_events(&app_data_path).expect("clear appdata");
        assert!(read_events(&app_data_path)
            .expect("read cleared")
            .is_empty());
        assert_eq!(read_events(&portable_path).expect("read portable").len(), 1);

        // The cleared location's id sequence continues (its file held
        // next_id 2 before the clear) instead of restarting from 1.
        let resumed = append_events(&app_data_path, vec![pending_app_started(false)])
            .expect("append after clear");
        assert_eq!(
            resumed[0].id, 2,
            "ids continue the cleared location's sequence"
        );
    }

    #[test]
    fn persist_replaces_an_existing_history_file_without_temporary_residue() {
        let _guard = isolate_history();
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("config.json");

        append_events(&path, vec![pending_app_started(false)]).expect("first append");
        append_events(&path, vec![pending_app_started(true)])
            .expect("second append replaces the existing file");

        assert_eq!(read_events(&path).expect("read").len(), 2);
        let temporary_path = history_path_for_config_path(&path)
            .with_file_name(format!(".{EVENT_HISTORY_FILE_NAME}.tmp"));
        assert!(!temporary_path.exists(), "no temporary file residue");
    }

    #[test]
    fn append_prunes_oldest_events_beyond_the_limit() {
        let _guard = isolate_history();
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("config.json");

        for _ in 0..(EVENT_HISTORY_LIMIT + 5) {
            append_events(&path, vec![pending_app_started(false)]).expect("append");
        }

        let events = read_events(&path).expect("read");
        assert_eq!(events.len(), EVENT_HISTORY_LIMIT);
        assert_eq!(
            events[0].id,
            (EVENT_HISTORY_LIMIT + 5) as u64,
            "newest kept"
        );
        assert_eq!(events[events.len() - 1].id, 6, "oldest pruned");
    }

    #[test]
    fn corrupt_history_file_is_treated_as_empty() {
        let _guard = isolate_history();
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("config.json");
        fs::write(history_path_for_config_path(&path), "{ not json").expect("write corrupt file");

        assert!(read_events(&path).expect("read").is_empty());
        let recorded = append_events(&path, vec![pending_app_started(true)]).expect("append");
        assert_eq!(recorded[0].id, 1);
    }

    #[test]
    fn quota_event_serializes_frontend_shape() {
        let event = QuotaEvent {
            id: 7,
            occurred_at: "2026-10-05T12:00:00Z".to_string(),
            event_type: NOTIFICATION_EVENT_QUOTA_RESET.to_string(),
            severity: SEVERITY_POSITIVE.to_string(),
            provider_id: Some("remote-a".to_string()),
            provider_name: Some("Remote A".to_string()),
            window_id: Some("5h".to_string()),
            window_label: Some("5h window".to_string()),
            details: Some(serde_json::json!({ "remainingPercent": 95.0 })),
        };

        let value = serde_json::to_value(&event).expect("serialize");
        assert_eq!(value["eventType"], serde_json::json!("quota-reset"));
        assert_eq!(
            value["occurredAt"],
            serde_json::json!("2026-10-05T12:00:00Z")
        );
        assert_eq!(value["windowLabel"], serde_json::json!("5h window"));
        assert!(value.get("event_type").is_none());
    }
}
