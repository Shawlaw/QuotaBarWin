//! Quota snapshot types and the legacy refresh entries.
//!
//! Since v1.10.0 every entry in this module is a thin wrapper over the
//! process-wide [`RefreshCoordinator`](crate::refresh_coordinator::RefreshCoordinator)
//! (`docs/refresh-pipeline.md` §9). The serial whole-batch pipeline that used
//! to live here was replaced by bounded concurrent per-instance refresh with
//! per-provider atomic commit; the command signatures, return types, error
//! texts and the legacy `AppSnapshot` shape are unchanged.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::config::config_path_for_app;
use crate::refresh_coordinator::{RefreshReason, RequestScope};
use crate::refresh_runtime;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    pub unit: Option<String>,
    pub used_percent: Option<f64>,
    pub remaining_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning_remaining: Option<f64>,
    pub reset_at: Option<String>,
    pub reset_text: Option<String>,
    pub confidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDiagnostics {
    pub checked_at: String,
    pub messages: Vec<String>,
    pub command_path: Option<String>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub timed_out: Option<bool>,
    pub stderr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSnapshot {
    pub id: String,
    pub name: String,
    pub status: String,
    pub source: String,
    pub updated_at: Option<String>,
    pub windows: Vec<QuotaWindow>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub diagnostics: Option<ProviderDiagnostics>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AppSnapshot {
    pub schema_version: u8,
    pub providers: Vec<ProviderSnapshot>,
    pub refreshed_at: String,
}

pub fn clamp_percent(percent: f64) -> f64 {
    percent.clamp(0.0, 100.0)
}

pub fn clamp_snapshot_percentages(provider: &mut ProviderSnapshot) {
    for window in &mut provider.windows {
        if let Some(used_percent) = window.used_percent {
            let used = clamp_percent(used_percent);
            window.used_percent = Some(used);
            window.remaining_percent = Some(clamp_percent(100.0 - used));
        } else if let Some(remaining_percent) = window.remaining_percent {
            let remaining = clamp_percent(remaining_percent);
            window.remaining_percent = Some(remaining);
            window.used_percent = Some(clamp_percent(100.0 - remaining));
        } else if let (Some(used), Some(limit)) = (window.used, window.limit) {
            if limit > 0.0 {
                let used_percent = clamp_percent((used / limit) * 100.0);
                window.used_percent = Some(used_percent);
                window.remaining_percent = Some(clamp_percent(100.0 - used_percent));
            }
        } else if let (Some(remaining), Some(limit)) = (window.remaining, window.limit) {
            if limit > 0.0 {
                let remaining_percent = clamp_percent((remaining / limit) * 100.0);
                window.remaining_percent = Some(remaining_percent);
                window.used_percent = Some(clamp_percent(100.0 - remaining_percent));
            }
        }
    }
}

/// Legacy cached read: the latest accepted (possibly mixed old/new) snapshot
/// projected with the current config, or `None` before any data exists. Never
/// waits for network or the refresh owner lock.
pub fn get_cached_snapshot_from_config_path(path: &Path) -> Result<Option<AppSnapshot>, String> {
    refresh_runtime::cached_snapshot(path)
}

/// Legacy full refresh: registers an all-providers round, waits until every
/// target is terminal and the legacy durability/side effects are done, then
/// returns the projected snapshot. Blocks; call off the UI thread only.
pub fn build_app_snapshot_from_config_path(path: &Path) -> Result<AppSnapshot, String> {
    refresh_runtime::refresh_and_wait(path, RequestScope::All, RefreshReason::Manual)
}

/// Legacy single-provider refresh: waits only for its own instance.
pub fn refresh_provider_from_config_path(
    path: &Path,
    provider_id: &str,
) -> Result<AppSnapshot, String> {
    refresh_runtime::refresh_and_wait(
        path,
        RequestScope::Single(provider_id.to_string()),
        RefreshReason::Manual,
    )
}

#[tauri::command]
pub async fn refresh_snapshot(app: AppHandle) -> Result<AppSnapshot, String> {
    let path = config_path_for_app(&app)?;
    tauri::async_runtime::spawn_blocking(move || build_app_snapshot_from_config_path(&path))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn refresh_provider(app: AppHandle, provider_id: String) -> Result<AppSnapshot, String> {
    let path = config_path_for_app(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        refresh_provider_from_config_path(&path, &provider_id)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn get_cached_snapshot(app: AppHandle) -> Result<Option<AppSnapshot>, String> {
    let path = config_path_for_app(&app)?;
    get_cached_snapshot_from_config_path(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::AppSnapshot;
    use crate::refresh_durability::{
        snapshot_cache_path_for_config_path, FileLegacyCacheReader, FileSnapshotWriter,
    };
    use crate::refresh_seams::LegacyCacheReader;
    use crate::refresh_test_support::{
        broken_remote_provider, cached_provider, remote_provider, save_config, test_config,
        verification_snapshot,
    };
    use crate::refresh_types::InstancePhase;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    const CONFIG_FILE_NAME: &str = "config.quotaBarWin.json";

    fn config_path(temp: &tempfile::TempDir) -> PathBuf {
        temp.path().join(CONFIG_FILE_NAME)
    }

    fn snapshot_from_config(config: crate::config::AppConfig) -> AppSnapshot {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = save_config(temp.path(), &config);
        build_app_snapshot_from_config_path(&path).expect("snapshot")
    }

    fn write_disk_cache(path: &Path, snapshot: &AppSnapshot) {
        let cache_path = snapshot_cache_path_for_config_path(path);
        std::fs::create_dir_all(cache_path.parent().expect("cache parent")).expect("cache dir");
        std::fs::write(
            &cache_path,
            serde_json::to_string_pretty(snapshot).expect("serialize cache"),
        )
        .expect("write disk cache");
    }

    fn wait_for_file(path: PathBuf, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if path.exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        path.exists()
    }

    /// Both scripts signal `started.txt`; the slow script then blocks until
    /// `release.txt` appears (bounded so a failure can never hang the suite).
    fn barrier_provider_source(used_percent: f64, slow: bool) -> String {
        let wait = if slow {
            r#"
const deadline = Date.now() + 20000;
const sleeper = new Int32Array(new SharedArrayBuffer(4));
while (!fs.existsSync(path.join(__dirname, "release.txt"))) {
  if (Date.now() > deadline) { process.stderr.write("barrier timeout"); process.exit(3); }
  Atomics.wait(sleeper, 0, 0, 20);
}"#
        } else {
            ""
        };
        format!(
            r#"const fs = require("node:fs");
const path = require("node:path");
fs.writeFileSync(path.join(__dirname, "started.txt"), String(Date.now()));{wait}
console.log(JSON.stringify({{status:"ok",updatedAt:null,windows:[{{id:"weekly",label:"Weekly",usedPercent:{used_percent},confidence:"exact"}}]}}));"#
        )
    }

    fn write_provider_source(temp: &tempfile::TempDir, id: &str, source: &str) {
        let provider_dir =
            crate::remote_provider_commands::remote_provider_dir_for_config_dir(temp.path(), id);
        std::fs::write(provider_dir.join("provider.cjs"), source).expect("write provider source");
    }

    fn provider_file(temp: &tempfile::TempDir, id: &str, name: &str) -> PathBuf {
        crate::remote_provider_commands::remote_provider_dir_for_config_dir(temp.path(), id)
            .join(name)
    }

    fn slow_fast_config(temp: &tempfile::TempDir) -> (crate::config::AppConfig, PathBuf) {
        let slow = remote_provider(temp, "slow-a", "Slow A", true, 80.0);
        let fast = remote_provider(temp, "fast-b", "Fast B", true, 70.0);
        write_provider_source(temp, "slow-a", &barrier_provider_source(75.0, true));
        write_provider_source(temp, "fast-b", &barrier_provider_source(65.0, false));
        (test_config(vec![slow, fast]), config_path(temp))
    }

    #[test]
    fn quota_window_serializes_frontend_shape() {
        let window = QuotaWindow {
            id: "weekly".to_string(),
            label: "Weekly limit".to_string(),
            remaining: Some(60.0),
            used: Some(40.0),
            limit: Some(100.0),
            unit: Some("requests".to_string()),
            used_percent: Some(40.0),
            remaining_percent: Some(60.0),
            warning_remaining: Some(20.0),
            reset_at: Some("2026-06-15T00:00:00Z".to_string()),
            reset_text: Some("Monday".to_string()),
            confidence: "exact".to_string(),
        };

        let value = serde_json::to_value(&window).expect("serialize window");
        let parsed = serde_json::from_value::<QuotaWindow>(value.clone()).expect("round trip");

        assert_eq!(value["usedPercent"], serde_json::json!(40.0));
        assert_eq!(value["remaining"], serde_json::json!(60.0));
        assert_eq!(value["warningRemaining"], serde_json::json!(20.0));
        assert_eq!(value["remainingPercent"], serde_json::json!(60.0));
        assert_eq!(value["resetAt"], serde_json::json!("2026-06-15T00:00:00Z"));
        assert!(value.get("used_percent").is_none());
        assert_eq!(parsed, window);
    }

    #[test]
    fn percentages_are_clamped_to_0_100() {
        let mut provider = ProviderSnapshot {
            id: "clamp".to_string(),
            name: "Clamp".to_string(),
            status: "ok".to_string(),
            source: "remote".to_string(),
            updated_at: None,
            windows: vec![QuotaWindow {
                id: "window".to_string(),
                label: "Window".to_string(),
                remaining: None,
                used: None,
                limit: None,
                unit: None,
                used_percent: Some(140.0),
                remaining_percent: None,
                warning_remaining: None,
                reset_at: None,
                reset_text: None,
                confidence: "estimated".to_string(),
            }],
            error: None,
            diagnostics: None,
            metadata: None,
        };

        clamp_snapshot_percentages(&mut provider);

        assert_eq!(provider.windows[0].used_percent, Some(100.0));
        assert_eq!(provider.windows[0].remaining_percent, Some(0.0));
    }

    #[test]
    fn remote_provider_returns_app_snapshot() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let config = test_config(vec![remote_provider(
            &temp, "remote-a", "Remote A", true, 28.0,
        )]);
        save_config(&path, &config);
        let snapshot = build_app_snapshot_from_config_path(&path).expect("snapshot");

        assert_eq!(snapshot.schema_version, 1);
        assert_eq!(snapshot.providers.len(), 1);
        assert_eq!(snapshot.providers[0].name, "Remote A");
        assert_eq!(snapshot.providers[0].source, "remote");
        assert_eq!(snapshot.providers[0].windows.len(), 1);
    }

    #[test]
    fn quota_data_logging_is_disabled_by_default() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let config = test_config(vec![remote_provider(
            &temp, "remote-a", "Remote A", true, 28.0,
        )]);
        save_config(&path, &config);

        build_app_snapshot_from_config_path(&path).expect("snapshot");

        let log_contents =
            std::fs::read_to_string(temp.path().join("quotabarwin.log")).expect("read log");
        assert!(!log_contents.contains("\"target\":\"quota_data\""));
    }

    #[test]
    fn quota_data_logging_writes_refreshed_window_values_when_enabled() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let mut config = test_config(vec![remote_provider(
            &temp, "remote-a", "Remote A", true, 28.0,
        )]);
        config.log_quota_data = true;
        save_config(&path, &config);

        build_app_snapshot_from_config_path(&path).expect("snapshot");

        let log_contents =
            std::fs::read_to_string(temp.path().join("quotabarwin.log")).expect("read log");
        assert!(log_contents.contains("\"target\":\"quota_data\""));
        assert!(log_contents.contains("providerId=\\\"remote-a\\\""));
        assert!(log_contents.contains("windowId=\\\"weekly\\\""));
        assert!(log_contents.contains("usedPercent=28"));
        assert!(log_contents.contains("remainingPercent=72"));
        // Each accepted group is logged exactly once.
        assert_eq!(log_contents.matches("windowId=\\\"weekly\\\"").count(), 1);
    }

    #[test]
    fn quota_percentages_are_in_range() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let config = test_config(vec![remote_provider(
            &temp, "remote-a", "Remote A", true, 28.0,
        )]);
        save_config(&path, &config);
        let snapshot = build_app_snapshot_from_config_path(&path).expect("snapshot");

        for provider in snapshot.providers {
            for window in provider.windows {
                let used = window.used_percent.expect("used percent exists");
                let remaining = window.remaining_percent.expect("remaining percent exists");

                assert!((0.0..=100.0).contains(&used));
                assert!((0.0..=100.0).contains(&remaining));
                assert_eq!(remaining, 100.0 - used);
            }
        }
    }

    #[test]
    fn disabled_provider_is_not_included() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config = test_config(vec![remote_provider(
            &temp, "disabled", "Disabled", false, 28.0,
        )]);

        let snapshot = snapshot_from_config(config);

        assert!(snapshot.providers.is_empty());
    }

    #[test]
    fn cached_snapshot_persists_to_disk_for_cold_start() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let config = test_config(vec![remote_provider(
            &temp, "remote-a", "Remote A", true, 28.0,
        )]);
        save_config(&path, &config);
        let initial = build_app_snapshot_from_config_path(&path).expect("snapshot");
        assert_eq!(initial.providers.len(), 1);
        assert!(snapshot_cache_path_for_config_path(&path).exists());

        // A cold process reads the same rows from the legacy disk cache.
        let cold = FileLegacyCacheReader
            .read(&path)
            .expect("cache exists on disk");
        assert_eq!(cold.providers.len(), 1);
        assert_eq!(cold.providers[0].id, "remote-a");

        let cached = get_cached_snapshot_from_config_path(&path)
            .expect("read cache")
            .expect("cache exists");
        assert_eq!(cached.providers.len(), 1);
        assert_eq!(cached.providers[0].id, "remote-a");
    }

    #[test]
    fn disk_snapshot_cache_is_filtered_by_current_config() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let config = test_config(vec![
            remote_provider(&temp, "remote-b", "Remote B", true, 40.0),
            remote_provider(&temp, "remote-a", "Remote A", false, 20.0),
        ]);
        save_config(&path, &config);
        write_disk_cache(
            &path,
            &AppSnapshot {
                schema_version: 1,
                refreshed_at: "2026-06-08T10:00:00Z".to_string(),
                providers: vec![
                    cached_provider("remote-a", "Remote A"),
                    cached_provider("remote-b", "Remote B"),
                    cached_provider("removed", "Removed"),
                ],
            },
        );

        let cached = get_cached_snapshot_from_config_path(&path)
            .expect("read cache")
            .expect("cache exists");

        assert_eq!(
            cached
                .providers
                .iter()
                .map(|provider| provider.id.as_str())
                .collect::<Vec<_>>(),
            vec!["remote-b"]
        );
    }

    #[test]
    fn memory_snapshot_cache_is_filtered_by_current_config() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let initial_config = test_config(vec![
            remote_provider(&temp, "remote-a", "Remote A", true, 20.0),
            remote_provider(&temp, "remote-b", "Remote B", true, 40.0),
        ]);
        save_config(&path, &initial_config);
        build_app_snapshot_from_config_path(&path).expect("snapshot");

        let mut reordered_config = test_config(vec![
            remote_provider(&temp, "remote-b", "Remote B", true, 40.0),
            remote_provider(&temp, "remote-a", "Remote A", false, 20.0),
        ]);
        let crate::config::ProviderConfig::Remote {
            name,
            window_label_overrides,
            visible_window_ids,
            ..
        } = &mut reordered_config.providers[0];
        *name = "Renamed B".to_string();
        window_label_overrides.insert("weekly".to_string(), "Renamed Weekly".to_string());
        visible_window_ids.push("weekly".to_string());
        save_config(&path, &reordered_config);

        let cached = get_cached_snapshot_from_config_path(&path)
            .expect("read cache")
            .expect("cache exists");

        assert_eq!(
            cached
                .providers
                .iter()
                .map(|provider| provider.id.as_str())
                .collect::<Vec<_>>(),
            vec!["remote-b"]
        );
        assert_eq!(cached.providers[0].name, "Renamed B");
        assert_eq!(cached.providers[0].windows[0].label, "Renamed Weekly");
    }

    #[test]
    fn disk_snapshot_cache_omits_provider_metadata() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let config = test_config(vec![remote_provider(
            &temp, "remote-a", "Remote A", true, 28.0,
        )]);
        save_config(&path, &config);
        let mut provider = cached_provider("remote-a", "Remote A");
        provider.metadata = Some(serde_json::json!({ "secretLike": "do-not-persist" }));
        let snapshot = AppSnapshot {
            schema_version: 1,
            refreshed_at: "2026-06-08T10:00:00Z".to_string(),
            providers: vec![provider],
        };

        let key = crate::refresh_types::context_key(&path);
        let resolver_path = path.clone();
        let writer = FileSnapshotWriter::new(move |_: &str| resolver_path.clone());
        use crate::refresh_seams::SnapshotWriter;
        writer.enqueue(&key, 1, snapshot);
        writer.flush(&key, 1).expect("flush cache");
        let contents = std::fs::read_to_string(snapshot_cache_path_for_config_path(&path))
            .expect("read cache file");

        assert!(!contents.contains("secretLike"));
        assert!(!contents.contains("do-not-persist"));
    }

    #[test]
    fn refresh_provider_updates_only_target_provider_cache_entry() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);

        let config = test_config(vec![
            remote_provider(&temp, "stale-a", "Stale A", true, 20.0),
            remote_provider(&temp, "stale-b", "Stale B", true, 40.0),
        ]);
        save_config(&path, &config);

        let initial = build_app_snapshot_from_config_path(&path).expect("initial snapshot");
        let refreshed =
            refresh_provider_from_config_path(&path, "stale-a").expect("refresh provider");

        assert_eq!(initial.providers.len(), 2);
        assert_eq!(refreshed.providers[0].id, "stale-a");
        assert_eq!(refreshed.providers[1].id, "stale-b");
        assert_eq!(refreshed.providers.len(), 2);
    }

    /// Makes an installed Provider fail on its next run without touching the
    /// config (same generation): the script reports an authorization failure
    /// and exits non-zero, which is not retried.
    fn break_provider_script(temp: &tempfile::TempDir, id: &str) {
        std::fs::write(
            provider_file(temp, id, "provider.cjs"),
            r#"console.error("HTTP 401 unauthorized"); process.exit(2);"#,
        )
        .expect("write failing provider source");
    }

    #[test]
    fn refresh_provider_failure_falls_back_to_cached_snapshot() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);

        let config = test_config(vec![
            remote_provider(&temp, "stale-a", "Stale A", true, 20.0),
            remote_provider(&temp, "stale-b", "Stale B", true, 40.0),
        ]);
        save_config(&path, &config);

        let initial = build_app_snapshot_from_config_path(&path).expect("initial snapshot");
        assert_eq!(initial.providers[0].status, "ok");
        assert!(!initial.providers[0].windows.is_empty());

        break_provider_script(&temp, "stale-a");

        let refreshed =
            refresh_provider_from_config_path(&path, "stale-a").expect("refresh provider");

        assert_eq!(refreshed.providers[0].id, "stale-a");
        assert_eq!(refreshed.providers[0].status, "stale");
        assert_eq!(refreshed.providers[0].windows[0].used_percent, Some(20.0));
        assert_eq!(
            refreshed.providers[0].updated_at, initial.providers[0].updated_at,
            "the original data time is preserved"
        );
        assert!(refreshed.providers[0].error.is_some());
        assert_eq!(refreshed.providers[1].id, "stale-b");
        assert_eq!(refreshed.providers[1].status, "ok");
        assert!(!refreshed.providers[1].windows.is_empty());
    }

    #[test]
    fn build_snapshot_failure_falls_back_to_cached_provider_data() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);

        let config = test_config(vec![
            remote_provider(&temp, "stale-a", "Stale A", true, 20.0),
            remote_provider(&temp, "stale-b", "Stale B", true, 40.0),
        ]);
        save_config(&path, &config);

        let initial = build_app_snapshot_from_config_path(&path).expect("initial snapshot");
        assert_eq!(initial.providers.len(), 2);

        break_provider_script(&temp, "stale-a");

        let snapshot = build_app_snapshot_from_config_path(&path).expect("snapshot");

        assert_eq!(snapshot.providers[0].id, "stale-a");
        assert_eq!(snapshot.providers[0].status, "stale");
        assert!(!snapshot.providers[0].windows.is_empty());
        assert!(snapshot.providers[0].error.is_some());
        assert_eq!(snapshot.providers[1].id, "stale-b");
        assert_eq!(snapshot.providers[1].status, "ok");
        assert!(!snapshot.providers[1].windows.is_empty());
    }

    /// A config change in the identity set (plugin source/version) drops the
    /// instance's cached rows at once, so a failing refresh afterwards reports
    /// `error` instead of presenting the old account's data as `stale`.
    #[test]
    fn identity_config_change_drops_cached_rows_before_the_next_refresh() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);

        let config = test_config(vec![
            remote_provider(&temp, "stale-a", "Stale A", true, 20.0),
            remote_provider(&temp, "stale-b", "Stale B", true, 40.0),
        ]);
        save_config(&path, &config);
        let initial = build_app_snapshot_from_config_path(&path).expect("initial snapshot");
        assert_eq!(initial.providers.len(), 2);

        let broken_config = test_config(vec![
            broken_remote_provider(&temp, "stale-a", "Stale A"),
            remote_provider(&temp, "stale-b", "Stale B", true, 40.0),
        ]);
        save_config(&path, &broken_config);

        // The old rows leave every view immediately (no refresh needed).
        let cached = get_cached_snapshot_from_config_path(&path)
            .expect("read cache")
            .expect("cache exists");
        assert_eq!(
            cached
                .providers
                .iter()
                .map(|provider| provider.id.as_str())
                .collect::<Vec<_>>(),
            vec!["stale-b"]
        );
        // The urgent flush reached the disk cache as well.
        let disk = FileLegacyCacheReader.read(&path).expect("disk cache");
        assert_eq!(
            disk.providers
                .iter()
                .map(|provider| provider.id.as_str())
                .collect::<Vec<_>>(),
            vec!["stale-b"]
        );

        let snapshot = build_app_snapshot_from_config_path(&path).expect("snapshot");
        assert_eq!(snapshot.providers[0].id, "stale-a");
        assert_eq!(snapshot.providers[0].status, "error");
        assert!(snapshot.providers[0].windows.is_empty());
        assert_eq!(snapshot.providers[1].id, "stale-b");
        assert_eq!(snapshot.providers[1].status, "ok");
    }

    #[test]
    fn refresh_provider_failure_without_cache_returns_error() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);

        let config = test_config(vec![broken_remote_provider(&temp, "broken", "Broken")]);
        save_config(&path, &config);

        let snapshot = build_app_snapshot_from_config_path(&path).expect("snapshot");

        assert_eq!(snapshot.providers[0].id, "broken");
        assert_eq!(snapshot.providers[0].status, "error");
        assert!(snapshot.providers[0].windows.is_empty());
        assert!(snapshot.providers[0].error.is_some());
    }

    #[test]
    fn refresh_confirms_an_optimistic_jump_and_records_the_verification_flow() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let provider = remote_provider(&temp, "remote-a", "Remote A", true, 80.0);
        let provider_dir = match &provider {
            crate::config::ProviderConfig::Remote { provider_dir, .. } => {
                provider_dir.clone().expect("provider dir")
            }
        };
        std::fs::write(
            provider_dir.join("provider.cjs"),
            r#"
const fs = require("node:fs");
const path = require("node:path");
const statePath = path.join(__dirname, "verification-state.txt");
const count = Number(fs.existsSync(statePath) ? fs.readFileSync(statePath, "utf8") : "0");
fs.writeFileSync(statePath, String(count + 1));
const usedPercent = count === 0 ? 5 : 3;
console.log(JSON.stringify({
  status: "ok",
  updatedAt: new Date().toISOString(),
  windows: [{
    id: "5h",
    label: "5h",
    usedPercent,
    resetAt: "2030-01-01T00:00:00Z",
    confidence: "exact"
  }]
}));
"#,
        )
        .expect("write sequenced provider");
        let config = test_config(vec![provider]);
        save_config(&path, &config);

        // The previous accepted state (80% used) comes from the legacy disk
        // cache, exactly as a restarted process would see it.
        write_disk_cache(
            &path,
            &AppSnapshot {
                schema_version: 1,
                providers: vec![verification_snapshot(
                    80.0,
                    "2026-01-01T00:00:00Z",
                    Some("2030-01-01T00:00:00Z"),
                )],
                refreshed_at: "2026-01-01T00:00:00Z".to_string(),
            },
        );

        let refreshed =
            refresh_provider_from_config_path(&path, "remote-a").expect("refresh provider");
        assert_eq!(refreshed.providers[0].status, "ok");
        assert_eq!(refreshed.providers[0].windows[0].used_percent, Some(3.0));

        let log = std::fs::read_to_string(temp.path().join("quotabarwin.log")).expect("read log");
        assert!(log.contains("quota verification detected id=remote-a windowId=5h"));
        assert!(log.contains("quota verification refresh started providerId=remote-a candidates=1"));
        assert!(log.contains("quota verification finished id=remote-a windowId=5h"));
        assert!(log.contains("outcome=confirmed"));
    }

    /// M01: a fast Provider must be fetched and committed while a slow
    /// Provider is still blocked on its barrier, and the committed row must
    /// already be visible to cache readers (reproduced failing on v1.9.1).
    #[test]
    fn progressive_refresh_commits_fast_provider_before_slow_provider_releases() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (_config, path) = slow_fast_config(&temp);
        save_config(&path, &_config);

        let refresh_path = path.clone();
        let refresh =
            std::thread::spawn(move || build_app_snapshot_from_config_path(&refresh_path));

        assert!(
            wait_for_file(
                provider_file(&temp, "slow-a", "started.txt"),
                Duration::from_secs(10)
            ),
            "slow provider must start"
        );

        // While the slow provider is held, the fast provider must run and its
        // accepted row must already be readable without waiting for the batch.
        let mut fast_started = false;
        let mut fast_value_visible = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            fast_started |= provider_file(&temp, "fast-b", "started.txt").exists();
            fast_value_visible |= matches!(
                get_cached_snapshot_from_config_path(&path),
                Ok(Some(ref snapshot)) if snapshot.providers.iter().any(|provider| provider.id == "fast-b"
                    && provider.windows[0].used_percent == Some(65.0))
            );
            if fast_started && fast_value_visible {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        // The progressive view reports the slow instance still running while
        // the fast one is already accepted, and the round is unfinished.
        let view = refresh_runtime::read_view(&path).expect("view");
        assert_eq!(view.instance_phase("slow-a"), InstancePhase::Running);
        assert_eq!(
            view.rounds[0].terminal, 1,
            "fast provider counted terminal before the slow one released"
        );
        assert_eq!(view.rounds[0].total, 2);
        assert!(view.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.providers.iter().any(|provider| {
                provider.id == "fast-b" && provider.windows[0].used_percent == Some(65.0)
            })
        }));

        std::fs::write(provider_file(&temp, "slow-a", "release.txt"), "go").expect("release slow");
        let snapshot = refresh.join().expect("refresh thread").expect("snapshot");

        assert_eq!(snapshot.providers.len(), 2);
        assert_eq!(snapshot.providers[0].id, "slow-a");
        assert_eq!(snapshot.providers[1].id, "fast-b");
        assert!(
            fast_started,
            "fast provider must start while the slow provider is held"
        );
        assert!(
            fast_value_visible,
            "fast provider row must be visible before the slow provider releases"
        );
    }

    /// M03/M14: the progressive IPC surface registers a ticket and answers
    /// immediately with the current view; it never waits for the round, and a
    /// cached read never waits for the refresh owner lock.
    #[test]
    fn requesting_a_refresh_returns_the_view_immediately_and_joins_the_active_round() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (config, path) = slow_fast_config(&temp);
        save_config(&path, &config);

        let refresh_path = path.clone();
        let refresh =
            std::thread::spawn(move || build_app_snapshot_from_config_path(&refresh_path));
        assert!(wait_for_file(
            provider_file(&temp, "slow-a", "started.txt"),
            Duration::from_secs(10)
        ));

        let started = Instant::now();
        let view = refresh_runtime::request(&path, refresh_runtime::RefreshRequestPayload::All)
            .expect("view");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "request_refresh must not wait for the held slow provider"
        );
        // Joins the active round: one round, not two.
        assert_eq!(view.rounds.len(), 1);
        assert_eq!(view.rounds[0].total, 2);
        let read_started = Instant::now();
        let _ = get_cached_snapshot_from_config_path(&path).expect("cached read");
        assert!(read_started.elapsed() < Duration::from_secs(2));

        std::fs::write(provider_file(&temp, "slow-a", "release.txt"), "go").expect("release slow");
        let snapshot = refresh.join().expect("refresh thread").expect("snapshot");
        assert_eq!(snapshot.providers.len(), 2);
        // The joined request did not start a second run of either instance:
        // each barrier script records exactly one start.
        for id in ["slow-a", "fast-b"] {
            let starts = std::fs::read_to_string(provider_file(&temp, id, "started.txt"))
                .expect("started file");
            assert_eq!(starts.lines().count(), 1, "{id} must run only once");
        }
    }

    #[test]
    fn refresh_provider_keeps_the_legacy_error_text_for_a_missing_provider() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let config = test_config(vec![remote_provider(
            &temp, "remote-a", "Remote A", true, 28.0,
        )]);
        save_config(&path, &config);

        let error = refresh_provider_from_config_path(&path, "does-not-exist")
            .expect_err("missing provider must fail");
        assert_eq!(error, "Provider does-not-exist was not found");
    }

    /// A managed-secret write invalidates the instance AND re-requests it right
    /// away: the card never sits on "—" until the next scheduler tick.
    #[test]
    fn credential_change_drops_the_old_rows_and_refreshes_the_instance_at_once() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = config_path(&temp);
        let provider = remote_provider(&temp, "remote-a", "Remote A", true, 28.0);
        std::fs::write(
            provider_file(&temp, "remote-a", "provider.cjs"),
            r#"
const fs = require("node:fs");
const path = require("node:path");
const starts = path.join(__dirname, "started.txt");
const count = (fs.existsSync(starts) ? fs.readFileSync(starts, "utf8").trim().split("\n").length : 0) + 1;
fs.appendFileSync(starts, count + "\n");
console.log(JSON.stringify({status:"ok",updatedAt:null,windows:[{id:"weekly",label:"Weekly",usedPercent:28 + count,confidence:"exact"}]}));
"#,
        )
        .expect("write counting provider");
        save_config(&path, &test_config(vec![provider]));

        build_app_snapshot_from_config_path(&path).expect("initial snapshot");
        let before = refresh_runtime::read_view(&path).expect("view");
        assert_eq!(
            before
                .snapshot
                .as_ref()
                .map(|s| s.providers[0].windows[0].used_percent),
            Some(Some(29.0))
        );

        refresh_runtime::credentials_changed(&path, "remote-a");

        // The new generation runs on its own (no explicit request) and the
        // view settles on the new account's value.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut settled = None;
        while Instant::now() < deadline {
            let view = refresh_runtime::read_view(&path).expect("view");
            let instance = view
                .instances
                .iter()
                .find(|i| i.instance_id == "remote-a")
                .expect("instance");
            if instance.generation == 2
                && instance.outcome == Some(crate::refresh_types::TerminalOutcome::Accepted)
            {
                settled = Some(view);
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let settled = settled.expect("generation 2 accepted without a scheduler tick");
        assert_eq!(
            settled
                .snapshot
                .as_ref()
                .map(|s| s.providers[0].windows[0].used_percent),
            Some(Some(30.0))
        );
        let starts = std::fs::read_to_string(provider_file(&temp, "remote-a", "started.txt"))
            .expect("started file");
        assert_eq!(
            starts.trim().split('\n').count(),
            2,
            "exactly one run per generation"
        );
    }
}
