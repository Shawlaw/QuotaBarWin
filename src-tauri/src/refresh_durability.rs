//! Durability behind the refresh pipeline (`docs/refresh-pipeline.md` §6, §7):
//! the single ordered snapshot writer with atomic replace, the cross-process
//! owner-lease file lock and the transition event recorder.
//!
//! # Lock order (frozen, §6)
//!
//! Two independent chains; the state lock never appears inside the commit
//! chain (same contract as ADR §6):
//!
//! ```text
//! Chain A (registration / dispatch / accounting):
//!   owner file lock (held for the whole round; acquired while holding no other lock)
//!     -> coordinator state lock (short; never spans file-lock acquisition,
//!          Provider execution, disk writes, network or notifications)
//!        -> store lock (read view / update phase, short)
//!
//! Chain B (commit):
//!   commit lock (serializes commit order)
//!     -> CONFIG_WRITE_MUTEX (short; re-reads the on-disk config for validation)
//!        -> store lock (sync + merge + revision assignment)
//!     -> with CONFIG_WRITE_MUTEX and the store lock released, still inside the
//!        commit lock, enqueue the snapshot writer and the event recorder in order
//!     -> only afterwards take the state lock again for round/ticket accounting
//!        and notifications
//! ```
//!
//! The state lock and the commit lock never nest: a committing thread has
//! released the state lock before entering chain B, and code that needs both
//! the state lock and the store may only take them as state lock -> store lock.
//!
//! What this module requires from the coordinator (T03) and the entries (T06):
//!
//! * [`SnapshotWriter::enqueue`] and [`EventSink::record`] only take a short
//!   mutex on the calling thread; all disk I/O, config reads and notification
//!   dispatch run on the dedicated threads started here, outside both chains.
//! * `flush` and `shutdown` block (bounded: 10 s / 5 s) on that I/O, so they
//!   must not be called with the coordinator state lock held (chain A forbids
//!   disk writes under it) nor with `CONFIG_WRITE_MUTEX` held (the recorder
//!   thread reads the config under that mutex and would stall the flush until
//!   it times out).
//! * [`OwnershipGate::acquire`] never blocks its caller and takes the file
//!   lock with no other lock held; its callback runs on the lock thread, so a
//!   thread that holds the state lock must not wait for it.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{self, ThreadId},
    time::{Duration, Instant},
};

use chrono::Utc;
use fs2::FileExt;

use crate::config::{self, AppConfig, AppLanguage, NotificationSettings};
use crate::logger::{LogLevel, LogSink};
use crate::proxy::ProxyConfig;
use crate::quota::{AppSnapshot, ProviderSnapshot};
use crate::quota_events;
use crate::redact::redact_sensitive;
use crate::refresh_seams::{
    EventSink, LegacyCacheReader, OwnershipGate, SnapshotWriter, Transition,
};
use crate::refresh_types::TerminalOutcome;

/// Legacy on-disk snapshot cache, beside the active config (unchanged path and
/// schema, §6).
const SNAPSHOT_CACHE_FILE_NAME: &str = "last_snapshot.quotaBarWin.json";
/// Cross-process refresh-owner lock file, beside the active config (§6).
const REFRESH_LOCK_FILE_NAME: &str = ".refresh.quotaBarWin.lock";

/// Upper bound of one `flush` call.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `shutdown` lets queued work drain before the threads stop.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// Delay before a failed snapshot write is retried; doubles per consecutive
/// failure up to `MAX_RETRY_BACKOFF` (a `flush` asks for an immediate retry).
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_millis(100);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(5);
/// A thread with nothing to do for this long exits; the next `enqueue` or
/// `record` for that context starts a fresh one. There is never more than one
/// thread per context (or per recorder).
const IDLE_EXIT: Duration = Duration::from_secs(60);

const FLUSH_TIMEOUT_ERROR: &str = "snapshot cache flush timed out";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn step_error(step: &str, error: std::io::Error) -> String {
    format!("{step}: {error}")
}

// ---------------------------------------------------------------------------
// Snapshot cache files
// ---------------------------------------------------------------------------

/// Path of the legacy on-disk snapshot cache beside a config file.
pub(crate) fn snapshot_cache_path_for_config_path(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(SNAPSHOT_CACHE_FILE_NAME)
}

/// The disk cache never carries live Provider `metadata`; `diagnostics` are
/// kept (same rule as the legacy `snapshot_for_disk_cache`).
fn snapshot_for_disk_cache(snapshot: &AppSnapshot) -> AppSnapshot {
    let mut cached = snapshot.clone();
    for provider in &mut cached.providers {
        provider.metadata = None;
    }
    cached
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temporary_path_for(target: &Path) -> PathBuf {
    target.with_file_name(format!(
        ".{SNAPSHOT_CACHE_FILE_NAME}.{}.{}.tmp",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Prefix of the temporary files belonging to *this* process.
fn own_temporary_prefix() -> String {
    format!(".{SNAPSHOT_CACHE_FILE_NAME}.{}.", std::process::id())
}

/// Writes `snapshot` to `target` through a unique same-directory temporary
/// file and a direct `rename`. On Windows `std::fs::rename` is
/// `MoveFileExW(.., MOVEFILE_REPLACE_EXISTING)`, so a concurrent reader sees
/// either the previous complete file or the new one — never a missing or
/// partial one. The destination is never deleted first.
fn write_snapshot_atomically(target: &Path, snapshot: &AppSnapshot) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| step_error("create snapshot cache directory", error))?;
    }
    let contents = serde_json::to_string_pretty(&snapshot_for_disk_cache(snapshot))
        .map_err(|error| format!("serialize snapshot cache: {error}"))?;
    let temporary = temporary_path_for(target);
    let result = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|error| step_error("create temporary snapshot cache", error))?;
        file.write_all(contents.as_bytes())
            .map_err(|error| step_error("write temporary snapshot cache", error))?;
        file.sync_all()
            .map_err(|error| step_error("flush temporary snapshot cache", error))?;
        drop(file);
        fs::rename(&temporary, target).map_err(|error| step_error("replace snapshot cache", error))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
        return result;
    }
    remove_own_stale_temporaries(target);
    Ok(())
}

/// Best-effort removal of temporary files this process left behind (a write
/// that died between creating its temporary file and the rename). Another
/// process's temporaries are not ours to delete.
fn remove_own_stale_temporaries(target: &Path) {
    let Some(directory) = target.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let prefix = own_temporary_prefix();
    for entry in entries.flatten() {
        let is_own_temporary = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".tmp"));
        if is_own_temporary {
            let _ = fs::remove_file(entry.path());
        }
    }
}

// ---------------------------------------------------------------------------
// A. FileSnapshotWriter — one ordered writer thread per context
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ContextWriter {
    /// Not yet written, oldest first. Only the newest entry is ever written:
    /// adjacent not-yet-persisted revisions coalesce into the latest complete
    /// value.
    queue: VecDeque<(u64, AppSnapshot)>,
    /// Revision currently being written (outside the lock).
    in_flight: Option<u64>,
    last_persisted: Option<u64>,
    /// Redacted reason of the last failed attempt; cleared by the next success.
    last_error: Option<String>,
    /// Failed attempts so far; a waiting `flush` reports only failures that
    /// happened after it started.
    failures: u64,
    /// Earliest instant a failed entry may be retried (backoff).
    retry_at: Option<Instant>,
    writer_thread: Option<ThreadId>,
}

impl ContextWriter {
    /// Coalesces the queue to its newest entry and takes it for writing.
    /// `None` while a failed entry is still backing off or nothing is queued.
    fn next_entry(&mut self, now: Instant) -> Option<(u64, AppSnapshot)> {
        if self.retry_at.is_some_and(|at| now < at) {
            return None;
        }
        while self.queue.len() > 1 {
            self.queue.pop_front();
        }
        loop {
            let (revision, snapshot) = self.queue.pop_front()?;
            if revision > self.last_persisted.unwrap_or(0) {
                self.in_flight = Some(revision);
                return Some((revision, snapshot));
            }
            // Already persisted (or superseded by a persisted newer value):
            // the file must never regress.
        }
    }
}

#[derive(Default)]
struct WriterState {
    contexts: HashMap<String, ContextWriter>,
    shutdown: bool,
    shutdown_at: Option<Instant>,
}

enum Pick {
    Write((u64, AppSnapshot)),
    Exit,
}

struct WriterInner {
    config_path_for: Box<dyn Fn(&str) -> PathBuf + Send + Sync>,
    state: Mutex<WriterState>,
    changed: Condvar,
}

impl WriterInner {
    /// Guarantees exactly one live writer thread for the context.
    fn ensure_thread(
        self: &Arc<Self>,
        state: &mut WriterState,
        context_key: &str,
    ) -> Result<(), String> {
        if state.shutdown {
            return Err("snapshot cache writer is shut down".to_string());
        }
        let context = state.contexts.entry(context_key.to_string()).or_default();
        if context.writer_thread.is_some() {
            return Ok(());
        }
        let spawn = thread::Builder::new()
            .name("quotabarwin-snapshot-writer".to_string())
            .spawn({
                let inner = Arc::clone(self);
                let context_key = context_key.to_string();
                move || inner.writer_loop(context_key)
            });
        match spawn {
            Ok(handle) => {
                context.writer_thread = Some(handle.thread().id());
                Ok(())
            }
            Err(error) => {
                let message = redact_sensitive(&format!(
                    "failed to spawn snapshot cache writer thread: {error}"
                ));
                context.last_error = Some(message.clone());
                Err(message)
            }
        }
    }

    fn persisted_at_least(state: &WriterState, context_key: &str, min_revision: u64) -> bool {
        state
            .contexts
            .get(context_key)
            .and_then(|context| context.last_persisted)
            .is_some_and(|persisted| persisted >= min_revision)
    }

    fn has_pending_work(state: &WriterState, context_key: &str) -> bool {
        state
            .contexts
            .get(context_key)
            .is_some_and(|context| context.in_flight.is_some() || !context.queue.is_empty())
    }

    /// True once every writer thread has exited; a thread only exits with an
    /// empty queue (or when the shutdown deadline passed), so this implies
    /// the drain finished.
    fn stopped(state: &WriterState) -> bool {
        state
            .contexts
            .values()
            .all(|context| context.writer_thread.is_none())
    }

    fn thread_exiting(state: &mut WriterState, context_key: &str, error: Option<&str>) {
        if let Some(context) = state.contexts.get_mut(context_key) {
            context.writer_thread = None;
            context.in_flight = None;
            if let Some(error) = error {
                context.last_error = Some(error.to_string());
            }
        }
    }

    fn shutdown_deadline_passed(state: &WriterState, now: Instant) -> bool {
        state
            .shutdown_at
            .is_some_and(|at| now.saturating_duration_since(at) >= SHUTDOWN_TIMEOUT)
    }

    fn writer_loop(self: Arc<Self>, context_key: String) {
        // The resolver belongs to the entries (T06): a panic in it, or in
        // the one-time config load, must not strand the context. The target
        // path and the log sink are resolved once per thread start; a config
        // that cannot be loaded simply disables logging.
        let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let config_path = (self.config_path_for)(&context_key);
            let target = snapshot_cache_path_for_config_path(&config_path);
            let log = config::load_or_create_config(&config_path)
                .ok()
                .map(|loaded| LogSink::from_config_path(&config_path, &loaded.config));
            (target, log)
        }));
        let (target, log) = match started {
            Ok(started) => started,
            Err(_) => {
                Self::thread_exiting(
                    &mut lock(&self.state),
                    &context_key,
                    Some("failed to persist snapshot cache: writer thread panicked at startup"),
                );
                drop(lock(&self.state));
                self.changed.notify_all();
                return;
            }
        };
        let mut idle_since: Option<Instant> = None;
        let mut backoff = INITIAL_RETRY_BACKOFF;
        loop {
            let picked = {
                let mut state = lock(&self.state);
                loop {
                    let now = Instant::now();
                    if Self::shutdown_deadline_passed(&state, now) {
                        Self::thread_exiting(&mut state, &context_key, None);
                        break Pick::Exit;
                    }
                    if let Some(entry) = state
                        .contexts
                        .get_mut(&context_key)
                        .and_then(|context| context.next_entry(now))
                    {
                        break Pick::Write(entry);
                    }
                    if state.shutdown {
                        Self::thread_exiting(&mut state, &context_key, None);
                        break Pick::Exit;
                    }
                    let idle_started = *idle_since.get_or_insert(now);
                    let idle_remaining =
                        IDLE_EXIT.saturating_sub(now.saturating_duration_since(idle_started));
                    if idle_remaining.is_zero() {
                        Self::thread_exiting(&mut state, &context_key, None);
                        break Pick::Exit;
                    }
                    let retry_remaining = state
                        .contexts
                        .get(&context_key)
                        .and_then(|context| context.retry_at)
                        .map(|at| at.saturating_duration_since(now))
                        .unwrap_or(IDLE_EXIT);
                    let (next, _) = self
                        .changed
                        .wait_timeout(state, idle_remaining.min(retry_remaining))
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state = next;
                }
            };
            idle_since = None;
            let (revision, snapshot) = match picked {
                Pick::Write(entry) => entry,
                Pick::Exit => {
                    // The alive marker is already cleared: wake a `shutdown`
                    // waiting for this thread to stop.
                    self.changed.notify_all();
                    return;
                }
            };
            // The write runs with no lock held; a panic is treated as one
            // failed attempt so the thread survives and the entry is retried.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                write_snapshot_atomically(&target, &snapshot)
            }))
            .unwrap_or_else(|_| {
                Err("failed to persist snapshot cache: writer panicked".to_string())
            });
            let failure = {
                let mut state = lock(&self.state);
                let context = state.contexts.entry(context_key.clone()).or_default();
                context.in_flight = None;
                match result {
                    Ok(()) => {
                        context.last_persisted = Some(revision);
                        context.last_error = None;
                        context.retry_at = None;
                        backoff = INITIAL_RETRY_BACKOFF;
                        None
                    }
                    Err(error) => {
                        let error =
                            redact_sensitive(&format!("failed to persist snapshot cache: {error}"));
                        // Keep the pending entry for a retry: pushed to the
                        // front so it is the next candidate (a newer entry
                        // queued meanwhile supersedes it through coalescing).
                        context.queue.push_front((revision, snapshot));
                        context.failures += 1;
                        context.retry_at = Some(Instant::now() + backoff);
                        backoff = backoff.saturating_mul(2).min(MAX_RETRY_BACKOFF);
                        context.last_error = Some(error.clone());
                        Some(error)
                    }
                }
            };
            // Log before waking waiters, so a `flush` that returns the error
            // finds the redacted warning already in the structured log
            // (same line and target as the legacy refresh path).
            if let (Some(error), Some(log)) = (failure.as_deref(), log.as_ref()) {
                let _ = log.write(LogLevel::Warn, "quota", error);
            }
            self.changed.notify_all();
        }
    }

    fn shutdown(&self) {
        let mut state = lock(&self.state);
        let calling_thread = thread::current().id();
        let on_writer_thread = state
            .contexts
            .values()
            .any(|context| context.writer_thread == Some(calling_thread));
        if !state.shutdown {
            state.shutdown = true;
            state.shutdown_at = Some(Instant::now());
        }
        let Some(deadline) = state.shutdown_at else {
            return;
        };
        let deadline = deadline + SHUTDOWN_TIMEOUT;
        drop(state);
        self.changed.notify_all();
        // A thread never waits for itself to exit.
        if on_writer_thread {
            return;
        }
        let mut state = lock(&self.state);
        while !Self::stopped(&state) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, _) = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }
}

/// Production [`SnapshotWriter`]: one ordered writer thread per context key,
/// writing `last_snapshot.quotaBarWin.json` beside the context's config file.
///
/// `config_path_for` resolves a context key to its config file (T06 passes the
/// coordinator's context registry lookup). Created once per process.
pub(crate) struct FileSnapshotWriter {
    inner: Arc<WriterInner>,
}

impl FileSnapshotWriter {
    pub(crate) fn new(config_path_for: impl Fn(&str) -> PathBuf + Send + Sync + 'static) -> Self {
        Self {
            inner: Arc::new(WriterInner {
                config_path_for: Box::new(config_path_for),
                state: Mutex::new(WriterState::default()),
                changed: Condvar::new(),
            }),
        }
    }

    /// Redacted reason of the last failed write of the context (`None` after
    /// the latest success).
    #[cfg_attr(not(test), allow(dead_code))] // diagnostics / tests
    pub(crate) fn last_error(&self, context_key: &str) -> Option<String> {
        lock(&self.inner.state)
            .contexts
            .get(context_key)
            .and_then(|context| context.last_error.clone())
    }

    /// Whether a writer thread is currently alive for the context.
    #[cfg_attr(not(test), allow(dead_code))] // diagnostics / tests
    pub(crate) fn writer_alive(&self, context_key: &str) -> bool {
        lock(&self.inner.state)
            .contexts
            .get(context_key)
            .is_some_and(|context| context.writer_thread.is_some())
    }

    /// Revisions not yet persisted, oldest first (diagnostics).
    #[cfg_attr(not(test), allow(dead_code))] // diagnostics / tests
    pub(crate) fn pending_revisions(&self, context_key: &str) -> Vec<u64> {
        lock(&self.inner.state)
            .contexts
            .get(context_key)
            .map(|context| {
                context
                    .queue
                    .iter()
                    .map(|(revision, _)| *revision)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Drains what is queued (bounded, 5 s) and stops every writer thread.
    /// Afterwards `enqueue` is refused and `flush` only reports what was
    /// already persisted. Idempotent.
    pub(crate) fn shutdown(&self) {
        self.inner.shutdown();
    }
}

impl SnapshotWriter for FileSnapshotWriter {
    /// Never blocks the caller beyond the state mutex. Older pending entries
    /// are dropped in favour of the newest revision; the thread is started
    /// lazily on the first enqueue of a context.
    fn enqueue(&self, context_key: &str, revision: u64, snapshot: AppSnapshot) {
        let mut state = lock(&self.inner.state);
        if state.shutdown {
            return;
        }
        // A spawn failure is recorded as the context's last error (surfaced
        // by `flush`); the entry stays queued for a later retry.
        let _ = self.inner.ensure_thread(&mut state, context_key);
        let context = state.contexts.entry(context_key.to_string()).or_default();
        context.queue.retain(|(queued, _)| *queued > revision);
        context.queue.push_back((revision, snapshot));
        drop(state);
        self.inner.changed.notify_all();
    }

    /// Waits until `last_persisted_revision(context) >= min_revision`.
    ///
    /// * `Ok(())` once that revision (or a newer one) is on disk, or when
    ///   nothing is pending for the context (the revision was never enqueued
    ///   or was coalesced into a newer persisted value).
    /// * `Err(last_error)` when a write attempt fails while waiting (the
    ///   previous complete file is kept and the entry stays queued; calling
    ///   `flush` again retries immediately).
    /// * `Err("snapshot cache flush timed out")` after 10 s.
    ///
    /// Called from the writer thread itself it returns at once with the
    /// current state instead of waiting for itself.
    fn flush(&self, context_key: &str, min_revision: u64) -> Result<(), String> {
        let mut state = lock(&self.inner.state);
        let on_writer_thread = state
            .contexts
            .get(context_key)
            .and_then(|context| context.writer_thread)
            .is_some_and(|writer| writer == thread::current().id());
        let last_error = |state: &WriterState| {
            state
                .contexts
                .get(context_key)
                .and_then(|context| context.last_error.clone())
                .unwrap_or_else(|| {
                    let reason = if state.shutdown { "is shut down" } else { "stopped" };
                    format!("snapshot cache writer {reason} before revision {min_revision} was persisted")
                })
        };
        if on_writer_thread || state.shutdown {
            return if WriterInner::persisted_at_least(&state, context_key, min_revision) {
                Ok(())
            } else {
                Err(last_error(&state))
            };
        }
        if !WriterInner::persisted_at_least(&state, context_key, min_revision)
            && WriterInner::has_pending_work(&state, context_key)
        {
            // Make sure a thread is (still) running: a spawn failure is
            // reported at once instead of waiting for the timeout.
            self.inner.ensure_thread(&mut state, context_key)?;
            // Ask for an immediate retry of an entry that is backing off.
            if let Some(context) = state.contexts.get_mut(context_key) {
                context.retry_at = None;
            }
            let reported_failures = state
                .contexts
                .get(context_key)
                .map(|context| context.failures)
                .unwrap_or(0);
            let deadline = Instant::now() + FLUSH_TIMEOUT;
            self.inner.changed.notify_all();
            loop {
                if WriterInner::persisted_at_least(&state, context_key, min_revision)
                    || !WriterInner::has_pending_work(&state, context_key)
                {
                    break;
                }
                // No live thread with work still pending: the shutdown drain
                // window is over or the thread died. Nothing will persist
                // the entry until a later enqueue or flush.
                if state
                    .contexts
                    .get(context_key)
                    .is_some_and(|context| context.writer_thread.is_none())
                {
                    return Err(last_error(&state));
                }
                let context = &state.contexts[context_key];
                if context.failures > reported_failures {
                    if let Some(error) = &context.last_error {
                        return Err(error.clone());
                    }
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(FLUSH_TIMEOUT_ERROR.to_string());
                }
                let (next, _) = self
                    .inner
                    .changed
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
            }
        }
        if WriterInner::persisted_at_least(&state, context_key, min_revision) {
            return Ok(());
        }
        // Nothing is pending for a revision below `min_revision`: nothing
        // will ever persist it on its own.
        state
            .contexts
            .get(context_key)
            .and_then(|context| context.last_error.clone())
            .map_or(Ok(()), Err)
    }

    fn last_persisted_revision(&self, context_key: &str) -> Option<u64> {
        lock(&self.inner.state)
            .contexts
            .get(context_key)
            .and_then(|context| context.last_persisted)
    }
}

impl Drop for FileSnapshotWriter {
    fn drop(&mut self) {
        self.inner.shutdown();
    }
}

/// Production [`LegacyCacheReader`]: reads the atomically published cache
/// file without taking any lock a refresh holds.
pub(crate) struct FileLegacyCacheReader;

impl LegacyCacheReader for FileLegacyCacheReader {
    /// `None` when the file is missing, unreadable or corrupt (never logged).
    fn read(&self, config_path: &Path) -> Option<AppSnapshot> {
        let contents = fs::read_to_string(snapshot_cache_path_for_config_path(config_path)).ok()?;
        serde_json::from_str(&contents).ok()
    }

    fn stamp(&self, config_path: &Path) -> Option<(u64, u128)> {
        let metadata = fs::metadata(snapshot_cache_path_for_config_path(config_path)).ok()?;
        let mtime = metadata
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some((metadata.len(), mtime.as_nanos()))
    }
}

// ---------------------------------------------------------------------------
// B. FileOwnershipGate — the cross-process refresh-owner lease
// ---------------------------------------------------------------------------

fn refresh_lock_path_for_config_path(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(REFRESH_LOCK_FILE_NAME)
}

/// Opens (creating) the lock file and takes the exclusive lock, blocking
/// until it is available. The lock is released when the returned handle is
/// dropped (fs2 `lock_exclusive` = `LockFileEx(LOCKFILE_EXCLUSIVE_LOCK)`).
fn lock_exclusive_blocking(lock_path: &Path) -> Result<File, String> {
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| step_error("create refresh lock directory", error))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|error| step_error("open refresh lock file", error))?;
    file.lock_exclusive()
        .map_err(|error| step_error("lock refresh lock file", error))?;
    Ok(file)
}

#[derive(Default)]
struct GateState {
    /// Bumped by every `acquire` and `release` of a context. An acquisition
    /// thread only keeps the lock it obtained while its generation is still
    /// the current one (a `release` while it was waiting cancels it).
    generations: HashMap<String, u64>,
    /// Contexts whose acquisition thread is blocked on the file lock.
    pending: HashSet<String>,
    /// Held leases; dropping the handle releases the OS lock.
    held: HashMap<String, File>,
}

/// Production [`OwnershipGate`]: the `.refresh.quotaBarWin.lock` exclusive
/// file lock beside the context's config file. Independent processes (the
/// GUI and the standalone CLI) serialize their refresh rounds through it.
pub(crate) struct FileOwnershipGate {
    state: Arc<Mutex<GateState>>,
}

impl Default for FileOwnershipGate {
    fn default() -> Self {
        Self::new()
    }
}

impl FileOwnershipGate {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(GateState::default())),
        }
    }

    /// Whether this gate currently holds the lease of `context_key`.
    #[cfg_attr(not(test), allow(dead_code))] // diagnostics / tests
    pub(crate) fn is_held(&self, context_key: &str) -> bool {
        lock(&self.state).held.contains_key(context_key)
    }

    /// Whether an acquisition of `context_key` is blocked on the file lock.
    #[cfg_attr(not(test), allow(dead_code))] // diagnostics / tests
    pub(crate) fn is_acquiring(&self, context_key: &str) -> bool {
        lock(&self.state).pending.contains(context_key)
    }

    /// Application shutdown: cancels every pending acquisition and releases
    /// every held lease (the OS locks go away when the handles close).
    pub(crate) fn release_all(&self) {
        let keys: Vec<String> = {
            let state = lock(&self.state);
            state
                .pending
                .iter()
                .chain(state.held.keys())
                .cloned()
                .collect()
        };
        for key in keys {
            self.release(&key);
        }
    }

    /// Cancels a pending acquisition and drops the held handle of the
    /// context; the file is returned so the caller decides when it closes.
    fn release_inner(state: &Arc<Mutex<GateState>>, context_key: &str) -> Option<File> {
        let mut state = lock(state);
        state.pending.remove(context_key);
        let generation = state
            .generations
            .entry(context_key.to_string())
            .or_insert(0);
        *generation += 1;
        state.held.remove(context_key)
    }
}

impl OwnershipGate for FileOwnershipGate {
    /// Never blocks the caller. The lock is taken on a dedicated thread
    /// (`quotabarwin-refresh-lock`) with no other lock held; the result is
    /// delivered there through `on_acquired`. Idempotent per context: a
    /// second `acquire` while one is pending is ignored (its callback is
    /// dropped, the pending acquisition reports the result), and an
    /// `acquire` of an already-held context reports `Ok(())` at once.
    fn acquire(
        &self,
        context_key: &str,
        config_path: &Path,
        on_acquired: Box<dyn FnOnce(Result<(), String>) + Send>,
    ) {
        let lock_path = refresh_lock_path_for_config_path(config_path);
        let generation = {
            let mut state = lock(&self.state);
            if state.pending.contains(context_key) {
                return;
            }
            if state.held.contains_key(context_key) {
                drop(state);
                on_acquired(Ok(()));
                return;
            }
            let generation = {
                let generation = state
                    .generations
                    .entry(context_key.to_string())
                    .or_insert(0);
                *generation += 1;
                *generation
            };
            state.pending.insert(context_key.to_string());
            generation
        };
        let state = Arc::clone(&self.state);
        let key = context_key.to_string();
        // Shared so the callback can still be delivered if the thread cannot
        // be spawned (a failed spawn drops its closure).
        let callback = Arc::new(Mutex::new(Some(on_acquired)));
        let thread_callback = Arc::clone(&callback);
        let spawned = thread::Builder::new()
            .name("quotabarwin-refresh-lock".to_string())
            .spawn(move || {
                let result = lock_exclusive_blocking(&lock_path);
                let outcome = {
                    let mut state = lock(&state);
                    state.pending.remove(&key);
                    let still_current = state.generations.get(&key).copied() == Some(generation);
                    if !still_current {
                        // Released (or dropped) while this thread was still
                        // waiting: hand the lock straight back and say
                        // nothing — the coordinator already moved on.
                        None
                    } else {
                        match result {
                            Ok(file) => {
                                state.held.insert(key.clone(), file);
                                Some(Ok(()))
                            }
                            Err(error) => Some(Err(redact_sensitive(&error))),
                        }
                    }
                };
                if let Some(outcome) = outcome {
                    if let Some(on_acquired) = lock(&thread_callback).take() {
                        on_acquired(outcome);
                    }
                }
            });
        if let Err(error) = spawned {
            let mut state = lock(&self.state);
            state.pending.remove(context_key);
            drop(state);
            if let Some(on_acquired) = lock(&callback).take() {
                on_acquired(Err(redact_sensitive(&format!(
                    "failed to spawn refresh lock thread: {error}"
                ))));
            }
        }
    }

    /// Drops the held handle of the context (closing it releases the OS
    /// lock). A pending acquisition is cancelled; releasing a context that is
    /// neither held nor pending is a no-op.
    fn release(&self, context_key: &str) {
        let file = Self::release_inner(&self.state, context_key);
        drop(file);
    }
}

impl Drop for FileOwnershipGate {
    fn drop(&mut self) {
        // Cancel every pending acquisition (they release as soon as the
        // lock is granted) and close every held handle.
        let held = {
            let mut state = lock(&self.state);
            for generation in state.generations.values_mut() {
                *generation += 1;
            }
            state.pending.clear();
            std::mem::take(&mut state.held)
        };
        drop(held);
    }
}

// ---------------------------------------------------------------------------
// C. TransitionEventRecorder — history + notifications in commit order
// ---------------------------------------------------------------------------

/// Everything one transition needs from the config that is current at
/// detection time, read under the config write lock (§3 linearization point).
struct DetectionSettings {
    low_quota_threshold: f64,
    notifications: NotificationSettings,
    muted_provider_ids: HashSet<String>,
    global_proxy: Option<ProxyConfig>,
    language: AppLanguage,
    /// Opt-in `quota_data` logging of every accepted window value.
    log_quota_data: bool,
    log: LogSink,
}

impl DetectionSettings {
    fn from_config(config_path: &Path, config: &AppConfig) -> Self {
        Self {
            low_quota_threshold: config.low_quota_warning_threshold,
            notifications: config.notifications.clone(),
            muted_provider_ids: config::muted_notification_provider_ids(config),
            global_proxy: config.network_proxy.clone(),
            language: config.language.clone(),
            log_quota_data: config.log_quota_data,
            log: LogSink::from_config_path(config_path, config),
        }
    }

    /// Locked read-only view first; a config that is missing or not yet
    /// migrated falls back to `load_or_create_config` (which creates or
    /// migrates it). `None` only when even that fails: nothing is recorded
    /// or logged then.
    fn load(config_path: &Path) -> Option<Self> {
        if let Ok(settings) = config::with_config_read_lock(config_path, |config| {
            Self::from_config(config_path, config)
        }) {
            return Some(settings);
        }
        config::load_or_create_config(config_path)
            .ok()
            .map(|loaded| Self::from_config(config_path, &loaded.config))
    }
}

#[derive(Default)]
struct RecorderState {
    /// Commit order, oldest first.
    queue: VecDeque<Transition>,
    in_flight: Option<(String, u64)>,
    /// Idempotence safety net: the highest revision recorded per context.
    /// A transition whose revision is `<=` this value is a duplicate delivery
    /// and is ignored (checked when enqueued and again when processed).
    last_recorded: HashMap<String, u64>,
    /// Highest revision fully handled (history persisted, dispatch spawned)
    /// per context; `flush` waits on it.
    processed: HashMap<String, u64>,
    shutdown: bool,
    shutdown_at: Option<Instant>,
    thread: Option<ThreadId>,
}

struct RecorderInner {
    state: Mutex<RecorderState>,
    changed: Condvar,
}

impl RecorderInner {
    fn ensure_thread(self: &Arc<Self>, state: &mut RecorderState) -> Result<(), String> {
        if state.shutdown {
            return Err("quota event recorder is shut down".to_string());
        }
        if state.thread.is_some() {
            return Ok(());
        }
        let spawn = thread::Builder::new()
            .name("quotabarwin-event-recorder".to_string())
            .spawn({
                let inner = Arc::clone(self);
                move || inner.recorder_loop()
            });
        match spawn {
            Ok(handle) => {
                state.thread = Some(handle.thread().id());
                Ok(())
            }
            Err(error) => Err(redact_sensitive(&format!(
                "failed to spawn quota event recorder thread: {error}"
            ))),
        }
    }

    fn pending_for(state: &RecorderState, context_key: &str, min_revision: u64) -> bool {
        let matches = |key: &str, revision: u64| key == context_key && revision <= min_revision;
        state
            .in_flight
            .as_ref()
            .is_some_and(|(key, revision)| matches(key, *revision))
            || state
                .queue
                .iter()
                .any(|transition| matches(&transition.context_key, transition.revision))
    }

    fn processed_at_least(state: &RecorderState, context_key: &str, min_revision: u64) -> bool {
        state
            .processed
            .get(context_key)
            .is_some_and(|processed| *processed >= min_revision)
    }

    /// Reproduces the legacy `record_detected_events` sequence for one
    /// accepted-group commit (§7): detect, append to the history, log every
    /// recorded event, then hand the recorded events to the notification
    /// dispatcher (which already spawns its own delivery thread).
    fn process(&self, transition: &Transition) {
        let Some(settings) = DetectionSettings::load(&transition.config_path) else {
            return;
        };
        // Opt-in quota data logging follows the accepted rows (the legacy
        // refresh logged them once per batch; per-group commit logs each
        // group exactly once, when its commit is recorded).
        if settings.log_quota_data && transition.outcome == TerminalOutcome::Accepted {
            log_quota_data(&settings.log, &transition.after);
        }
        let pending = quota_events::detect_provider_events(
            &transition.before,
            &transition.after,
            Utc::now(),
            settings.low_quota_threshold,
        );
        if pending.is_empty() {
            return;
        }
        match quota_events::append_events(&transition.config_path, pending) {
            Ok(recorded) => {
                for event in &recorded {
                    let _ = settings.log.write(
                        LogLevel::Info,
                        "quota_events",
                        &format!(
                            "quota event recorded id={} type={} providerId={} windowId={}",
                            event.id,
                            event.event_type,
                            event.provider_id.as_deref().unwrap_or("-"),
                            event.window_id.as_deref().unwrap_or("-")
                        ),
                    );
                }
                crate::notifications::dispatch_events(
                    &transition.config_path,
                    settings.notifications,
                    settings.muted_provider_ids,
                    settings.global_proxy,
                    settings.language,
                    recorded,
                );
            }
            Err(error) => {
                let _ = settings.log.write(
                    LogLevel::Warn,
                    "quota_events",
                    &format!("failed to persist quota event history: {error}"),
                );
            }
        }
    }

    fn recorder_loop(self: Arc<Self>) {
        let mut idle_since: Option<Instant> = None;
        loop {
            let picked = {
                let mut state = lock(&self.state);
                loop {
                    let now = Instant::now();
                    let shutdown_deadline_passed = state
                        .shutdown_at
                        .is_some_and(|at| now.saturating_duration_since(at) >= SHUTDOWN_TIMEOUT);
                    if let Some(transition) = state.queue.pop_front() {
                        state.in_flight =
                            Some((transition.context_key.clone(), transition.revision));
                        break Some(transition);
                    }
                    if state.shutdown || shutdown_deadline_passed {
                        state.thread = None;
                        break None;
                    }
                    let idle_started = *idle_since.get_or_insert(now);
                    let idle_remaining =
                        IDLE_EXIT.saturating_sub(now.saturating_duration_since(idle_started));
                    if idle_remaining.is_zero() {
                        state.thread = None;
                        break None;
                    }
                    let (next, _) = self
                        .changed
                        .wait_timeout(state, idle_remaining)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state = next;
                }
            };
            idle_since = None;
            let Some(transition) = picked else {
                // The alive marker is already cleared: wake a `shutdown`
                // waiting for this thread to stop.
                self.changed.notify_all();
                return;
            };
            let already_recorded = {
                let state = lock(&self.state);
                state
                    .last_recorded
                    .get(&transition.context_key)
                    .is_some_and(|recorded| transition.revision <= *recorded)
            };
            if !already_recorded {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.process(&transition)
                }))
                .ok();
            }
            let mut state = lock(&self.state);
            let context_key = transition.context_key.clone();
            let revision = transition.revision;
            let recorded = state.last_recorded.entry(context_key.clone()).or_insert(0);
            if revision > *recorded {
                *recorded = revision;
            }
            let processed = state.processed.entry(context_key).or_insert(0);
            if revision > *processed {
                *processed = revision;
            }
            state.in_flight = None;
            drop(state);
            self.changed.notify_all();
        }
    }

    fn shutdown(&self) {
        let mut state = lock(&self.state);
        let on_recorder_thread = state.thread == Some(thread::current().id());
        if !state.shutdown {
            state.shutdown = true;
            state.shutdown_at = Some(Instant::now());
        }
        let Some(deadline) = state.shutdown_at else {
            return;
        };
        let deadline = deadline + SHUTDOWN_TIMEOUT;
        drop(state);
        self.changed.notify_all();
        if on_recorder_thread {
            return;
        }
        let mut state = lock(&self.state);
        // The thread only exits with an empty queue (or once the shutdown
        // deadline passed), so waiting for it to stop also waits for the drain.
        while state.thread.is_some() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, _) = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }
}

/// Production [`EventSink`]: one recorder thread per recorder (create one per
/// process) that persists quota events and dispatches notifications in commit
/// order, off the committing thread.
///
/// Idempotence safety net: the recorder keeps `last_recorded_revision` per
/// context and ignores any transition whose `revision` is `<=` it, so a
/// duplicate delivery of the same commit is never recorded or dispatched twice.
pub(crate) struct TransitionEventRecorder {
    inner: Arc<RecorderInner>,
}

impl Default for TransitionEventRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl TransitionEventRecorder {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(RecorderInner {
                state: Mutex::new(RecorderState::default()),
                changed: Condvar::new(),
            }),
        }
    }

    /// Highest revision recorded so far for the context.
    #[cfg_attr(not(test), allow(dead_code))] // diagnostics / tests
    pub(crate) fn last_recorded_revision(&self, context_key: &str) -> Option<u64> {
        lock(&self.inner.state)
            .last_recorded
            .get(context_key)
            .copied()
    }

    /// Highest revision fully handled (history persisted, dispatch spawned).
    #[cfg_attr(not(test), allow(dead_code))] // diagnostics / tests
    pub(crate) fn processed_revision(&self, context_key: &str) -> Option<u64> {
        lock(&self.inner.state).processed.get(context_key).copied()
    }

    /// Drains the queue (bounded, 5 s) and stops the thread. Idempotent.
    pub(crate) fn shutdown(&self) {
        self.inner.shutdown();
    }
}

impl EventSink for TransitionEventRecorder {
    /// Never blocks the caller beyond the state mutex: the transition is
    /// queued and the recorder thread does the config read, detection,
    /// history append and dispatch later, in commit order.
    fn record(&self, transition: &Transition) {
        let mut state = lock(&self.inner.state);
        if state.shutdown {
            return;
        }
        let duplicate = state
            .last_recorded
            .get(&transition.context_key)
            .is_some_and(|recorded| transition.revision <= *recorded);
        if duplicate {
            return;
        }
        let _ = self.inner.ensure_thread(&mut state);
        state.queue.push_back(transition.clone());
        drop(state);
        self.inner.changed.notify_all();
    }

    /// Waits (bounded, 10 s) until every queued transition of the context up
    /// to `min_revision` has been processed — the history is on disk and the
    /// notification dispatch has been spawned. A revision that was never
    /// recorded (or a context with nothing pending) returns at once.
    fn flush(&self, context_key: &str, min_revision: u64) -> Result<(), String> {
        let mut state = lock(&self.inner.state);
        let on_recorder_thread = state.thread == Some(thread::current().id());
        let done = |state: &RecorderState| {
            RecorderInner::processed_at_least(state, context_key, min_revision)
        };
        if on_recorder_thread || state.shutdown {
            return if done(&state) {
                Ok(())
            } else {
                Err(format!(
                    "quota event recorder is shut down before revision {min_revision} was recorded"
                ))
            };
        }
        if RecorderInner::pending_for(&state, context_key, min_revision) {
            self.inner.ensure_thread(&mut state)?;
            let deadline = Instant::now() + FLUSH_TIMEOUT;
            loop {
                if done(&state) || !RecorderInner::pending_for(&state, context_key, min_revision) {
                    break;
                }
                // The shutdown drain window is over and the thread is gone.
                if state.shutdown && state.thread.is_none() {
                    return Err(format!(
                        "quota event recorder is shut down before revision {min_revision} was recorded"
                    ));
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(format!(
                        "quota event recording flush timed out (revision {min_revision})"
                    ));
                }
                let (next, _) = self
                    .inner
                    .changed
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
            }
        }
        Ok(())
    }
}

impl Drop for TransitionEventRecorder {
    fn drop(&mut self) {
        self.inner.shutdown();
    }
}

/// Opt-in `quota_data` logging (config `logQuotaData`): one unfiltered line
/// per accepted window, in the legacy format.
fn log_quota_data(log: &LogSink, providers: &[ProviderSnapshot]) {
    for provider in providers {
        if provider.windows.is_empty() {
            let _ = log.write_unfiltered(
                LogLevel::Info,
                "quota_data",
                &format!(
                    "quota data providerId={} providerStatus={} windows=0",
                    log_string(&provider.id),
                    log_string(&provider.status)
                ),
            );
            continue;
        }

        for window in &provider.windows {
            let _ = log.write_unfiltered(
                LogLevel::Info,
                "quota_data",
                &format!(
                    "quota data providerId={} providerStatus={} windowId={} used={} limit={} remaining={} usedPercent={} remainingPercent={} resetAt={} confidence={}",
                    log_string(&provider.id),
                    log_string(&provider.status),
                    log_string(&window.id),
                    log_number(window.used),
                    log_number(window.limit),
                    log_number(window.remaining),
                    log_number(window.used_percent),
                    log_number(window.remaining_percent),
                    log_optional_string(window.reset_at.as_deref()),
                    log_string(&window.confidence)
                ),
            );
        }
    }
}

fn log_number(value: Option<f64>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "null".to_string())
}

fn log_optional_string(value: Option<&str>) -> String {
    value.map(log_string).unwrap_or_else(|| "null".to_string())
}

fn log_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::config::{
        ProviderConfig, WebhookEndpointSettings, DEFAULT_WEBHOOK_TIMEOUT_SECONDS,
        NOTIFICATION_EVENT_PROVIDER_ERROR, NOTIFICATION_EVENT_QUOTA_LOW,
    };
    use crate::quota::{ProviderSnapshot, QuotaWindow};
    use crate::refresh_test_support::{inline_remote_provider, save_config, test_config};
    use crate::refresh_types::TerminalOutcome;

    /// Bound for anything that should happen almost immediately.
    const WAIT: Duration = Duration::from_secs(5);
    /// Startup of a helper test process (dynamic linking, harness init).
    const CHILD_STARTUP: Duration = Duration::from_secs(30);
    const CHILD_TEST_NAME: &str = "refresh_durability::tests::durability_child_lock_holder";
    const CONFIG_FILE_NAME: &str = "config.quotaBarWin.json";

    // -- shared builders ----------------------------------------------------

    fn temp_config_path(temp: &tempfile::TempDir) -> PathBuf {
        temp.path().join(CONFIG_FILE_NAME)
    }

    fn window(id: &str, remaining_percent: f64) -> QuotaWindow {
        QuotaWindow {
            id: id.to_string(),
            label: format!("{id} window"),
            remaining: None,
            used: None,
            limit: None,
            unit: Some("percent".to_string()),
            used_percent: Some(100.0 - remaining_percent),
            remaining_percent: Some(remaining_percent),
            warning_remaining: None,
            // Far in the future and identical on both sides of every
            // transition, so only status and threshold edges are detected.
            reset_at: Some("2099-01-01T00:00:00Z".to_string()),
            reset_text: None,
            confidence: "exact".to_string(),
        }
    }

    fn row(id: &str, status: &str, remaining_percent: f64) -> ProviderSnapshot {
        ProviderSnapshot {
            id: id.to_string(),
            name: format!("Provider {id}"),
            status: status.to_string(),
            source: "remote".to_string(),
            updated_at: Some("2026-11-01T00:00:00Z".to_string()),
            windows: vec![window("weekly", remaining_percent)],
            error: None,
            diagnostics: None,
            metadata: None,
        }
    }

    fn failing_row(id: &str, status: &str, remaining_percent: f64) -> ProviderSnapshot {
        let mut row = row(id, status, remaining_percent);
        row.error = Some("Remote provider timed out".to_string());
        row
    }

    /// An `ok` row for `remote-a` whose `name` is the tag.
    fn tagged_row(tag: &str) -> ProviderSnapshot {
        let mut row = row("remote-a", "ok", 60.0);
        row.name = tag.to_string();
        row
    }

    fn tagged_snapshot(tag: &str) -> AppSnapshot {
        AppSnapshot {
            schema_version: 1,
            providers: vec![tagged_row(tag)],
            refreshed_at: "2026-11-01T00:00:00Z".to_string(),
        }
    }

    fn writer_for(contexts: &[(&str, PathBuf)]) -> FileSnapshotWriter {
        let paths: HashMap<String, PathBuf> = contexts
            .iter()
            .map(|(key, path)| (key.to_string(), path.clone()))
            .collect();
        FileSnapshotWriter::new(move |key| {
            paths
                .get(key)
                .cloned()
                .unwrap_or_else(|| panic!("unknown context {key}"))
        })
    }

    fn temporary_files(directory: &Path) -> Vec<String> {
        fs::read_dir(directory)
            .expect("list directory")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect()
    }

    /// Events persisted in `events.quotaBarWin.json`, oldest first.
    fn read_history(config_path: &Path) -> Vec<serde_json::Value> {
        let path = config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("events.quotaBarWin.json");
        let Ok(contents) = fs::read_to_string(path) else {
            return Vec::new();
        };
        let history: serde_json::Value = serde_json::from_str(&contents).expect("history JSON");
        history["events"].as_array().cloned().unwrap_or_default()
    }

    fn event_types(config_path: &Path) -> Vec<String> {
        read_history(config_path)
            .iter()
            .map(|event| event["eventType"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn transition(
        context_key: &str,
        config_path: &Path,
        instance_id: &str,
        revision: u64,
        before: Vec<ProviderSnapshot>,
        after: Vec<ProviderSnapshot>,
    ) -> Transition {
        Transition {
            context_key: context_key.to_string(),
            config_path: config_path.to_path_buf(),
            instance_id: instance_id.to_string(),
            generation: 1,
            outcome: TerminalOutcome::Accepted,
            before,
            after,
            revision,
        }
    }

    fn unix_nanos() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after the epoch")
            .as_nanos()
    }

    // -- A. snapshot writer (M14 / M15) --------------------------------------

    #[test]
    fn fast_revision_is_flushed_while_more_work_is_pending() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let writer = writer_for(&[("ctx", config_path.clone())]);
        let reader = FileLegacyCacheReader;

        // A fast commit is on disk before anything else is queued.
        let mut first = tagged_snapshot("row-a");
        first.providers[0].metadata = Some(serde_json::json!({
            "account": "must-not-persist",
            "token": "fake-token-value"
        }));
        writer.enqueue("ctx", 1, first);
        writer.flush("ctx", 1).expect("flush 1");
        let disk = reader
            .read(&config_path)
            .expect("cache written by the first flush");
        assert_eq!(disk.providers[0].name, "row-a");
        assert!(disk.providers[0].metadata.is_none());
        assert_eq!(writer.last_persisted_revision("ctx"), Some(1));

        // A burst of revisions: each is enqueued without blocking and the
        // newest complete value ends up on disk.
        for revision in 2..=50u64 {
            let mut snapshot = tagged_snapshot("row-a");
            snapshot
                .providers
                .push(tagged_row(&format!("row-{revision}")));
            writer.enqueue("ctx", revision, snapshot);
        }
        writer.flush("ctx", 50).expect("flush 50");
        assert_eq!(writer.last_persisted_revision("ctx"), Some(50));
        assert!(writer.pending_revisions("ctx").is_empty());

        let target = snapshot_cache_path_for_config_path(&config_path);
        let contents = fs::read_to_string(&target).expect("read raw cache");
        let parsed: AppSnapshot = serde_json::from_str(&contents).expect("valid JSON");
        assert!(
            parsed
                .providers
                .iter()
                .any(|provider| provider.name == "row-50"),
            "the newest value is on disk"
        );
        assert!(
            !contents.contains("row-49\""),
            "older pending revisions coalesce into the newest"
        );
        assert!(parsed
            .providers
            .iter()
            .all(|provider| provider.metadata.is_none()));
        assert!(contents.contains("\"metadata\": null"));
        assert!(!contents.contains("must-not-persist"));
        assert!(!contents.contains("fake-token-value"));

        // Exactly one cache file and no temporary residue.
        let files: Vec<String> = fs::read_dir(temp.path())
            .expect("list directory")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            files
                .iter()
                .filter(|name| *name == SNAPSHOT_CACHE_FILE_NAME)
                .count(),
            1
        );
        assert!(temporary_files(temp.path()).is_empty(), "{files:?}");
    }

    #[test]
    fn rename_replaces_an_existing_file_and_readers_never_see_a_partial_write() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let target = snapshot_cache_path_for_config_path(&config_path);
        let writer = writer_for(&[("ctx", config_path.clone())]);
        let reader = FileLegacyCacheReader;
        let alpha = tagged_snapshot("alpha");
        let beta = tagged_snapshot("beta");
        let expected = [
            serde_json::to_string_pretty(&snapshot_for_disk_cache(&alpha)).expect("serialize"),
            serde_json::to_string_pretty(&snapshot_for_disk_cache(&beta)).expect("serialize"),
        ];

        writer.enqueue("ctx", 1, alpha.clone());
        writer.flush("ctx", 1).expect("first write");
        assert_eq!(reader.read(&config_path), Some(alpha.clone()));

        // The reader keeps opening the file while the writer replaces it
        // 99 times. Every raw read must be byte-identical to one of the two
        // complete serializations: the existing target is replaced in place,
        // never removed first and never observed half-written.
        let stop = Arc::new(AtomicBool::new(false));
        let reader_thread = {
            let stop = Arc::clone(&stop);
            let target = target.clone();
            let config_path = config_path.clone();
            let (alpha, beta) = (alpha.clone(), beta.clone());
            let reader = FileLegacyCacheReader;
            thread::spawn(move || {
                let mut problems = Vec::new();
                let mut reads = 0usize;
                while reads < 200 || !stop.load(Ordering::Relaxed) {
                    if reads >= 20_000 {
                        break;
                    }
                    match fs::read_to_string(&target) {
                        Ok(contents) => {
                            if !expected.contains(&contents) {
                                problems.push(format!("partial or unknown file: {contents}"));
                            }
                        }
                        Err(error) => problems.push(format!(
                            "reader could not open the cache during a replace: {error}"
                        )),
                    }
                    match reader.read(&config_path) {
                        Some(snapshot) if snapshot == alpha || snapshot == beta => {}
                        Some(other) => problems.push(format!(
                            "reader saw an unexpected snapshot: {:?}",
                            other.providers[0].name
                        )),
                        None => problems.push("reader saw a missing or corrupt cache".to_string()),
                    }
                    reads += 1;
                }
                (reads, problems)
            })
        };
        for revision in 2..=100u64 {
            let snapshot = if revision % 2 == 0 {
                beta.clone()
            } else {
                alpha.clone()
            };
            writer.enqueue("ctx", revision, snapshot);
            writer.flush("ctx", revision).expect("replace");
        }
        stop.store(true, Ordering::Relaxed);
        let (reads, problems) = reader_thread.join().expect("reader thread");
        assert!(problems.is_empty(), "{problems:#?}");
        assert!(reads >= 200, "the reader looped {reads} times");

        assert_eq!(reader.read(&config_path), Some(beta), "the last write wins");
        assert_eq!(writer.last_persisted_revision("ctx"), Some(100));
        assert!(temporary_files(temp.path()).is_empty());
    }
    #[cfg(windows)]
    #[test]
    fn write_failure_keeps_the_previous_complete_file_and_surfaces_the_error() {
        use std::os::windows::fs::OpenOptionsExt;
        // Sharing read only: the target stays readable but cannot be replaced
        // (MoveFileEx needs DELETE access) — like a scanner or indexer that
        // holds the file open without FILE_SHARE_DELETE.
        const FILE_SHARE_READ: u32 = 0x1;

        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let target = snapshot_cache_path_for_config_path(&config_path);
        let writer = writer_for(&[("ctx", config_path.clone())]);
        let reader = FileLegacyCacheReader;

        writer.enqueue("ctx", 1, tagged_snapshot("first"));
        writer.flush("ctx", 1).expect("first write");

        let handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&target)
            .expect("hold the target open without delete sharing");
        writer.enqueue("ctx", 2, tagged_snapshot("second"));
        let error = writer
            .flush("ctx", 2)
            .expect_err("the replace must fail while the target denies delete sharing");
        assert!(
            error.contains("failed to persist snapshot cache") && error.contains("os error"),
            "{error}"
        );
        assert_eq!(writer.last_error("ctx").as_deref(), Some(error.as_str()));
        assert_eq!(
            writer.last_persisted_revision("ctx"),
            Some(1),
            "no regression"
        );
        assert_eq!(
            reader.read(&config_path),
            Some(tagged_snapshot("first")),
            "the previous complete file is intact"
        );
        assert!(temporary_files(temp.path()).is_empty(), "temporary removed");

        // Same warning as the legacy path, in the structured log.
        let log = fs::read_to_string(crate::logger::log_path_for_config_path(&config_path))
            .expect("log file");
        assert!(log.contains("failed to persist snapshot cache"), "{log}");

        // The blocker goes away: the kept entry is retried and the file
        // advances to the newest revision.
        drop(handle);
        writer.flush("ctx", 2).expect("retry succeeds");
        assert_eq!(writer.last_persisted_revision("ctx"), Some(2));
        assert_eq!(reader.read(&config_path), Some(tagged_snapshot("second")));
        assert_eq!(writer.last_error("ctx"), None);
        assert!(writer.pending_revisions("ctx").is_empty());
    }

    #[test]
    fn leftover_temp_file_is_ignored_and_removed() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let target = snapshot_cache_path_for_config_path(&config_path);
        let writer = writer_for(&[("ctx", config_path.clone())]);
        let reader = FileLegacyCacheReader;

        let own_stale = target.with_file_name(format!(
            ".{SNAPSHOT_CACHE_FILE_NAME}.{}.999.tmp",
            std::process::id()
        ));
        let foreign_stale =
            target.with_file_name(format!(".{SNAPSHOT_CACHE_FILE_NAME}.424242.1.tmp"));
        fs::write(&own_stale, "garbage from a crashed write").expect("stale temp");
        fs::write(&foreign_stale, "another process's temp").expect("foreign temp");
        assert_eq!(
            reader.read(&config_path),
            None,
            "a temporary is not a cache"
        );
        assert_eq!(reader.stamp(&config_path), None);

        writer.enqueue("ctx", 1, tagged_snapshot("fresh"));
        writer.flush("ctx", 1).expect("write");
        assert_eq!(reader.read(&config_path), Some(tagged_snapshot("fresh")));
        assert!(!own_stale.exists(), "own stale temporary removed");
        assert!(
            foreign_stale.exists(),
            "another process's temporaries are left alone"
        );
    }

    #[test]
    fn legacy_reader_reports_stamp_changes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let writer = writer_for(&[("ctx", config_path.clone())]);
        let reader = FileLegacyCacheReader;

        assert_eq!(
            reader.stamp(&config_path),
            None,
            "absent before the first write"
        );

        writer.enqueue("ctx", 1, tagged_snapshot("short"));
        writer.flush("ctx", 1).expect("write");
        let first = reader
            .stamp(&config_path)
            .expect("stamp after the first write");
        assert!(first.0 > 0);

        // Different content of a different length: the stamp must change.
        // (Windows mtimes move only at the system clock tick, so two writes a
        // few ms apart can share one; the length keeps the stamp decisive.)
        let mut longer = tagged_snapshot("a-much-longer-tag");
        longer.providers.push(tagged_row("another-row"));
        writer.enqueue("ctx", 2, longer.clone());
        writer.flush("ctx", 2).expect("second write");
        let second = reader
            .stamp(&config_path)
            .expect("stamp after the second write");

        assert_ne!(first, second);
        assert!(second.0 > first.0, "length grew: {first:?} -> {second:?}");
        assert!(
            second.1 >= first.1,
            "mtime never moves backwards: {first:?} -> {second:?}"
        );
        assert_eq!(reader.read(&config_path), Some(longer));
    }

    #[test]
    fn legacy_reader_returns_none_for_missing_or_corrupt_files() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let target = snapshot_cache_path_for_config_path(&config_path);
        let reader = FileLegacyCacheReader;
        assert_eq!(reader.read(&config_path), None);

        fs::write(&target, "{ not json").expect("corrupt cache");
        assert_eq!(
            reader.read(&config_path),
            None,
            "corrupt files are not a cache"
        );
        assert!(
            reader.stamp(&config_path).is_some(),
            "the stamp still tracks the file"
        );

        let valid = serde_json::to_string(&tagged_snapshot("valid")).expect("serialize");
        fs::write(&target, valid).expect("valid cache");
        assert_eq!(reader.read(&config_path), Some(tagged_snapshot("valid")));
    }

    #[test]
    fn shutdown_drains_queued_revisions_then_stops_the_writer() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let writer = writer_for(&[("ctx", config_path.clone())]);
        let reader = FileLegacyCacheReader;
        assert!(!writer.writer_alive("ctx"), "started lazily");

        for revision in 1..=5u64 {
            writer.enqueue("ctx", revision, tagged_snapshot(&format!("rev-{revision}")));
        }
        assert!(writer.writer_alive("ctx"));
        let started = Instant::now();
        writer.shutdown();
        assert!(started.elapsed() < WAIT, "bounded drain");
        assert!(!writer.writer_alive("ctx"), "thread stopped");
        assert_eq!(writer.last_persisted_revision("ctx"), Some(5));
        assert_eq!(
            reader.read(&config_path).expect("cache").providers[0].name,
            "rev-5"
        );

        // After shutdown nothing new is accepted or persisted.
        writer.enqueue("ctx", 6, tagged_snapshot("rev-6"));
        assert!(!writer.writer_alive("ctx"));
        assert_eq!(writer.last_persisted_revision("ctx"), Some(5));
        writer.flush("ctx", 5).expect("already persisted");
        assert!(writer.flush("ctx", 6).is_err());
        writer.shutdown();
    }

    #[test]
    fn contexts_are_isolated_per_config_path() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_a = temp.path().join("a").join(CONFIG_FILE_NAME);
        let config_b = temp.path().join("b").join(CONFIG_FILE_NAME);
        let writer = writer_for(&[("a", config_a.clone()), ("b", config_b.clone())]);
        let reader = FileLegacyCacheReader;

        writer.enqueue("a", 1, tagged_snapshot("in-a"));
        writer.enqueue("b", 1, tagged_snapshot("in-b"));
        writer.enqueue("b", 2, tagged_snapshot("in-b-newer"));
        writer.flush("a", 1).expect("flush a");
        writer.flush("b", 2).expect("flush b");

        assert_eq!(
            reader.read(&config_a).expect("cache a").providers[0].name,
            "in-a"
        );
        assert_eq!(
            reader.read(&config_b).expect("cache b").providers[0].name,
            "in-b-newer"
        );
        assert_eq!(writer.last_persisted_revision("a"), Some(1));
        assert_eq!(writer.last_persisted_revision("b"), Some(2));
        assert_eq!(writer.last_persisted_revision("missing"), None);
        assert_eq!(writer.last_error("missing"), None);
        assert!(
            writer.flush("missing", 1).is_ok(),
            "nothing pending for an unknown context"
        );
        assert!(writer.writer_alive("a") && writer.writer_alive("b"));
    }

    #[test]
    fn a_panicking_resolver_surfaces_an_error_instead_of_stranding_the_context() {
        // The resolver belongs to the entries (T06). If it panics on the
        // writer thread, the context must fail fast on every flush rather
        // than keep a stale alive marker and time out over and over.
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let writer =
            FileSnapshotWriter::new(|_| panic!("resolver-test: context registry lost the key"));
        writer.enqueue("ctx", 1, tagged_snapshot("never-written"));
        let started = Instant::now();
        let error = writer.flush("ctx", 1).expect_err("the resolver panicked");
        assert!(error.contains("panicked at startup"), "{error}");
        assert!(
            started.elapsed() < WAIT,
            "reported at once, not after the timeout"
        );
        assert!(!writer.writer_alive("ctx"));
        assert_eq!(writer.last_error("ctx").as_deref(), Some(error.as_str()));
        assert_eq!(writer.last_persisted_revision("ctx"), None);
        assert!(!snapshot_cache_path_for_config_path(&config_path).exists());
        // The failure is sticky for the kept entry, and nothing hangs later.
        assert!(writer.flush("ctx", 1).is_err());
        writer.shutdown();
    }
    // -- B. ownership gate (M17) ---------------------------------------------

    /// Helper *process*: takes the same exclusive lock and holds it for
    /// `QBW_TEST_HOLD_MILLIS`, printing stamped `TRY` / `HELD` / `RELEASED`
    /// lines on stdout. Spawned by `file_lock_is_exclusive_across_processes`
    /// through the test harness; a no-op without the env var.
    #[test]
    #[ignore]
    fn durability_child_lock_holder() {
        let Some(lock_path) = std::env::var_os("QBW_TEST_LOCK_PATH") else {
            return;
        };
        let hold_millis: u64 = std::env::var("QBW_TEST_HOLD_MILLIS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(1500);
        println!("TRY {}", unix_nanos());
        let file =
            lock_exclusive_blocking(Path::new(&lock_path)).expect("helper acquires the lock");
        println!("HELD {}", unix_nanos());
        thread::sleep(Duration::from_millis(hold_millis));
        println!("RELEASED {}", unix_nanos());
        drop(file);
    }

    /// A spawned `durability_child_lock_holder` with its stdout lines on a
    /// channel.
    struct LockChild {
        child: std::process::Child,
        lines: mpsc::Receiver<String>,
    }

    impl LockChild {
        fn spawn(lock_path: &Path, hold: Duration) -> Self {
            let mut command = std::process::Command::new(
                std::env::current_exe().expect("path of the test binary"),
            );
            command
                .args([
                    "--exact",
                    CHILD_TEST_NAME,
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("QBW_TEST_LOCK_PATH", lock_path)
                .env("QBW_TEST_HOLD_MILLIS", hold.as_millis().to_string())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::inherit());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                // CREATE_NO_WINDOW: the helper never flashes a console.
                command.creation_flags(0x0800_0000);
            }
            let mut child = command.spawn().expect("spawn helper process");
            let stdout = child.stdout.take().expect("piped stdout");
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            Self { child, lines: rx }
        }

        /// Next stdout line containing `marker` within `timeout`.
        fn wait_for_line(&self, marker: &str, timeout: Duration) -> Option<String> {
            let deadline = Instant::now() + timeout;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                match self.lines.recv_timeout(remaining) {
                    Ok(line) if line.contains(marker) => return Some(line),
                    Ok(_) => continue,
                    Err(_) => return None,
                }
            }
        }

        /// The nanosecond stamp the helper printed after `marker`
        /// (`"HELD 1700000000000000000"`); the harness prefixes the first
        /// helper line with its own `test ... ` text, hence `split_once`.
        fn wait_for_stamp(&self, marker: &str) -> u128 {
            let line = self
                .wait_for_line(marker, CHILD_STARTUP)
                .unwrap_or_else(|| panic!("helper did not print {marker}"));
            line.split_once(marker)
                .and_then(|(_, rest)| rest.trim().parse::<u128>().ok())
                .unwrap_or_else(|| panic!("malformed stamp line: {line}"))
        }

        fn finish(mut self) -> std::process::ExitStatus {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(status) = self.child.try_wait().expect("wait for helper") {
                    return status;
                }
                assert!(Instant::now() < deadline, "helper did not exit");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn file_lock_is_exclusive_across_processes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let lock_path = refresh_lock_path_for_config_path(&config_path);
        let gate = FileOwnershipGate::new();
        let (tx, rx) = mpsc::channel();

        // Part 1: another *process* holds the lock.
        let child = LockChild::spawn(&lock_path, Duration::from_millis(1500));
        child.wait_for_stamp("HELD ");
        gate.acquire(
            "ctx",
            &config_path,
            Box::new(move |result| {
                let _ = tx.send(result);
            }),
        );
        assert!(gate.is_acquiring("ctx"), "acquire never blocks its caller");
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(500)),
            Err(RecvTimeoutError::Timeout),
            "acquire must not succeed while another process holds the lock"
        );
        child.wait_for_stamp("RELEASED ");
        assert!(child.finish().success(), "helper exited cleanly");
        assert_eq!(
            rx.recv_timeout(WAIT),
            Ok(Ok(())),
            "acquire succeeds once the other process released the lock"
        );
        assert!(gate.is_held("ctx"));
        assert!(!gate.is_acquiring("ctx"));
        gate.release("ctx");
        assert!(!gate.is_held("ctx"));

        // Part 2: two processes serialize through the same lock. The parent
        // holds the lock first so both helpers are provably blocked before
        // either can take it.
        let parent_holder = lock_exclusive_blocking(&lock_path).expect("parent holds the lock");
        let first = LockChild::spawn(&lock_path, Duration::from_millis(500));
        let second = LockChild::spawn(&lock_path, Duration::from_millis(500));
        first.wait_for_stamp("TRY ");
        second.wait_for_stamp("TRY ");
        // Both helpers announced their attempt; give them a moment to block.
        thread::sleep(Duration::from_millis(200));
        drop(parent_holder);

        let interval = |child: &LockChild| {
            (
                child.wait_for_stamp("HELD "),
                child.wait_for_stamp("RELEASED "),
            )
        };
        let (first_held, first_released) = interval(&first);
        let (second_held, second_released) = interval(&second);
        assert!(first.finish().success() && second.finish().success());
        let first = (first_held, first_released);
        let second = (second_held, second_released);
        assert!(
            first_released <= second_held || second_released <= first_held,
            "hold intervals must never overlap: first={first:?} second={second:?}"
        );
        // Whichever helper won the lock held it for its full 500 ms before
        // the other could even start.
        let held_apart = first_held.abs_diff(second_held);
        assert!(
            held_apart >= Duration::from_millis(450).as_nanos(),
            "helpers did not serialize through a full hold: first={first:?} second={second:?}"
        );
    }

    #[test]
    fn release_lets_the_next_acquire_proceed_and_double_acquire_is_ignored() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let lock_path = refresh_lock_path_for_config_path(&config_path);
        let gate = FileOwnershipGate::new();
        let other = FileOwnershipGate::new();

        let (tx, rx) = mpsc::channel();
        gate.acquire(
            "ctx",
            &config_path,
            Box::new(move |result| {
                let _ = tx.send(result);
            }),
        );
        assert_eq!(rx.recv_timeout(WAIT), Ok(Ok(())));
        assert!(
            lock_path.exists(),
            "the lock file is created beside the config"
        );

        // Double acquire while held: idempotent `Ok` on the calling thread,
        // no second acquisition.
        let (tx_again, rx_again) = mpsc::channel();
        gate.acquire(
            "ctx",
            &config_path,
            Box::new(move |result| {
                let _ = tx_again.send(result);
            }),
        );
        assert_eq!(rx_again.try_recv(), Ok(Ok(())));
        assert!(!gate.is_acquiring("ctx"));

        // Another gate (standing in for another process) waits until release.
        let (tx_other, rx_other) = mpsc::channel();
        other.acquire(
            "ctx",
            &config_path,
            Box::new(move |result| {
                let _ = tx_other.send(result);
            }),
        );
        assert!(other.is_acquiring("ctx"));
        assert_eq!(
            rx_other.recv_timeout(Duration::from_millis(300)),
            Err(RecvTimeoutError::Timeout)
        );
        gate.release("ctx");
        assert!(!gate.is_held("ctx"));
        assert_eq!(
            rx_other.recv_timeout(WAIT),
            Ok(Ok(())),
            "release lets the next acquire proceed"
        );
        assert!(other.is_held("ctx"));
        // Releasing a context that is neither held nor pending is a no-op.
        gate.release("ctx");
        gate.release("unknown");
        other.release("ctx");

        // Double acquire while *pending* is ignored: exactly one callback.
        let holder = lock_exclusive_blocking(&lock_path).expect("stand-in holder");
        let (tx_pending, rx_pending) = mpsc::channel();
        let (tx_duplicate, rx_duplicate) = mpsc::channel();
        gate.acquire(
            "ctx",
            &config_path,
            Box::new(move |result| {
                let _ = tx_pending.send(result);
            }),
        );
        assert!(gate.is_acquiring("ctx"));
        gate.acquire(
            "ctx",
            &config_path,
            Box::new(move |result| {
                let _ = tx_duplicate.send(result);
            }),
        );
        assert_eq!(
            rx_duplicate.recv_timeout(Duration::from_millis(100)),
            Err(RecvTimeoutError::Disconnected),
            "the duplicate callback is dropped without being called"
        );
        drop(holder);
        assert_eq!(rx_pending.recv_timeout(WAIT), Ok(Ok(())));
        assert!(gate.is_held("ctx"));
        gate.release("ctx");
        assert!(!gate.is_held("ctx"));
    }

    #[test]
    fn release_while_acquiring_cancels_the_pending_acquire() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let lock_path = refresh_lock_path_for_config_path(&config_path);
        let gate = FileOwnershipGate::new();
        let holder = lock_exclusive_blocking(&lock_path).expect("stand-in holder");

        let (tx, rx) = mpsc::channel();
        gate.acquire(
            "ctx",
            &config_path,
            Box::new(move |result| {
                let _ = tx.send(result);
            }),
        );
        assert!(gate.is_acquiring("ctx"));
        gate.release("ctx");
        assert!(!gate.is_acquiring("ctx") && !gate.is_held("ctx"));

        // The blocked thread obtains the lock and hands it straight back:
        // no callback is delivered and the lock is free again.
        drop(holder);
        let mut outcome = None;
        let deadline = Instant::now() + WAIT;
        while outcome.is_none() {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(result) => outcome = Some(Some(result)),
                Err(RecvTimeoutError::Disconnected) => outcome = Some(None),
                Err(RecvTimeoutError::Timeout) => panic!("cancelled acquisition never settled"),
            }
        }
        assert_eq!(outcome, Some(None), "a cancelled acquire reports nothing");
        drop(lock_exclusive_blocking(&lock_path).expect("lock is free again"));

        // A fresh acquisition after the cancelled one succeeds normally.
        let (tx, rx) = mpsc::channel();
        gate.acquire(
            "ctx",
            &config_path,
            Box::new(move |result| {
                let _ = tx.send(result);
            }),
        );
        assert_eq!(rx.recv_timeout(WAIT), Ok(Ok(())));
    }

    #[test]
    fn dropping_the_gate_releases_the_lock() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp_config_path(&temp);
        let lock_path = refresh_lock_path_for_config_path(&config_path);
        let (tx, rx) = mpsc::channel();
        {
            let gate = FileOwnershipGate::default();
            gate.acquire(
                "ctx",
                &config_path,
                Box::new(move |result| {
                    let _ = tx.send(result);
                }),
            );
            assert_eq!(rx.recv_timeout(WAIT), Ok(Ok(())));
        }
        // Would block forever if the dropped gate still held the lock.
        drop(lock_exclusive_blocking(&lock_path).expect("lock released by drop"));
    }
    // -- C. transition event recorder (M23) ----------------------------------

    fn plain_config(temp: &tempfile::TempDir) -> PathBuf {
        // low_quota_warning_threshold = 20, no notification channel enabled.
        save_config(temp_config_path(temp), &test_config(Vec::new()))
    }

    /// Saves a config whose only webhook endpoint is `url`; the providers in
    /// `muted` opt out of notifications. Toasts stay off.
    fn webhook_config(config_path: &Path, url: &str, muted: &[&str]) -> PathBuf {
        let providers = ["remote-a", "remote-b"]
            .into_iter()
            .map(|id| {
                let mut provider = inline_remote_provider(id, id);
                if muted.contains(&id) {
                    // The only Provider kind is `remote` (schema 29).
                    let ProviderConfig::Remote {
                        notifications_enabled,
                        ..
                    } = &mut provider;
                    *notifications_enabled = false;
                }
                provider
            })
            .collect();
        let mut config = test_config(providers);
        config.notifications.webhook_enabled = true;
        config.notifications.webhooks = vec![WebhookEndpointSettings {
            id: "webhook-1".to_string(),
            name: None,
            url: url.to_string(),
            timeout_seconds: DEFAULT_WEBHOOK_TIMEOUT_SECONDS,
            template: None,
            enabled: true,
        }];
        save_config(config_path, &config)
    }

    fn webhook_server() -> (tiny_http::Server, String) {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("test server");
        let url = format!("http://{}/hook", server.server_addr());
        (server, url)
    }

    /// Waits up to `timeout` for the next webhook request, answers 200 and
    /// returns the JSON body; `None` when nothing arrived.
    fn receive_webhook(server: &tiny_http::Server, timeout: Duration) -> Option<serde_json::Value> {
        let mut request = server.recv_timeout(timeout).ok()??;
        let mut body = String::new();
        request
            .as_reader()
            .read_to_string(&mut body)
            .expect("request body");
        let _ = request.respond(tiny_http::Response::from_string("ok").with_status_code(200));
        Some(serde_json::from_str(&body).expect("JSON payload"))
    }

    #[test]
    fn threshold_crossing_is_recorded_once_per_transition() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = plain_config(&temp);
        let recorder = TransitionEventRecorder::new();
        let crossing = transition(
            "ctx",
            &config_path,
            "remote-a",
            7,
            vec![row("remote-a", "ok", 30.0)],
            vec![row("remote-a", "ok", 15.0)],
        );

        let started = Instant::now();
        recorder.record(&crossing);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "record only enqueues"
        );
        recorder.flush("ctx", 7).expect("recorded");
        assert_eq!(
            event_types(&config_path),
            vec![NOTIFICATION_EVENT_QUOTA_LOW]
        );
        assert_eq!(recorder.last_recorded_revision("ctx"), Some(7));
        assert_eq!(recorder.processed_revision("ctx"), Some(7));

        // The legacy structured-log line is reproduced verbatim.
        let log = fs::read_to_string(crate::logger::log_path_for_config_path(&config_path))
            .expect("log file");
        assert!(
            log.contains(
                "quota event recorded id=1 type=quota-low providerId=remote-a windowId=weekly"
            ),
            "{log}"
        );

        // The same transition delivered again adds nothing.
        recorder.record(&crossing);
        recorder.flush("ctx", 7).expect("recorded");
        assert_eq!(
            event_types(&config_path),
            vec![NOTIFICATION_EVENT_QUOTA_LOW]
        );
        assert_eq!(recorder.last_recorded_revision("ctx"), Some(7));

        // A revision that was never recorded has nothing to wait for.
        let started = Instant::now();
        recorder.flush("ctx", 99).expect("nothing pending");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn failed_with_cache_records_provider_error_without_window_events() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = plain_config(&temp);
        let recorder = TransitionEventRecorder::new();

        // Already below the threshold before the failure: the cached windows
        // carried over as `stale` must not fire a quota edge, only the
        // provider error.
        recorder.record(&transition(
            "ctx",
            &config_path,
            "remote-a",
            1,
            vec![row("remote-a", "ok", 15.0)],
            vec![failing_row("remote-a", "stale", 15.0)],
        ));
        recorder.flush("ctx", 1).expect("recorded");
        assert_eq!(
            event_types(&config_path),
            vec![NOTIFICATION_EVENT_PROVIDER_ERROR]
        );

        // No previous state: a first-seen failure fabricates nothing.
        let mut failed = row("remote-b", "error", 50.0);
        failed.windows.clear();
        failed.error = Some("Remote provider timed out".to_string());
        recorder.record(&transition(
            "ctx",
            &config_path,
            "remote-b",
            2,
            Vec::new(),
            vec![failed],
        ));
        recorder.flush("ctx", 2).expect("recorded");
        assert_eq!(
            event_types(&config_path),
            vec![NOTIFICATION_EVENT_PROVIDER_ERROR]
        );
        assert_eq!(recorder.processed_revision("ctx"), Some(2));
    }

    #[test]
    fn mute_and_per_provider_opt_out_are_honoured() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (server, url) = webhook_server();
        let config_path = webhook_config(&temp_config_path(&temp), &url, &["remote-a"]);
        let recorder = TransitionEventRecorder::new();

        // Opted-out provider: recorded in the history, never dispatched.
        recorder.record(&transition(
            "ctx",
            &config_path,
            "remote-a",
            1,
            vec![row("remote-a", "ok", 30.0)],
            vec![row("remote-a", "ok", 15.0)],
        ));
        recorder.flush("ctx", 1).expect("recorded");
        assert_eq!(
            event_types(&config_path),
            vec![NOTIFICATION_EVENT_QUOTA_LOW]
        );
        assert!(
            receive_webhook(&server, Duration::from_millis(600)).is_none(),
            "an opted-out provider must not reach the webhook"
        );

        // Opted-in provider: dispatched, and only with its own event.
        recorder.record(&transition(
            "ctx",
            &config_path,
            "remote-b",
            2,
            vec![row("remote-b", "ok", 30.0)],
            vec![row("remote-b", "ok", 15.0)],
        ));
        recorder.flush("ctx", 2).expect("recorded");
        assert_eq!(
            event_types(&config_path),
            vec![NOTIFICATION_EVENT_QUOTA_LOW, NOTIFICATION_EVENT_QUOTA_LOW]
        );
        let payload = receive_webhook(&server, WAIT).expect("the opted-in provider is delivered");
        let delivered: Vec<&str> = payload["events"]
            .as_array()
            .expect("events array")
            .iter()
            .map(|event| event["providerId"].as_str().expect("providerId"))
            .collect();
        assert_eq!(delivered, vec!["remote-b"]);

        // Event-type opt-out: the configured event list no longer selects
        // quota-low, so the history still records it but nothing is sent.
        let mut loaded = config::load_or_create_config(&config_path).expect("load config");
        loaded.config.notifications.events =
            vec![crate::config::NOTIFICATION_EVENT_QUOTA_RESET.to_string()];
        config::save_config_to_path(&config_path, &loaded.config).expect("save config");
        recorder.record(&transition(
            "ctx",
            &config_path,
            "remote-c",
            3,
            vec![row("remote-c", "ok", 30.0)],
            vec![row("remote-c", "ok", 15.0)],
        ));
        recorder.flush("ctx", 3).expect("recorded");
        assert_eq!(event_types(&config_path).len(), 3);
        assert!(
            receive_webhook(&server, Duration::from_millis(600)).is_none(),
            "unselected event types are not dispatched"
        );
    }

    #[test]
    fn slow_webhook_does_not_block_record_or_flush_of_other_contexts() {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("test server");
        let url = format!("http://{}/slow", server.server_addr());
        // The endpoint answers only after 3 s.
        let slow_endpoint = thread::spawn(move || {
            let mut request = server
                .recv_timeout(Duration::from_secs(10))
                .expect("accept")
                .expect("the webhook arrives");
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).expect("body");
            thread::sleep(Duration::from_secs(3));
            let _ = request.respond(tiny_http::Response::from_string("ok").with_status_code(200));
            serde_json::from_str::<serde_json::Value>(&body).expect("JSON payload")
        });

        let temp_a = tempfile::tempdir().expect("temp dir");
        let config_a = webhook_config(&temp_config_path(&temp_a), &url, &[]);
        let temp_b = tempfile::tempdir().expect("temp dir");
        let config_b = plain_config(&temp_b);
        let recorder = TransitionEventRecorder::new();

        let started = Instant::now();
        recorder.record(&transition(
            "a",
            &config_a,
            "remote-a",
            1,
            vec![row("remote-a", "ok", 30.0)],
            vec![row("remote-a", "ok", 15.0)],
        ));
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "record only enqueues"
        );
        recorder.record(&transition(
            "b",
            &config_b,
            "remote-b",
            1,
            vec![row("remote-b", "ok", 30.0)],
            vec![row("remote-b", "ok", 15.0)],
        ));

        // Context a's webhook is in flight for seconds; context b is
        // recorded and flushed meanwhile.
        let started = Instant::now();
        recorder.flush("b", 1).expect("context b recorded");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "flush(b) waited {:?} behind the webhook",
            started.elapsed()
        );
        assert_eq!(event_types(&config_b), vec![NOTIFICATION_EVENT_QUOTA_LOW]);
        let started = Instant::now();
        recorder.flush("a", 1).expect("context a recorded");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(event_types(&config_a), vec![NOTIFICATION_EVENT_QUOTA_LOW]);

        // The endpoint really was slow and really received the event.
        let payload = slow_endpoint.join().expect("slow endpoint thread");
        assert_eq!(
            payload["events"][0]["providerId"],
            serde_json::json!("remote-a")
        );
    }

    #[test]
    fn recorder_shutdown_drains_the_queue_then_stops() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = plain_config(&temp);
        let recorder = TransitionEventRecorder::new();
        for revision in 1..=3u64 {
            recorder.record(&transition(
                "ctx",
                &config_path,
                "remote-a",
                revision,
                vec![row("remote-a", "ok", 30.0)],
                vec![row("remote-a", "ok", 15.0)],
            ));
        }
        let started = Instant::now();
        recorder.shutdown();
        assert!(started.elapsed() < WAIT, "bounded drain");
        assert_eq!(event_types(&config_path).len(), 3);
        assert_eq!(recorder.processed_revision("ctx"), Some(3));

        recorder.record(&transition(
            "ctx",
            &config_path,
            "remote-a",
            4,
            vec![row("remote-a", "ok", 30.0)],
            vec![row("remote-a", "ok", 15.0)],
        ));
        assert_eq!(
            event_types(&config_path).len(),
            3,
            "nothing recorded after shutdown"
        );
        assert!(recorder.flush("ctx", 3).is_ok());
        assert!(recorder.flush("ctx", 4).is_err());
        recorder.shutdown();
    }
}
