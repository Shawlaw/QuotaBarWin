//! Refresh coordinator (`docs/refresh-pipeline.md` §4, §6): tickets,
//! per-instance single-flight, the process-wide 8-run budget, the
//! cross-process ownership state machine and completion handling.
//!
//! Two independent lock chains (§6), never nested:
//!
//! * registration / dispatch / bookkeeping: the owner file lock is taken and
//!   released with no other coordinator lock held → coordinator state lock
//!   (short; never across ownership, Provider execution, disk writes or
//!   publishing) → store lock (view, phase);
//! * commit: commit lock → `CONFIG_WRITE_MUTEX` → store lock; then, with the
//!   config mutex and store lock released but still under the commit lock,
//!   the writer and the event recorder are fed in commit order; only
//!   afterwards is the state lock taken again for round bookkeeping.
use std::{
    any::Any,
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, Weak},
    thread,
    time::{Duration, Instant},
};

use crate::config::{self, AppConfig, ProviderConfig};
use crate::proxy::ProxyConfig;
use crate::quota::{AppSnapshot, ProviderSnapshot};
use crate::refresh_seams::{
    CommitResult, EventSink, FlightCommit, InstanceRunner, InstanceTask, LegacyCacheReader,
    OwnershipGate, RefreshClock, RefreshStore, RejectReason, RunFailure, SnapshotWriter,
    ViewPublisher,
};
use crate::refresh_types::{
    context_id, context_key, session_id, InstancePhase, RefreshRound, RefreshScope, RefreshView,
    TerminalOutcome, MAX_CONCURRENT_PROVIDER_RUNS,
};

/// Finished rounds kept per context besides the active ones, so the view and
/// the ticket registry stay bounded (§4).
const MAX_FINISHED_ROUNDS: usize = 16;
/// Error of every ticket ended by [`RefreshCoordinator::shutdown`].
const SHUTDOWN_MESSAGE: &str = "refresh canceled: application is shutting down";
/// Error of a ticket whose `await_ticket` gave up before the round finished.
const TIMEOUT_MESSAGE: &str = "refresh timed out";
/// Upper bound of the synchronous flush waits: in front of an urgent
/// publish (§6) and before the owner lock is released.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(10);

/// What a refresh request targets: every enabled instance, or one instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestScope {
    All,
    Single(String),
}

/// Which entry point asked for the refresh. Informational: scheduling follows
/// `docs/refresh-pipeline.md` §4 for every reason (a tray presentation
/// request arrives through `request_refresh` and joins an active all-scope
/// round exactly like a manual one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshReason {
    Manual,
    Scheduled,
    Api,
}

/// Handle of a registered round; `await_ticket` blocks on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ticket {
    pub refresh_id: u64,
}

/// Result of a finished (or abandoned) ticket.
#[derive(Debug, Clone)]
pub struct FinalizedRefresh {
    /// The view as of completion (tests and diagnostics read it; production
    /// entries return the legacy snapshot).
    #[allow(dead_code)]
    pub view: RefreshView,
    pub snapshot: Option<AppSnapshot>,
    pub error: Option<String>,
}

/// The seams the coordinator drives.
pub struct CoordinatorDeps {
    pub runner: Arc<dyn InstanceRunner>,
    pub ownership: Arc<dyn OwnershipGate>,
    pub writer: Arc<dyn SnapshotWriter>,
    pub events: Arc<dyn EventSink>,
    pub publisher: Arc<dyn ViewPublisher>,
    pub disk: Arc<dyn LegacyCacheReader>,
    pub clock: Arc<dyn RefreshClock>,
    /// Creates the authoritative store for a context, lazily on first use;
    /// receives the context's config file path (credential fingerprints and
    /// the legacy cache live beside it).
    pub store_factory: Arc<dyn Fn(&Path) -> Box<dyn RefreshStore> + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ownership {
    None,
    Acquiring,
    Held,
    Releasing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlightState {
    Queued,
    Running,
}

/// One actual execution of an instance, from queueing until its worker
/// reports back. Flights of the same instance never overlap.
struct Flight {
    flight_id: u64,
    instance_id: String,
    generation: u64,
    state: FlightState,
    /// Frozen copy taken at queue time; the worker never reads live config.
    provider: ProviderConfig,
    global_proxy: Option<ProxyConfig>,
    recovery_messages: Vec<String>,
    queued_at: Instant,
    /// Rounds whose targets include this instance and are not terminal yet.
    waiting_rounds: Vec<u64>,
}

struct RoundState {
    round: RefreshRound,
    outcomes: HashMap<String, TerminalOutcome>,
    error: Option<String>,
    /// Store revision after the round finished; what `await_ticket` flushes.
    final_revision: Option<u64>,
    /// Entry reason of the round; kept for diagnostics only.
    #[allow(dead_code)]
    reason: RefreshReason,
}

impl RoundState {
    fn new(
        refresh_id: u64,
        scope: RefreshScope,
        target_id: Option<String>,
        total: usize,
        started_at: &str,
        reason: RefreshReason,
    ) -> Self {
        Self {
            round: RefreshRound {
                refresh_id,
                scope,
                target_id,
                total,
                terminal: 0,
                accepted: 0,
                failed: 0,
                superseded: 0,
                canceled: 0,
                started_at: started_at.to_string(),
                finished_at: None,
            },
            outcomes: HashMap::new(),
            error: None,
            final_revision: None,
            reason,
        }
    }

    fn is_finished(&self) -> bool {
        self.round.finished_at.is_some()
    }

    fn is_complete(&self) -> bool {
        self.round.terminal >= self.round.total
    }

    /// Fans one terminal outcome in; each target counts exactly once.
    fn record(&mut self, instance_id: &str, outcome: TerminalOutcome) {
        if self.is_finished() || self.outcomes.contains_key(instance_id) {
            return;
        }
        self.outcomes.insert(instance_id.to_string(), outcome);
        self.round.terminal += 1;
        match outcome {
            TerminalOutcome::Accepted => self.round.accepted += 1,
            TerminalOutcome::Failed => self.round.failed += 1,
            TerminalOutcome::Superseded => self.round.superseded += 1,
            TerminalOutcome::Canceled => self.round.canceled += 1,
            TerminalOutcome::Disabled | TerminalOutcome::InternalError => {}
        }
    }
}

/// Per-context state. The scalar fields and maps are protected by the
/// coordinator state lock; `store` and `commit_lock` have their own locks so
/// they can be used with the state lock released.
struct ContextState {
    key: String,
    config_path: PathBuf,
    context_id: String,
    store: Arc<Mutex<Box<dyn RefreshStore>>>,
    commit_lock: Arc<Mutex<()>>,
    /// The last config the store was synced with.
    config: AppConfig,
    /// Non-terminal flights by flight id.
    flights: HashMap<u64, Flight>,
    /// Active rounds plus the most recent finished ones.
    rounds: Vec<RoundState>,
    ownership: Ownership,
    /// `(len, mtime_nanos)` of the disk baseline the store was built from,
    /// or of our own last persisted write before releasing ownership.
    disk_stamp: Option<(u64, u128)>,
    /// Instances with a worker thread still alive (permit held). A
    /// newer-generation flight of the same instance waits for these to drain.
    live_workers: HashMap<String, usize>,
}

struct CoordinatorState {
    contexts: HashMap<String, ContextState>,
    /// Process-wide permits in use.
    running: usize,
    /// High-water mark of `running` (observability §11; stress tests assert
    /// it never exceeds the budget).
    peak_running: usize,
    next_flight_id: u64,
    next_refresh_id: u64,
    shutdown: bool,
}

/// Locks a store, surviving a poisoned mutex (a panicking store must not
/// freeze every later refresh).
fn lock_store(store: &Mutex<Box<dyn RefreshStore>>) -> MutexGuard<'_, Box<dyn RefreshStore>> {
    store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Cheap clones of a context's own locks, taken under the state lock and
/// used outside it.
#[derive(Clone)]
struct ContextLocks {
    store: Arc<Mutex<Box<dyn RefreshStore>>>,
    commit_lock: Arc<Mutex<()>>,
    config_path: PathBuf,
}

impl ContextLocks {
    fn lock_store(&self) -> MutexGuard<'_, Box<dyn RefreshStore>> {
        lock_store(&self.store)
    }

    fn lock_commit(&self) -> MutexGuard<'_, ()> {
        self.commit_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Work that must run after the state lock is released.
enum Action {
    /// Rows were dropped (`ConfigSync::urgent`): persist up to this revision
    /// before the view is published (§6 urgent flush).
    UrgentFlush(String, u64),
    Publish(RefreshView),
    /// A worker could not be spawned: finish the flight with the failure.
    CompleteSpawnFailure(u64, RunFailure),
    /// `ownership = Acquiring` was set; call `gate.acquire` unlocked.
    Acquire(String, PathBuf),
    /// `ownership = Releasing` was set; flush and `gate.release` unlocked.
    Release(String, PathBuf),
}

/// What the commit critical section decided about a finished flight.
struct CommitSummary {
    outcome: TerminalOutcome,
    bumped: Vec<(String, u64)>,
    config: Option<AppConfig>,
    committed: bool,
    urgent_revision: Option<u64>,
}

impl CommitSummary {
    fn superseded() -> Self {
        Self {
            outcome: TerminalOutcome::Superseded,
            bumped: Vec::new(),
            config: None,
            committed: false,
            urgent_revision: None,
        }
    }
}

/// Releases the worker's permit when dropped, after `complete` returned, so
/// the budget (and the instance's single-flight slot) is freed only once the
/// worker really finished.
struct Permit {
    coordinator: Arc<RefreshCoordinator>,
    key: String,
    instance_id: String,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.coordinator
            .worker_finished(&self.key, &self.instance_id);
    }
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "provider worker panicked".to_string()
    }
}

fn provider_id(provider: &ProviderConfig) -> &str {
    let ProviderConfig::Remote { id, .. } = provider;
    id
}

fn enabled_ids(config: &AppConfig) -> Vec<String> {
    config
        .providers
        .iter()
        .filter_map(|provider| match provider {
            ProviderConfig::Remote {
                id, enabled: true, ..
            } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn rejected_outcome(reason: RejectReason) -> TerminalOutcome {
    match reason {
        RejectReason::Superseded => TerminalOutcome::Superseded,
        RejectReason::Disabled => TerminalOutcome::Disabled,
        RejectReason::Deleted => TerminalOutcome::Canceled,
    }
}

/// The coordinator: registered once per process and shared by every refresh
/// entry point (§4).
pub struct RefreshCoordinator {
    deps: CoordinatorDeps,
    state: Mutex<CoordinatorState>,
    wake: Condvar,
    me: Weak<Self>,
}

impl RefreshCoordinator {
    pub fn new(deps: CoordinatorDeps) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            deps,
            state: Mutex::new(CoordinatorState {
                contexts: HashMap::new(),
                running: 0,
                peak_running: 0,
                next_flight_id: 0,
                next_refresh_id: 0,
                shutdown: false,
            }),
            wake: Condvar::new(),
            me: me.clone(),
        })
    }

    fn lock_state(&self) -> MutexGuard<'_, CoordinatorState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Config file of a known context key (used by the snapshot writer to
    /// resolve the on-disk cache location). `None` for unknown contexts.
    pub fn config_path_for_key(&self, context_key: &str) -> Option<PathBuf> {
        self.lock_state()
            .contexts
            .get(context_key)
            .map(|ctx| ctx.config_path.clone())
    }

    /// Diagnostics helper (tests, observability).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_shut_down(&self) -> bool {
        self.lock_state().shutdown
    }

    /// High-water mark of concurrently running workers (observability §11).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn peak_running(&self) -> usize {
        self.lock_state().peak_running
    }

    /// Workers currently executing across every context.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn running_now(&self) -> usize {
        self.lock_state().running
    }

    /// Registers a round and returns immediately; no network runs on the
    /// calling thread.
    pub fn request(
        &self,
        config_path: &Path,
        scope: RequestScope,
        reason: RefreshReason,
    ) -> Result<Ticket, String> {
        let loaded = config::load_or_create_config(config_path)?;
        let key = context_key(config_path);
        let locks = self.context(&key, config_path, &loaded.config);
        self.ensure_store_data(&locks, &loaded.config);
        let (bumped, urgent_revision) = self.sync_store(&key, &locks, &loaded.config);
        self.flush_urgent(&key, urgent_revision);
        let mut actions = Vec::new();
        let ticket = self.schedule(&key, &locks, &loaded, bumped, scope, reason, &mut actions);
        self.run_actions(actions);
        ticket
    }

    /// Blocks until the ticket's targets are all terminal (or the round is
    /// gone, the coordinator shuts down, or `timeout` elapses). Must only be
    /// called on a non-UI thread.
    pub fn await_ticket(
        &self,
        config_path: &Path,
        ticket: Ticket,
        timeout: Option<Duration>,
    ) -> FinalizedRefresh {
        let key = context_key(config_path);
        let deadline = timeout.map(|limit| Instant::now() + limit);
        let mut error = None;
        let mut final_revision = None;
        {
            let mut state = self.lock_state();
            loop {
                let round = state
                    .contexts
                    .get(&key)
                    .and_then(|ctx| Self::round(ctx, ticket.refresh_id));
                match round {
                    Some(round) if round.is_finished() => {
                        error = round.error.clone();
                        final_revision = round.final_revision;
                        break;
                    }
                    // Still running.
                    Some(_) => {}
                    // No longer present (finished and pruned, or never
                    // registered): after shutdown that is a cancellation.
                    None => {
                        if state.shutdown {
                            error = Some(SHUTDOWN_MESSAGE.to_string());
                        }
                        break;
                    }
                }
                let remaining = match deadline {
                    Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                    None => {
                        state = self
                            .wake
                            .wait(state)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        continue;
                    }
                };
                if remaining.is_zero() {
                    error = Some(TIMEOUT_MESSAGE.to_string());
                    break;
                }
                let (next, _) = self
                    .wake
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
            }
        }
        let revision = final_revision.unwrap_or_else(|| self.current_revision(&key));
        self.flush_through(&key, revision, deadline);
        let view = self
            .read_view(config_path)
            .unwrap_or_else(|_| self.memory_view(&key));
        let snapshot = self.project(&key);
        FinalizedRefresh {
            view,
            snapshot,
            error,
        }
    }

    /// Read-only authoritative view: no network, no ownership, no waiting.
    pub fn read_view(&self, config_path: &Path) -> Result<RefreshView, String> {
        let loaded = config::load_or_create_config(config_path)?;
        let key = context_key(config_path);
        let locks = self.context(&key, config_path, &loaded.config);
        self.ensure_store_data(&locks, &loaded.config);
        let (bumped, urgent_revision) = self.sync_store(&key, &locks, &loaded.config);
        self.flush_urgent(&key, urgent_revision);
        let mut state = self.lock_state();
        let Some(ctx) = state.contexts.get_mut(&key) else {
            return Ok(Self::empty_view(&key));
        };
        let now = self.deps.clock.now_rfc3339();
        let mut touched = Vec::new();
        Self::terminate_bumped(ctx, &bumped, &mut touched);
        ctx.config = loaded.config.clone();
        let finished = self.finish_rounds(ctx, &touched, &now);
        if finished {
            self.wake.notify_all();
        }
        Ok(Self::build_view(ctx))
    }

    /// Config writers call this after a save (outside
    /// `CONFIG_WRITE_MUTEX`): the store re-syncs, bumped queued flights are
    /// terminated as superseded and the view is republished.
    pub fn config_changed(&self, config_path: &Path) {
        self.apply_config(config_path, None);
    }

    /// A managed secret of `instance_id` was written: the instance's
    /// generation moves on like an identity change (§3).
    pub fn credentials_changed(&self, config_path: &Path, instance_id: &str) {
        self.apply_config(config_path, Some(instance_id));
    }

    /// Stops accepting work: queued flights are canceled, every active round
    /// ends with an error and waiters wake. Running workers finish on their
    /// own, release their permit and do not commit.
    pub fn shutdown(&self) {
        let mut actions = Vec::new();
        {
            let mut guard = self.lock_state();
            if guard.shutdown {
                return;
            }
            let state = &mut *guard;
            state.shutdown = true;
            let now = self.deps.clock.now_rfc3339();
            let keys: Vec<String> = state.contexts.keys().cloned().collect();
            for key in keys {
                let revision = {
                    let ctx = state
                        .contexts
                        .get_mut(key.as_str())
                        .expect("context exists");
                    let queued: Vec<u64> = ctx
                        .flights
                        .values()
                        .filter(|flight| flight.state == FlightState::Queued)
                        .map(|flight| flight.flight_id)
                        .collect();
                    for flight_id in queued {
                        Self::terminate_flight(
                            ctx,
                            flight_id,
                            TerminalOutcome::Canceled,
                            &mut Vec::new(),
                        );
                    }
                    lock_store(&ctx.store).revision()
                };
                let ctx = state
                    .contexts
                    .get_mut(key.as_str())
                    .expect("context exists");
                for round in &mut ctx.rounds {
                    if !round.is_finished() {
                        round.error = Some(SHUTDOWN_MESSAGE.to_string());
                        round.round.finished_at = Some(now.clone());
                        round.final_revision = Some(revision);
                    }
                }
                Self::prune_rounds(ctx);
                if ctx.ownership == Ownership::Held && state.running == 0 {
                    ctx.ownership = Ownership::Releasing;
                    actions.push(Action::Release(key.clone(), ctx.config_path.clone()));
                }
            }
            self.wake.notify_all();
        }
        self.run_actions(actions);
    }

    // ------------------------------------------------------------------
    // Context and store plumbing
    // ------------------------------------------------------------------

    /// Gets (or lazily creates) the context and returns clones of its locks.
    fn context(&self, key: &str, config_path: &Path, config: &AppConfig) -> ContextLocks {
        let mut state = self.lock_state();
        if !state.contexts.contains_key(key) {
            state.contexts.insert(
                key.to_string(),
                ContextState {
                    key: key.to_string(),
                    config_path: config_path.to_path_buf(),
                    context_id: context_id(key),
                    store: Arc::new(Mutex::new((self.deps.store_factory)(config_path))),
                    commit_lock: Arc::new(Mutex::new(())),
                    config: config.clone(),
                    flights: HashMap::new(),
                    rounds: Vec::new(),
                    ownership: Ownership::None,
                    disk_stamp: None,
                    live_workers: HashMap::new(),
                },
            );
        }
        let ctx = state.contexts.get(key).expect("context was just inserted");
        ContextLocks {
            store: Arc::clone(&ctx.store),
            commit_lock: Arc::clone(&ctx.commit_lock),
            config_path: ctx.config_path.clone(),
        }
    }

    /// Adopts the legacy disk cache when the store has no data yet (cold
    /// start). Runs under the store lock so concurrent first requests load
    /// it once; never takes the ownership lock.
    fn ensure_store_data(&self, locks: &ContextLocks, config: &AppConfig) {
        let mut store = locks.lock_store();
        if store.has_data() {
            return;
        }
        let Some(snapshot) = self.deps.disk.read(&locks.config_path) else {
            return;
        };
        let stamp = self.deps.disk.stamp(&locks.config_path);
        store.load_legacy(config, snapshot);
        drop(store);
        let key = context_key(&locks.config_path);
        let mut state = self.lock_state();
        if let Some(ctx) = state.contexts.get_mut(&key) {
            ctx.disk_stamp = stamp;
        }
    }

    /// Applies `config` to the store (outside the state lock). Returns the
    /// bumped generations and, when rows were dropped (`urgent`), the
    /// revision that must reach disk before the next publish — the current
    /// projection is enqueued for it.
    fn sync_store(
        &self,
        key: &str,
        locks: &ContextLocks,
        config: &AppConfig,
    ) -> (Vec<(String, u64)>, Option<u64>) {
        let mut store = locks.lock_store();
        let sync = store.sync_config(config);
        let urgent_revision = if sync.urgent {
            let revision = store.revision();
            if let Some(snapshot) = store.project(config) {
                self.deps.writer.enqueue(key, revision, snapshot);
            }
            Some(revision)
        } else {
            None
        };
        (sync.bumped, urgent_revision)
    }

    /// Synchronous, bounded persistence in front of a publish that drops
    /// rows (§6). `None` when nothing is urgent.
    fn flush_urgent(&self, key: &str, urgent_revision: Option<u64>) {
        if let Some(revision) = urgent_revision {
            self.flush_through(key, revision, Some(Instant::now() + FLUSH_TIMEOUT));
        }
    }

    fn current_revision(&self, key: &str) -> u64 {
        self.lock_state()
            .contexts
            .get(key)
            .map(|ctx| lock_store(&ctx.store).revision())
            .unwrap_or(0)
    }

    fn project(&self, key: &str) -> Option<AppSnapshot> {
        let state = self.lock_state();
        let ctx = state.contexts.get(key)?;
        let store = lock_store(&ctx.store);
        store.project(&ctx.config)
    }

    fn memory_view(&self, key: &str) -> RefreshView {
        let state = self.lock_state();
        match state.contexts.get(key) {
            Some(ctx) => Self::build_view(ctx),
            None => Self::empty_view(key),
        }
    }

    fn empty_view(key: &str) -> RefreshView {
        RefreshView {
            schema_version: crate::refresh_types::REFRESH_VIEW_SCHEMA_VERSION,
            session_id: session_id().to_string(),
            context_id: context_id(key),
            revision: 0,
            snapshot: None,
            instances: Vec::new(),
            rounds: Vec::new(),
            config_presentation_revision: 0,
        }
    }

    /// Persists everything up to `revision`, waiting at most until
    /// `deadline`. Returns `Some(result)` when the flush completed in time
    /// and `None` when the wait was abandoned (a slow flush keeps running on
    /// its own thread and a later flush persists everything again).
    fn flush_through(
        &self,
        key: &str,
        revision: u64,
        deadline: Option<Instant>,
    ) -> Option<Result<(), String>> {
        let writer = Arc::clone(&self.deps.writer);
        let events = Arc::clone(&self.deps.events);
        let key = key.to_string();
        let flush_key = key.clone();
        let (tx, rx) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name("quotabarwin-refresh-flush".to_string())
            .spawn(move || {
                let flushed = writer.flush(&flush_key, revision);
                let _ = events.flush(&flush_key, revision);
                let _ = tx.send(flushed);
            });
        let handle = match spawned {
            Ok(handle) => handle,
            Err(_) => {
                let flushed = self.deps.writer.flush(&key, revision);
                let _ = self.deps.events.flush(&key, revision);
                return Some(flushed);
            }
        };
        let waited: Option<Result<(), String>> = match deadline {
            Some(deadline) => rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok(),
            None => rx.recv().ok(),
        };
        match waited {
            Some(flushed) => {
                let _ = handle.join();
                Some(flushed)
            }
            None => None,
        }
    }

    fn apply_config(&self, config_path: &Path, credential_bump: Option<&str>) {
        let Ok(loaded) = config::load_or_create_config(config_path) else {
            return;
        };
        let key = context_key(config_path);
        let locks = self.context(&key, config_path, &loaded.config);
        self.ensure_store_data(&locks, &loaded.config);
        let (bumped, urgent_revision) = {
            let mut store = locks.lock_store();
            let mut sync = store.sync_config(&loaded.config);
            let mut urgent_revision = if sync.urgent {
                let revision = store.revision();
                if let Some(snapshot) = store.project(&loaded.config) {
                    self.deps.writer.enqueue(&key, revision, snapshot);
                }
                Some(revision)
            } else {
                None
            };
            if let Some(id) = credential_bump {
                if store.bump_generation(&loaded.config, id) {
                    if let Some(generation) = store.generation_of(id) {
                        sync.bumped.push((id.to_string(), generation));
                    }
                    // A credential bump is an identity-set change: dropped
                    // rows must reach disk before the next view.
                    let revision = store.revision();
                    if let Some(snapshot) = store.project(&loaded.config) {
                        self.deps.writer.enqueue(&key, revision, snapshot);
                        urgent_revision = Some(revision);
                    }
                }
            }
            (sync.bumped, urgent_revision)
        };
        self.flush_urgent(&key, urgent_revision);
        let mut actions = Vec::new();
        {
            let mut state = self.lock_state();
            if state.shutdown {
                return;
            }
            let Some(ctx) = state.contexts.get_mut(&key) else {
                return;
            };
            let now = self.deps.clock.now_rfc3339();
            let mut touched = Vec::new();
            Self::terminate_bumped(ctx, &bumped, &mut touched);
            ctx.config = loaded.config.clone();
            let finished = self.finish_rounds(ctx, &touched, &now);
            if finished {
                self.wake.notify_all();
            }
            let view = self.settle(&mut state, &key, &mut actions);
            actions.push(Action::Publish(view));
        }
        self.run_actions(actions);
    }

    // ------------------------------------------------------------------
    // Scheduling
    // ------------------------------------------------------------------

    /// Steps 3–6 of `request`, under the state lock.
    fn schedule(
        &self,
        key: &str,
        locks: &ContextLocks,
        loaded: &config::LoadedConfig,
        bumped: Vec<(String, u64)>,
        scope: RequestScope,
        reason: RefreshReason,
        actions: &mut Vec<Action>,
    ) -> Result<Ticket, String> {
        let config = &loaded.config;
        let mut guard = self.lock_state();
        let state = &mut *guard;
        if state.shutdown {
            return Err(SHUTDOWN_MESSAGE.to_string());
        }
        let now = self.deps.clock.now_rfc3339();
        // 4. Targets; a missing single target keeps the legacy error text.
        let targets: Result<Vec<String>, String> = match &scope {
            RequestScope::All => Ok(enabled_ids(config)),
            RequestScope::Single(id) => match config
                .providers
                .iter()
                .find(|provider| provider_id(provider) == id.as_str())
            {
                None => Err(format!("Provider {id} was not found")),
                Some(_) => Ok(vec![id.clone()]),
            },
        };
        let mut ticket = None;
        {
            let ctx = state.contexts.get_mut(key).expect("context exists");
            // 3. Queued flights of bumped instances never run.
            let mut touched = Vec::new();
            Self::terminate_bumped(ctx, &bumped, &mut touched);
            ctx.config = config.clone();
            if self.finish_rounds(ctx, &touched, &now) {
                self.wake.notify_all();
            }
            if let Ok(targets) = &targets {
                // 5. Join rule: an unfinished all-scope round absorbs every
                // later all-scope request; completed targets are not re-run.
                let active_all = || {
                    ctx.rounds
                        .iter()
                        .find(|round| {
                            !round.is_finished() && round.round.scope == RefreshScope::All
                        })
                        .map(|round| round.round.refresh_id)
                };
                if let Some(refresh_id) = if matches!(scope, RequestScope::All) {
                    active_all()
                } else {
                    None
                } {
                    ticket = Some(Ticket { refresh_id });
                } else {
                    let refresh_id = state.next_refresh_id + 1;
                    state.next_refresh_id = refresh_id;
                    let (wire_scope, target_id) = match &scope {
                        RequestScope::All => (RefreshScope::All, None),
                        RequestScope::Single(id) => (RefreshScope::Provider, Some(id.clone())),
                    };
                    let mut round = RoundState::new(
                        refresh_id,
                        wire_scope,
                        target_id,
                        targets.len(),
                        &now,
                        reason,
                    );
                    let generations: HashMap<String, u64> = {
                        let store = locks.lock_store();
                        targets
                            .iter()
                            .map(|id| (id.clone(), store.generation_of(id).unwrap_or(1)))
                            .collect()
                    };
                    for id in targets {
                        let provider = config
                            .providers
                            .iter()
                            .find(|candidate| provider_id(candidate) == id.as_str())
                            .expect("target is configured");
                        let ProviderConfig::Remote { enabled: true, .. } = provider else {
                            // Disabled: terminal at once, no fetch.
                            round.record(id, TerminalOutcome::Disabled);
                            continue;
                        };
                        let generation = generations[id];
                        if let Some(flight) = ctx.flights.values_mut().find(|flight| {
                            flight.instance_id.as_str() == id.as_str()
                                && flight.generation == generation
                        }) {
                            flight.waiting_rounds.push(refresh_id);
                            continue;
                        }
                        let flight_id = state.next_flight_id + 1;
                        state.next_flight_id = flight_id;
                        Self::queue_flight(
                            ctx,
                            flight_id,
                            id,
                            generation,
                            provider,
                            config,
                            &loaded.recovery_messages,
                            self.deps.clock.monotonic(),
                            refresh_id,
                        );
                    }
                    ctx.rounds.push(round);
                    let touched = [refresh_id];
                    if self.finish_rounds(ctx, &touched, &now) {
                        self.wake.notify_all();
                    }
                    ticket = Some(Ticket { refresh_id });
                }
            }
        }
        // 6. Ownership and dispatch; 7. publish.
        let view = self.settle(state, key, actions);
        targets?;
        actions.push(Action::Publish(view));
        Ok(ticket.expect("a ticket is always registered"))
    }

    fn queue_flight(
        ctx: &mut ContextState,
        flight_id: u64,
        instance_id: &str,
        generation: u64,
        provider: &ProviderConfig,
        config: &AppConfig,
        recovery_messages: &[String],
        queued_at: Instant,
        refresh_id: u64,
    ) {
        ctx.flights.insert(
            flight_id,
            Flight {
                flight_id,
                instance_id: instance_id.to_string(),
                generation,
                state: FlightState::Queued,
                provider: provider.clone(),
                global_proxy: config.network_proxy.clone(),
                recovery_messages: recovery_messages.to_vec(),
                queued_at,
                waiting_rounds: vec![refresh_id],
            },
        );
        lock_store(&ctx.store).set_phase(instance_id, InstancePhase::Queued, Some(flight_id));
    }

    /// Dispatches what can run, acquires ownership when work waits, releases
    /// it when nothing does, and returns the current view. State lock held.
    fn settle(
        &self,
        state: &mut CoordinatorState,
        key: &str,
        actions: &mut Vec<Action>,
    ) -> RefreshView {
        if !state.shutdown {
            self.dispatch(state, actions);
            if let Some(ctx) = state.contexts.get_mut(key) {
                if ctx.ownership == Ownership::None && !ctx.flights.is_empty() {
                    ctx.ownership = Ownership::Acquiring;
                    actions.push(Action::Acquire(key.to_string(), ctx.config_path.clone()));
                }
            }
        }
        self.release_idle_contexts(state, actions);
        Self::build_view(state.contexts.get(key).expect("context exists"))
    }

    /// Starts queued flights while permits remain: oldest `queued_at` first
    /// across all held contexts (FIFO fairness), skipping flights whose
    /// instance still has a worker (single-flight across generations).
    /// Returns the contexts in which something started.
    fn dispatch(&self, state: &mut CoordinatorState, actions: &mut Vec<Action>) -> Vec<String> {
        let mut started_keys = Vec::new();
        while state.running < MAX_CONCURRENT_PROVIDER_RUNS {
            let mut candidates: Vec<(Instant, String, u64)> = Vec::new();
            for (key, ctx) in &state.contexts {
                if ctx.ownership != Ownership::Held {
                    continue;
                }
                for flight in ctx.flights.values() {
                    if flight.state != FlightState::Queued
                        || ctx.live_workers.contains_key(&flight.instance_id)
                    {
                        continue;
                    }
                    candidates.push((flight.queued_at, key.clone(), flight.flight_id));
                }
            }
            let Some((_, key, flight_id)) = candidates.into_iter().min_by_key(|c| c.0) else {
                break;
            };
            let before = started_keys.len();
            if self.start_flight(state, &key, flight_id, actions) && before == started_keys.len() {
                started_keys.push(key);
            }
        }
        started_keys
    }

    /// Returns whether the worker was spawned. State lock held.
    fn start_flight(
        &self,
        state: &mut CoordinatorState,
        key: &str,
        flight_id: u64,
        actions: &mut Vec<Action>,
    ) -> bool {
        state.running += 1;
        state.peak_running = state.peak_running.max(state.running);
        let Some(ctx) = state.contexts.get_mut(key) else {
            state.running -= 1;
            return false;
        };
        let Some(flight) = ctx.flights.get_mut(&flight_id) else {
            state.running -= 1;
            return false;
        };
        flight.state = FlightState::Running;
        let instance_id = flight.instance_id.clone();
        let task = {
            let mut store = lock_store(&ctx.store);
            store.set_phase(&instance_id, InstancePhase::Running, Some(flight_id));
            let previous_group = store.previous_group(&instance_id);
            InstanceTask {
                context_key: key.to_string(),
                instance_id: instance_id.clone(),
                generation: flight.generation,
                provider: flight.provider.clone(),
                config_path: ctx.config_path.clone(),
                global_proxy: flight.global_proxy.clone(),
                recovery_messages: flight.recovery_messages.clone(),
                previous_group,
                log_level: ctx.config.log_level.clone(),
                log_max_bytes: ctx.config.log_max_bytes,
                queued_at: flight.queued_at,
                flight_id,
            }
        };
        let runner = Arc::clone(&self.deps.runner);
        let worker_key = key.to_string();
        let worker_instance = instance_id.clone();
        let spawned = match self.me.upgrade() {
            Some(coordinator) => thread::Builder::new()
                .name(format!("quotabarwin-refresh-{flight_id}"))
                .spawn(move || {
                    let permit = Permit {
                        coordinator: coordinator.clone(),
                        key: worker_key,
                        instance_id: worker_instance,
                    };
                    let result = catch_unwind(AssertUnwindSafe(|| runner.run(&task)))
                        .unwrap_or_else(|panic| Err(RunFailure::Panic(panic_message(panic))));
                    coordinator.complete(flight_id, result);
                    drop(permit);
                }),
            None => {
                state.running -= 1;
                actions.push(Action::CompleteSpawnFailure(
                    flight_id,
                    RunFailure::Spawn("refresh coordinator was dropped".to_string()),
                ));
                return false;
            }
        };
        match spawned {
            Ok(_) => {
                *ctx.live_workers.entry(instance_id).or_insert(0) += 1;
                true
            }
            Err(error) => {
                state.running -= 1;
                actions.push(Action::CompleteSpawnFailure(
                    flight_id,
                    RunFailure::Spawn(error.to_string()),
                ));
                false
            }
        }
    }

    /// Releases the ownership of every held context with nothing in flight.
    fn release_idle_contexts(&self, state: &mut CoordinatorState, actions: &mut Vec<Action>) {
        if state.running != 0 {
            return;
        }
        let idle: Vec<String> = state
            .contexts
            .iter()
            .filter(|(_, ctx)| {
                ctx.ownership == Ownership::Held
                    && ctx.flights.is_empty()
                    && !ctx.rounds.iter().any(|round| !round.is_finished())
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in idle {
            if let Some(ctx) = state.contexts.get_mut(&key) {
                ctx.ownership = Ownership::Releasing;
                actions.push(Action::Release(key, ctx.config_path.clone()));
            }
        }
    }

    // ------------------------------------------------------------------
    // Completion
    // ------------------------------------------------------------------

    /// Called by every worker (and for a spawn failure) exactly once per
    /// flight; duplicates are ignored.
    fn complete(&self, flight_id: u64, result: Result<Vec<ProviderSnapshot>, RunFailure>) {
        let mut actions = Vec::new();
        let (key, flight) = {
            let mut state = self.lock_state();
            let shut_down = state.shutdown;
            let mut found = None;
            for (key, ctx) in &mut state.contexts {
                if let Some(flight) = ctx.flights.remove(&flight_id) {
                    found = Some((key.clone(), flight));
                    break;
                }
            }
            let Some((key, flight)) = found else {
                return;
            };
            if shut_down {
                // The round already ended with the shutdown error; the
                // result is discarded and nothing is committed.
                if let Some(ctx) = state.contexts.get_mut(&key) {
                    Self::release_phase(ctx, &flight.instance_id, flight.flight_id);
                }
                return;
            }
            (key, flight)
        };
        // 2. Commit critical section, kept through the round bookkeeping and
        //    the publish so every published view is self-consistent: two
        //    workers finishing at the same time otherwise let the store show
        //    both accepted while `rounds[]` still counted one. Lock order is
        //    commit lock → state lock here; nothing takes the commit lock
        //    while holding the state lock.
        let locks = {
            let state = self.lock_state();
            let ctx = state.contexts.get(&key).expect("context exists");
            ContextLocks {
                store: Arc::clone(&ctx.store),
                commit_lock: Arc::clone(&ctx.commit_lock),
                config_path: ctx.config_path.clone(),
            }
        };
        let commit_guard = locks.lock_commit();
        let summary = self.commit_flight(&key, &locks, &flight, result);
        // 3. Round bookkeeping under the state lock.
        {
            let mut state = self.lock_state();
            let Some(ctx) = state.contexts.get_mut(&key) else {
                return;
            };
            let now = self.deps.clock.now_rfc3339();
            let mut touched = Vec::new();
            if let Some(config) = summary.config {
                ctx.config = config;
            }
            Self::terminate_bumped(ctx, &summary.bumped, &mut touched);
            if !summary.committed {
                Self::release_phase(ctx, &flight.instance_id, flight.flight_id);
            }
            for round_id in &flight.waiting_rounds {
                if let Some(round) = Self::round_mut(ctx, *round_id) {
                    round.record(&flight.instance_id, summary.outcome);
                    touched.push(*round_id);
                }
            }
            let finished = self.finish_rounds(ctx, &touched, &now);
            if finished {
                self.wake.notify_all();
            }
            let view = self.settle(&mut state, &key, &mut actions);
            if let Some(revision) = summary.urgent_revision {
                actions.push(Action::UrgentFlush(key.clone(), revision));
            }
            actions.push(Action::Publish(view));
        }
        // Ownership transitions stay outside the commit lock; the ordered
        // persistence and the publish of this completion run inside it so
        // views leave in revision order.
        let (ordered, deferred): (Vec<Action>, Vec<Action>) = actions
            .into_iter()
            .partition(|action| matches!(action, Action::UrgentFlush(..) | Action::Publish(..)));
        self.run_actions(ordered);
        drop(commit_guard);
        self.run_actions(deferred);
    }

    /// Chain B: commit lock → config read lock → store lock, then writer and
    /// recorder in commit order. Never holds the state lock. The caller holds
    /// the commit lock (`complete`).
    fn commit_flight(
        &self,
        key: &str,
        locks: &ContextLocks,
        flight: &Flight,
        result: Result<Vec<ProviderSnapshot>, RunFailure>,
    ) -> CommitSummary {
        let commit = FlightCommit {
            instance_id: flight.instance_id.clone(),
            generation: flight.generation,
            flight_id: flight.flight_id,
            result,
        };
        let attempt = catch_unwind(AssertUnwindSafe(|| {
            let (bumped, urgent, commit_result, snapshot, revision, config) =
                config::with_config_read_lock(&locks.config_path, |disk_config| {
                    let (sync, commit_result) = {
                        let mut store = locks.lock_store();
                        let sync = store.sync_config(disk_config);
                        let commit_result = store.commit(disk_config, &commit);
                        (sync, commit_result)
                    };
                    let (snapshot, revision) = {
                        let store = locks.lock_store();
                        (store.project(disk_config), store.revision())
                    };
                    (
                        sync.bumped,
                        sync.urgent,
                        commit_result,
                        snapshot,
                        revision,
                        disk_config.clone(),
                    )
                })?;
            let committed = match &commit_result {
                CommitResult::Committed(transition) => {
                    if let Some(snapshot) = snapshot {
                        self.deps.writer.enqueue(key, transition.revision, snapshot);
                    }
                    self.deps.events.record(transition);
                    true
                }
                CommitResult::Rejected(_) => {
                    // Rows dropped by the sync still need to reach disk.
                    if urgent {
                        if let Some(snapshot) = snapshot {
                            self.deps.writer.enqueue(key, revision, snapshot);
                        }
                    }
                    false
                }
            };
            Ok::<_, String>(CommitSummary {
                outcome: match &commit_result {
                    CommitResult::Committed(transition) => transition.outcome,
                    CommitResult::Rejected(reason) => rejected_outcome(*reason),
                },
                bumped,
                config: Some(config),
                committed,
                urgent_revision: urgent.then_some(revision),
            })
        }));
        match attempt {
            Ok(Ok(summary)) => summary,
            // Unreadable config or a panicking store: nothing was committed.
            Ok(Err(_)) | Err(_) => CommitSummary::superseded(),
        }
    }

    /// The worker exited: give the permit back, let the next flight of the
    /// instance run, release ownership when nothing is left.
    fn worker_finished(&self, key: &str, instance_id: &str) {
        let mut actions = Vec::new();
        {
            let mut state = self.lock_state();
            state.running = state.running.saturating_sub(1);
            if let Some(ctx) = state.contexts.get_mut(key) {
                if let Some(count) = ctx.live_workers.get_mut(instance_id) {
                    *count -= 1;
                    if *count == 0 {
                        ctx.live_workers.remove(instance_id);
                    }
                }
            }
            let started = if state.shutdown {
                Vec::new()
            } else {
                self.dispatch(&mut state, &mut actions)
            };
            self.release_idle_contexts(&mut state, &mut actions);
            for key in started {
                let ctx = state.contexts.get(&key).expect("context exists");
                actions.push(Action::Publish(Self::build_view(ctx)));
            }
        }
        self.run_actions(actions);
    }

    /// `gate.acquire` callback. Never runs under the state lock.
    fn ownership_acquired(&self, key: &str, result: Result<(), String>) {
        let mut actions = Vec::new();
        match result {
            Ok(()) => {
                let (config_path, store, previous_stamp) = {
                    let state = self.lock_state();
                    let Some(ctx) = state.contexts.get(key) else {
                        return;
                    };
                    (
                        ctx.config_path.clone(),
                        Arc::clone(&ctx.store),
                        ctx.disk_stamp,
                    )
                };
                // Outside the lock: compare the disk baseline with the stamp
                // of our last load/write and rebuild the store when another
                // process moved it (§6).
                let stamp = self.deps.disk.stamp(&config_path);
                let snapshot = if stamp != previous_stamp {
                    self.deps.disk.read(&config_path)
                } else {
                    None
                };
                let mut urgent_revision = None;
                {
                    let mut state = self.lock_state();
                    let Some(ctx) = state.contexts.get_mut(key) else {
                        return;
                    };
                    ctx.ownership = Ownership::Held;
                    if let Some(snapshot) = snapshot {
                        let sync = {
                            let mut store = lock_store(&store);
                            store.load_legacy(&ctx.config, snapshot);
                            store.sync_config(&ctx.config)
                        };
                        ctx.disk_stamp = stamp;
                        if sync.urgent {
                            let store = lock_store(&store);
                            let revision = store.revision();
                            if let Some(snapshot) = store.project(&ctx.config) {
                                self.deps.writer.enqueue(key, revision, snapshot);
                                urgent_revision = Some(revision);
                            }
                        }
                    }
                    let view = self.settle(&mut state, key, &mut actions);
                    if let Some(revision) = urgent_revision {
                        actions.push(Action::UrgentFlush(key.to_string(), revision));
                    }
                    actions.push(Action::Publish(view));
                }
            }
            Err(message) => {
                // Nothing can run without the owner lock: every queued
                // flight and every active round ends here, exactly like a
                // legacy refresh that cannot take the lock.
                {
                    let mut state = self.lock_state();
                    let Some(ctx) = state.contexts.get_mut(key) else {
                        return;
                    };
                    let now = self.deps.clock.now_rfc3339();
                    ctx.ownership = Ownership::None;
                    let revision = lock_store(&ctx.store).revision();
                    let mut touched = Vec::new();
                    let queued: Vec<u64> = ctx
                        .flights
                        .values()
                        .filter(|flight| flight.state == FlightState::Queued)
                        .map(|flight| flight.flight_id)
                        .collect();
                    for flight_id in queued {
                        Self::terminate_flight(
                            ctx,
                            flight_id,
                            TerminalOutcome::InternalError,
                            &mut touched,
                        );
                    }
                    for round in &mut ctx.rounds {
                        if !round.is_finished() {
                            round.error = Some(message.clone());
                            round.round.finished_at = Some(now.clone());
                            round.final_revision = Some(revision);
                        }
                    }
                    Self::prune_rounds(ctx);
                    self.wake.notify_all();
                    actions.push(Action::Publish(Self::build_view(ctx)));
                }
            }
        }
        self.run_actions(actions);
    }

    /// The second half of ownership release, with the state lock released:
    /// bounded flush, `gate.release`, then `None` and a fresh acquisition if
    /// work arrived meanwhile. Never called on the UI thread.
    fn release_ownership(&self, key: &str, config_path: &Path) {
        let revision = self.current_revision(key);
        let flushed =
            self.flush_through(key, revision, Some(Instant::now() + FLUSH_TIMEOUT)) == Some(Ok(()));
        // Our own write moved the baseline: the next acquisition must only
        // reload when somebody else changed the file.
        let stamp = if flushed {
            self.deps.disk.stamp(config_path)
        } else {
            None
        };
        self.deps.ownership.release(key);
        let mut actions = Vec::new();
        {
            let state = &mut *self.lock_state();
            let shut_down = state.shutdown;
            if let Some(ctx) = state.contexts.get_mut(key) {
                ctx.ownership = Ownership::None;
                if let Some(stamp) = stamp {
                    ctx.disk_stamp = Some(stamp);
                }
                if !shut_down && !ctx.flights.is_empty() {
                    ctx.ownership = Ownership::Acquiring;
                    actions.push(Action::Acquire(key.to_string(), ctx.config_path.clone()));
                }
            }
        }
        self.run_actions(actions);
    }

    /// Runs the deferred work in the order the contract needs: urgent
    /// persistence before the publish, then ownership and completions.
    fn run_actions(&self, actions: Vec<Action>) {
        let mut rest = Vec::new();
        for action in actions {
            match action {
                Action::UrgentFlush(key, revision) => {
                    self.flush_through(&key, revision, Some(Instant::now() + FLUSH_TIMEOUT));
                }
                other => rest.push(other),
            }
        }
        let mut rest_after_publish = Vec::new();
        for action in rest {
            match action {
                Action::Publish(view) => self.deps.publisher.publish(view),
                other => rest_after_publish.push(other),
            }
        }
        for action in rest_after_publish {
            match action {
                Action::CompleteSpawnFailure(flight_id, failure) => {
                    self.complete(flight_id, Err(failure))
                }
                Action::Acquire(key, config_path) => {
                    let me = Weak::clone(&self.me);
                    let acquired_key = key.clone();
                    self.deps.ownership.acquire(
                        &key,
                        &config_path,
                        Box::new(move |result| {
                            if let Some(coordinator) = me.upgrade() {
                                coordinator.ownership_acquired(&acquired_key, result);
                            }
                        }),
                    );
                }
                Action::Release(key, config_path) => self.release_ownership(&key, &config_path),
                Action::UrgentFlush(..) | Action::Publish(..) => unreachable!("handled above"),
            }
        }
    }

    // ------------------------------------------------------------------
    // Round bookkeeping helpers (state lock held)
    // ------------------------------------------------------------------

    fn round(ctx: &ContextState, refresh_id: u64) -> Option<&RoundState> {
        ctx.rounds
            .iter()
            .find(|round| round.round.refresh_id == refresh_id)
    }

    fn round_mut(ctx: &mut ContextState, refresh_id: u64) -> Option<&mut RoundState> {
        ctx.rounds
            .iter_mut()
            .find(|round| round.round.refresh_id == refresh_id)
    }

    /// Queued flights of bumped instances never run: they end as superseded
    /// and their rounds are told so.
    fn terminate_bumped(ctx: &mut ContextState, bumped: &[(String, u64)], touched: &mut Vec<u64>) {
        let stale: Vec<u64> = ctx
            .flights
            .values()
            .filter(|flight| {
                flight.state == FlightState::Queued
                    && bumped.iter().any(|(instance_id, generation)| {
                        *instance_id == flight.instance_id && flight.generation < *generation
                    })
            })
            .map(|flight| flight.flight_id)
            .collect();
        for flight_id in stale {
            Self::terminate_flight(ctx, flight_id, TerminalOutcome::Superseded, touched);
        }
    }

    fn terminate_flight(
        ctx: &mut ContextState,
        flight_id: u64,
        outcome: TerminalOutcome,
        touched: &mut Vec<u64>,
    ) {
        let Some(flight) = ctx.flights.remove(&flight_id) else {
            return;
        };
        Self::release_phase(ctx, &flight.instance_id, flight.flight_id);
        for round_id in flight.waiting_rounds {
            if let Some(round) = Self::round_mut(ctx, round_id) {
                round.record(&flight.instance_id, outcome);
                touched.push(round_id);
            }
        }
    }

    /// After a flight leaves without a commit, the instance shows idle again
    /// unless a newer flight of the same instance is still non-terminal.
    fn release_phase(ctx: &ContextState, instance_id: &str, flight_id: u64) {
        let has_other = ctx
            .flights
            .values()
            .any(|flight| flight.instance_id == instance_id);
        if !has_other {
            lock_store(&ctx.store).set_phase(instance_id, InstancePhase::Idle, Some(flight_id));
        }
    }

    /// Finishes every touched round whose targets are all terminal: the
    /// legacy `refreshedAt` moves now and the final projection is enqueued.
    /// Returns whether any round finished.
    fn finish_rounds(&self, ctx: &mut ContextState, touched: &[u64], now: &str) -> bool {
        let mut finished_any = false;
        for round_id in touched {
            let Some(index) = ctx
                .rounds
                .iter()
                .position(|round| round.round.refresh_id == *round_id)
            else {
                continue;
            };
            if ctx.rounds[index].is_finished() || !ctx.rounds[index].is_complete() {
                continue;
            }
            let revision = {
                let mut store = lock_store(&ctx.store);
                store.mark_round_finished(now);
                let revision = store.revision();
                if let Some(snapshot) = store.project(&ctx.config) {
                    self.deps.writer.enqueue(&ctx.key, revision, snapshot);
                }
                revision
            };
            let round = &mut ctx.rounds[index];
            round.round.finished_at = Some(now.to_string());
            round.final_revision = Some(revision);
            finished_any = true;
        }
        if finished_any {
            Self::prune_rounds(ctx);
        }
        finished_any
    }

    /// Keeps at most `MAX_FINISHED_ROUNDS` finished rounds per context.
    fn prune_rounds(ctx: &mut ContextState) {
        let finished = ctx
            .rounds
            .iter()
            .filter(|round| round.is_finished())
            .count();
        let excess = finished.saturating_sub(MAX_FINISHED_ROUNDS);
        if excess == 0 {
            return;
        }
        let mut removed = 0;
        ctx.rounds.retain(|round| {
            if round.is_finished() && removed < excess {
                removed += 1;
                false
            } else {
                true
            }
        });
    }

    fn build_view(ctx: &ContextState) -> RefreshView {
        let rounds: Vec<RefreshRound> =
            ctx.rounds.iter().map(|round| round.round.clone()).collect();
        lock_store(&ctx.store).view(&ctx.config, session_id(), &ctx.context_id, rounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::save_config_to_path;
    use crate::refresh_seams::{ConfigSync, Transition};
    use crate::refresh_test_support::{
        cached_provider, inline_remote_provider, ok_row, test_config, Call, CallEvent, FakeRunner,
        Hold, ImmediateOwnership, MemoryEventSink, MemoryWriter, TestClock,
    };
    use crate::refresh_types::RefreshInstance;
    use rand::{rngs::StdRng, RngExt, SeedableRng};
    use sha2::{Digest, Sha256};
    use std::{
        collections::{BTreeMap, BTreeSet, HashSet},
        path::PathBuf,
        sync::{atomic::Ordering, mpsc, Arc, Condvar, Mutex, MutexGuard},
        thread,
    };

    /// Bounded wait for a condition that is expected to hold.
    const WAIT: Duration = Duration::from_secs(10);
    /// Every test must finish well before this or the watchdog panics.
    const WATCHDOG: Duration = Duration::from_secs(30);
    const CONFIG_FILE_NAME: &str = "config.quotaBarWin.json";
    const BASELINE_STAMP: (u64, u128) = (10, 1);

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Runs a test body on its own thread and fails it when the body does not
    /// finish in time (a forgotten release or a deadlock can never hang the
    /// suite). A panic inside the body is re-raised on the test thread.
    fn watchdog<F: FnOnce() + Send + 'static>(name: &'static str, body: F) {
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            body();
            let _ = tx.send(());
        });
        match rx.recv_timeout(WATCHDOG) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("watchdog: `{name}` did not finish within {WATCHDOG:?}")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
        if let Err(payload) = worker.join() {
            std::panic::resume_unwind(payload);
        }
    }

    /// Polling wait, used only to observe quiescence during cleanup; the
    /// assertions themselves wait on latches.
    fn wait_until(timeout: Duration, mut ready: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while !ready() {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(1));
        }
        true
    }

    fn blocked(receiver: &mpsc::Receiver<FinalizedRefresh>) -> bool {
        matches!(
            receiver.recv_timeout(Duration::from_millis(300)),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    }

    // ------------------------------------------------------------------
    // Fakes
    // ------------------------------------------------------------------

    /// `FakeRunner` plus a process-wide latch on the number of in-flight
    /// runs, so a test can wait for "n runs are active right now".
    struct CountingRunner {
        inner: Arc<FakeRunner>,
        /// `(active, started total)`
        counts: Mutex<(usize, usize)>,
        changed: Condvar,
    }

    struct ActiveRun<'a>(&'a CountingRunner);

    impl Drop for ActiveRun<'_> {
        fn drop(&mut self) {
            lock(&self.0.counts).0 -= 1;
            self.0.changed.notify_all();
        }
    }

    impl CountingRunner {
        fn new(inner: Arc<FakeRunner>) -> Self {
            Self {
                inner,
                counts: Mutex::new((0, 0)),
                changed: Condvar::new(),
            }
        }

        fn wait_on(
            &self,
            timeout: Duration,
            ready: impl Fn(&(usize, usize)) -> bool,
        ) -> (usize, usize) {
            let deadline = Instant::now() + timeout;
            let mut counts = lock(&self.counts);
            while !ready(&counts) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (next, _) = self
                    .changed
                    .wait_timeout(counts, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                counts = next;
            }
            *counts
        }

        /// Waits until exactly `expected` runs are in flight.
        fn wait_active(&self, expected: usize, timeout: Duration) -> usize {
            self.wait_on(timeout, |(active, _)| *active == expected).0
        }

        /// Waits until at least `minimum` runs have started in total.
        fn wait_started(&self, minimum: usize, timeout: Duration) -> usize {
            self.wait_on(timeout, |(_, started)| *started >= minimum).1
        }
    }

    impl InstanceRunner for CountingRunner {
        fn run(&self, task: &InstanceTask) -> Result<Vec<ProviderSnapshot>, RunFailure> {
            {
                let mut counts = lock(&self.counts);
                counts.0 += 1;
                counts.1 += 1;
            }
            self.changed.notify_all();
            let _active = ActiveRun(self);
            self.inner.run(task)
        }
    }

    /// Records every published view together with the largest revision the
    /// writer had flushed before that publish (an ordering probe for the
    /// urgent-flush contract).
    struct RecordingPublisher {
        views: Mutex<Vec<(RefreshView, u64)>>,
        changed: Condvar,
        writer: Arc<RecordingWriter>,
    }

    impl RecordingPublisher {
        fn new(writer: Arc<RecordingWriter>) -> Self {
            Self {
                views: Mutex::new(Vec::new()),
                changed: Condvar::new(),
                writer,
            }
        }

        fn views(&self) -> Vec<RefreshView> {
            lock(&self.views)
                .iter()
                .map(|(view, _)| view.clone())
                .collect()
        }

        /// Largest revision flushed before the view with `revision` was
        /// published (0 when nothing had been flushed).
        fn flushed_before_publish(&self, revision: u64) -> Option<u64> {
            lock(&self.views)
                .iter()
                .find(|(view, _)| view.revision == revision)
                .map(|(_, flushed)| *flushed)
        }

        /// Blocks until a published view satisfies `predicate`.
        fn wait_for_view(
            &self,
            timeout: Duration,
            predicate: impl Fn(&RefreshView) -> bool,
        ) -> Option<RefreshView> {
            let deadline = Instant::now() + timeout;
            let mut views = lock(&self.views);
            loop {
                if let Some((view, _)) = views.iter().find(|(view, _)| predicate(view)) {
                    return Some(view.clone());
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                let (next, _) = self
                    .changed
                    .wait_timeout(views, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                views = next;
            }
        }
    }

    /// Also records `flush` calls so publishes can be ordered against them.
    #[derive(Default)]
    struct RecordingWriter {
        inner: MemoryWriter,
        flushed: Mutex<Vec<(String, u64)>>,
    }

    impl RecordingWriter {
        fn flushed_revisions(&self) -> Vec<u64> {
            lock(&self.flushed)
                .iter()
                .map(|(_, revision)| *revision)
                .collect()
        }

        fn max_flushed(&self) -> u64 {
            lock(&self.flushed)
                .iter()
                .map(|(_, revision)| *revision)
                .max()
                .unwrap_or(0)
        }
    }

    impl SnapshotWriter for RecordingWriter {
        fn enqueue(&self, context_key: &str, revision: u64, snapshot: AppSnapshot) {
            self.inner.enqueue(context_key, revision, snapshot);
        }

        fn flush(&self, context_key: &str, min_revision: u64) -> Result<(), String> {
            let result = self.inner.flush(context_key, min_revision);
            lock(&self.flushed).push((context_key.to_string(), min_revision));
            result
        }

        fn last_persisted_revision(&self, context_key: &str) -> Option<u64> {
            self.inner.last_persisted_revision(context_key)
        }
    }

    /// `OwnershipGate` whose acquisitions the test grants by hand; the
    /// failing variant answers every acquisition with an error at once.
    #[derive(Default)]
    struct GatedOwnership {
        state: Mutex<GateState>,
        changed: Condvar,
    }

    #[derive(Default)]
    struct GateState {
        pending: Vec<Box<dyn FnOnce(Result<(), String>) + Send>>,
        acquires: usize,
        releases: usize,
        fail_with: Option<String>,
    }

    impl GatedOwnership {
        fn pending(&self) -> usize {
            lock(&self.state).pending.len()
        }

        fn acquires(&self) -> usize {
            lock(&self.state).acquires
        }

        fn releases(&self) -> usize {
            lock(&self.state).releases
        }

        /// Waits until at least `minimum` releases happened.
        fn wait_releases(&self, minimum: usize, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut state = lock(&self.state);
            while state.releases < minimum {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                let (next, _) = self
                    .changed
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
            }
            true
        }

        /// Grants the oldest pending acquisition on the calling thread, the
        /// way the real gate's background thread would.
        fn grant_oldest(&self) -> bool {
            let callback = {
                let mut state = lock(&self.state);
                if state.pending.is_empty() {
                    return false;
                }
                state.pending.remove(0)
            };
            callback(Ok(()));
            true
        }

        /// Makes every later acquisition fail at once with `message`.
        fn fail_with(&self, message: &str) {
            lock(&self.state).fail_with = Some(message.to_string());
        }
    }

    impl OwnershipGate for GatedOwnership {
        fn acquire(
            &self,
            _context_key: &str,
            _config_path: &Path,
            on_acquired: Box<dyn FnOnce(Result<(), String>) + Send>,
        ) {
            let mut state = lock(&self.state);
            state.acquires += 1;
            if let Some(message) = state.fail_with.clone() {
                drop(state);
                on_acquired(Err(message));
                return;
            }
            state.pending.push(on_acquired);
            self.changed.notify_all();
        }

        fn release(&self, _context_key: &str) {
            lock(&self.state).releases += 1;
            self.changed.notify_all();
        }
    }

    /// The legacy on-disk cache, as the coordinator sees it.
    struct RecordingDisk {
        state: Mutex<DiskState>,
    }

    #[derive(Default)]
    struct DiskState {
        snapshot: Option<AppSnapshot>,
        stamp: Option<(u64, u128)>,
        reads: usize,
    }

    impl RecordingDisk {
        fn new(snapshot: Option<AppSnapshot>, stamp: Option<(u64, u128)>) -> Self {
            Self {
                state: Mutex::new(DiskState {
                    snapshot,
                    stamp,
                    reads: 0,
                }),
            }
        }

        fn set(&self, snapshot: AppSnapshot, stamp: Option<(u64, u128)>) {
            let mut state = lock(&self.state);
            state.snapshot = Some(snapshot);
            state.stamp = stamp;
        }

        fn reads(&self) -> usize {
            lock(&self.state).reads
        }
    }

    impl LegacyCacheReader for RecordingDisk {
        fn read(&self, _config_path: &Path) -> Option<AppSnapshot> {
            let mut state = lock(&self.state);
            state.reads += 1;
            state.snapshot.clone()
        }

        fn stamp(&self, _config_path: &Path) -> Option<(u64, u128)> {
            lock(&self.state).stamp
        }
    }

    // ------------------------------------------------------------------
    // In-memory RefreshStore
    // ------------------------------------------------------------------

    #[derive(Clone, Debug)]
    struct CommitRecord {
        instance_id: String,
        generation: u64,
        flight_id: u64,
        produced_group: bool,
        result: CommitResult,
    }

    #[derive(Clone, Debug)]
    struct PhaseRecord {
        instance_id: String,
        phase: InstancePhase,
        flight_id: Option<u64>,
    }

    #[derive(Default)]
    struct StoreLog {
        commits: Vec<CommitRecord>,
        phases: Vec<PhaseRecord>,
        legacy_loads: Vec<AppSnapshot>,
        round_finishes: Vec<String>,
    }

    /// Faithful enough to prove scheduling: generations keyed by a
    /// signature over the identity set, rows owned per instance, commit
    /// validation against existence / enabled / generation, the legacy
    /// projections and a monotonic revision.
    struct TestStore {
        log: Arc<Mutex<StoreLog>>,
        config_path: PathBuf,
        generations: HashMap<String, u64>,
        identity: HashMap<String, u64>,
        proxy: HashMap<String, u64>,
        rows: HashMap<String, Vec<ProviderSnapshot>>,
        phases: HashMap<String, (InstancePhase, Option<u64>)>,
        last_attempt: HashMap<String, String>,
        last_success: HashMap<String, String>,
        outcomes: HashMap<String, TerminalOutcome>,
        stale: HashSet<String>,
        presentation: u64,
        presentation_revision: u64,
        refreshed_at: String,
        revision: u64,
        has_data: bool,
    }

    fn fingerprint(text: &str) -> u64 {
        let digest = Sha256::digest(text.as_bytes());
        u64::from_be_bytes(digest[..8].try_into().expect("eight bytes"))
    }

    fn provider_enabled(provider: &ProviderConfig) -> bool {
        matches!(provider, ProviderConfig::Remote { enabled: true, .. })
    }

    /// Everything in `provider_refresh_signature` except the proxy/timeout
    /// part: a change here is an identity-set change (rows dropped).
    fn identity_key(provider: &ProviderConfig) -> String {
        let ProviderConfig::Remote {
            id,
            version,
            manifest_url,
            source_url,
            provider_dir,
            runtime,
            resolved_runtime,
            trusted_checksum,
            env_vars,
            ..
        } = provider;
        let env: BTreeMap<&String, &String> = env_vars.iter().collect();
        format!(
            "{id:?}|{version:?}|{manifest_url:?}|{source_url:?}|{provider_dir:?}|{runtime:?}|{resolved_runtime:?}|{trusted_checksum:?}|{env:?}"
        )
    }

    fn proxy_key(provider: &ProviderConfig, config: &AppConfig) -> String {
        let ProviderConfig::Remote {
            id,
            proxy_url,
            timeout_seconds,
            ..
        } = provider;
        format!(
            "{id:?}|{proxy_url:?}|{timeout_seconds}|{:?}",
            config.network_proxy
        )
    }

    fn presentation_key(config: &AppConfig) -> u64 {
        let providers: Vec<serde_json::Value> = config
            .providers
            .iter()
            .map(|provider| match provider {
                ProviderConfig::Remote {
                    id,
                    name,
                    enabled,
                    visible_window_ids,
                    window_label_overrides,
                    show_in_tray,
                    show_in_screenshot,
                    ..
                } => {
                    let mut visible = visible_window_ids.clone();
                    visible.sort();
                    let labels: BTreeMap<&String, &String> =
                        window_label_overrides.iter().collect();
                    serde_json::json!([
                        id,
                        name,
                        enabled,
                        visible,
                        labels,
                        show_in_tray,
                        show_in_screenshot
                    ])
                }
            })
            .collect();
        fingerprint(
            &serde_json::json!([
                config.display_mode,
                config.low_quota_warning_threshold,
                config.language,
                config.theme,
                providers
            ])
            .to_string(),
        )
    }

    fn failure_text(failure: &RunFailure) -> String {
        match failure {
            RunFailure::Spawn(message) => {
                format!("provider worker could not be spawned: {message}")
            }
            RunFailure::Panic(message) => format!("provider worker panicked: {message}"),
            RunFailure::Internal(message) => message.clone(),
        }
    }

    impl TestStore {
        fn new(log: Arc<Mutex<StoreLog>>, config_path: PathBuf) -> Self {
            Self {
                log,
                config_path,
                generations: HashMap::new(),
                identity: HashMap::new(),
                proxy: HashMap::new(),
                rows: HashMap::new(),
                phases: HashMap::new(),
                last_attempt: HashMap::new(),
                last_success: HashMap::new(),
                outcomes: HashMap::new(),
                stale: HashSet::new(),
                presentation: 0,
                presentation_revision: 0,
                refreshed_at: String::new(),
                revision: 0,
                has_data: false,
            }
        }

        /// Failure fallback (§2): the same-generation history kept as
        /// `stale`, or an `error` row without invented values.
        fn fallback(
            &self,
            instance_id: &str,
            before: &[ProviderSnapshot],
            error: &str,
        ) -> Vec<ProviderSnapshot> {
            if before.is_empty() {
                return vec![ProviderSnapshot {
                    id: instance_id.to_string(),
                    name: format!("Fake {instance_id}"),
                    status: "error".to_string(),
                    source: "remote".to_string(),
                    updated_at: None,
                    windows: Vec::new(),
                    error: Some(error.to_string()),
                    diagnostics: None,
                    metadata: None,
                }];
            }
            before
                .iter()
                .cloned()
                .map(|mut row| {
                    row.status = "stale".to_string();
                    row.error = Some(error.to_string());
                    row.diagnostics = None;
                    row
                })
                .collect()
        }

        fn accept_or_fail(&mut self, config: &AppConfig, commit: FlightCommit) -> CommitResult {
            let instance_id = commit.instance_id.clone();
            let now = crate::refresh_seams::SystemClock.now_rfc3339();
            self.last_attempt.insert(instance_id.clone(), now.clone());
            self.phases.insert(
                instance_id.clone(),
                (InstancePhase::Idle, Some(commit.flight_id)),
            );
            let before = self.rows.get(&instance_id).cloned().unwrap_or_default();
            let (outcome, after) = match commit.result {
                Err(failure) => (
                    TerminalOutcome::InternalError,
                    self.fallback(&instance_id, &before, &failure_text(&failure)),
                ),
                Ok(group) => {
                    // A row whose id belongs to another configured instance is
                    // dropped; losing the main row that way is an internal error.
                    let others: HashSet<&str> = config
                        .providers
                        .iter()
                        .map(provider_id)
                        .filter(|other| *other != instance_id)
                        .collect();
                    let kept: Vec<ProviderSnapshot> = group
                        .iter()
                        .filter(|row| !others.contains(row.id.as_str()))
                        .cloned()
                        .collect();
                    let main_dropped = group.iter().any(|row| row.id == instance_id)
                        && !kept.iter().any(|row| row.id == instance_id);
                    if main_dropped {
                        (
                            TerminalOutcome::InternalError,
                            self.fallback(
                                &instance_id,
                                &before,
                                "output group lost its main row to an id conflict",
                            ),
                        )
                    } else if group.iter().any(|row| row.status == "error") {
                        let error = group
                            .iter()
                            .find_map(|row| row.error.clone())
                            .unwrap_or_else(|| "unknown error".to_string());
                        (
                            TerminalOutcome::Failed,
                            self.fallback(&instance_id, &before, &error),
                        )
                    } else {
                        self.last_success.insert(instance_id.clone(), now.clone());
                        (TerminalOutcome::Accepted, kept)
                    }
                }
            };
            if outcome == TerminalOutcome::Accepted || before.is_empty() {
                self.stale.remove(&instance_id);
            } else {
                self.stale.insert(instance_id.clone());
            }
            self.rows.insert(instance_id.clone(), after.clone());
            self.outcomes.insert(instance_id.clone(), outcome);
            self.revision += 1;
            CommitResult::Committed(Transition {
                context_key: String::new(),
                config_path: self.config_path.clone(),
                instance_id,
                generation: commit.generation,
                outcome,
                before,
                after,
                revision: self.revision,
            })
        }
    }

    impl RefreshStore for TestStore {
        fn sync_config(&mut self, config: &AppConfig) -> ConfigSync {
            let mut bumped = Vec::new();
            let mut dropped = false;
            let mut rows_changed = false;
            for provider in &config.providers {
                let ProviderConfig::Remote { id, enabled, .. } = provider;
                let identity = fingerprint(&identity_key(provider));
                let proxy = fingerprint(&proxy_key(provider, config));
                match self.generations.get_mut(id) {
                    None => {
                        self.generations.insert(id.clone(), 1);
                        self.identity.insert(id.clone(), identity);
                        self.proxy.insert(id.clone(), proxy);
                    }
                    Some(generation) => {
                        if self.identity.get(id) != Some(&identity) {
                            // Identity-set change: generation +1, rows dropped.
                            *generation += 1;
                            bumped.push((id.clone(), *generation));
                            self.identity.insert(id.clone(), identity);
                            self.proxy.insert(id.clone(), proxy);
                            self.outcomes
                                .insert(id.clone(), TerminalOutcome::Superseded);
                            self.stale.remove(id);
                            if self.rows.remove(id).is_some() {
                                dropped = true;
                            }
                        } else if self.proxy.get(id) != Some(&proxy) {
                            // Proxy/timeout only: rows kept, marked stale.
                            *generation += 1;
                            bumped.push((id.clone(), *generation));
                            self.proxy.insert(id.clone(), proxy);
                            self.outcomes
                                .insert(id.clone(), TerminalOutcome::Superseded);
                            if self.rows.contains_key(id) {
                                self.stale.insert(id.clone());
                                rows_changed = true;
                            }
                        }
                    }
                }
                if !*enabled && self.rows.remove(id).is_some() {
                    dropped = true;
                }
            }
            let live: HashSet<&str> = config.providers.iter().map(provider_id).collect();
            let orphaned: Vec<String> = self
                .rows
                .keys()
                .filter(|id| !live.contains(id.as_str()))
                .cloned()
                .collect();
            for id in orphaned {
                self.rows.remove(&id);
                dropped = true;
            }
            let presentation = presentation_key(config);
            let first_sync = self.presentation == 0;
            let presentation_changed = self.presentation != presentation;
            if presentation_changed {
                self.presentation = presentation;
                self.presentation_revision = if first_sync {
                    1
                } else {
                    self.presentation_revision + 1
                };
            }
            if dropped
                || rows_changed
                || !bumped.is_empty()
                || (!first_sync && presentation_changed)
            {
                self.revision += 1;
            }
            let changed = dropped || rows_changed || !bumped.is_empty() || presentation_changed;
            ConfigSync {
                bumped,
                changed,
                urgent: dropped,
            }
        }

        fn bump_generation(&mut self, _config: &AppConfig, instance_id: &str) -> bool {
            let Some(generation) = self.generations.get_mut(instance_id) else {
                return false;
            };
            *generation += 1;
            self.rows.remove(instance_id);
            self.outcomes
                .insert(instance_id.to_string(), TerminalOutcome::Superseded);
            self.stale.remove(instance_id);
            self.revision += 1;
            true
        }

        fn generation_of(&self, instance_id: &str) -> Option<u64> {
            self.generations.get(instance_id).copied()
        }

        fn previous_group(&self, instance_id: &str) -> Vec<ProviderSnapshot> {
            self.rows.get(instance_id).cloned().unwrap_or_default()
        }

        fn set_phase(
            &mut self,
            instance_id: &str,
            phase: InstancePhase,
            flight_id: Option<u64>,
        ) -> bool {
            lock(&self.log).phases.push(PhaseRecord {
                instance_id: instance_id.to_string(),
                phase,
                flight_id,
            });
            if !self.generations.contains_key(instance_id) {
                return false;
            }
            self.phases
                .insert(instance_id.to_string(), (phase, flight_id));
            true
        }

        fn commit(&mut self, config: &AppConfig, commit: &FlightCommit) -> CommitResult {
            let instance_id = commit.instance_id.as_str();
            let produced_group = commit.result.is_ok();
            let provider = config
                .providers
                .iter()
                .find(|candidate| provider_id(candidate) == instance_id);
            let result = match provider {
                None => CommitResult::Rejected(RejectReason::Deleted),
                Some(candidate) if !provider_enabled(candidate) => {
                    CommitResult::Rejected(RejectReason::Disabled)
                }
                Some(_) if self.generations.get(instance_id) != Some(&commit.generation) => {
                    CommitResult::Rejected(RejectReason::Superseded)
                }
                Some(_) => self.accept_or_fail(
                    config,
                    FlightCommit {
                        instance_id: commit.instance_id.clone(),
                        generation: commit.generation,
                        flight_id: commit.flight_id,
                        result: commit.result.clone(),
                    },
                ),
            };
            lock(&self.log).commits.push(CommitRecord {
                instance_id: instance_id.to_string(),
                generation: commit.generation,
                flight_id: commit.flight_id,
                produced_group,
                result: result.clone(),
            });
            result
        }

        fn load_legacy(&mut self, config: &AppConfig, snapshot: AppSnapshot) {
            self.has_data = true;
            lock(&self.log).legacy_loads.push(snapshot.clone());
            for row in &snapshot.providers {
                let Some(instance) = config
                    .providers
                    .iter()
                    .find(|candidate| provider_id(candidate) == row.id.as_str())
                else {
                    continue;
                };
                let instance_id = provider_id(instance).to_string();
                // Only instances whose generation never advanced adopt disk rows.
                if self
                    .generations
                    .get(&instance_id)
                    .is_none_or(|generation| *generation == 1)
                {
                    self.rows.insert(instance_id, vec![row.clone()]);
                }
            }
            self.refreshed_at = snapshot.refreshed_at;
            self.revision += 1;
        }

        fn mark_round_finished(&mut self, now: &str) {
            self.refreshed_at = now.to_string();
            self.revision += 1;
            lock(&self.log).round_finishes.push(now.to_string());
        }

        fn has_data(&self) -> bool {
            self.has_data
        }

        fn revision(&self) -> u64 {
            self.revision
        }

        fn project(&self, config: &AppConfig) -> Option<AppSnapshot> {
            if !self.has_data && self.rows.is_empty() {
                return None;
            }
            let mut providers = Vec::new();
            for provider in &config.providers {
                let ProviderConfig::Remote {
                    id, enabled, name, ..
                } = provider;
                if !enabled {
                    continue;
                }
                if let Some(rows) = self.rows.get(id) {
                    for row in rows {
                        let mut row = row.clone();
                        row.name = name.clone();
                        providers.push(row);
                    }
                }
            }
            Some(AppSnapshot {
                schema_version: 1,
                providers,
                refreshed_at: self.refreshed_at.clone(),
            })
        }

        fn view(
            &self,
            config: &AppConfig,
            session_id: &str,
            context_id: &str,
            rounds: Vec<RefreshRound>,
        ) -> RefreshView {
            let instances = config
                .providers
                .iter()
                .map(|provider| {
                    let instance_id = provider_id(provider);
                    let (phase, flight_id) = self
                        .phases
                        .get(instance_id)
                        .cloned()
                        .unwrap_or((InstancePhase::Idle, None));
                    RefreshInstance {
                        instance_id: instance_id.to_string(),
                        generation: self.generations.get(instance_id).copied().unwrap_or(1),
                        phase,
                        flight_id,
                        last_attempt_at: self.last_attempt.get(instance_id).cloned(),
                        last_success_at: self.last_success.get(instance_id).cloned(),
                        outcome: self.outcomes.get(instance_id).copied(),
                        stale: self.stale.contains(instance_id),
                        row_ids: self
                            .rows
                            .get(instance_id)
                            .map(|rows| rows.iter().map(|row| row.id.clone()).collect())
                            .unwrap_or_default(),
                        last_error: None,
                    }
                })
                .collect();
            RefreshView {
                schema_version: crate::refresh_types::REFRESH_VIEW_SCHEMA_VERSION,
                session_id: session_id.to_string(),
                context_id: context_id.to_string(),
                revision: self.revision,
                snapshot: self.project(config),
                instances,
                rounds,
                config_presentation_revision: self.presentation_revision,
            }
        }
    }

    impl ViewPublisher for RecordingPublisher {
        fn publish(&self, view: RefreshView) {
            let flushed = self.writer.max_flushed();
            lock(&self.views).push((view, flushed));
            self.changed.notify_all();
        }
    }

    // ------------------------------------------------------------------
    // Harness
    // ------------------------------------------------------------------

    enum Gate {
        Immediate(Arc<ImmediateOwnership>),
        Gated(Arc<GatedOwnership>),
    }

    impl Gate {
        fn ownership(&self) -> Arc<dyn OwnershipGate> {
            match self {
                Gate::Immediate(gate) => gate.clone() as Arc<dyn OwnershipGate>,
                Gate::Gated(gate) => gate.clone() as Arc<dyn OwnershipGate>,
            }
        }

        fn acquires(&self) -> usize {
            match self {
                Gate::Immediate(gate) => gate.acquires.load(Ordering::SeqCst),
                Gate::Gated(gate) => gate.acquires(),
            }
        }

        fn releases(&self) -> usize {
            match self {
                Gate::Immediate(gate) => gate.releases.load(Ordering::SeqCst),
                Gate::Gated(gate) => gate.releases(),
            }
        }
    }

    struct Harness {
        temp: tempfile::TempDir,
        config_path: PathBuf,
        key: String,
        runner: Arc<FakeRunner>,
        counted: Arc<CountingRunner>,
        gate: Gate,
        writer: Arc<RecordingWriter>,
        events: Arc<MemoryEventSink>,
        publisher: Arc<RecordingPublisher>,
        disk: Arc<RecordingDisk>,
        clock: Arc<TestClock>,
        log: Arc<Mutex<StoreLog>>,
        /// Config paths handed to stores, in creation order.
        planned_paths: Arc<Mutex<Vec<PathBuf>>>,
        coordinator: Arc<RefreshCoordinator>,
    }

    fn provider(id: &str, enabled: bool) -> ProviderConfig {
        let mut provider = inline_remote_provider(id, id);
        let ProviderConfig::Remote { enabled: flag, .. } = &mut provider;
        *flag = enabled;
        provider
    }

    fn with_env_vars(mut provider: ProviderConfig, vars: &[(&str, &str)]) -> ProviderConfig {
        let ProviderConfig::Remote { env_vars, .. } = &mut provider;
        for (key, value) in vars {
            env_vars.insert((*key).to_string(), (*value).to_string());
        }
        provider
    }

    fn with_name(mut provider: ProviderConfig, name: &str) -> ProviderConfig {
        let ProviderConfig::Remote { name: label, .. } = &mut provider;
        *label = name.to_string();
        provider
    }

    fn providers(ids: &[&str]) -> Vec<ProviderConfig> {
        ids.iter().map(|id| provider(id, true)).collect()
    }

    fn providers_for(ids: &[String]) -> Vec<ProviderConfig> {
        ids.iter().map(|id| provider(id, true)).collect()
    }

    fn n_ids(count: usize, prefix: &str) -> Vec<String> {
        (1..=count)
            .map(|index| format!("{prefix}{index}"))
            .collect()
    }

    fn single(id: &str) -> RequestScope {
        RequestScope::Single(id.to_string())
    }

    fn baseline(ids: &[&str], used_percent: f64, refreshed_at: &str) -> AppSnapshot {
        AppSnapshot {
            schema_version: 1,
            providers: ids
                .iter()
                .map(|id| {
                    let mut row = cached_provider(id, id);
                    row.windows[0].used_percent = Some(used_percent);
                    row.windows[0].remaining_percent = Some(100.0 - used_percent);
                    row
                })
                .collect(),
            refreshed_at: refreshed_at.to_string(),
        }
    }

    fn outcome_of(view: &RefreshView, instance_id: &str) -> Option<TerminalOutcome> {
        view.instances
            .iter()
            .find(|instance| instance.instance_id == instance_id)
            .and_then(|instance| instance.outcome)
    }

    fn phase_of(view: &RefreshView, instance_id: &str) -> InstancePhase {
        view.instances
            .iter()
            .find(|instance| instance.instance_id == instance_id)
            .map(|instance| instance.phase)
            .expect("instance is in the view")
    }

    fn generation_of(view: &RefreshView, instance_id: &str) -> u64 {
        view.instances
            .iter()
            .find(|instance| instance.instance_id == instance_id)
            .map(|instance| instance.generation)
            .expect("instance is in the view")
    }

    fn row_percent(view: &RefreshView, instance_id: &str) -> Option<f64> {
        let row = view
            .snapshot
            .as_ref()?
            .providers
            .iter()
            .find(|row| row.id == instance_id)?;
        row.windows.first().and_then(|window| window.used_percent)
    }

    fn row_ids(view: &RefreshView) -> Vec<String> {
        view.snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .providers
                    .iter()
                    .map(|row| row.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn refreshed_at(view: &RefreshView) -> String {
        view.snapshot
            .as_ref()
            .map(|snapshot| snapshot.refreshed_at.clone())
            .expect("view has a snapshot")
    }

    fn round_in<'a>(view: &'a RefreshView, ticket: Ticket) -> &'a RefreshRound {
        view.rounds
            .iter()
            .find(|round| round.refresh_id == ticket.refresh_id)
            .expect("round is in the view")
    }

    fn committed_instances(h: &Harness) -> BTreeSet<String> {
        h.commits()
            .into_iter()
            .filter(|record| matches!(record.result, CommitResult::Committed(_)))
            .map(|record| record.instance_id)
            .collect()
    }

    impl Harness {
        fn build(gate: Gate, disk: Option<(AppSnapshot, Option<(u64, u128)>)>) -> Self {
            Self::build_with(gate, disk, false)
        }

        /// `real_store` wires T04's `SnapshotStore` instead of the test
        /// double, so the seams contract is proven against the real store.
        fn build_with(
            gate: Gate,
            disk: Option<(AppSnapshot, Option<(u64, u128)>)>,
            real_store: bool,
        ) -> Self {
            let temp = tempfile::tempdir().expect("temp dir");
            let config_path = temp.path().join("main").join(CONFIG_FILE_NAME);
            let key = context_key(&config_path);
            let runner = Arc::new(FakeRunner::new());
            let counted = Arc::new(CountingRunner::new(Arc::clone(&runner)));
            let writer = Arc::new(RecordingWriter::default());
            let publisher = Arc::new(RecordingPublisher::new(Arc::clone(&writer)));
            let events = Arc::new(MemoryEventSink::new());
            let (snapshot, stamp) =
                disk.map_or((None, None), |(snapshot, stamp)| (Some(snapshot), stamp));
            let disk = Arc::new(RecordingDisk::new(snapshot, stamp));
            let clock = Arc::new(TestClock::new());
            let log = Arc::new(Mutex::new(StoreLog::default()));
            let planned_paths = Arc::new(Mutex::new(vec![config_path.clone()]));
            let store_log = Arc::clone(&log);
            let store_clock: Arc<dyn RefreshClock> = if real_store {
                Arc::clone(&clock) as Arc<dyn RefreshClock>
            } else {
                Arc::new(crate::refresh_seams::SystemClock)
            };
            let coordinator = RefreshCoordinator::new(CoordinatorDeps {
                runner: counted.clone(),
                ownership: gate.ownership(),
                writer: writer.clone(),
                events: events.clone(),
                publisher: publisher.clone(),
                disk: disk.clone(),
                clock: clock.clone(),
                store_factory: Arc::new(move |config_path: &Path| {
                    if real_store {
                        Box::new(crate::snapshot_store::SnapshotStore::new(
                            Arc::clone(&store_clock) as Arc<dyn RefreshClock>,
                            config_path,
                        )) as Box<dyn RefreshStore>
                    } else {
                        Box::new(TestStore::new(
                            Arc::clone(&store_log),
                            config_path.to_path_buf(),
                        ))
                    }
                }),
            });
            Self {
                temp,
                config_path,
                key,
                runner,
                counted,
                gate,
                writer,
                events,
                publisher,
                disk,
                clock,
                log,
                planned_paths,
                coordinator,
            }
        }

        fn new(providers: &[ProviderConfig]) -> Self {
            let harness = Self::build(Gate::Immediate(Arc::new(ImmediateOwnership::new())), None);
            harness.save(providers.to_vec());
            harness
        }

        /// Immediate ownership over a preset legacy disk cache.
        fn with_baseline(providers: &[ProviderConfig], snapshot: AppSnapshot) -> Self {
            let harness = Self::build(
                Gate::Immediate(Arc::new(ImmediateOwnership::new())),
                Some((snapshot, Some(BASELINE_STAMP))),
            );
            harness.save(providers.to_vec());
            harness
        }

        /// Immediate ownership, the real `SnapshotStore`, a preset disk cache.
        fn with_real_store(providers: &[ProviderConfig], snapshot: AppSnapshot) -> Self {
            let harness = Self::build_with(
                Gate::Immediate(Arc::new(ImmediateOwnership::new())),
                Some((snapshot, Some(BASELINE_STAMP))),
                true,
            );
            harness.save(providers.to_vec());
            harness
        }

        /// Hand-granted ownership over a saved config.
        fn gated(providers: &[ProviderConfig]) -> (Self, Arc<GatedOwnership>) {
            let ownership = Arc::new(GatedOwnership::default());
            let harness = Self::build(Gate::Gated(Arc::clone(&ownership)), None);
            harness.save(providers.to_vec());
            (harness, ownership)
        }

        fn save(&self, providers: Vec<ProviderConfig>) {
            save_config_to_path(&self.config_path, &test_config(providers)).expect("save config");
        }

        /// A second config directory served by the same coordinator.
        fn add_context(&self, providers: Vec<ProviderConfig>) -> (PathBuf, String) {
            let index = lock(&self.planned_paths).len();
            let path = self
                .temp
                .path()
                .join(format!("context-{index}"))
                .join(CONFIG_FILE_NAME);
            save_config_to_path(&path, &test_config(providers)).expect("save config");
            lock(&self.planned_paths).push(path.clone());
            let key = context_key(&path);
            (path, key)
        }

        fn request(&self, scope: RequestScope) -> Result<Ticket, String> {
            self.coordinator
                .request(&self.config_path, scope, RefreshReason::Manual)
        }

        fn request_with(
            &self,
            scope: RequestScope,
            reason: RefreshReason,
        ) -> Result<Ticket, String> {
            self.coordinator.request(&self.config_path, scope, reason)
        }

        fn await_ticket(&self, path: &Path, ticket: Ticket) -> FinalizedRefresh {
            self.coordinator.await_ticket(path, ticket, Some(WAIT))
        }

        /// Awaits (bounded) and asserts the round finished normally.
        fn await_ok(&self, path: &Path, ticket: Ticket) -> RefreshView {
            let finalized = self.await_ticket(path, ticket);
            assert!(
                finalized.error.is_none(),
                "round {:?} ended with {:?}",
                ticket.refresh_id,
                finalized.error
            );
            let round = round_in(&finalized.view, ticket);
            assert_eq!(round.terminal, round.total, "every target is terminal");
            assert!(round.finished_at.is_some());
            finalized.view
        }

        fn request_at(&self, path: &Path, scope: RequestScope) -> Result<Ticket, String> {
            self.coordinator.request(path, scope, RefreshReason::Manual)
        }

        /// Awaits on a helper thread so the test can prove it blocks.
        fn await_async(&self, path: &Path, ticket: Ticket) -> mpsc::Receiver<FinalizedRefresh> {
            let coordinator = Arc::clone(&self.coordinator);
            let path = path.to_path_buf();
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let _ = tx.send(coordinator.await_ticket(&path, ticket, Some(WATCHDOG)));
            });
            rx
        }

        fn view(&self) -> RefreshView {
            self.coordinator.read_view(&self.config_path).expect("view")
        }

        fn commits(&self) -> Vec<CommitRecord> {
            lock(&self.log).commits.clone()
        }

        /// `(phase, flight id)` the coordinator pushed for `instance_id`.
        fn phases_for(&self, instance_id: &str) -> Vec<(InstancePhase, Option<u64>)> {
            lock(&self.log)
                .phases
                .iter()
                .filter(|record| record.instance_id == instance_id)
                .map(|record| (record.phase, record.flight_id))
                .collect()
        }

        fn round_reason(&self, ticket: Ticket) -> RefreshReason {
            self.state().contexts[&self.key]
                .rounds
                .iter()
                .find(|round| round.round.refresh_id == ticket.refresh_id)
                .map(|round| round.reason)
                .expect("round is registered")
        }

        fn legacy_loads(&self) -> usize {
            lock(&self.log).legacy_loads.len()
        }

        fn round_finishes(&self) -> usize {
            lock(&self.log).round_finishes.len()
        }

        fn state(&self) -> MutexGuard<'_, CoordinatorState> {
            self.coordinator.lock_state()
        }

        /// Non-terminal flights of `instance_id` in context `key`:
        /// `(generation, state)` by flight id.
        fn flights(&self, key: &str, instance_id: &str) -> Vec<(u64, FlightState)> {
            let state = self.state();
            let mut flights: Vec<(u64, u64, FlightState)> = state.contexts[key]
                .flights
                .values()
                .filter(|flight| flight.instance_id == instance_id)
                .map(|flight| (flight.flight_id, flight.generation, flight.state))
                .collect();
            flights.sort_by_key(|(flight_id, _, _)| *flight_id);
            flights
                .into_iter()
                .map(|(_, generation, flight_state)| (generation, flight_state))
                .collect()
        }

        fn queued_flights(&self, key: &str) -> usize {
            self.state().contexts[key]
                .flights
                .values()
                .filter(|flight| flight.state == FlightState::Queued)
                .count()
        }

        fn running(&self) -> usize {
            self.state().running
        }

        fn all_flights_empty(&self) -> bool {
            self.state()
                .contexts
                .values()
                .all(|ctx| ctx.flights.is_empty())
        }

        fn round_count(&self) -> usize {
            self.state().contexts[&self.key].rounds.len()
        }

        /// Cleanup: shutdown, then wait (bounded) until every worker exited.
        fn finish(&self) {
            self.coordinator.shutdown();
            assert!(
                wait_until(WAIT, || self.running() == 0 && self.all_flights_empty()),
                "workers exit after shutdown"
            );
        }
    }

    // ------------------------------------------------------------------
    // Scheduling proofs
    // ------------------------------------------------------------------

    #[test]
    fn m02_eight_instances_run_concurrently_and_the_ninth_waits_for_a_permit() {
        watchdog("m02", || {
            let ids = n_ids(9, "i");
            let h = Harness::new(&providers_for(&ids));
            let holds: Vec<Arc<Hold>> = ids.iter().map(|id| h.runner.hold_for(id)).collect();

            let ticket = h.request(RequestScope::All).expect("ticket");
            assert_eq!(
                h.counted.wait_active(8, WAIT),
                8,
                "eight runs fill the budget"
            );
            assert_eq!(h.runner.max_active(), 8);
            assert_eq!(
                h.counted.wait_started(9, Duration::from_millis(300)),
                8,
                "the ninth has not started"
            );
            assert_eq!(h.running(), 8);
            let ninth = (0..9)
                .find(|index| holds[*index].started() == 0)
                .expect("exactly one instance waits");
            assert_eq!(
                h.flights(&h.key, &ids[ninth]),
                vec![(1, FlightState::Queued)]
            );

            let released = (0..9)
                .find(|index| holds[*index].started() == 1 && *index != ninth)
                .expect("a started instance");
            holds[released].release();
            assert!(
                holds[ninth].wait_started(WAIT),
                "the ninth starts once a permit frees"
            );
            assert_eq!(h.runner.active(), 8, "seven still held plus the ninth");
            assert_eq!(h.runner.max_active(), 8);
            assert_eq!(h.runner.calls_for(&ids[ninth]), 1);

            for hold in &holds {
                hold.release();
            }
            let view = h.await_ok(&h.config_path, ticket);
            let round = round_in(&view, ticket);
            assert_eq!((round.total, round.terminal, round.accepted), (9, 9, 9));
            for id in &ids {
                assert_eq!(
                    outcome_of(&view, id),
                    Some(TerminalOutcome::Accepted),
                    "{id}"
                );
            }
            assert_eq!(h.runner.overlapping(), 0);
            h.finish();
        });
    }

    #[test]
    fn m01_a_held_slow_instance_does_not_block_fast_commits() {
        watchdog("m01", || {
            let ids = ["a", "b", "c", "d"];
            let h = Harness::with_baseline(
                &providers(&ids),
                baseline(&ids, 20.0, "2026-01-01T00:00:00Z"),
            );
            h.clock.set_now("2026-06-01T12:00:00Z");
            let hold_a = h.runner.hold_for("a");
            let hold_b = h.runner.hold_for("b");

            let ticket = h.request(RequestScope::All).expect("ticket");
            assert!(
                hold_a.wait_started(WAIT) && hold_b.wait_started(WAIT),
                "A and B are in flight"
            );

            let view = h
                .publisher
                .wait_for_view(WAIT, |view| {
                    outcome_of(view, "c") == Some(TerminalOutcome::Accepted)
                        && outcome_of(view, "d") == Some(TerminalOutcome::Accepted)
                })
                .expect("C and D commit while A and B still run");
            assert_eq!(phase_of(&view, "a"), InstancePhase::Running);
            assert_eq!(phase_of(&view, "b"), InstancePhase::Running);
            assert_eq!(outcome_of(&view, "a"), None);
            assert_eq!(row_percent(&view, "c"), Some(50.0), "C shows its new value");
            assert_eq!(row_percent(&view, "d"), Some(50.0), "D shows its new value");
            assert_eq!(
                row_percent(&view, "a"),
                Some(20.0),
                "A keeps the cached value"
            );
            let round = &view.rounds[0];
            assert_eq!((round.total, round.terminal, round.accepted), (4, 2, 2));
            assert!(round.finished_at.is_none(), "the round is unfinished");
            assert_eq!(
                refreshed_at(&view),
                "2026-01-01T00:00:00Z",
                "refreshedAt does not move before the round finishes"
            );
            let commits = h.commits();
            assert_eq!(commits.len(), 2, "exactly C and D committed so far");
            assert!(commits.iter().all(|record| {
                matches!(record.result, CommitResult::Committed(_))
                    && ["c", "d"].contains(&record.instance_id.as_str())
            }));
            let transitions = h.events.transitions();
            assert_eq!(
                transitions
                    .iter()
                    .map(|transition| transition.instance_id.clone())
                    .collect::<BTreeSet<_>>(),
                BTreeSet::from(["c".to_string(), "d".to_string()])
            );
            for transition in &transitions {
                assert_eq!(transition.config_path, h.config_path);
                assert_eq!(transition.outcome, TerminalOutcome::Accepted);
            }
            assert_eq!(
                h.writer.inner.enqueued_revisions(&h.key).last(),
                Some(&view.revision),
                "every commit is enqueued for persistence right away"
            );

            let waiter = h.await_async(&h.config_path, ticket);
            assert!(blocked(&waiter), "the full waiter still blocks on A and B");

            h.clock.set_now("2026-06-01T12:00:05Z");
            hold_a.release();
            hold_b.release();
            let finalized = waiter.recv_timeout(WAIT).expect("the waiter finishes");
            assert!(finalized.error.is_none());
            let round = round_in(&finalized.view, ticket);
            assert_eq!((round.terminal, round.accepted), (4, 4));
            assert!(round.finished_at.is_some());
            assert_eq!(
                finalized.snapshot.map(|snapshot| snapshot.refreshed_at),
                Some("2026-06-01T12:00:05Z".to_string()),
                "refreshedAt moves exactly when the round finishes"
            );
            assert!(
                h.writer
                    .flushed_revisions()
                    .contains(&round_final_revision(&h, ticket)),
                "await_ticket flushes through the round's final revision"
            );
            h.finish();
        });
    }

    fn round_final_revision(h: &Harness, ticket: Ticket) -> u64 {
        h.state().contexts[&h.key]
            .rounds
            .iter()
            .find(|round| round.round.refresh_id == ticket.refresh_id)
            .and_then(|round| round.final_revision)
            .expect("round finished with a final revision")
    }

    #[test]
    fn m03_requests_join_the_active_round_without_duplicate_runs() {
        watchdog("m03", || {
            let h = Harness::new(&providers(&["a", "b", "c"]));
            let hold_a = h.runner.hold_for("a");
            let hold_b = h.runner.hold_for("b");
            let full = h.request(RequestScope::All).expect("ticket");
            assert!(hold_a.wait_started(WAIT) && hold_b.wait_started(WAIT));

            for _ in 0..10 {
                let joined = h
                    .request_with(RequestScope::All, RefreshReason::Manual)
                    .expect("ticket");
                assert_eq!(
                    joined, full,
                    "presentation requests join the active all-round"
                );
            }
            assert_eq!(h.flights(&h.key, "a").len(), 1);
            assert_eq!(h.flights(&h.key, "b").len(), 1);
            assert_eq!(
                h.runner.calls_for("a") + h.runner.calls_for("b") + h.runner.calls_for("c"),
                3,
                "nothing was scheduled twice"
            );

            // Single requests attach to the in-flight runs of their target.
            let single_a = h.request(single("a")).expect("ticket");
            let single_b = h.request(single("b")).expect("ticket");
            assert_ne!(single_a, full);
            assert_ne!(single_b, full);
            assert_eq!(h.flights(&h.key, "a").len(), 1, "A keeps its single flight");
            assert_eq!(h.flights(&h.key, "b").len(), 1, "B keeps its single flight");

            let waiter_full = h.await_async(&h.config_path, full);
            let waiter_a = h.await_async(&h.config_path, single_a);
            assert!(blocked(&waiter_a), "A is still held");

            hold_a.release();
            let a = waiter_a
                .recv_timeout(WAIT)
                .expect("the single waiter for A resolves");
            assert!(a.error.is_none());
            let round = round_in(&a.view, single_a);
            assert_eq!((round.total, round.terminal, round.accepted), (1, 1, 1));
            assert_eq!(round.scope, RefreshScope::Provider);
            assert_eq!(round.target_id.as_deref(), Some("a"));
            assert!(!hold_b.released(), "B is still held");
            assert!(blocked(&waiter_full), "the full waiter waits for B");

            hold_b.release();
            let done = waiter_full
                .recv_timeout(WAIT)
                .expect("the full waiter finishes");
            assert!(done.error.is_none());
            let round = round_in(&done.view, full);
            assert_eq!((round.terminal, round.accepted), (3, 3));
            let view = h.await_ok(&h.config_path, single_b);
            assert_eq!(round_in(&view, single_b).accepted, 1);
            assert_eq!(h.runner.calls_for("a"), 1);
            assert_eq!(h.runner.calls_for("b"), 1);
            assert_eq!(h.runner.calls_for("c"), 1);
            assert_eq!(h.runner.overlapping(), 0);

            // Step 5 of the contract: with no in-flight run left, a single
            // request fetches again (single-flight is about overlap, not
            // about deduplicating sequential requests).
            let again = h.request(single("a")).expect("ticket");
            h.await_ok(&h.config_path, again);
            assert_eq!(h.runner.calls_for("a"), 2);
            h.finish();
        });
    }

    #[test]
    fn m03b_same_generation_single_flight_never_overlaps() {
        watchdog("m03b", || {
            let h = Harness::new(&providers(&["x", "y"]));
            let hold = h.runner.hold_for("x");
            let all = h.request(RequestScope::All).expect("ticket");
            assert!(hold.wait_started(WAIT));
            let single = h.request(single("x")).expect("ticket");
            let again = h.request(RequestScope::All).expect("ticket");
            assert_eq!(again, all, "all + all joins the same round");
            assert_eq!(
                h.flights(&h.key, "x").len(),
                1,
                "all + single + all share one flight"
            );
            hold.release();
            let view = h.await_ok(&h.config_path, all);
            assert_eq!(round_in(&view, all).accepted, 2);
            let view = h.await_ok(&h.config_path, single);
            assert_eq!(round_in(&view, single).accepted, 1);
            assert_eq!(h.runner.overlapping(), 0, "x never overlapped itself");
            assert_eq!(h.runner.calls_for("x"), 1);
            assert!(
                h.runner.max_active() <= 2,
                "only x and y exist: {}",
                h.runner.max_active()
            );
            h.finish();
        });
    }

    #[test]
    fn m07_a_config_change_supersedes_the_running_generation_and_queues_the_latest() {
        watchdog("m07", || {
            let h = Harness::new(&providers(&["a"]));
            let hold = h.runner.hold_for("a");
            let first = h.request(RequestScope::All).expect("ticket");
            assert!(hold.wait_started(WAIT));

            h.save(vec![with_env_vars(
                provider("a", true),
                &[("TOKEN", "two")],
            )]);
            h.coordinator.config_changed(&h.config_path);
            assert_eq!(
                generation_of(&h.view(), "a"),
                2,
                "the identity change bumps the generation"
            );

            let second = h.request(single("a")).expect("ticket");
            assert_eq!(
                h.flights(&h.key, "a"),
                vec![(1, FlightState::Running), (2, FlightState::Queued)],
                "generation 2 queues behind the running generation 1"
            );
            assert_eq!(
                h.runner.calls_for("a"),
                1,
                "the new generation does not start while the old worker runs"
            );

            hold.release();
            let view = h.await_ok(&h.config_path, first);
            let round = round_in(&view, first);
            assert_eq!(
                (round.terminal, round.superseded),
                (1, 1),
                "the old round ends superseded"
            );
            let commits = h.commits();
            assert_eq!(commits[0].generation, 1);
            assert_eq!(
                commits[0].result,
                CommitResult::Rejected(RejectReason::Superseded)
            );

            let view = h.await_ok(&h.config_path, second);
            assert_eq!(round_in(&view, second).accepted, 1);
            assert_eq!(outcome_of(&view, "a"), Some(TerminalOutcome::Accepted));
            assert_eq!(h.runner.calls_for("a"), 2);
            assert_eq!(h.runner.overlapping(), 0);
            // One commit per flight: the rejected generation-1 result, then
            // the accepted generation-2 result of the second flight.
            let commits = h.commits();
            assert_eq!(commits.len(), 2);
            assert_eq!((commits[0].flight_id, commits[0].generation), (1, 1));
            assert_eq!((commits[1].flight_id, commits[1].generation), (2, 2));
            assert!(matches!(commits[1].result, CommitResult::Committed(_)));
            // Generation 2 started only after generation 1's worker finished.
            let calls = h.runner.calls();
            let a_calls: Vec<&Call> = calls
                .iter()
                .filter(|call| call.instance_id == "a")
                .collect();
            let events: Vec<CallEvent> = a_calls.iter().map(|call| call.event).collect();
            assert_eq!(
                events,
                vec![
                    CallEvent::Started,
                    CallEvent::Finished,
                    CallEvent::Started,
                    CallEvent::Finished
                ]
            );
            assert_eq!(a_calls[0].generation, 1);
            assert_eq!(a_calls[2].generation, 2);
            h.finish();
        });
    }

    #[test]
    fn m08_deleting_or_disabling_an_instance_ends_its_ticket_without_a_fetch() {
        watchdog("m08", || {
            // (a) A disabled single target is terminal at once, without a fetch.
            let h = Harness::new(&[provider("d", false)]);
            let ticket = h.request(single("d")).expect("ticket");
            let view = h.await_ok(&h.config_path, ticket);
            let round = round_in(&view, ticket);
            assert_eq!((round.total, round.terminal), (1, 1));
            assert!(round.finished_at.is_some());
            assert!(h.runner.calls().is_empty());
            assert!(h.commits().is_empty());
            assert_eq!(
                h.gate.acquires(),
                0,
                "nothing to run, no ownership is taken"
            );
            h.finish();

            // (b) Deleting a held instance: its commit is rejected, no row lands.
            let h = Harness::new(&providers(&["a", "b"]));
            let hold = h.runner.hold_for("a");
            let ticket = h.request(single("a")).expect("ticket");
            assert!(hold.wait_started(WAIT));
            h.save(providers(&["b"]));
            h.coordinator.config_changed(&h.config_path);
            assert_eq!(
                h.flights(&h.key, "a").len(),
                1,
                "a running flight is not killed by the delete; it ends at commit"
            );
            hold.release();
            let view = h.await_ok(&h.config_path, ticket);
            let round = round_in(&view, ticket);
            assert_eq!((round.terminal, round.canceled), (1, 1));
            let commits = h.commits();
            assert_eq!(commits.len(), 1);
            assert_eq!(
                commits[0].result,
                CommitResult::Rejected(RejectReason::Deleted)
            );
            let view = h.view();
            assert!(
                row_ids(&view).iter().all(|id| id != "a"),
                "no row is committed for a"
            );
            assert_eq!(view.instances.len(), 1, "a is gone from the view");
            h.finish();

            // (c) Zero enabled instances: the all-round finishes at once.
            let h = Harness::new(&[provider("x", false), provider("y", false)]);
            let ticket = h.request(RequestScope::All).expect("ticket");
            let view = h.await_ok(&h.config_path, ticket);
            let round = round_in(&view, ticket);
            assert_eq!((round.total, round.terminal), (0, 0));
            assert!(round.finished_at.is_some());
            assert!(h.runner.calls().is_empty());
            assert_eq!(
                h.round_finishes(),
                1,
                "the empty round still moves refreshedAt"
            );
            h.finish();
        });
    }

    #[test]
    fn m05_spawn_failure_and_runner_panic_release_the_permit_and_finish_waiters() {
        watchdog("m05", || {
            let ids = n_ids(9, "i");
            let h = Harness::new(&providers_for(&ids));
            let holds: Vec<Arc<Hold>> = ids.iter().map(|id| h.runner.hold_for(id)).collect();
            h.runner
                .fail_with("i1", RunFailure::Panic("fake panic".to_string()));

            // i1 runs alone first, so the all-round deterministically finds it
            // in flight and queues exactly eight flights behind it.
            let single = h.request(single("i1")).expect("ticket");
            assert!(holds[0].wait_started(WAIT));
            let all = h.request(RequestScope::All).expect("ticket");
            assert_eq!(h.counted.wait_active(8, WAIT), 8);
            assert_eq!(
                h.queued_flights(&h.key),
                1,
                "the ninth flight waits for a permit"
            );
            let waiter = h.await_async(&h.config_path, all);
            assert!(blocked(&waiter));

            // i1 fails: its permit lets the ninth flight start while the
            // other seven are still held.
            holds[0].release();
            assert_eq!(
                h.counted.wait_started(9, WAIT),
                9,
                "the failed run released its permit for the ninth"
            );
            assert_eq!(h.runner.active(), 8);
            assert_eq!(h.runner.calls_for("i1"), 1);
            assert_eq!(
                outcome_of(&h.view(), "i1"),
                Some(TerminalOutcome::InternalError)
            );
            let view = h.await_ok(&h.config_path, single);
            assert_eq!(
                outcome_of(&view, "i1"),
                Some(TerminalOutcome::InternalError)
            );
            assert_eq!(round_in(&view, single).terminal, 1);

            for hold in &holds[1..] {
                hold.release();
            }
            let finalized = waiter.recv_timeout(WAIT).expect("the waiter resolves");
            assert_eq!(finalized.error, None);
            let round = round_in(&finalized.view, all);
            assert_eq!((round.total, round.terminal, round.accepted), (9, 9, 8));
            assert_eq!(h.runner.max_active(), 8);
            let failure = h
                .commits()
                .into_iter()
                .find(|record| record.instance_id == "i1")
                .expect("the failed run is committed as internal-error");
            assert!(!failure.produced_group);
            assert!(matches!(
                failure.result,
                CommitResult::Committed(ref transition)
                    if transition.outcome == TerminalOutcome::InternalError
            ));
            h.finish();
        });
    }

    #[test]
    fn a_real_panic_inside_the_runner_is_caught_and_committed_as_internal_error() {
        watchdog("real-panic", || {
            let h = Harness::new(&providers(&["boom"]));
            h.runner.set_script(|_| panic!("scripted boom"));
            let ticket = h.request(RequestScope::All).expect("ticket");
            let finalized = h.await_ticket(&h.config_path, ticket);
            assert!(finalized.error.is_none());
            assert_eq!(
                outcome_of(&finalized.view, "boom"),
                Some(TerminalOutcome::InternalError)
            );
            let round = round_in(&finalized.view, ticket);
            assert_eq!((round.total, round.terminal), (1, 1));
            assert!(round.finished_at.is_some());
            let row = finalized
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.providers.first())
                .expect("an error row without invented values");
            assert_eq!(row.status, "error");
            assert!(row.windows.is_empty() && row.updated_at.is_none());
            assert!(row.error.as_deref().unwrap().contains("scripted boom"));
            assert!(
                wait_until(WAIT, || h.gate.releases() == 1),
                "the permit was released"
            );
            assert_eq!(h.running(), 0);
            h.finish();
        });
    }

    #[test]
    fn m04_contexts_share_the_budget_fairly() {
        watchdog("m04", || {
            let ids = n_ids(10, "x");
            let h = Harness::new(&providers_for(&ids));
            let (path_y, key_y) = h.add_context(providers(&["y1"]));
            let y1 = "y1".to_string();
            let mut holds: HashMap<String, Arc<Hold>> = ids
                .iter()
                .map(|id| (id.clone(), h.runner.hold_for(id)))
                .collect();
            holds.insert(y1.clone(), h.runner.hold_for(&y1));

            // Context X: eight single flights occupy the whole budget.
            let mut tickets = Vec::new();
            for id in &ids[..8] {
                tickets.push(h.request(single(id)).expect("ticket"));
            }
            assert_eq!(h.counted.wait_active(8, WAIT), 8);
            // Context Y queues one flight while the budget is full ...
            let ticket_y = h
                .coordinator
                .request(&path_y, RequestScope::All, RefreshReason::Api)
                .expect("ticket");
            assert_eq!(h.flights(&key_y, "y1"), vec![(1, FlightState::Queued)]);
            // ... and only afterwards does X queue its ninth and tenth.
            for id in &ids[8..] {
                tickets.push(h.request(single(id)).expect("ticket"));
            }
            assert_eq!(h.flights(&h.key, &ids[8]), vec![(1, FlightState::Queued)]);
            assert_eq!(h.flights(&h.key, &ids[9]), vec![(1, FlightState::Queued)]);
            assert_eq!(h.gate.acquires(), 2, "each context takes its own ownership");

            // One permit frees: FIFO by queued_at gives it to Y before X's ninth.
            holds[&ids[0]].release();
            assert!(holds[&y1].wait_started(WAIT), "Y runs before X's ninth");
            assert_eq!(h.runner.calls_for(&ids[8]), 0);
            assert_eq!(h.runner.calls_for(&ids[9]), 0);
            assert_eq!(h.runner.active(), 8);
            assert_eq!(h.flights(&h.key, &ids[8]), vec![(1, FlightState::Queued)]);
            assert_eq!(h.flights(&key_y, "y1"), vec![(1, FlightState::Running)]);

            for hold in holds.values() {
                hold.release();
            }
            for ticket in tickets {
                let view = h.await_ok(&h.config_path, ticket);
                assert_eq!(round_in(&view, ticket).accepted, 1);
            }
            let view = h.await_ok(&path_y, ticket_y);
            assert_eq!(round_in(&view, ticket_y).accepted, 1);
            assert_eq!(view.context_id, context_id(&key_y));
            assert_eq!(h.runner.max_active(), 8);
            assert!(h.flights(&h.key, &ids[8]).is_empty());
            assert!(wait_until(WAIT, || h.gate.releases() == 2));
            h.finish();
        });
    }

    // ------------------------------------------------------------------
    // Ownership state machine
    // ------------------------------------------------------------------

    #[test]
    fn m16_ownership_is_released_only_after_the_round_and_reacquired_on_the_next_request() {
        watchdog("m16", || {
            let (h, gate) = Harness::gated(&providers(&["a"]));
            let hold = h.runner.hold_for("a");

            let first = h.request(RequestScope::All).expect("ticket");
            assert_eq!(gate.acquires(), 1, "the request asks for ownership");
            assert_eq!(gate.pending(), 1);
            assert!(
                h.runner.calls().is_empty(),
                "nothing runs before ownership is granted"
            );
            assert_eq!(h.flights(&h.key, "a"), vec![(1, FlightState::Queued)]);

            assert!(gate.grant_oldest());
            assert!(hold.wait_started(WAIT));
            assert_eq!(gate.releases(), 0, "ownership is held while the round runs");

            hold.release();
            let view = h.await_ok(&h.config_path, first);
            assert_eq!(round_in(&view, first).accepted, 1);
            assert!(
                gate.wait_releases(1, WAIT),
                "ownership is released only once the round finished"
            );
            assert_eq!(gate.acquires(), 1);

            let second = h.request(RequestScope::All).expect("ticket");
            assert_eq!(gate.acquires(), 2, "the next request acquires again");
            assert_eq!(h.runner.calls_for("a"), 1, "and waits for the grant");
            assert!(gate.grant_oldest());
            let view = h.await_ok(&h.config_path, second);
            assert_eq!(round_in(&view, second).accepted, 1);
            assert_eq!(h.runner.calls_for("a"), 2);
            assert!(gate.wait_releases(2, WAIT));
            h.finish();
        });
    }

    #[test]
    fn m20_a_failed_owner_acquisition_fails_every_waiter() {
        watchdog("m20-failed-acquisition", || {
            let (h, gate) = Harness::gated(&providers(&["a", "b"]));
            gate.fail_with("refresh lock is held by another process");

            let all = h.request(RequestScope::All).expect("ticket");
            let single = h.request(single("b")).expect("ticket");
            let first = h.await_ticket(&h.config_path, all);
            let second = h.await_ticket(&h.config_path, single);
            assert_eq!(
                first.error.as_deref(),
                Some("refresh lock is held by another process")
            );
            assert_eq!(second.error, first.error);
            assert!(h.runner.calls().is_empty());
            assert!(h.all_flights_empty(), "queued flights ended internal-error");
            let view = h.view();
            assert!(
                view.rounds.iter().all(|round| round.finished_at.is_some()),
                "every active round finished"
            );
            assert_eq!(gate.releases(), 0, "nothing was ever held");
            h.finish();
        });
    }

    #[test]
    fn m20_shutdown_cancels_queued_flights_and_releases_the_lock() {
        watchdog("m20-shutdown", || {
            let ids = n_ids(9, "i");
            let h = Harness::new(&providers_for(&ids));
            let holds: Vec<Arc<Hold>> = ids.iter().map(|id| h.runner.hold_for(id)).collect();
            let ticket = h.request(RequestScope::All).expect("ticket");
            assert_eq!(h.counted.wait_active(8, WAIT), 8);
            assert_eq!(h.queued_flights(&h.key), 1);

            let waiter = h.await_async(&h.config_path, ticket);
            assert!(blocked(&waiter));
            h.coordinator.shutdown();
            assert!(h.coordinator.is_shut_down());
            let finalized = waiter.recv_timeout(WAIT).expect("the waiter wakes");
            assert_eq!(
                finalized.error.as_deref(),
                Some("refresh canceled: application is shutting down")
            );
            assert!(round_in(&finalized.view, ticket).finished_at.is_some());
            assert_eq!(h.queued_flights(&h.key), 0, "the queued flight is canceled");
            assert_eq!(
                h.gate.releases(),
                0,
                "ownership outlives the running workers"
            );
            assert_eq!(
                h.request(RequestScope::All).unwrap_err(),
                "refresh canceled: application is shutting down"
            );

            for hold in &holds {
                hold.release();
            }
            assert!(wait_until(WAIT, || h.running() == 0 && h.all_flights_empty()));
            assert!(
                h.commits().is_empty(),
                "workers finishing after shutdown do not commit"
            );
            assert!(
                wait_until(WAIT, || h.gate.releases() == 1),
                "the lock is released"
            );
            assert_eq!(h.gate.acquires(), 1);
            h.finish();
        });
    }

    // ------------------------------------------------------------------
    // Config, credentials, urgent flush
    // ------------------------------------------------------------------

    #[test]
    fn credentials_changed_bumps_the_generation_and_supersedes_the_running_flight() {
        watchdog("credentials", || {
            let h = Harness::new(&providers(&["a", "b"]));
            let hold = h.runner.hold_for("a");
            let first = h.request(RequestScope::All).expect("ticket");
            assert!(hold.wait_started(WAIT));
            let view = h.view();
            let revision_before = view.revision;

            h.coordinator.credentials_changed(&h.config_path, "a");
            let view = h.view();
            assert_eq!(generation_of(&view, "a"), 2);
            assert_eq!(
                generation_of(&view, "b"),
                1,
                "other instances keep their generation"
            );
            assert!(view.revision > revision_before);
            assert_eq!(outcome_of(&view, "a"), Some(TerminalOutcome::Superseded));

            hold.release();
            let view = h.await_ok(&h.config_path, first);
            assert_eq!(round_in(&view, first).superseded, 1);
            let commit = h
                .commits()
                .into_iter()
                .find(|record| record.instance_id == "a")
                .expect("a's result was offered to the store");
            assert_eq!(commit.generation, 1);
            assert_eq!(
                commit.result,
                CommitResult::Rejected(RejectReason::Superseded)
            );

            let second = h.request(single("a")).expect("ticket");
            let view = h.await_ok(&h.config_path, second);
            assert_eq!(round_in(&view, second).accepted, 1);
            assert_eq!(generation_of(&view, "a"), 2);
            assert_eq!(h.runner.calls_for("a"), 2);
            h.finish();
        });
    }

    #[test]
    fn presentation_changes_reproject_without_a_new_generation_or_fetch() {
        watchdog("presentation", || {
            let h = Harness::new(&providers(&["a"]));
            let ticket = h.request(RequestScope::All).expect("ticket");
            h.await_ok(&h.config_path, ticket);
            assert!(
                wait_until(WAIT, || h.gate.releases() == 1),
                "the round and the release settled before the config changes"
            );
            let before = h.view();
            assert_eq!(before.snapshot.as_ref().unwrap().providers[0].name, "a");
            let flushes_before = h.writer.flushed_revisions().len();

            h.save(vec![with_name(provider("a", true), "Renamed A")]);
            h.coordinator.config_changed(&h.config_path);
            let after = h.view();
            assert_eq!(
                generation_of(&after, "a"),
                1,
                "a pure presentation change keeps the generation"
            );
            assert_eq!(
                after.config_presentation_revision,
                before.config_presentation_revision + 1
            );
            assert!(after.revision > before.revision);
            assert_eq!(
                after.snapshot.as_ref().unwrap().providers[0].name,
                "Renamed A"
            );
            assert_eq!(
                h.runner.calls_for("a"),
                1,
                "presentation changes do not fetch"
            );
            assert_eq!(
                h.writer.flushed_revisions().len(),
                flushes_before,
                "nothing was dropped, so nothing is flushed urgently"
            );
            h.finish();
        });
    }

    #[test]
    fn an_urgent_config_sync_is_flushed_before_the_view_is_published() {
        watchdog("urgent-flush", || {
            let h = Harness::new(&providers(&["a", "b"]));
            let ticket = h.request(RequestScope::All).expect("ticket");
            let view = h.await_ok(&h.config_path, ticket);
            assert_eq!(
                committed_instances(&h),
                BTreeSet::from(["a".to_string(), "b".to_string()])
            );
            // Ordinary commits are published without waiting for a flush.
            let published_before_flush = h
                .publisher
                .views()
                .iter()
                .filter(|published| published.revision > 0 && published.revision < view.revision)
                .map(|published| {
                    (
                        published.revision,
                        h.publisher.flushed_before_publish(published.revision),
                    )
                })
                .collect::<Vec<_>>();
            assert!(
                !published_before_flush.is_empty(),
                "commit views were published"
            );
            assert!(
                published_before_flush
                    .iter()
                    .all(|(revision, flushed)| *flushed < Some(*revision)),
                "commit views go out before any flush: {published_before_flush:?}"
            );
            assert!(
                wait_until(WAIT, || h.gate.releases() == 1),
                "the round and the release settled before the config changes"
            );
            let flushes_before = h.writer.flushed_revisions().len();

            // An identity-set change drops A's rows: the projection without
            // them must be on disk before the rowless view is published.
            h.save(vec![
                with_env_vars(provider("a", true), &[("TOKEN", "rotated")]),
                provider("b", true),
            ]);
            h.coordinator.config_changed(&h.config_path);
            let views = h.publisher.views();
            let rowless = views
                .iter()
                .rev()
                .find(|published| !row_ids(published).iter().any(|id| id == "a"))
                .expect("the rowless view was published");
            assert_eq!(generation_of(rowless, "a"), 2);
            assert_eq!(row_ids(rowless), vec!["b".to_string()]);
            let flushed = h
                .publisher
                .flushed_before_publish(rowless.revision)
                .expect("probed publish");
            assert!(
                flushed >= rowless.revision,
                "urgent flush (revision {flushed}) precedes the publish of revision {}",
                rowless.revision
            );
            assert!(
                h.writer.flushed_revisions().len() > flushes_before,
                "config_changed flushed synchronously"
            );
            assert!(h.writer.flushed_revisions().contains(&rowless.revision));
            h.finish();
        });
    }

    #[test]
    fn read_view_supersedes_queued_flights_of_bumped_instances() {
        watchdog("read-view-bump", || {
            // Two contexts: X holds the whole budget, so Y's flight stays queued.
            let ids = n_ids(8, "x");
            let h = Harness::new(&providers_for(&ids));
            let holds: Vec<Arc<Hold>> = ids.iter().map(|id| h.runner.hold_for(id)).collect();
            let ticket_x = h.request(RequestScope::All).expect("ticket");
            assert_eq!(h.counted.wait_active(8, WAIT), 8);
            let (path_y, key_y) = h.add_context(providers(&["y"]));
            let ticket_y = h.request_at(&path_y, single("y")).expect("ticket");
            assert_eq!(h.flights(&key_y, "y"), vec![(1, FlightState::Queued)]);
            // Y owns its lock already (immediate gate); the flight only waits for a permit.
            let view_y = h.coordinator.read_view(&path_y).expect("view");
            assert_eq!(view_y.rounds.len(), 1);

            // The config on disk changes Y's identity: the next read (which
            // never touches the gate or the runner) must supersede the queued flight.
            let path = path_y.clone();
            save_config_to_path(
                &path,
                &test_config(vec![with_env_vars(
                    provider("y", true),
                    &[("TOKEN", "new")],
                )]),
            )
            .expect("save config");
            let view_y = h.coordinator.read_view(&path_y).expect("view");
            assert!(
                h.flights(&key_y, "y").is_empty(),
                "the stale queued flight never runs"
            );
            assert_eq!(h.runner.calls_for("y"), 0);
            let round = view_y
                .rounds
                .iter()
                .find(|round| round.refresh_id == ticket_y.refresh_id)
                .expect("round");
            assert_eq!((round.terminal, round.superseded), (1, 1));
            assert!(round.finished_at.is_some());
            let finalized = h.await_ticket(&path_y, ticket_y);
            assert!(finalized.error.is_none());
            assert_eq!(h.gate.acquires(), 2, "read_view never touches the gate");

            for hold in &holds {
                hold.release();
            }
            h.await_ok(&h.config_path, ticket_x);
            h.finish();
        });
    }

    #[test]
    fn the_real_snapshot_store_composes_with_the_coordinator() {
        watchdog("real-store", || {
            let ids = ["a", "b", "c", "d"];
            let rest = providers(&["b", "c", "d"]);
            let h = Harness::with_real_store(
                &providers(&ids),
                baseline(&ids, 20.0, "2026-01-01T00:00:00Z"),
            );
            h.clock.set_now("2026-06-01T12:00:00Z");
            let hold_a = h.runner.hold_for("a");
            let hold_b = h.runner.hold_for("b");
            let ticket = h.request(RequestScope::All).expect("ticket");
            assert!(hold_a.wait_started(WAIT) && hold_b.wait_started(WAIT));
            let view = h
                .publisher
                .wait_for_view(WAIT, |view| {
                    outcome_of(view, "c") == Some(TerminalOutcome::Accepted)
                        && outcome_of(view, "d") == Some(TerminalOutcome::Accepted)
                })
                .expect("C and D are accepted on the real store while A and B run");
            assert_eq!(phase_of(&view, "a"), InstancePhase::Running);
            assert_eq!(refreshed_at(&view), "2026-01-01T00:00:00Z");
            assert_eq!(row_percent(&view, "c"), Some(50.0));
            assert_eq!(row_percent(&view, "a"), Some(20.0));
            assert_eq!(
                view.instances
                    .iter()
                    .map(|instance| instance.instance_id.clone())
                    .collect::<Vec<_>>(),
                ids
            );

            hold_a.release();
            hold_b.release();
            let view = h.await_ok(&h.config_path, ticket);
            let round = round_in(&view, ticket);
            assert_eq!((round.terminal, round.accepted), (4, 4));
            assert_eq!(refreshed_at(&view), "2026-06-01T12:00:00Z");
            for id in ids {
                let instance = view
                    .instances
                    .iter()
                    .find(|instance| instance.instance_id == id)
                    .unwrap();
                assert_eq!(instance.phase, InstancePhase::Idle, "{id}");
                assert_eq!(instance.outcome, Some(TerminalOutcome::Accepted), "{id}");
                assert!(
                    instance.flight_id.is_some() && instance.last_success_at.is_some(),
                    "{id}"
                );
                assert_eq!(instance.row_ids, vec![id.to_string()], "{id}");
            }

            // Identity change: the real store reports it urgent and the
            // rowless projection is flushed before the view goes out.
            assert!(wait_until(WAIT, || h.gate.releases() == 1));
            let flushes_before = h.writer.flushed_revisions().len();
            let mut next = vec![with_env_vars(provider("a", true), &[("TOKEN", "rotated")])];
            next.extend(rest.iter().cloned());
            h.save(next);
            h.coordinator.config_changed(&h.config_path);
            let views = h.publisher.views();
            let rowless = views
                .iter()
                .rev()
                .find(|published| row_ids(published).iter().all(|id| id != "a"))
                .expect("the rowless view was published");
            assert_eq!(generation_of(rowless, "a"), 2);
            assert_eq!(outcome_of(rowless, "a"), Some(TerminalOutcome::Superseded));
            assert_eq!(
                row_ids(rowless),
                vec!["b".to_string(), "c".to_string(), "d".to_string()]
            );
            let flushed = h
                .publisher
                .flushed_before_publish(rowless.revision)
                .unwrap();
            assert!(
                flushed >= rowless.revision,
                "urgent flush {flushed} before revision {}",
                rowless.revision
            );
            assert!(h.writer.flushed_revisions().len() > flushes_before);

            // A worker failure is committed as internal-error by the real store.
            h.runner
                .fail_with("c", RunFailure::Panic("boom".to_string()));
            let ticket = h.request(single("c")).expect("ticket");
            let view = h.await_ok(&h.config_path, ticket);
            let c = view
                .instances
                .iter()
                .find(|instance| instance.instance_id == "c")
                .unwrap();
            assert_eq!(c.outcome, Some(TerminalOutcome::InternalError));
            assert!(
                c.stale && c.row_ids == vec!["c".to_string()],
                "history kept as stale"
            );
            assert_eq!(c.phase, InstancePhase::Idle);
            h.finish();
        });
    }

    // ------------------------------------------------------------------
    // Disk baseline
    // ------------------------------------------------------------------

    #[test]
    fn read_view_adopts_the_legacy_disk_cache_without_fetching() {
        watchdog("disk-baseline", || {
            let ids = ["a", "b"];
            let h = Harness::with_baseline(
                &providers(&ids),
                baseline(&ids, 20.0, "2026-01-01T00:00:00Z"),
            );
            let view = h.view();
            let snapshot = view.snapshot.as_ref().expect("legacy rows adopted");
            assert_eq!(refreshed_at(&view), "2026-01-01T00:00:00Z");
            assert_eq!(row_ids(&view), vec!["a".to_string(), "b".to_string()]);
            assert_eq!(row_percent(&view, "a"), Some(20.0));
            assert_eq!(
                snapshot.providers[0].name, "a",
                "projected with the current config"
            );
            assert!(h.runner.calls().is_empty(), "no fetch for a read");
            assert_eq!(h.gate.acquires(), 0, "no ownership for a read");
            assert_eq!(h.legacy_loads(), 1);
            assert_eq!(view.rounds, Vec::<RefreshRound>::new());
            assert_eq!(view.context_id, context_id(&h.key));

            // A later request builds on the baseline instead of re-reading it.
            let ticket = h.request(RequestScope::All).expect("ticket");
            let view = h.await_ok(&h.config_path, ticket);
            assert_eq!(row_percent(&view, "a"), Some(50.0));
            assert_eq!(h.legacy_loads(), 1);
            assert_eq!(h.disk.reads(), 1);
            h.finish();
        });
    }

    #[test]
    fn ownership_acquisition_reloads_a_changed_disk_baseline() {
        watchdog("disk-reload", || {
            let ids = ["a"];
            let h = Harness::with_baseline(
                &providers(&ids),
                baseline(&ids, 20.0, "2026-01-01T00:00:00Z"),
            );
            let first = h.request(RequestScope::All).expect("ticket");
            h.await_ok(&h.config_path, first);
            assert_eq!(
                h.legacy_loads(),
                1,
                "an unchanged disk baseline is not reloaded"
            );
            assert!(wait_until(WAIT, || h.gate.releases() == 1));

            // Another process rewrote the cache while the lock was free.
            h.disk
                .set(baseline(&ids, 77.0, "2026-01-02T00:00:00Z"), Some((11, 2)));
            let hold = h.runner.hold_for("a");
            let second = h.request(RequestScope::All).expect("ticket");
            let view = h
                .publisher
                .wait_for_view(WAIT, |view| row_percent(view, "a") == Some(77.0))
                .expect("the changed disk baseline is reloaded on acquisition");
            assert_eq!(refreshed_at(&view), "2026-01-02T00:00:00Z");
            assert!(hold.wait_started(WAIT));
            assert_eq!(h.legacy_loads(), 2);
            assert_eq!(h.gate.acquires(), 2);
            hold.release();
            let view = h.await_ok(&h.config_path, second);
            assert_eq!(row_percent(&view, "a"), Some(50.0), "the fresh run wins");

            // The release after our own write recorded the new stamp: the next
            // acquisition does not mistake our file for a foreign baseline.
            assert!(wait_until(WAIT, || h.gate.releases() == 2));
            let third = h.request(RequestScope::All).expect("ticket");
            h.await_ok(&h.config_path, third);
            assert_eq!(h.legacy_loads(), 2, "our own write is not reloaded");
            h.finish();
        });
    }

    // ------------------------------------------------------------------
    // Tickets
    // ------------------------------------------------------------------

    #[test]
    fn request_keeps_the_legacy_error_text_for_a_missing_provider() {
        watchdog("missing-provider", || {
            let h = Harness::new(&providers(&["a"]));
            let legacy = crate::quota::refresh_provider_from_config_path(&h.config_path, "nope")
                .unwrap_err();
            assert_eq!(
                h.request(single("nope")).unwrap_err(),
                legacy,
                "the invalid-id error text is unchanged"
            );
            assert_eq!(
                h.request(single("nope")).unwrap_err(),
                "Provider nope was not found"
            );
            assert!(
                h.runner.calls().is_empty(),
                "the failed request schedules nothing"
            );
            assert!(h.publisher.views().is_empty(), "and publishes nothing");
            assert_eq!(h.gate.acquires(), 0);

            let ticket = h.request(RequestScope::All).expect("ticket");
            let view = h.await_ok(&h.config_path, ticket);
            assert_eq!(round_in(&view, ticket).accepted, 1);
            h.finish();
        });
    }

    #[test]
    fn await_ticket_times_out_and_can_be_awaited_again() {
        watchdog("timeout", || {
            let ids = ["a"];
            let h = Harness::with_baseline(
                &providers(&ids),
                baseline(&ids, 20.0, "2026-01-01T00:00:00Z"),
            );
            h.clock.set_now("2026-06-01T12:00:00Z");
            let hold = h.runner.hold_for("a");
            let ticket = h.request(RequestScope::All).expect("ticket");
            assert!(hold.wait_started(WAIT));

            let timed_out = h.coordinator.await_ticket(
                &h.config_path,
                ticket,
                Some(Duration::from_millis(200)),
            );
            assert_eq!(timed_out.error.as_deref(), Some("refresh timed out"));
            assert!(round_in(&timed_out.view, ticket).finished_at.is_none());
            assert_eq!(
                row_percent(&timed_out.view, "a"),
                Some(20.0),
                "the cached snapshot is still served"
            );
            assert_eq!(
                timed_out.snapshot.map(|snapshot| snapshot.refreshed_at),
                Some("2026-01-01T00:00:00Z".to_string())
            );
            assert_eq!(
                h.gate.releases(),
                0,
                "the round is still active: ownership is kept"
            );

            hold.release();
            let done = h.await_ticket(&h.config_path, ticket);
            assert!(done.error.is_none());
            assert!(round_in(&done.view, ticket).finished_at.is_some());
            assert_eq!(
                done.snapshot.map(|snapshot| snapshot.refreshed_at),
                Some("2026-06-01T12:00:00Z".to_string()),
                "refreshedAt moved when the round finished"
            );
            h.finish();
        });
    }

    #[test]
    fn finished_rounds_are_bounded_to_sixteen_per_context() {
        watchdog("bounded-rounds", || {
            let h = Harness::new(&providers(&["a"]));
            let mut tickets = Vec::new();
            for _ in 0..20 {
                // The background timer's shape: a scheduled all-round.
                let ticket = h
                    .request_with(RequestScope::All, RefreshReason::Scheduled)
                    .expect("ticket");
                assert_eq!(h.round_reason(ticket), RefreshReason::Scheduled);
                h.await_ok(&h.config_path, ticket);
                tickets.push(ticket);
            }
            assert!(h.round_count() <= 16, "{} rounds kept", h.round_count());
            assert_eq!(h.view().rounds.len(), h.round_count());
            // The oldest finished tickets were pruned; awaiting them still returns.
            let oldest = h.await_ticket(&h.config_path, tickets[0]);
            assert!(oldest.error.is_none());
            assert!(
                !h.view()
                    .rounds
                    .iter()
                    .any(|round| round.refresh_id == tickets[0].refresh_id),
                "the oldest finished round is gone"
            );
            let newest = h.view().rounds.last().cloned().expect("newest round kept");
            assert_eq!(newest.refresh_id, tickets[19].refresh_id);
            h.finish();
        });
    }

    #[test]
    fn set_phase_follows_queued_running_idle_with_the_flight_id() {
        watchdog("phases", || {
            let h = Harness::new(&providers(&["a", "b"]));
            let hold_b = h.runner.hold_for("b");
            let ticket = h.request(RequestScope::All).expect("ticket");
            assert!(hold_b.wait_started(WAIT));
            // A ran and committed while B is held.
            h.publisher
                .wait_for_view(WAIT, |view| {
                    outcome_of(view, "a") == Some(TerminalOutcome::Accepted)
                })
                .expect("A committed while B is held");
            // The coordinator pushes queued and running with the flight id;
            // the store's own commit sets idle (fixture 02-c-first).
            assert_eq!(
                h.phases_for("a"),
                vec![
                    (InstancePhase::Queued, Some(1)),
                    (InstancePhase::Running, Some(1)),
                ]
            );
            assert_eq!(
                h.phases_for("b"),
                vec![
                    (InstancePhase::Queued, Some(2)),
                    (InstancePhase::Running, Some(2)),
                ]
            );
            let view = h.view();
            let a = view
                .instances
                .iter()
                .find(|instance| instance.instance_id == "a")
                .unwrap();
            assert_eq!((a.phase, a.flight_id), (InstancePhase::Idle, Some(1)));
            let b = view
                .instances
                .iter()
                .find(|instance| instance.instance_id == "b")
                .unwrap();
            assert_eq!((b.phase, b.flight_id), (InstancePhase::Running, Some(2)));
            assert_eq!(h.round_reason(ticket), RefreshReason::Manual);
            hold_b.release();
            h.await_ok(&h.config_path, ticket);
            assert_eq!(
                h.phases_for("b").len(),
                2,
                "a committed flight needs no idle push"
            );
            assert_eq!(phase_of(&h.view(), "b"), InstancePhase::Idle);
            h.finish();
        });
    }

    #[test]
    fn a_rejected_commit_resets_the_phase_to_idle_when_no_newer_flight_exists() {
        watchdog("phase-reset", || {
            let h = Harness::new(&providers(&["a"]));
            let hold = h.runner.hold_for("a");
            let ticket = h.request(RequestScope::All).expect("ticket");
            assert!(hold.wait_started(WAIT));
            // Disable A while it runs: the commit is rejected as disabled.
            h.save(vec![provider("a", false)]);
            h.coordinator.config_changed(&h.config_path);
            hold.release();
            h.await_ok(&h.config_path, ticket);
            assert_eq!(
                commits_last(&h),
                CommitResult::Rejected(RejectReason::Disabled)
            );
            assert_eq!(
                h.phases_for("a").last(),
                Some(&(InstancePhase::Idle, Some(1)))
            );
            h.finish();
        });
    }

    fn commits_last(h: &Harness) -> CommitResult {
        h.commits()
            .last()
            .expect("a commit was attempted")
            .result
            .clone()
    }

    // ------------------------------------------------------------------
    // Stress
    // ------------------------------------------------------------------

    fn shuffle<T>(items: &mut [T], rng: &mut StdRng) {
        for index in (1..items.len()).rev() {
            let swap = rng.random_range(0..=index);
            items.swap(index, swap);
        }
    }

    #[test]
    fn m18_stress_24_instances_50_rounds_stay_bounded_and_terminal() {
        watchdog("m18", || {
            let ids = n_ids(24, "s");
            let mut providers = providers_for(&ids);
            let h = Harness::new(&providers);
            let mut rng = StdRng::seed_from_u64(0x5EED_1010);
            let delays = Arc::new(Mutex::new(StdRng::seed_from_u64(0xD3_1A7)));
            h.runner.set_script(move |task| {
                // Simulated network latency only; never used for ordering.
                let millis = delays
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .random_range(0..6u64);
                thread::sleep(Duration::from_millis(millis));
                vec![ok_row(&task.instance_id)]
            });

            for round in 0..50 {
                if round % 6 == 5 {
                    let index = rng.random_range(0..ids.len());
                    h.runner.fail_instance(&ids[index]);
                }
                if round % 4 == 3 {
                    shuffle(&mut providers, &mut rng);
                    h.save(providers.clone());
                    h.coordinator.config_changed(&h.config_path);
                }
                let ticket = h.request(RequestScope::All).expect("ticket");
                let finalized = h
                    .coordinator
                    .await_ticket(&h.config_path, ticket, Some(WAIT));
                assert!(
                    finalized.error.is_none(),
                    "round {round}: {:?}",
                    finalized.error
                );
                let round_state = round_in(&finalized.view, ticket);
                assert_eq!(
                    (round_state.total, round_state.terminal),
                    (24, 24),
                    "round {round}"
                );
                assert!(round_state.finished_at.is_some());
                assert!(h.runner.max_active() <= 8, "round {round}");
            }

            assert!(wait_until(WAIT, || h.running() == 0 && h.all_flights_empty()));
            assert_eq!(h.runner.overlapping(), 0);
            assert!(h.round_count() <= 16, "{} rounds kept", h.round_count());
            assert!(
                wait_until(WAIT, || h.gate.acquires() == h.gate.releases()),
                "acquires {} == releases {}",
                h.gate.acquires(),
                h.gate.releases()
            );
            assert!(h.gate.acquires() >= 2);
            let commits = h.commits();
            assert_eq!(commits.len(), 24 * 50, "one commit per instance per round");
            assert!(
                commits
                    .iter()
                    .all(|record| matches!(record.result, CommitResult::Committed(_))),
                "every ticket ends terminal through a commit"
            );
            let final_view = h.view();
            assert_eq!(final_view.rounds.len(), h.round_count());
            for instance in &final_view.instances {
                assert!(instance.outcome.is_some(), "{}", instance.instance_id);
                assert_eq!(
                    instance.phase,
                    InstancePhase::Idle,
                    "{}",
                    instance.instance_id
                );
            }
            h.finish();
        });
    }
}
