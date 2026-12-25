//! Injectable seams of the concurrent refresh pipeline
//! (`docs/refresh-pipeline.md` §4–§7).
//!
//! The coordinator (T03) depends only on these traits. Production
//! implementations arrive with the worker (T02) and the store / ownership /
//! writer (T05); hermetic fakes live in `refresh_test_support`.
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use crate::config::{AppConfig, ProviderConfig};
use crate::proxy::ProxyConfig;
use crate::quota::{AppSnapshot, ProviderSnapshot};
use crate::refresh_types::{InstancePhase, RefreshView, TerminalOutcome};

/// Frozen read-only copy of everything a worker needs for one instance run.
///
/// The coordinator snapshots these values when it queues the task; the worker
/// never reads the live config or the store while it runs, so a config save
/// during a network cycle cannot change what an in-flight task executes. The
/// identity fields (`context_key`, `instance_id`, `generation`, `queued_at`,
/// `flight_id`) are carried for diagnostics and tests.
#[derive(Clone)]
#[allow(dead_code)]
pub struct InstanceTask {
    pub context_key: String,
    pub instance_id: String,
    pub generation: u64,
    pub provider: ProviderConfig,
    pub config_path: PathBuf,
    pub global_proxy: Option<ProxyConfig>,
    /// Config-load recovery messages captured with the task (mirrors
    /// `LoadedConfig::recovery_messages`).
    pub recovery_messages: Vec<String>,
    /// The instance's last accepted output group, for retry stabilization.
    pub previous_group: Vec<ProviderSnapshot>,
    /// `AppConfig.log_level` frozen with the task. The runner builds its
    /// `LogSink` from exactly these two values (see
    /// `provider_execution::task_log_sink`); the whole config is deliberately
    /// not copied into the task.
    pub log_level: String,
    /// `AppConfig.log_max_bytes` frozen with the task (log rotation limit).
    pub log_max_bytes: u64,
    pub queued_at: Instant,
    pub flight_id: u64,
}

/// Why a worker could not produce an output group. Every string must already
/// be redacted and safe to log; the coordinator maps any variant to the
/// `internal-error` terminal outcome.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // `Internal` is reserved for runner implementations.
pub enum RunFailure {
    /// The worker thread / process could not be spawned.
    Spawn(String),
    /// The worker panicked; the payload is the panic message.
    Panic(String),
    /// Any other unexpected failure inside the worker.
    Internal(String),
}

/// Runs exactly one instance and returns its complete output group after the
/// existing retry and stabilization semantics. Rows may carry `"ok"`,
/// `"warning"` or `"error"` status; only `Err` means no group was produced.
pub trait InstanceRunner: Send + Sync {
    fn run(&self, task: &InstanceTask) -> Result<Vec<ProviderSnapshot>, RunFailure>;
}

/// The cross-process refresh-owner file lock (§6). `acquire` never blocks its
/// caller: the result is delivered on a background thread through
/// `on_acquired`, and the lock is held until the coordinator calls `release`.
pub trait OwnershipGate: Send + Sync {
    fn acquire(
        &self,
        context_key: &str,
        config_path: &Path,
        on_acquired: Box<dyn FnOnce(Result<(), String>) + Send>,
    );
    fn release(&self, context_key: &str);
}

/// The single ordered persistence writer behind the store. Commits are
/// enqueued in revision order and `flush` persists everything up to
/// `min_revision` (adjacent revisions may coalesce into the newest complete
/// value). A failed flush keeps the previous complete file and the enqueued
/// values so the caller can retry.
pub trait SnapshotWriter: Send + Sync {
    fn enqueue(&self, context_key: &str, revision: u64, snapshot: AppSnapshot);
    fn flush(&self, context_key: &str, min_revision: u64) -> Result<(), String>;
    /// Latest revision known to be on disk (diagnostics / tests).
    #[allow(dead_code)]
    fn last_persisted_revision(&self, context_key: &str) -> Option<u64>;
}

/// One accepted-group commit, before and after, for edge-triggered event
/// detection (§7). `before`/`after` are the instance's own rows only.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    pub context_key: String,
    /// Config file of the context, so the recorder can read the notification
    /// settings that are current at detection time.
    pub config_path: PathBuf,
    pub instance_id: String,
    pub generation: u64,
    pub outcome: TerminalOutcome,
    pub before: Vec<ProviderSnapshot>,
    pub after: Vec<ProviderSnapshot>,
    pub revision: u64,
}

/// Time source of the pipeline: wall-clock RFC 3339 stamps for the view and a
/// monotonic clock for local durations.
pub trait RefreshClock: Send + Sync {
    fn now_rfc3339(&self) -> String;
    fn monotonic(&self) -> Instant;
}

pub struct SystemClock;

impl RefreshClock for SystemClock {
    /// UTC with millisecond precision and a `Z` suffix, the fixture format.
    fn now_rfc3339(&self) -> String {
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    fn monotonic(&self) -> Instant {
        Instant::now()
    }
}

/// Records transitions in commit order (history append + notification
/// dispatch happen behind this seam).
pub trait EventSink: Send + Sync {
    fn record(&self, transition: &Transition);

    /// Blocks until every transition up to `min_revision` has been recorded
    /// (history persisted). Synchronous sinks use the default no-op.
    fn flush(&self, _context_key: &str, _min_revision: u64) -> Result<(), String> {
        Ok(())
    }
}

/// Publishes the authoritative view to the UI (`refresh-view-updated`).
pub trait ViewPublisher: Send + Sync {
    fn publish(&self, view: RefreshView);
}

/// Reads the legacy on-disk snapshot cache (`last_snapshot.quotaBarWin.json`)
/// without taking any lock that a refresh holds.
pub trait LegacyCacheReader: Send + Sync {
    /// `None` when the file is missing or unreadable; never waits for network.
    fn read(&self, config_path: &Path) -> Option<AppSnapshot>;
    /// Change stamp of the disk file (`(len, mtime_nanos)`); `None` when absent.
    fn stamp(&self, config_path: &Path) -> Option<(u64, u128)>;
}

/// One finished flight as seen by the store.
#[derive(Debug, Clone)]
pub struct FlightCommit {
    pub instance_id: String,
    pub generation: u64,
    pub flight_id: u64,
    /// The complete output group after retry + stabilization, or the reason
    /// no group was produced (`RunFailure` → `internal-error`).
    pub result: Result<Vec<ProviderSnapshot>, RunFailure>,
}

/// Why a finished flight was not committed (§3 commit validation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    /// The instance's generation moved on (config/credentials/plugin changed).
    Superseded,
    /// The instance is disabled in the config read at commit time.
    Disabled,
    /// The instance no longer exists in the config read at commit time.
    Deleted,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommitResult {
    Committed(Transition),
    Rejected(RejectReason),
}

/// Outcome of applying a config to the store (§3).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConfigSync {
    /// `(instance id, new generation)` for every instance whose generation
    /// moved, in config order.
    pub bumped: Vec<(String, u64)>,
    /// True when rows, instance state or presentation revision changed, i.e.
    /// a new view must be published.
    pub changed: bool,
    /// True when accepted rows were dropped (identity-set change, delete,
    /// disable): the coordinator must flush the writer synchronously before
    /// publishing, so a cold start never re-adopts the old account's rows.
    pub urgent: bool,
}

/// Authoritative per-context state behind the coordinator (implemented by
/// `snapshot_store::SnapshotStore`; `docs/refresh-pipeline.md` §2, §3, §5).
///
/// Every method is synchronous and never performs network I/O. The
/// coordinator calls them under its short state lock (or the commit lock).
pub trait RefreshStore: Send {
    /// Applies `config`: creates generation entries, bumps generations whose
    /// signature changed (identity-set change drops the instance's rows,
    /// proxy/timeout-only change and `visibleWindowIds` expansion mark them
    /// stale), drops rows of deleted/disabled instances, and advances the
    /// presentation revision when presentation-relevant fields changed. The
    /// signature is re-derived from `config` on every call (sorted keys,
    /// credential-file stat fingerprint), so an external config or secret
    /// file edit is detected here even if no signal was received.
    fn sync_config(&mut self, config: &AppConfig) -> ConfigSync;
    /// Explicit bump for an instance whose managed credentials were written
    /// (treated as an identity-set change). Returns false for unknown ids.
    fn bump_generation(&mut self, config: &AppConfig, instance_id: &str) -> bool;
    fn generation_of(&self, instance_id: &str) -> Option<u64>;
    /// The instance's last accepted group (same generation only).
    fn previous_group(&self, instance_id: &str) -> Vec<ProviderSnapshot>;
    /// Updates phase/flight for the UI; returns false for unknown instances.
    fn set_phase(
        &mut self,
        instance_id: &str,
        phase: InstancePhase,
        flight_id: Option<u64>,
    ) -> bool;
    /// Validates the flight against `config` (existence, enabled, unchanged
    /// generation), merges the group per §2 and assigns the next revision on
    /// success. Updates `lastAttemptAt`/`lastSuccessAt`/`outcome`/`stale`.
    /// Implementations first run the same signature derivation as
    /// `sync_config`, so a commit can never land for a stale generation even
    /// when the caller skipped `sync_config`.
    fn commit(&mut self, config: &AppConfig, commit: &FlightCommit) -> CommitResult;
    /// Adopts a legacy snapshot (cold start or external-process disk update):
    /// rows are attributed by exact id and only for instances whose
    /// generation never advanced in this process.
    fn load_legacy(&mut self, config: &AppConfig, snapshot: AppSnapshot);
    /// A ticket finished: moves the legacy `refreshedAt` to `now`.
    fn mark_round_finished(&mut self, now: &str);
    fn has_data(&self) -> bool;
    fn revision(&self) -> u64;
    /// Legacy snapshot projected with `config`; `None` before any data exists.
    fn project(&self, config: &AppConfig) -> Option<AppSnapshot>;
    /// Full envelope for the UI.
    fn view(
        &self,
        config: &AppConfig,
        session_id: &str,
        context_id: &str,
        rounds: Vec<crate::refresh_types::RefreshRound>,
    ) -> RefreshView;
}
