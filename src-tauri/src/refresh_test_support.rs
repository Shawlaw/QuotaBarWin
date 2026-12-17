//! Hermetic fakes for the refresh pipeline seams (`refresh_seams`) and the
//! config builders shared by the coordinator and store tests. Compiled only in
//! test builds (`#[cfg(test)] mod refresh_test_support;` in `lib.rs`).
//!
//! Synchronization is condvar-based and bounded by timeouts: the fakes never
//! sleep to coordinate, and a test that forgets to release a hold still
//! terminates (the runner gives up after 30 s and a wait reports `false`).

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

use crate::config::{
    save_config_to_path, AppConfig, AppLanguage, ProviderConfig, RemoteProviderRegistrySettings,
};
use crate::quota::{AppSnapshot, ProviderSnapshot, QuotaWindow};
use crate::refresh_seams::{
    EventSink, InstanceRunner, InstanceTask, OwnershipGate, RefreshClock, RunFailure,
    SnapshotWriter, Transition,
};

/// How long the fake runner waits on a hold before giving up.
const RUN_HOLD_TIMEOUT: Duration = Duration::from_secs(30);
/// Mirrors the private `config::CONFIG_FILE_NAME`.
const CONFIG_FILE_NAME: &str = "config.quotaBarWin.json";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Blocks until `ready(&value)` holds or `timeout` elapses. Returns whether the
/// condition was met. Every wait is bounded; nothing sleeps to synchronize.
fn wait_until<T>(
    value: &Mutex<T>,
    changed: &Condvar,
    timeout: Duration,
    ready: impl Fn(&T) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    let mut guard = lock(value);
    while !ready(&guard) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let (next, _) = changed
            .wait_timeout(guard, remaining)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard = next;
    }
    true
}

/// Pauses fake runs at a well-defined point so a test can observe in-flight
/// state. Arrivals are counted, so a test can wait for the n-th run of an
/// instance to reach the hold (for example to prove two runs overlap). A
/// release before a run arrives is honoured too.
#[derive(Debug, Default)]
pub struct Hold {
    starts: Mutex<usize>,
    starts_changed: Condvar,
    released: Mutex<bool>,
    released_changed: Condvar,
}

impl Hold {
    pub fn new() -> Self {
        Self::default()
    }

    /// Called by the fake runner once a run of this instance has started.
    pub fn mark_started(&self) {
        *lock(&self.starts) += 1;
        self.starts_changed.notify_all();
    }

    /// How many runs have reached this hold so far.
    pub fn started(&self) -> usize {
        *lock(&self.starts)
    }

    /// Blocks until the fake runner for this instance has started.
    pub fn wait_started(&self, timeout: Duration) -> bool {
        self.wait_starts(1, timeout)
    }

    /// Blocks until at least `minimum` runs of this instance have reached the
    /// hold (each run is announced after it is counted as active).
    pub fn wait_starts(&self, minimum: usize, timeout: Duration) -> bool {
        wait_until(&self.starts, &self.starts_changed, timeout, |starts| {
            *starts >= minimum
        })
    }

    pub fn release(&self) {
        *lock(&self.released) = true;
        self.released_changed.notify_all();
    }

    pub fn released(&self) -> bool {
        *lock(&self.released)
    }

    fn wait_released(&self, timeout: Duration) -> bool {
        wait_until(
            &self.released,
            &self.released_changed,
            timeout,
            |released| *released,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallEvent {
    Started,
    Finished,
}

/// One fake run boundary. `Started` is recorded before the run waits on its
/// hold and `Finished` after, so a held run is visibly in flight.
#[derive(Debug, Clone)]
pub struct Call {
    pub instance_id: String,
    pub event: CallEvent,
    pub at: Instant,
    pub generation: u64,
    pub flight_id: u64,
}

/// Counts an in-flight run and forgets it on drop, even if a script panics.
struct ActiveRun<'a> {
    runner: &'a FakeRunner,
    instance_id: String,
}

impl<'a> ActiveRun<'a> {
    fn begin(runner: &'a FakeRunner, instance_id: &str) -> Self {
        let active = runner.active.fetch_add(1, Ordering::SeqCst) + 1;
        runner.max_active.fetch_max(active, Ordering::SeqCst);
        let mut running = lock(&runner.running_instances);
        let first = running.insert(instance_id.to_string());
        drop(running);
        if !first {
            runner.overlapping.fetch_add(1, Ordering::SeqCst);
        }
        Self {
            runner,
            instance_id: instance_id.to_string(),
        }
    }
}

impl Drop for ActiveRun<'_> {
    fn drop(&mut self) {
        lock(&self.runner.running_instances).remove(&self.instance_id);
        self.runner.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `InstanceRunner` fake. Every run records `Started`/`Finished`, counts
/// concurrency, optionally blocks on a per-instance [`Hold`] and then returns
/// a scripted or default output group.
pub struct FakeRunner {
    holds: Mutex<HashMap<String, Arc<Hold>>>,
    script: Mutex<Option<Box<dyn Fn(&InstanceTask) -> Vec<ProviderSnapshot> + Send>>>,
    log: Mutex<Vec<Call>>,
    active: AtomicUsize,
    max_active: AtomicUsize,
    overlapping: AtomicUsize,
    calls: Mutex<HashMap<String, usize>>,
    fail_instances: Mutex<HashSet<String>>,
    failures: Mutex<HashMap<String, RunFailure>>,
    running_instances: Mutex<HashSet<String>>,
}

impl Default for FakeRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeRunner {
    pub fn new() -> Self {
        Self {
            holds: Mutex::new(HashMap::new()),
            script: Mutex::new(None),
            log: Mutex::new(Vec::new()),
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
            overlapping: AtomicUsize::new(0),
            calls: Mutex::new(HashMap::new()),
            fail_instances: Mutex::new(HashSet::new()),
            failures: Mutex::new(HashMap::new()),
            running_instances: Mutex::new(HashSet::new()),
        }
    }

    /// Returns the hold for `instance_id`, creating it on first use. Runs of
    /// that instance block on it until [`Hold::release`] is called.
    pub fn hold_for(&self, instance_id: &str) -> Arc<Hold> {
        lock(&self.holds)
            .entry(instance_id.to_string())
            .or_insert_with(|| Arc::new(Hold::new()))
            .clone()
    }

    pub fn with_hold(&self, instance_id: &str, action: impl FnOnce(&Hold)) {
        action(&self.hold_for(instance_id));
    }

    /// Replaces the default output for every instance.
    pub fn set_script(
        &self,
        script: impl Fn(&InstanceTask) -> Vec<ProviderSnapshot> + Send + 'static,
    ) {
        *lock(&self.script) = Some(Box::new(script));
    }

    /// Makes runs of `instance_id` succeed with a single `"error"` row
    /// (`error: "fake failure"`), like a failed Provider.
    pub fn fail_instance(&self, instance_id: &str) {
        lock(&self.fail_instances).insert(instance_id.to_string());
    }

    /// Makes runs of `instance_id` fail without an output group.
    pub fn fail_with(&self, instance_id: &str, failure: RunFailure) {
        lock(&self.failures).insert(instance_id.to_string(), failure);
    }

    pub fn calls_for(&self, instance_id: &str) -> usize {
        lock(&self.calls).get(instance_id).copied().unwrap_or(0)
    }

    pub fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    pub fn max_active(&self) -> usize {
        self.max_active.load(Ordering::SeqCst)
    }

    /// How many runs found the same instance already running.
    pub fn overlapping(&self) -> usize {
        self.overlapping.load(Ordering::SeqCst)
    }

    /// The run boundaries so far, in recording order.
    pub fn calls(&self) -> Vec<Call> {
        lock(&self.log).clone()
    }

    pub fn events_for(&self, instance_id: &str) -> Vec<CallEvent> {
        lock(&self.log)
            .iter()
            .filter(|call| call.instance_id == instance_id)
            .map(|call| call.event)
            .collect()
    }

    fn record(&self, task: &InstanceTask, event: CallEvent) {
        lock(&self.log).push(Call {
            instance_id: task.instance_id.clone(),
            event,
            at: Instant::now(),
            generation: task.generation,
            flight_id: task.flight_id,
        });
    }

    fn output_for(&self, task: &InstanceTask) -> Result<Vec<ProviderSnapshot>, RunFailure> {
        if let Some(failure) = lock(&self.failures).get(&task.instance_id).cloned() {
            return Err(failure);
        }
        if lock(&self.fail_instances).contains(&task.instance_id) {
            return Ok(vec![error_row(&task.instance_id)]);
        }
        let script = lock(&self.script);
        if let Some(script) = script.as_ref() {
            return Ok(script(task));
        }
        Ok(vec![ok_row(&task.instance_id)])
    }
}

/// The default accepted row: one `weekly` window at 50 %.
pub fn ok_row(instance_id: &str) -> ProviderSnapshot {
    ProviderSnapshot {
        id: instance_id.to_string(),
        name: format!("Fake {instance_id}"),
        status: "ok".to_string(),
        source: "remote".to_string(),
        updated_at: Some("2026-01-01T00:00:00Z".to_string()),
        windows: vec![QuotaWindow {
            id: "weekly".to_string(),
            label: "Weekly".to_string(),
            remaining: None,
            used: None,
            limit: None,
            unit: None,
            used_percent: Some(50.0),
            remaining_percent: Some(50.0),
            warning_remaining: None,
            reset_at: None,
            reset_text: None,
            confidence: "exact".to_string(),
        }],
        error: None,
        diagnostics: None,
        metadata: None,
    }
}

fn error_row(instance_id: &str) -> ProviderSnapshot {
    ProviderSnapshot {
        id: instance_id.to_string(),
        name: format!("Fake {instance_id}"),
        status: "error".to_string(),
        source: "remote".to_string(),
        updated_at: None,
        windows: Vec::new(),
        error: Some("fake failure".to_string()),
        diagnostics: None,
        metadata: None,
    }
}

impl InstanceRunner for FakeRunner {
    fn run(&self, task: &InstanceTask) -> Result<Vec<ProviderSnapshot>, RunFailure> {
        let _run = ActiveRun::begin(self, &task.instance_id);
        *lock(&self.calls)
            .entry(task.instance_id.clone())
            .or_insert(0) += 1;
        self.record(task, CallEvent::Started);

        let hold = lock(&self.holds).get(&task.instance_id).cloned();
        if let Some(hold) = hold {
            hold.mark_started();
            // Bounded so a test that never releases still terminates.
            let _ = hold.wait_released(RUN_HOLD_TIMEOUT);
        }

        self.record(task, CallEvent::Finished);
        self.output_for(task)
    }
}

/// `SnapshotWriter` fake: enqueued values stay in memory and are marked
/// persisted by `flush`. `flushed` records the `min_revision` of every flush
/// call in order, including failed attempts.
#[derive(Default)]
pub struct MemoryWriter {
    enqueued: Mutex<HashMap<String, Vec<(u64, AppSnapshot)>>>,
    persisted: Mutex<HashMap<String, u64>>,
    fail_next: AtomicBool,
    pub flushed: Mutex<Vec<u64>>,
}

impl MemoryWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes the next `flush` fail once with `injected disk failure`.
    pub fn fail_next_flush(&self) {
        self.fail_next.store(true, Ordering::SeqCst);
    }

    pub fn enqueued_revisions(&self, context_key: &str) -> Vec<u64> {
        lock(&self.enqueued)
            .get(context_key)
            .map(|entries| entries.iter().map(|(revision, _)| *revision).collect())
            .unwrap_or_default()
    }

    pub fn flushed_revisions(&self) -> Vec<u64> {
        lock(&self.flushed).clone()
    }
}

impl SnapshotWriter for MemoryWriter {
    fn enqueue(&self, context_key: &str, revision: u64, snapshot: AppSnapshot) {
        lock(&self.enqueued)
            .entry(context_key.to_string())
            .or_default()
            .push((revision, snapshot));
    }

    fn flush(&self, context_key: &str, min_revision: u64) -> Result<(), String> {
        lock(&self.flushed).push(min_revision);
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err("injected disk failure".to_string());
        }
        let newest = lock(&self.enqueued).get(context_key).and_then(|entries| {
            entries
                .iter()
                .map(|(revision, _)| *revision)
                .filter(|revision| *revision <= min_revision)
                .max()
        });
        if let Some(revision) = newest {
            let mut persisted = lock(&self.persisted);
            let next = persisted
                .get(context_key)
                .copied()
                .unwrap_or(0)
                .max(revision);
            persisted.insert(context_key.to_string(), next);
        }
        Ok(())
    }

    fn last_persisted_revision(&self, context_key: &str) -> Option<u64> {
        lock(&self.persisted).get(context_key).copied()
    }
}

/// `EventSink` fake keeping every transition in recording order.
#[derive(Default)]
pub struct MemoryEventSink {
    transitions: Mutex<Vec<Transition>>,
}

impl MemoryEventSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn transitions(&self) -> Vec<Transition> {
        lock(&self.transitions).clone()
    }
}

impl EventSink for MemoryEventSink {
    fn record(&self, transition: &Transition) {
        lock(&self.transitions).push(transition.clone());
    }
}

/// `OwnershipGate` fake that grants ownership synchronously inside `acquire`.
/// The synchronous callback also proves the coordinator calls `acquire`
/// without holding a lock the callback needs (std locks are not re-entrant).
#[derive(Default)]
pub struct ImmediateOwnership {
    pub acquires: AtomicUsize,
    pub releases: AtomicUsize,
}

impl ImmediateOwnership {
    pub fn new() -> Self {
        Self::default()
    }
}

impl OwnershipGate for ImmediateOwnership {
    fn acquire(
        &self,
        _context_key: &str,
        _config_path: &Path,
        on_acquired: Box<dyn FnOnce(Result<(), String>) + Send>,
    ) {
        self.acquires.fetch_add(1, Ordering::SeqCst);
        on_acquired(Ok(()));
    }

    fn release(&self, _context_key: &str) {
        self.releases.fetch_add(1, Ordering::SeqCst);
    }
}

/// `RefreshClock` fake with a settable wall-clock stamp and a real monotonic
/// clock.
pub struct TestClock {
    now: Mutex<String>,
}

impl Default for TestClock {
    fn default() -> Self {
        Self::new()
    }
}

impl TestClock {
    pub fn new() -> Self {
        Self {
            now: Mutex::new("2026-01-01T00:00:00Z".to_string()),
        }
    }

    pub fn set_now(&self, now: &str) {
        *lock(&self.now) = now.to_string();
    }
}

impl RefreshClock for TestClock {
    fn now_rfc3339(&self) -> String {
        lock(&self.now).clone()
    }

    fn monotonic(&self) -> Instant {
        Instant::now()
    }
}

// ---------------------------------------------------------------------------
// Config builders (copied from `quota.rs` tests, which keep their own copies).
// ---------------------------------------------------------------------------

pub fn test_config(providers: Vec<ProviderConfig>) -> AppConfig {
    AppConfig {
        schema_version: crate::config::CURRENT_CONFIG_SCHEMA_VERSION,
        refresh_interval_seconds: 300,
        display_mode: "remaining".to_string(),
        low_quota_warning_threshold: 20.0,
        launch_at_startup: false,
        log_level: "info".to_string(),
        log_max_bytes: crate::config::DEFAULT_LOG_MAX_BYTES,
        log_quota_data: false,
        language: AppLanguage::System,
        theme: crate::config::AppTheme::System,
        network_proxy: None,
        tray_popup_position: None,
        tray_popup_size: None,
        app_update: crate::config::AppUpdateSettings { auto_check: true },
        local_api: crate::config::LocalApiSettings::default(),
        notifications: crate::config::default_notification_settings(),
        secrets_storage: crate::config::SecretStorageMode::Encrypted,
        secrets_encryption_prompt_pending: false,
        remote_provider_registry: RemoteProviderRegistrySettings::default(),
        providers,
    }
}

/// A `node` Provider whose cached `provider.cjs` prints one `weekly` window at
/// `used_percent`, with its cache beside `temp` (the active config directory).
pub fn remote_provider(
    temp: &tempfile::TempDir,
    id: &str,
    name: &str,
    enabled: bool,
    used_percent: f64,
) -> ProviderConfig {
    let provider_dir =
        crate::remote_provider_commands::remote_provider_dir_for_config_dir(temp.path(), id);
    std::fs::create_dir_all(&provider_dir).expect("create provider dir");
    std::fs::write(
        provider_dir.join("provider.json"),
        serde_json::json!({
            "schemaVersion": 1,
            "id": id,
            "displayName": name,
            "version": "1.0.0",
            "runtime": "node",
            "entry": "provider.cjs",
            "requiredEnvVars": [],
            "output": "provider-snapshot-v1"
        })
        .to_string(),
    )
    .expect("write manifest");
    std::fs::write(
        provider_dir.join("provider.cjs"),
        format!(
            r#"console.log(JSON.stringify({{id:{id:?},name:{name:?},status:"ok",updatedAt:null,windows:[{{id:"weekly",label:"Weekly",usedPercent:{used_percent},confidence:"exact"}}]}}));"#
        ),
    )
    .expect("write source");

    remote_provider_with_dir(id, name, enabled, Some(provider_dir))
}

/// A Provider with no cache beside `temp` and a manifest URL that fails
/// locally without network, so refresh self-heal stays hermetic.
pub fn broken_remote_provider(temp: &tempfile::TempDir, id: &str, name: &str) -> ProviderConfig {
    let canonical =
        crate::remote_provider_commands::remote_provider_dir_for_config_dir(temp.path(), id);
    let _ = std::fs::remove_dir_all(canonical);
    let mut provider = remote_provider_with_dir(id, name, true, None);
    let ProviderConfig::Remote {
        version,
        manifest_url,
        source_url,
        ..
    } = &mut provider;
    *version = None;
    *manifest_url = "missing-test-manifest/provider.json".to_string();
    *source_url = "missing-test-manifest/provider.cjs".to_string();
    provider
}

/// A Provider config that never touches the file system: enough to build an
/// `InstanceTask` for fakes that do not execute anything.
pub fn inline_remote_provider(id: &str, name: &str) -> ProviderConfig {
    remote_provider_with_dir(id, name, true, None)
}

fn remote_provider_with_dir(
    id: &str,
    name: &str,
    enabled: bool,
    provider_dir: Option<PathBuf>,
) -> ProviderConfig {
    ProviderConfig::Remote {
        id: id.to_string(),
        name: name.to_string(),
        enabled,
        version: Some("1.0.0".to_string()),
        manifest_url: "https://example.com/provider.json".to_string(),
        source_url: "https://example.com/provider.cjs".to_string(),
        provider_dir,
        runtime: "node".to_string(),
        resolved_runtime: None,
        proxy_url: None,
        auto_update: false,
        update_interval_seconds: 3600,
        timeout_seconds: crate::config::DEFAULT_REMOTE_PROVIDER_TIMEOUT_SECONDS,
        trusted_checksum: None,
        installed_at: None,
        updated_at: None,
        last_checked_at: None,
        window_label_overrides: std::collections::HashMap::new(),
        visible_window_ids: Vec::new(),
        show_in_tray: true,
        notifications_enabled: true,
        show_in_screenshot: true,
        env_vars: std::collections::HashMap::new(),
        setup_state: crate::config::ProviderSetupState::Ready,
        setup_last_tested_at: None,
        install_source: None,
    }
}

/// A healthy cached row with one `weekly` window at 20 %.
pub fn cached_provider(id: &str, name: &str) -> ProviderSnapshot {
    ProviderSnapshot {
        id: id.to_string(),
        name: name.to_string(),
        status: "ok".to_string(),
        source: "remote".to_string(),
        updated_at: Some("2026-06-08T10:00:00Z".to_string()),
        windows: vec![QuotaWindow {
            id: "weekly".to_string(),
            label: "Weekly".to_string(),
            remaining: None,
            used: None,
            limit: None,
            unit: None,
            used_percent: Some(20.0),
            remaining_percent: Some(80.0),
            warning_remaining: None,
            reset_at: None,
            reset_text: None,
            confidence: "exact".to_string(),
        }],
        error: None,
        diagnostics: None,
        metadata: None,
    }
}

/// An `ok` row for `remote-a` with one `5h` window (unit `percent`).
pub fn verification_snapshot(
    used_percent: f64,
    updated_at: &str,
    reset_at: Option<&str>,
) -> ProviderSnapshot {
    ProviderSnapshot {
        id: "remote-a".to_string(),
        name: "Remote A".to_string(),
        status: "ok".to_string(),
        source: "remote".to_string(),
        updated_at: Some(updated_at.to_string()),
        windows: vec![QuotaWindow {
            id: "5h".to_string(),
            label: "5h".to_string(),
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
        }],
        error: None,
        diagnostics: None,
        metadata: None,
    }
}

/// Saves `config` and returns the path written. An existing directory (such as
/// a `TempDir`) gets `config.quotaBarWin.json` inside it; anything else is
/// used as the file path.
pub fn save_config(target: impl AsRef<Path>, config: &AppConfig) -> PathBuf {
    let target = target.as_ref();
    let path = if target.is_dir() {
        target.join(CONFIG_FILE_NAME)
    } else {
        target.to_path_buf()
    };
    save_config_to_path(&path, config).expect("save config");
    path
}

/// A minimal `InstanceTask` for fakes that do not execute anything.
pub fn test_task(instance_id: &str, generation: u64, flight_id: u64) -> InstanceTask {
    InstanceTask {
        context_key: "test-context".to_string(),
        instance_id: instance_id.to_string(),
        generation,
        provider: inline_remote_provider(instance_id, instance_id),
        config_path: PathBuf::from(CONFIG_FILE_NAME),
        global_proxy: None,
        recovery_messages: Vec::new(),
        previous_group: Vec::new(),
        log_level: "info".to_string(),
        log_max_bytes: crate::config::DEFAULT_LOG_MAX_BYTES,
        queued_at: Instant::now(),
        flight_id,
    }
}

/// A snapshot with the given providers and the fixed test stamp.
pub fn test_snapshot(providers: Vec<ProviderSnapshot>) -> AppSnapshot {
    AppSnapshot {
        schema_version: 1,
        providers,
        refreshed_at: "2026-01-01T00:00:00Z".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refresh_types::TerminalOutcome;
    use std::sync::mpsc;

    const WAIT: Duration = Duration::from_secs(5);

    fn run_in_thread(runner: Arc<FakeRunner>, task: InstanceTask) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            runner.run(&task).expect("fake run succeeds");
        })
    }

    #[test]
    fn fake_runner_returns_the_default_ok_row() {
        let runner = FakeRunner::new();
        let rows = runner.run(&test_task("a", 1, 11)).expect("run");
        assert_eq!(rows, vec![ok_row("a")]);
        assert_eq!(rows[0].name, "Fake a");
        assert_eq!(rows[0].status, "ok");
        assert_eq!(rows[0].source, "remote");
        assert_eq!(rows[0].updated_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(rows[0].windows.len(), 1);
        assert_eq!(rows[0].windows[0].id, "weekly");
        assert_eq!(rows[0].windows[0].used_percent, Some(50.0));
        assert_eq!(rows[0].windows[0].remaining_percent, Some(50.0));
        assert_eq!(runner.max_active(), 1);
        assert_eq!(runner.active(), 0);
        assert_eq!(runner.overlapping(), 0);
        assert!(lock(&runner.running_instances).is_empty());
    }

    #[test]
    fn fake_runner_hold_blocks_a_run_until_released() {
        let runner = Arc::new(FakeRunner::new());
        let hold = runner.hold_for("a");

        let worker = run_in_thread(Arc::clone(&runner), test_task("a", 1, 11));
        assert!(hold.wait_started(WAIT), "run reached the hold");
        assert!(!hold.released());

        // Deterministic without timing: Started is recorded before the hold is
        // announced, Finished only after it is released.
        assert_eq!(runner.events_for("a"), vec![CallEvent::Started]);
        assert_eq!(runner.active(), 1);
        assert_eq!(runner.calls_for("a"), 1);
        let calls = runner.calls();
        let call = &calls[0];
        assert_eq!((call.generation, call.flight_id), (1, 11));
        assert_eq!(hold.started(), 1);

        runner.with_hold("a", |hold| hold.release());
        assert!(
            hold.released(),
            "with_hold resolves to the instance's own hold"
        );
        worker.join().expect("worker thread");

        assert_eq!(
            runner.events_for("a"),
            vec![CallEvent::Started, CallEvent::Finished]
        );
        assert_eq!(runner.active(), 0);
        assert_eq!(runner.calls_for("a"), 1);
        assert!(hold.wait_started(WAIT), "arrivals are sticky");
    }

    #[test]
    fn hold_wait_reports_false_when_no_run_arrives() {
        let hold = Hold::new();
        assert_eq!(hold.started(), 0);
        assert!(!hold.wait_started(Duration::from_millis(20)));
        hold.mark_started();
        assert!(hold.wait_started(WAIT));
        assert!(
            !hold.wait_starts(2, Duration::from_millis(20)),
            "only one arrival"
        );
        hold.mark_started();
        assert!(hold.wait_starts(2, WAIT));
        assert_eq!(hold.started(), 2);
        assert!(!hold.released());
        hold.release();
        assert!(hold.released());
        assert!(hold.wait_released(WAIT), "release is sticky");
    }

    #[test]
    fn fake_runner_tracks_max_active_with_three_concurrent_threads() {
        let runner = Arc::new(FakeRunner::new());
        let holds: Vec<Arc<Hold>> = ["a", "b", "c"]
            .iter()
            .map(|id| runner.hold_for(id))
            .collect();

        let workers: Vec<_> = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(index, id)| {
                run_in_thread(Arc::clone(&runner), test_task(id, 1, index as u64 + 1))
            })
            .collect();
        for hold in &holds {
            assert!(hold.wait_started(WAIT), "all three runs are in flight");
        }

        assert_eq!(runner.active(), 3);
        assert_eq!(runner.max_active(), 3, "three runs genuinely overlapped");
        assert_eq!(runner.overlapping(), 0, "distinct instances never overlap");
        assert_eq!(lock(&runner.running_instances).len(), 3);

        for hold in &holds {
            hold.release();
        }
        for worker in workers {
            worker.join().expect("worker thread");
        }

        assert_eq!(runner.max_active(), 3, "max is kept after the runs end");
        assert_eq!(runner.active(), 0);
        assert!(lock(&runner.running_instances).is_empty());
        for id in ["a", "b", "c"] {
            assert_eq!(runner.calls_for(id), 1, "{id}");
            assert_eq!(
                runner.events_for(id),
                vec![CallEvent::Started, CallEvent::Finished]
            );
        }
        // Every Started precedes every Finished because nothing was released
        // until all three runs had started.
        let events: Vec<CallEvent> = runner.calls().into_iter().map(|call| call.event).collect();
        assert_eq!(
            events,
            vec![
                CallEvent::Started,
                CallEvent::Started,
                CallEvent::Started,
                CallEvent::Finished,
                CallEvent::Finished,
                CallEvent::Finished,
            ]
        );
    }

    #[test]
    fn fake_runner_counts_calls_per_instance() {
        let runner = FakeRunner::new();
        for _ in 0..3 {
            runner.run(&test_task("a", 1, 1)).expect("run");
        }
        runner.run(&test_task("b", 1, 2)).expect("run");

        assert_eq!(runner.calls_for("a"), 3);
        assert_eq!(runner.calls_for("b"), 1);
        assert_eq!(runner.calls_for("missing"), 0);
        assert_eq!(runner.max_active(), 1, "sequential runs never overlap");
        let calls = runner.calls();
        assert_eq!(calls.len(), 8);
        assert_eq!(calls[0].instance_id, "a");
        assert_eq!(calls[0].event, CallEvent::Started);
        assert_eq!(calls[1].event, CallEvent::Finished);
        assert!(
            calls[1].at >= calls[0].at,
            "Finished is stamped after Started"
        );
        assert_eq!(calls[7].instance_id, "b");
        assert_eq!(calls[7].event, CallEvent::Finished);
    }

    #[test]
    fn fake_runner_detects_overlap_for_the_same_instance() {
        let runner = Arc::new(FakeRunner::new());
        let first = runner.hold_for("a");
        let second = runner.hold_for("a");
        assert!(Arc::ptr_eq(&first, &second), "one hold per instance");

        let first_run = run_in_thread(Arc::clone(&runner), test_task("a", 1, 11));
        assert!(first.wait_started(WAIT));
        assert_eq!(runner.overlapping(), 0, "the first run does not overlap");

        let second_run = run_in_thread(Arc::clone(&runner), test_task("a", 2, 12));
        // The second arrival is announced only after it has been counted as an
        // overlapping active run, so the assertion below cannot race.
        assert!(
            first.wait_starts(2, WAIT),
            "the second run reached the same hold"
        );
        assert_eq!(runner.overlapping(), 1, "second concurrent run of a");
        assert_eq!(runner.active(), 2);
        assert_eq!(runner.max_active(), 2);
        assert_eq!(
            runner.events_for("a"),
            vec![CallEvent::Started, CallEvent::Started]
        );

        first.release();
        first_run.join().expect("first run");
        second_run.join().expect("second run");
        assert_eq!(runner.overlapping(), 1, "counted once per overlapping run");
        assert_eq!(runner.active(), 0);

        // Once both ended, a new run is clean again.
        runner.run(&test_task("a", 2, 13)).expect("run");
        assert_eq!(runner.overlapping(), 1);
        assert_eq!(runner.calls_for("a"), 3);
    }

    #[test]
    fn fake_runner_scripts_failures() {
        let runner = FakeRunner::new();
        runner.fail_instance("broken");
        let rows = runner
            .run(&test_task("broken", 1, 1))
            .expect("run returns a group");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "broken");
        assert_eq!(rows[0].status, "error");
        assert_eq!(rows[0].error.as_deref(), Some("fake failure"));
        assert!(rows[0].windows.is_empty());

        runner.fail_with("panics", RunFailure::Panic("fake panic".to_string()));
        assert_eq!(
            runner.run(&test_task("panics", 1, 2)),
            Err(RunFailure::Panic("fake panic".to_string()))
        );
        assert_eq!(
            runner.events_for("panics"),
            vec![CallEvent::Started, CallEvent::Finished],
            "failed runs still close their bookkeeping"
        );
        assert_eq!(runner.active(), 0);

        runner.set_script(|task| vec![cached_provider(&task.instance_id, "Scripted")]);
        let rows = runner.run(&test_task("other", 1, 3)).expect("run");
        assert_eq!(rows, vec![cached_provider("other", "Scripted")]);
    }

    #[test]
    fn memory_writer_persists_revisions_and_fails_once() {
        let writer = MemoryWriter::new();
        let key = "ctx";
        assert_eq!(writer.last_persisted_revision(key), None);

        writer.enqueue(key, 1, test_snapshot(vec![ok_row("a")]));
        writer.enqueue(key, 2, test_snapshot(vec![ok_row("a"), ok_row("b")]));
        assert_eq!(writer.enqueued_revisions(key), vec![1, 2]);
        assert_eq!(
            writer.last_persisted_revision(key),
            None,
            "not persisted before flush"
        );

        writer.flush(key, 2).expect("flush");
        assert_eq!(writer.last_persisted_revision(key), Some(2));
        assert_eq!(writer.flushed_revisions(), vec![2]);

        writer.enqueue(key, 3, test_snapshot(vec![ok_row("c")]));
        writer.fail_next_flush();
        assert_eq!(
            writer.flush(key, 3),
            Err("injected disk failure".to_string())
        );
        assert_eq!(
            writer.last_persisted_revision(key),
            Some(2),
            "failure persists nothing"
        );
        assert_eq!(
            writer.enqueued_revisions(key),
            vec![1, 2, 3],
            "enqueued values are kept"
        );

        writer.flush(key, 3).expect("retry succeeds");
        assert_eq!(writer.last_persisted_revision(key), Some(3));
        assert_eq!(writer.flushed_revisions(), vec![2, 3, 3]);
        assert_eq!(
            lock(&writer.flushed).clone(),
            vec![2, 3, 3],
            "flushed is public and records attempts in order"
        );

        // A flush never moves the persisted revision backwards.
        writer.flush(key, 1).expect("flush");
        assert_eq!(writer.last_persisted_revision(key), Some(3));
        assert_eq!(
            writer.last_persisted_revision("other"),
            None,
            "contexts are isolated"
        );
    }

    #[test]
    fn memory_event_sink_records_transitions_in_order() {
        let sink = MemoryEventSink::new();
        let transition = |instance_id: &str, revision: u64| Transition {
            context_key: "ctx".to_string(),
            config_path: std::path::PathBuf::from("ctx/config.json"),
            instance_id: instance_id.to_string(),
            generation: 1,
            outcome: TerminalOutcome::Accepted,
            before: Vec::new(),
            after: vec![ok_row(instance_id)],
            revision,
        };
        sink.record(&transition("a", 1));
        sink.record(&transition("b", 2));
        assert_eq!(
            sink.transitions()
                .iter()
                .map(|recorded| (recorded.instance_id.as_str(), recorded.revision))
                .collect::<Vec<_>>(),
            vec![("a", 1), ("b", 2)]
        );
        assert_eq!(sink.transitions()[1].outcome, TerminalOutcome::Accepted);
    }

    #[test]
    fn immediate_ownership_acquires_synchronously_and_counts() {
        let gate = ImmediateOwnership::new();
        let (tx, rx) = mpsc::channel();
        gate.acquire(
            "ctx",
            Path::new("config.json"),
            Box::new(move |result| {
                tx.send(result).expect("send result");
            }),
        );
        assert_eq!(rx.try_recv(), Ok(Ok(())), "callback fires inside acquire");
        assert_eq!(gate.acquires.load(Ordering::SeqCst), 1);
        assert_eq!(gate.releases.load(Ordering::SeqCst), 0);

        gate.release("ctx");
        assert_eq!(gate.releases.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_clock_returns_the_settable_stamp_and_a_real_monotonic_clock() {
        let clock = TestClock::new();
        assert_eq!(clock.now_rfc3339(), "2026-01-01T00:00:00Z");
        clock.set_now("2026-11-30T10:00:01.000Z");
        assert_eq!(clock.now_rfc3339(), "2026-11-30T10:00:01.000Z");

        let before = clock.monotonic();
        let after = clock.monotonic();
        assert!(after >= before);
    }

    #[test]
    fn config_builders_produce_a_loadable_config() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider = remote_provider(&temp, "remote-a", "Remote A", true, 25.0);
        let ProviderConfig::Remote {
            enabled,
            timeout_seconds,
            setup_state,
            provider_dir,
            ..
        } = &provider;
        assert!(*enabled);
        assert_eq!(*timeout_seconds, 30);
        assert_eq!(*setup_state, crate::config::ProviderSetupState::Ready);
        assert!(provider_dir
            .as_deref()
            .unwrap()
            .join("provider.cjs")
            .is_file());

        let broken = broken_remote_provider(&temp, "remote-b", "Remote B");
        let ProviderConfig::Remote {
            version,
            provider_dir,
            ..
        } = &broken;
        assert!(version.is_none() && provider_dir.is_none());

        let config = test_config(vec![provider, broken]);
        assert_eq!(
            config.schema_version,
            crate::config::CURRENT_CONFIG_SCHEMA_VERSION
        );

        let path = save_config(&temp, &config);
        assert_eq!(path, temp.path().join(CONFIG_FILE_NAME), "directory target");
        let loaded = crate::config::load_or_create_config(&path).expect("load config");
        assert_eq!(loaded.config.providers.len(), 2);
        assert_eq!(loaded.config.schema_version, config.schema_version);

        let explicit = temp.path().join("nested").join("other.json");
        std::fs::create_dir_all(explicit.parent().unwrap()).expect("nested dir");
        assert_eq!(save_config(&explicit, &config), explicit, "file target");
        assert!(explicit.is_file());

        assert_eq!(cached_provider("kimi", "Kimi"), {
            let mut row = ok_row("kimi");
            row.name = "Kimi".to_string();
            row.updated_at = Some("2026-06-08T10:00:00Z".to_string());
            row.windows[0].used_percent = Some(20.0);
            row.windows[0].remaining_percent = Some(80.0);
            row
        });
        let verification =
            verification_snapshot(80.0, "2026-01-01T00:00:00Z", Some("2030-01-01T00:00:00Z"));
        assert_eq!(verification.id, "remote-a");
        assert_eq!(verification.windows[0].id, "5h");
        assert_eq!(verification.windows[0].unit.as_deref(), Some("percent"));
        assert_eq!(verification.windows[0].remaining_percent, Some(20.0));
    }

    #[test]
    fn test_task_carries_the_frozen_copy() {
        let task = test_task("a", 7, 42);
        assert_eq!(task.instance_id, "a");
        assert_eq!(task.generation, 7);
        assert_eq!(task.flight_id, 42);
        assert_eq!(task.context_key, "test-context");
        assert!(task.previous_group.is_empty() && task.recovery_messages.is_empty());
        assert!(task.global_proxy.is_none());
        assert_eq!(task.log_level, "info");
        assert_eq!(
            task.log_max_bytes,
            crate::config::DEFAULT_LOG_MAX_BYTES
        );
        let cloned = task.clone();
        assert_eq!(cloned.instance_id, task.instance_id);
        assert_eq!(cloned.queued_at, task.queued_at);
    }
}
