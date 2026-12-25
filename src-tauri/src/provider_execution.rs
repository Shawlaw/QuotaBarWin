//! Per-instance Provider execution for the concurrent refresh pipeline
//! (`docs/refresh-pipeline.md` §4 retry/stabilization lifecycle, §10 runtime
//! isolation): the existing retry, non-retryable error classification and
//! stabilization, packaged as one [`InstanceRunner`] call with unchanged
//! semantics.
//!
//! The functions and constants below are moved here from `quota.rs` so the
//! legacy copies can be deleted (T06) without a behaviour change. The runner
//! never touches the snapshot cache or the store: it returns the instance's
//! complete output group (rows may carry `"ok"`, `"warning"` or `"error"`)
//! and nothing else; only `Err` means no group was produced.
//!
//! Isolation (§10): nothing here mutates process-global state. Every call
//! resolves its own cache directory, environment and pipes; log writes are
//! serialized inside `logger`. A panic inside the blocking execution is caught
//! and mapped to [`RunFailure::Panic`] (in the release profile `panic` is
//! `abort`, so there the process still terminates as before).
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    time::Duration,
};

use chrono::{DateTime, Utc};

use crate::{
    config::{default_config, ProviderConfig},
    logger::{LogLevel, LogSink},
    quota::{ProviderSnapshot, QuotaWindow},
    redact::redact_sensitive,
    refresh_seams::{InstanceRunner, InstanceTask, RunFailure},
    remote_provider_runner::run_remote_provider,
};

/// Back-off before the second and third execution of one instance run.
pub(crate) const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];

const OPTIMISTIC_PERCENT_JUMP_THRESHOLD: f64 = 20.0;
const CONFIRMATION_PERCENT_TOLERANCE: f64 = 20.0;
const RESET_REGRESSION_TOLERANCE_SECONDS: i64 = 2 * 60;

/// Runs exactly one Provider instance: cache heal → up to three executions
/// with the legacy 1 s / 2 s back-off → stabilization against the instance's
/// previous accepted group. See [`InstanceRunner`] for the contract.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProductionRunner;

impl InstanceRunner for ProductionRunner {
    fn run(&self, task: &InstanceTask) -> Result<Vec<ProviderSnapshot>, RunFailure> {
        let log = task_log_sink(task);
        let provider = task.provider.clone();
        let config_path = task.config_path.clone();
        let global_proxy = task.global_proxy.clone();
        let recovery_messages = task.recovery_messages.clone();
        let previous_group = task.previous_group.clone();
        catch_unwind(AssertUnwindSafe(|| {
            let results = run_provider_with_retry(
                provider,
                &config_path,
                global_proxy.as_ref(),
                &recovery_messages,
                &RETRY_DELAYS,
                Some(&log),
            );
            stabilize_provider_results(
                &task.provider,
                results,
                &previous_group,
                &config_path,
                global_proxy.as_ref(),
                &recovery_messages,
                Some(&log),
            )
        }))
        .map_err(|payload| RunFailure::Panic(panic_message(payload.as_ref())))
    }
}

/// Builds the run's `LogSink` the way the legacy entry points do
/// (`LogSink::from_config_path(path, &config)`), from a minimal `AppConfig`:
/// the sink reads only `log_level` and `log_max_bytes`, and the task carries
/// exactly those two values frozen at queue time.
pub(crate) fn task_log_sink(task: &InstanceTask) -> LogSink {
    let mut config = default_config();
    config.log_level = task.log_level.clone();
    config.log_max_bytes = task.log_max_bytes;
    LogSink::from_config_path(&task.config_path, &config)
}

/// Redacted message of a caught panic payload.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    let message = if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "worker panicked without a message".to_string()
    };
    redact_sensitive(&message)
}

pub(crate) fn should_retry_provider_result(providers: &[ProviderSnapshot]) -> bool {
    providers.iter().any(|provider| {
        if provider.status != "error" {
            return false;
        }
        !is_non_retryable_error(provider)
    })
}

pub(crate) fn is_non_retryable_error(provider: &ProviderSnapshot) -> bool {
    if provider
        .diagnostics
        .as_ref()
        .and_then(|d| d.timed_out)
        .unwrap_or(false)
    {
        return false;
    }

    let error_text = provider.error.as_deref().unwrap_or("").to_lowercase();
    let stderr_text = provider
        .diagnostics
        .as_ref()
        .and_then(|d| d.stderr.as_deref())
        .unwrap_or("")
        .to_lowercase();
    let combined = format!("{error_text} {stderr_text}");

    const LOCAL_CONFIGURATION_ERRORS: &[&str] = &[
        "remote provider cache directory is missing",
        "failed to load remote provider manifest",
        "failed to resolve runtime",
        "cached source file does not exist",
        "unsupported remote provider output type",
        "unable to resolve remote provider environment variable",
        "unable to resolve remote provider proxy url",
        "failed to parse remote provider stdout",
        // stdout past the capture limit is not parsed; retrying cannot help.
        "remote provider stdout exceeded",
    ];
    if LOCAL_CONFIGURATION_ERRORS
        .iter()
        .any(|pattern| combined.contains(pattern))
    {
        return true;
    }

    const AUTH_OR_INPUT_ERRORS: &[&str] = &[
        " 400",
        "400:",
        "bad request",
        " 401",
        "401:",
        "unauthorized",
        " 403",
        "403:",
        "forbidden",
        "access token is empty",
        "api key is empty",
        "token is empty",
        "invalid token",
        "invalid api key",
        "missing access token",
        "missing api key",
        "missing token",
        "no access token",
        "authentication failed",
        "permission denied",
    ];
    AUTH_OR_INPUT_ERRORS
        .iter()
        .any(|pattern| combined.contains(pattern))
}

pub(crate) fn run_provider_with_retry(
    provider: ProviderConfig,
    config_path: &Path,
    global_proxy: Option<&crate::proxy::ProxyConfig>,
    recovery_messages: &[String],
    delays: &[std::time::Duration],
    log: Option<&LogSink>,
) -> Vec<ProviderSnapshot> {
    let provider_id = provider_config_id(&provider).to_string();
    if matches!(provider, ProviderConfig::Remote { enabled: true, .. }) {
        // A missing or corrupted cache is repaired from the configured
        // manifest URL before running; failures fall through to the run
        // error below.
        let _ = crate::remote_provider_commands::ensure_remote_provider_cache(
            config_path,
            &provider,
            global_proxy,
            log,
        );
    }
    let mut result = run_provider_config(
        provider.clone(),
        config_path,
        global_proxy,
        recovery_messages,
        log,
    );
    for (attempt, delay) in delays.iter().enumerate() {
        if !should_retry_provider_result(&result) {
            break;
        }
        // Application shutdown: the result would be discarded anyway, so no
        // further child processes are spawned once the app is exiting.
        if shutdown_requested() {
            if let Some(log) = log {
                let _ = log.write(
                    LogLevel::Info,
                    "quota",
                    &format!("provider refresh retry skipped id={provider_id} reason=shutdown"),
                );
            }
            break;
        }
        if let Some(log) = log {
            let _ = log.write(
                LogLevel::Warn,
                "quota",
                &format!(
                    "provider refresh retry scheduled id={} attempt={} delayMs={}",
                    provider_id,
                    attempt + 2,
                    delay.as_millis()
                ),
            );
        }
        std::thread::sleep(*delay);
        result = run_provider_config(
            provider.clone(),
            config_path,
            global_proxy,
            recovery_messages,
            log,
        );
    }
    result
}

/// Set by the refresh runtime when the application is shutting down; stops
/// retry/confirmation runs from spawning further child processes.
pub(crate) static SHUTDOWN_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VerificationReason {
    InvalidProviderUpdatedAt,
    RegressedProviderUpdatedAt,
    InvalidResetAt,
    RegressedResetAt,
    OptimisticPercentJump,
}

impl VerificationReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::InvalidProviderUpdatedAt => "invalid-provider-updated-at",
            Self::RegressedProviderUpdatedAt => "regressed-provider-updated-at",
            Self::InvalidResetAt => "invalid-reset-at",
            Self::RegressedResetAt => "regressed-reset-at",
            Self::OptimisticPercentJump => "optimistic-percent-jump",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfirmationDecision {
    AcceptConfirmed,
    AcceptReverted,
    PreservePrevious,
}

pub(crate) fn stabilize_provider_results(
    provider_config: &ProviderConfig,
    initial_results: Vec<ProviderSnapshot>,
    previous_providers: &[ProviderSnapshot],
    config_path: &Path,
    global_proxy: Option<&crate::proxy::ProxyConfig>,
    recovery_messages: &[String],
    log: Option<&LogSink>,
) -> Vec<ProviderSnapshot> {
    let candidates = initial_results
        .iter()
        .filter_map(|provider| {
            if provider.status == "error" {
                return None;
            }
            let previous = previous_providers
                .iter()
                .find(|previous| previous.id == provider.id)?;
            let (window_id, reason) = verification_required(previous, provider)?;
            Some((provider.id.as_str(), window_id, reason))
        })
        .collect::<Vec<_>>();

    if candidates.is_empty() {
        return initial_results;
    }

    if let Some(log) = log {
        for (provider_id, window_id, reason) in &candidates {
            let _ = log.write(
                LogLevel::Warn,
                "quota",
                &format!(
                    "quota verification detected id={} windowId={} reason={} action=confirm",
                    provider_id,
                    window_id,
                    reason.as_str()
                ),
            );
        }
        let _ = log.write(
            LogLevel::Info,
            "quota",
            &format!(
                "quota verification refresh started providerId={} candidates={}",
                provider_config_id(provider_config),
                candidates.len()
            ),
        );
    }
    if shutdown_requested() {
        // The unconfirmed result is discarded by the coordinator after
        // shutdown; do not spawn the confirmation run.
        return initial_results;
    }

    let confirmation_results = run_provider_with_retry(
        provider_config.clone(),
        config_path,
        global_proxy,
        recovery_messages,
        &RETRY_DELAYS,
        log,
    );

    initial_results
        .into_iter()
        .map(|initial| {
            let Some(previous) = previous_providers
                .iter()
                .find(|previous| previous.id == initial.id)
            else {
                return initial;
            };
            let Some((window_id, reason)) = verification_required(previous, &initial) else {
                return initial;
            };
            let confirmation = confirmation_results
                .iter()
                .find(|confirmation| confirmation.id == initial.id);
            let decision = confirmation
                .map(|confirmation| confirmation_decision(previous, &initial, confirmation))
                .unwrap_or(ConfirmationDecision::PreservePrevious);

            if let Some(log) = log {
                let outcome = match decision {
                    ConfirmationDecision::AcceptConfirmed => "confirmed",
                    ConfirmationDecision::AcceptReverted => "reverted",
                    ConfirmationDecision::PreservePrevious => "pending",
                };
                let _ = log.write(
                    match decision {
                        ConfirmationDecision::PreservePrevious => LogLevel::Warn,
                        _ => LogLevel::Info,
                    },
                    "quota",
                    &format!(
                        "quota verification finished id={} windowId={} reason={} outcome={}",
                        initial.id,
                        window_id,
                        reason.as_str(),
                        outcome
                    ),
                );
            }

            match decision {
                ConfirmationDecision::AcceptConfirmed | ConfirmationDecision::AcceptReverted => {
                    confirmation.cloned().unwrap_or(initial)
                }
                ConfirmationDecision::PreservePrevious => {
                    verification_pending_provider(previous, confirmation, reason)
                }
            }
        })
        .collect()
}

pub(crate) fn verification_required(
    previous: &ProviderSnapshot,
    candidate: &ProviderSnapshot,
) -> Option<(String, VerificationReason)> {
    if let Some(reason) = provider_updated_at_reason(previous, candidate) {
        return Some(("<provider>".to_string(), reason));
    }

    for candidate_window in &candidate.windows {
        let Some(previous_window) = previous
            .windows
            .iter()
            .find(|window| window.id == candidate_window.id)
        else {
            continue;
        };
        if let Some(reason) = reset_at_reason(previous_window, candidate_window) {
            return Some((candidate_window.id.clone(), reason));
        }
        if is_optimistic_percent_jump(previous_window, candidate_window) {
            return Some((
                candidate_window.id.clone(),
                VerificationReason::OptimisticPercentJump,
            ));
        }
    }
    None
}

pub(crate) fn confirmation_decision(
    previous: &ProviderSnapshot,
    initial: &ProviderSnapshot,
    confirmation: &ProviderSnapshot,
) -> ConfirmationDecision {
    if confirmation.status != "ok" {
        return ConfirmationDecision::PreservePrevious;
    }
    if provider_updated_at_reason(previous, confirmation).is_some()
        || confirmation
            .windows
            .iter()
            .filter_map(|window| {
                previous
                    .windows
                    .iter()
                    .find(|previous_window| previous_window.id == window.id)
                    .map(|previous_window| reset_at_reason(previous_window, window))
            })
            .any(|reason| reason.is_some())
    {
        return ConfirmationDecision::PreservePrevious;
    }

    let still_optimistic = confirmation.windows.iter().any(|confirmation_window| {
        previous
            .windows
            .iter()
            .find(|previous_window| previous_window.id == confirmation_window.id)
            .is_some_and(|previous_window| {
                is_optimistic_percent_jump(previous_window, confirmation_window)
            })
    });
    if !still_optimistic {
        return ConfirmationDecision::AcceptReverted;
    }

    if initial_and_confirmation_match_new_state(previous, initial, confirmation) {
        ConfirmationDecision::AcceptConfirmed
    } else {
        ConfirmationDecision::PreservePrevious
    }
}

pub(crate) fn provider_updated_at_reason(
    previous: &ProviderSnapshot,
    candidate: &ProviderSnapshot,
) -> Option<VerificationReason> {
    let candidate_updated_at = candidate.updated_at.as_deref()?;
    let Some(candidate_time) = parse_rfc3339(candidate_updated_at) else {
        return Some(VerificationReason::InvalidProviderUpdatedAt);
    };
    let previous_time = previous.updated_at.as_deref().and_then(parse_rfc3339);
    if previous.updated_at.is_some() && previous_time.is_none() {
        return None;
    }
    if previous_time.is_some_and(|previous_time| candidate_time <= previous_time) {
        return Some(VerificationReason::RegressedProviderUpdatedAt);
    }
    None
}

pub(crate) fn reset_at_reason(
    previous: &QuotaWindow,
    candidate: &QuotaWindow,
) -> Option<VerificationReason> {
    let Some(candidate_reset_at) = candidate.reset_at.as_deref() else {
        return None;
    };
    let Some(candidate_time) = parse_rfc3339(candidate_reset_at) else {
        return Some(VerificationReason::InvalidResetAt);
    };
    let previous_time = previous.reset_at.as_deref().and_then(parse_rfc3339);
    if previous.reset_at.is_some() && previous_time.is_none() {
        return None;
    }
    if previous_time.is_some_and(|previous_time| {
        candidate_time.timestamp() < previous_time.timestamp() - RESET_REGRESSION_TOLERANCE_SECONDS
    }) {
        return Some(VerificationReason::RegressedResetAt);
    }
    None
}

pub(crate) fn parse_rfc3339(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

pub(crate) fn is_optimistic_percent_jump(previous: &QuotaWindow, candidate: &QuotaWindow) -> bool {
    let (Some(previous_used), Some(candidate_used)) =
        (previous.used_percent, candidate.used_percent)
    else {
        return false;
    };
    previous_used.is_finite()
        && candidate_used.is_finite()
        && previous_used - candidate_used >= OPTIMISTIC_PERCENT_JUMP_THRESHOLD
}

pub(crate) fn initial_and_confirmation_match_new_state(
    previous: &ProviderSnapshot,
    initial: &ProviderSnapshot,
    confirmation: &ProviderSnapshot,
) -> bool {
    confirmation.windows.iter().any(|confirmation_window| {
        let Some(previous_window) = previous
            .windows
            .iter()
            .find(|window| window.id == confirmation_window.id)
        else {
            return false;
        };
        let Some(initial_window) = initial
            .windows
            .iter()
            .find(|window| window.id == confirmation_window.id)
        else {
            return false;
        };
        let (Some(initial_used), Some(confirmation_used)) = (
            initial_window.used_percent,
            confirmation_window.used_percent,
        ) else {
            return false;
        };
        is_optimistic_percent_jump(previous_window, initial_window)
            && is_optimistic_percent_jump(previous_window, confirmation_window)
            && (initial_used - confirmation_used).abs() <= CONFIRMATION_PERCENT_TOLERANCE
    })
}

pub(crate) fn verification_pending_provider(
    previous: &ProviderSnapshot,
    confirmation: Option<&ProviderSnapshot>,
    reason: VerificationReason,
) -> ProviderSnapshot {
    let mut pending = previous.clone();
    pending.status = "stale".to_string();
    pending.error = Some(format!(
        "Latest quota result is awaiting a consistent confirmation ({})",
        reason.as_str()
    ));
    pending.diagnostics = confirmation.and_then(|provider| provider.diagnostics.clone());
    for window in &mut pending.windows {
        window.confidence = "unknown".to_string();
    }
    pending
}

pub(crate) fn run_provider_config(
    provider: ProviderConfig,
    config_path: &Path,
    global_proxy: Option<&crate::proxy::ProxyConfig>,
    _recovery_messages: &[String],
    log: Option<&LogSink>,
) -> Vec<ProviderSnapshot> {
    let config_dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    match provider {
        ProviderConfig::Remote {
            id,
            name,
            enabled,
            runtime,
            resolved_runtime,
            trusted_checksum,
            version,
            timeout_seconds,
            window_label_overrides,
            visible_window_ids,
            env_vars,
            ..
        } if enabled => {
            // The cache always resolves beside the active config; the
            // persisted providerDir is migration bookkeeping only.
            let provider_dir = crate::remote_provider_commands::remote_provider_dir_for_config_dir(
                config_dir, &id,
            );
            run_remote_provider(
                &id,
                &name,
                Some(&provider_dir),
                &runtime,
                resolved_runtime.as_deref(),
                trusted_checksum.as_deref(),
                version.as_deref(),
                global_proxy,
                timeout_seconds,
                config_path,
                &env_vars,
                &window_label_overrides,
                &visible_window_ids,
                log,
            )
        }
        ProviderConfig::Remote { .. } => Vec::new(),
    }
}

pub(crate) fn provider_config_id(provider: &ProviderConfig) -> &str {
    match provider {
        ProviderConfig::Remote { id, .. } => id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderConfig;
    use crate::quota::{ProviderDiagnostics, ProviderSnapshot};
    use crate::refresh_seams::InstanceRunner;
    use crate::refresh_test_support::{
        broken_remote_provider, remote_provider, verification_snapshot,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn write_provider_source(temp: &tempfile::TempDir, id: &str, source: &str) {
        let provider_dir =
            crate::remote_provider_commands::remote_provider_dir_for_config_dir(temp.path(), id);
        std::fs::write(provider_dir.join("provider.cjs"), source).expect("write provider source");
    }

    fn provider_file(temp: &tempfile::TempDir, id: &str, name: &str) -> std::path::PathBuf {
        crate::remote_provider_commands::remote_provider_dir_for_config_dir(temp.path(), id)
            .join(name)
    }

    fn log_contents(config_path: &Path) -> String {
        std::fs::read_to_string(config_path.with_file_name("quotabarwin.log")).expect("read log")
    }

    /// A task for a real cached Provider, with the active config directory
    /// beside `temp` so the run is fully hermetic (no network, temp dirs).
    fn production_task(
        temp: &tempfile::TempDir,
        provider: ProviderConfig,
        previous_group: Vec<ProviderSnapshot>,
    ) -> InstanceTask {
        InstanceTask {
            context_key: format!("test-context-{}", provider_config_id(&provider)),
            instance_id: provider_config_id(&provider).to_string(),
            generation: 1,
            provider,
            config_path: temp.path().join("config.json"),
            global_proxy: None,
            recovery_messages: Vec::new(),
            previous_group,
            log_level: "info".to_string(),
            log_max_bytes: crate::config::DEFAULT_LOG_MAX_BYTES,
            queued_at: std::time::Instant::now(),
            flight_id: 1,
        }
    }

    #[test]
    fn production_runner_returns_the_stabilized_group_for_one_instance() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider = remote_provider(&temp, "remote-a", "Remote A", true, 28.0);
        let task = production_task(&temp, provider, Vec::new());

        let rows = ProductionRunner.run(&task).expect("run produces a group");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "remote-a");
        assert_eq!(rows[0].name, "Remote A");
        assert_eq!(rows[0].status, "ok");
        assert_eq!(rows[0].source, "remote");
        assert_eq!(rows[0].windows.len(), 1);
        assert_eq!(rows[0].windows[0].used_percent, Some(28.0));
        assert_eq!(rows[0].windows[0].remaining_percent, Some(72.0));
        assert_eq!(rows[0].windows[0].confidence, "exact");
        assert!(rows[0].error.is_none());
        // The runner never persists anything: no snapshot cache is written.
        assert!(
            !temp.path().join("last_snapshot.quotaBarWin.json").exists(),
            "runner must not write the snapshot cache"
        );
        // But it logs through the task's own sink.
        let log = log_contents(&task.config_path);
        assert!(
            log.contains("remote provider run started name=Remote A runtime=node"),
            "{log}"
        );
    }

    #[test]
    fn production_runner_retries_transient_failures_then_succeeds() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider = remote_provider(&temp, "retry-a", "Retry A", true, 41.0);
        write_provider_source(
            &temp,
            "retry-a",
            r#"
            const fs = require("node:fs");
            const path = require("node:path");
            const statePath = path.join(__dirname, "retry-state.txt");
            const count = Number(fs.existsSync(statePath) ? fs.readFileSync(statePath, "utf8") : "0");
            fs.writeFileSync(statePath, String(count + 1));
            if (count < 2) { process.stderr.write("temporary upstream failure\n"); process.exit(2); }
            console.log(JSON.stringify({status:"ok",updatedAt:null,windows:[{id:"weekly",label:"Weekly",usedPercent:41,confidence:"exact"}]}));
            "#,
        );
        let task = production_task(&temp, provider, Vec::new());

        let rows = ProductionRunner.run(&task).expect("run produces a group");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "ok", "{:?}", rows[0].error);
        assert_eq!(rows[0].windows[0].used_percent, Some(41.0));
        assert_eq!(
            std::fs::read_to_string(provider_file(&temp, "retry-a", "retry-state.txt"))
                .expect("retry state"),
            "3",
            "exactly three executions"
        );
        let log = log_contents(&task.config_path);
        assert!(
            log.contains("provider refresh retry scheduled id=retry-a attempt=2 delayMs=1000"),
            "{log}"
        );
        assert!(
            log.contains("provider refresh retry scheduled id=retry-a attempt=3 delayMs=2000"),
            "{log}"
        );
    }

    #[test]
    fn production_runner_does_not_retry_auth_failures() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider = remote_provider(&temp, "auth-a", "Auth A", true, 10.0);
        write_provider_source(
            &temp,
            "auth-a",
            r#"
            const fs = require("node:fs");
            const path = require("node:path");
            fs.writeFileSync(path.join(__dirname, "auth-state.txt"), "1");
            process.stderr.write("401 Unauthorized: bad token\n");
            process.exit(1);
            "#,
        );
        let task = production_task(&temp, provider, Vec::new());

        let rows = ProductionRunner.run(&task).expect("run produces a group");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "error");
        assert_eq!(
            rows[0].error.as_deref(),
            Some("Remote provider exited with a non-zero status")
        );
        let diagnostics = rows[0].diagnostics.as_ref().expect("diagnostics");
        assert_eq!(diagnostics.exit_code, Some(1));
        assert_eq!(diagnostics.timed_out, Some(false));
        assert!(
            diagnostics
                .stderr
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .contains("unauthorized"),
            "{diagnostics:?}"
        );
        assert!(
            provider_file(&temp, "auth-a", "auth-state.txt").is_file(),
            "the script ran once"
        );
        assert_eq!(
            std::fs::read_to_string(provider_file(&temp, "auth-a", "auth-state.txt"))
                .expect("auth state"),
            "1",
            "exactly one execution"
        );
        assert!(
            !log_contents(&task.config_path).contains("provider refresh retry scheduled"),
            "auth failures are not retried"
        );
    }

    #[test]
    fn production_runner_confirms_an_optimistic_jump() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider = remote_provider(&temp, "remote-a", "Remote A", true, 80.0);
        write_provider_source(
            &temp,
            "remote-a",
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
        );
        let previous = vec![verification_snapshot(
            80.0,
            "2026-01-01T00:00:00Z",
            Some("2030-01-01T00:00:00Z"),
        )];
        let task = production_task(&temp, provider, previous);

        let rows = ProductionRunner.run(&task).expect("run produces a group");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "remote-a");
        assert_eq!(rows[0].status, "ok");
        assert_eq!(rows[0].windows[0].id, "5h");
        assert_eq!(
            rows[0].windows[0].used_percent,
            Some(3.0),
            "the confirmed sample is published, not the first optimistic one"
        );
        assert_eq!(
            std::fs::read_to_string(provider_file(&temp, "remote-a", "verification-state.txt"))
                .expect("verification state"),
            "2",
            "initial run plus exactly one confirmation run"
        );
        let log = log_contents(&task.config_path);
        assert!(log.contains(
            "quota verification detected id=remote-a windowId=5h reason=optimistic-percent-jump action=confirm"
        ), "{log}");
        assert!(
            log.contains("quota verification refresh started providerId=remote-a candidates=1"),
            "{log}"
        );
        assert!(log.contains(
            "quota verification finished id=remote-a windowId=5h reason=optimistic-percent-jump outcome=confirmed"
        ), "{log}");
    }

    #[test]
    fn a_panic_inside_the_run_becomes_a_redacted_run_failure() {
        let payload =
            catch_unwind(|| panic!("token=fake-credential-value")).expect_err("the closure panics");
        assert_eq!(
            panic_message(payload.as_ref()),
            "token=[REDACTED]",
            "the panic message is redacted before it reaches the coordinator"
        );
        let string_payload =
            catch_unwind(|| panic!("{}", "plain message")).expect_err("the closure panics");
        assert_eq!(panic_message(string_payload.as_ref()), "plain message");
    }

    /// M19 (§10): two `node` instances executed concurrently on two threads
    /// never see each other's environment, Provider id or result, and no
    /// credential value reaches the shared log file.
    #[test]
    fn concurrent_instances_do_not_share_environment_or_results() {
        const TOKEN_A: &str = "alpha-token-AAA";
        const TOKEN_B: &str = "bravo-token-BBB";
        std::env::set_var("FAKE_TOKEN_ISO_A", TOKEN_A);
        std::env::set_var("FAKE_TOKEN_ISO_B", TOKEN_B);
        struct EnvGuard;
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                std::env::remove_var("FAKE_TOKEN_ISO_A");
                std::env::remove_var("FAKE_TOKEN_ISO_B");
            }
        }
        let _env_guard = EnvGuard;

        let temp = tempfile::tempdir().expect("temp dir");
        let instances = [
            ("iso-a", "Iso A", "FAKE_TOKEN_ISO_A", "iso-b"),
            ("iso-b", "Iso B", "FAKE_TOKEN_ISO_B", "iso-a"),
        ];
        let mut tasks = Vec::new();
        for (id, name, token_var, peer) in instances {
            let mut provider = remote_provider(&temp, id, name, true, 10.0);
            let ProviderConfig::Remote { env_vars, .. } = &mut provider;
            env_vars.insert("FAKE_TOKEN".to_string(), format!("${{env:{token_var}}}"));
            // Each script announces itself, waits (bounded) for its peer so
            // the two processes genuinely overlap, then echoes its own
            // Provider id and the tail of its own token.
            write_provider_source(
                &temp,
                id,
                &format!(
                    r#"
                    const fs = require("node:fs");
                    const path = require("node:path");
                    const shared = path.join(__dirname, "..");
                    const sleeper = new Int32Array(new SharedArrayBuffer(4));
                    fs.writeFileSync(path.join(shared, "started-{id}"), "1");
                    const deadline = Date.now() + 10000;
                    while (!fs.existsSync(path.join(shared, "started-{peer}"))) {{
                      if (Date.now() > deadline) {{ process.stderr.write("peer timeout"); process.exit(3); }}
                      Atomics.wait(sleeper, 0, 0, 20);
                    }}
                    console.log(JSON.stringify({{status:"ok",updatedAt:null,windows:[{{id:"weekly",label:process.env.QBWIN_PROVIDER_ID + ":" + process.env.FAKE_TOKEN.slice(-3),usedPercent:10,confidence:"exact"}}]}}));
                    "#
                ),
            );
            tasks.push(production_task(&temp, provider, Vec::new()));
        }

        let active = AtomicUsize::new(0);
        let max_active = AtomicUsize::new(0);
        let runner = ProductionRunner;
        let results: Vec<(String, Vec<ProviderSnapshot>)> = std::thread::scope(|scope| {
            let workers: Vec<_> = tasks
                .into_iter()
                .map(|task| {
                    let active = &active;
                    let max_active = &max_active;
                    scope.spawn(move || {
                        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                        max_active.fetch_max(current, Ordering::SeqCst);
                        let rows = runner.run(&task).expect("run produces a group");
                        active.fetch_sub(1, Ordering::SeqCst);
                        (task.instance_id.clone(), rows)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().expect("worker thread"))
                .collect()
        });

        assert_eq!(max_active.load(Ordering::SeqCst), 2, "both runs overlapped");
        for id in ["iso-a", "iso-b"] {
            assert!(
                temp.path()
                    .join("providers")
                    .join("remote")
                    .join(format!("started-{id}"))
                    .is_file(),
                "{id} started"
            );
        }
        let label_for = |id: &str| {
            results
                .iter()
                .find(|(instance_id, _)| instance_id == id)
                .and_then(|(_, rows)| rows.first())
                .unwrap_or_else(|| panic!("{id} result"))
                .windows[0]
                .label
                .clone()
        };
        assert_eq!(label_for("iso-a"), "iso-a:AAA");
        assert_eq!(label_for("iso-b"), "iso-b:BBB");
        for (id, rows) in &results {
            assert_eq!(rows.len(), 1, "{id}");
            assert_eq!(rows[0].id, *id, "{id}: own instance identity");
            assert_eq!(rows[0].status, "ok", "{id}: {:?}", rows[0].error);
        }

        let log = log_contents(&temp.path().join("config.json"));
        assert!(!log.contains(TOKEN_A), "token leaked into the log: {log}");
        assert!(!log.contains(TOKEN_B), "token leaked into the log: {log}");
    }

    fn write_builtin_js_provider(temp: &tempfile::TempDir, id: &str) {
        let provider_dir =
            crate::remote_provider_commands::remote_provider_dir_for_config_dir(temp.path(), id);
        std::fs::create_dir_all(&provider_dir).expect("provider dir");
        std::fs::write(
            provider_dir.join("provider.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "id": id,
                "displayName": id,
                "version": "1.0.0",
                "runtime": "builtin-js",
                "entry": "provider.js",
                "requiredEnvVars": ["BUILTIN_TOKEN"],
                "permissions": ["env:BUILTIN_TOKEN"],
                "output": "provider-snapshot-v1"
            })
            .to_string(),
        )
        .expect("write manifest");
        std::fs::write(
            provider_dir.join("provider.js"),
            r#"
            function main(qb) {
              const token = qb.env.get("BUILTIN_TOKEN");
              return {
                status: "ok",
                metadata: { provider: qb.meta.providerId, tokenTail: token.slice(-5) },
                windows: [{ id: "weekly", label: qb.meta.providerId + ":" + token.slice(-5), remainingPercent: 50, confidence: "exact" }]
              };
            }
            "#,
        )
        .expect("write source");
    }

    /// §10: `builtin-js` builds a fresh engine per call, so two instances run
    /// in parallel threads with isolated environments and results.
    #[test]
    fn builtin_js_instances_run_in_parallel_with_isolated_environments() {
        let temp = tempfile::tempdir().expect("temp dir");
        let instances = [
            ("builtin-a", "alpha-builtin-AAAAA"),
            ("builtin-b", "bravo-builtin-BBBBB"),
        ];
        let mut tasks = Vec::new();
        for (id, token) in instances {
            write_builtin_js_provider(&temp, id);
            let provider = ProviderConfig::Remote {
                id: id.to_string(),
                name: id.to_string(),
                enabled: true,
                version: Some("1.0.0".to_string()),
                manifest_url: "https://example.com/provider.json".to_string(),
                source_url: "https://example.com/provider.js".to_string(),
                provider_dir: None,
                runtime: "builtin-js".to_string(),
                resolved_runtime: None,
                proxy_url: None,
                auto_update: false,
                update_interval_seconds: 3600,
                timeout_seconds: 30,
                trusted_checksum: None,
                installed_at: None,
                updated_at: None,
                last_checked_at: None,
                window_label_overrides: std::collections::HashMap::new(),
                visible_window_ids: Vec::new(),
                show_in_tray: true,
                notifications_enabled: true,
                show_in_screenshot: true,
                env_vars: std::collections::HashMap::from([(
                    "BUILTIN_TOKEN".to_string(),
                    token.to_string(),
                )]),
                setup_state: crate::config::ProviderSetupState::Ready,
                setup_last_tested_at: None,
                install_source: None,
            };
            tasks.push(production_task(&temp, provider, Vec::new()));
        }

        let active = AtomicUsize::new(0);
        let max_active = AtomicUsize::new(0);
        let runner = ProductionRunner;
        let results: Vec<(String, ProviderSnapshot)> = std::thread::scope(|scope| {
            let workers: Vec<_> = tasks
                .into_iter()
                .map(|task| {
                    let active = &active;
                    let max_active = &max_active;
                    scope.spawn(move || {
                        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                        max_active.fetch_max(current, Ordering::SeqCst);
                        let rows = runner.run(&task).expect("run produces a group");
                        active.fetch_sub(1, Ordering::SeqCst);
                        (task.instance_id.clone(), rows)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().expect("worker thread"))
                .map(|(id, mut rows)| (id, rows.pop().expect("one row")))
                .collect()
        });

        assert_eq!(
            max_active.load(Ordering::SeqCst),
            2,
            "both engines ran at once"
        );
        let label_for = |id: &str| {
            results
                .iter()
                .find(|(instance_id, _)| instance_id == id)
                .map(|(_, row)| row.windows[0].label.clone())
                .unwrap_or_else(|| panic!("{id} result"))
        };
        // Each engine saw only its own Provider id and its own token.
        assert_eq!(label_for("builtin-a"), "builtin-a:AAAAA");
        assert_eq!(label_for("builtin-b"), "builtin-b:BBBBB");
        for (id, row) in &results {
            assert_eq!(row.id, *id);
            assert_eq!(row.status, "ok", "{id}: {:?}", row.error);
            let metadata = row.metadata.as_ref().expect("metadata");
            assert_eq!(metadata["provider"], serde_json::json!(id));
            assert_eq!(
                metadata["tokenTail"],
                serde_json::json!(row.windows[0].label.split(':').next_back().unwrap_or(""))
            );
            assert_eq!(
                row.diagnostics
                    .as_ref()
                    .and_then(|d| d.command_path.as_deref()),
                Some("builtin-js")
            );
        }
        let ids: Vec<&str> = results.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["builtin-a", "builtin-b"]);
    }

    // -- moved from quota.rs (the functions under test live here now) -------

    #[test]
    fn run_provider_config_ignores_cached_paths_outside_active_config() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");
        let alien_dir = temp.path().join("alien").join("kimi");
        std::fs::create_dir_all(&alien_dir).expect("create alien dir");
        std::fs::write(
            alien_dir.join("provider.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "id": "kimi",
                "displayName": "Kimi",
                "version": "1.0.0",
                "runtime": "node",
                "entry": "provider.cjs",
                "requiredEnvVars": [],
                "output": "provider-snapshot-v1"
            })
            .to_string(),
        )
        .expect("write alien manifest");
        std::fs::write(alien_dir.join("provider.cjs"), "console.log('alien');")
            .expect("write alien source");

        let mut provider = broken_remote_provider(&temp, "kimi", "Kimi");
        let ProviderConfig::Remote { provider_dir, .. } = &mut provider;
        *provider_dir = Some(alien_dir.clone());

        let results = run_provider_config(provider, &config_path, None, &[], None);

        // The runnable cache must resolve beside the active config; the
        // alien directory referenced by the copied config is never used.
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, "error");
        assert!(results[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Failed to load remote provider manifest"));
        assert!(alien_dir.join("provider.json").is_file());
    }

    #[test]
    fn optimistic_quota_jump_requires_a_matching_second_sample() {
        let previous =
            verification_snapshot(80.0, "2026-01-01T00:00:00Z", Some("2030-01-01T00:00:00Z"));
        let initial =
            verification_snapshot(5.0, "2026-01-01T00:01:00Z", Some("2030-01-01T00:00:00Z"));
        let confirmation =
            verification_snapshot(3.0, "2026-01-01T00:02:00Z", Some("2030-01-01T00:00:00Z"));

        assert_eq!(
            verification_required(&previous, &initial),
            Some(("5h".to_string(), VerificationReason::OptimisticPercentJump))
        );
        assert_eq!(
            confirmation_decision(&previous, &initial, &confirmation),
            ConfirmationDecision::AcceptConfirmed
        );
    }

    #[test]
    fn verification_accepts_a_confirmation_that_reverts_to_the_prior_range() {
        let previous =
            verification_snapshot(80.0, "2026-01-01T00:00:00Z", Some("2030-01-01T00:00:00Z"));
        let initial =
            verification_snapshot(5.0, "2026-01-01T00:01:00Z", Some("2030-01-01T00:00:00Z"));
        let confirmation =
            verification_snapshot(79.0, "2026-01-01T00:02:00Z", Some("2030-01-01T00:00:00Z"));

        assert_eq!(
            confirmation_decision(&previous, &initial, &confirmation),
            ConfirmationDecision::AcceptReverted
        );
    }

    #[test]
    fn codex_log_style_quota_rebound_does_not_publish_the_transient_recovery() {
        // This mirrors the observed Codex pattern: used 75% (25% remaining),
        // then a one-off used 6% (94% remaining), followed by used 82%
        // (18% remaining). The middle response must never become the snapshot.
        let previous =
            verification_snapshot(75.0, "2026-01-01T00:00:00Z", Some("2030-01-01T00:00:00Z"));
        let transient_recovery =
            verification_snapshot(6.0, "2026-01-01T00:01:00Z", Some("2030-01-01T00:00:00Z"));
        let rebound =
            verification_snapshot(82.0, "2026-01-01T00:02:00Z", Some("2030-01-01T00:00:00Z"));

        assert_eq!(
            verification_required(&previous, &transient_recovery),
            Some(("5h".to_string(), VerificationReason::OptimisticPercentJump))
        );
        assert_eq!(
            confirmation_decision(&previous, &transient_recovery, &rebound),
            ConfirmationDecision::AcceptReverted
        );
    }

    #[test]
    fn invalid_reset_at_is_confirmed_before_a_new_sample_is_published() {
        let previous =
            verification_snapshot(40.0, "2026-01-01T00:00:00Z", Some("2030-01-01T00:00:00Z"));
        let initial = verification_snapshot(40.0, "2026-01-01T00:01:00Z", Some("not-a-time"));
        let confirmation =
            verification_snapshot(40.0, "2026-01-01T00:02:00Z", Some("2030-01-01T00:00:00Z"));

        assert_eq!(
            verification_required(&previous, &initial),
            Some(("5h".to_string(), VerificationReason::InvalidResetAt))
        );
        assert_eq!(
            confirmation_decision(&previous, &initial, &confirmation),
            ConfirmationDecision::AcceptReverted
        );
    }

    #[test]
    fn repeated_invalid_reset_at_preserves_the_previous_snapshot_as_stale() {
        let previous =
            verification_snapshot(40.0, "2026-01-01T00:00:00Z", Some("2030-01-01T00:00:00Z"));
        let initial = verification_snapshot(40.0, "2026-01-01T00:01:00Z", Some("not-a-time"));
        let confirmation =
            verification_snapshot(40.0, "2026-01-01T00:02:00Z", Some("still-not-a-time"));

        assert_eq!(
            confirmation_decision(&previous, &initial, &confirmation),
            ConfirmationDecision::PreservePrevious
        );
        let pending = verification_pending_provider(
            &previous,
            Some(&confirmation),
            VerificationReason::InvalidResetAt,
        );
        assert_eq!(pending.status, "stale");
        assert_eq!(pending.windows[0].confidence, "unknown");
    }

    #[test]
    fn regressed_provider_timestamp_requires_confirmation() {
        let previous =
            verification_snapshot(40.0, "2026-01-01T00:02:00Z", Some("2030-01-01T00:00:00Z"));
        let candidate =
            verification_snapshot(40.0, "2026-01-01T00:01:00Z", Some("2030-01-01T00:00:00Z"));

        assert_eq!(
            verification_required(&previous, &candidate),
            Some((
                "<provider>".to_string(),
                VerificationReason::RegressedProviderUpdatedAt
            ))
        );
    }

    fn error_result(error: &str, stderr: Option<&str>) -> Vec<ProviderSnapshot> {
        vec![ProviderSnapshot {
            id: "test".to_string(),
            name: "Test".to_string(),
            status: "error".to_string(),
            source: "remote".to_string(),
            updated_at: None,
            windows: vec![],
            error: Some(error.to_string()),
            diagnostics: stderr.map(|stderr| ProviderDiagnostics {
                checked_at: "2026-06-15T00:00:00Z".to_string(),
                messages: vec![],
                command_path: Some("node".to_string()),
                exit_code: Some(1),
                duration_ms: Some(100),
                timed_out: Some(false),
                stderr: Some(stderr.to_string()),
            }),
            metadata: None,
        }]
    }

    #[test]
    fn retry_decision_retries_timeout() {
        assert!(should_retry_provider_result(&error_result(
            "Remote provider timed out",
            None
        )));
    }

    #[test]
    fn retry_decision_retries_connection_failure() {
        assert!(should_retry_provider_result(&error_result(
            "error sending request: connection refused",
            None
        )));
    }

    #[test]
    fn retry_decision_retries_codex_5xx() {
        assert!(should_retry_provider_result(&error_result(
            "Codex usage API returned 503: service unavailable",
            None
        )));
    }

    #[test]
    fn retry_decision_retries_unknown_error_by_default() {
        assert!(should_retry_provider_result(&error_result(
            "Remote provider exited with a non-zero status",
            Some("temporary upstream failure")
        )));
    }

    #[test]
    fn retry_decision_retries_oversized_stdout_is_not_retried() {
        // An oversized stdout is a Provider bug: retrying cannot fix it.
        assert!(!should_retry_provider_result(&error_result(
            "Remote provider stdout exceeded the 16777216 byte capture limit",
            None
        )));
    }

    #[test]
    fn retry_decision_skips_empty_token() {
        assert!(!should_retry_provider_result(&error_result(
            "Codex access token is empty",
            None
        )));
    }

    #[test]
    fn retry_decision_skips_parse_failure() {
        assert!(!should_retry_provider_result(&error_result(
            "Failed to parse remote provider stdout: invalid JSON",
            None
        )));
    }

    #[test]
    fn retry_decision_skips_auth_failure() {
        assert!(!should_retry_provider_result(&error_result(
            "Codex usage API returned 401: unauthorized",
            None
        )));
    }

    #[test]
    fn retry_decision_skips_local_configuration_failure() {
        assert!(!should_retry_provider_result(&error_result(
            "Failed to resolve runtime: node was not found",
            None
        )));
    }
}
