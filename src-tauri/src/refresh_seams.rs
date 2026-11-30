//! Injectable seams of the concurrent refresh pipeline
//! (`docs/refresh-pipeline.md` §4–§7).
//!
//! The coordinator (T03) depends only on these traits. Production
//! implementations arrive with the worker (T02) and the store / ownership /
//! writer (T05); hermetic fakes live in `refresh_test_support`.
#![allow(dead_code)] // Wired into the refresh coordinator (T03) and entries (T06).

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use crate::config::ProviderConfig;
use crate::proxy::ProxyConfig;
use crate::quota::{AppSnapshot, ProviderSnapshot};
use crate::refresh_types::TerminalOutcome;

/// Frozen read-only copy of everything a worker needs for one instance run.
///
/// The coordinator snapshots these values when it queues the task; the worker
/// never reads the live config or the store while it runs, so a config save
/// during a network cycle cannot change what an in-flight task executes.
#[derive(Clone)]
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
    pub queued_at: Instant,
    pub flight_id: u64,
}

/// Why a worker could not produce an output group. Every string must already
/// be redacted and safe to log; the coordinator maps any variant to the
/// `internal-error` terminal outcome.
#[derive(Debug, Clone, PartialEq)]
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
    fn last_persisted_revision(&self, context_key: &str) -> Option<u64>;
}

/// One accepted-group commit, before and after, for edge-triggered event
/// detection (§7). `before`/`after` are the instance's own rows only.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    pub context_key: String,
    pub instance_id: String,
    pub generation: u64,
    pub outcome: TerminalOutcome,
    pub before: Vec<ProviderSnapshot>,
    pub after: Vec<ProviderSnapshot>,
    pub revision: u64,
}

/// Records transitions in commit order (history append + notification
/// dispatch happen behind this seam).
pub trait EventSink: Send + Sync {
    fn record(&self, transition: &Transition);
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
