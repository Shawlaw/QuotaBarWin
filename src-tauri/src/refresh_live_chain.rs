//! Records the real refresh pipeline's `RefreshView` envelopes for the
//! frontend live tests (`fixtures/expected/refresh-view/live/`). Test-only.
//!
//! The hand-written fixtures in `fixtures/expected/refresh-view/` pin the wire
//! shape. This module proves that shape against the production wiring of
//! `docs/refresh-pipeline.md` §4–§8: every envelope under `live/` was
//! published by the real `RefreshCoordinator` driving the real
//! `ProductionRunner` (node child processes), the real `SnapshotStore`,
//! `FileSnapshotWriter`, `TransitionEventRecorder`, `FileOwnershipGate` and
//! `FileLegacyCacheReader`, in a temp directory with fake accounts. Only the
//! `ViewPublisher` is replaced by a recorder and the clock is a `TestClock`,
//! so every stamp the pipeline itself assigns is deterministic.
//!
//! The scenario is driven through file barriers inside the Provider scripts
//! (bounded waits, 60 s watchdog). By default the test asserts that a live
//! run reproduces the committed files exactly after normalization; set
//! `QBW_RECORD_LIVE_FIXTURES=1` to (re)write them.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Map, Value};

use crate::config::{save_config_to_path, ProviderConfig};
use crate::provider_execution::ProductionRunner;
use crate::quota::AppSnapshot;
use crate::refresh_coordinator::{
    CoordinatorDeps, RefreshCoordinator, RefreshReason, RequestScope, Ticket,
};
use crate::refresh_durability::{
    snapshot_cache_path_for_config_path, FileLegacyCacheReader, FileOwnershipGate,
    FileSnapshotWriter, TransitionEventRecorder,
};
use crate::refresh_seams::{RefreshClock, RefreshStore, SnapshotWriter, ViewPublisher};
use crate::refresh_test_support::{remote_provider, save_config, test_config, TestClock};
use crate::refresh_types::{
    context_key, InstancePhase, RefreshInstance, RefreshRound, RefreshView, TerminalOutcome,
};
use crate::snapshot_store::SnapshotStore;

/// Every test must finish well before this or the watchdog panics.
const WATCHDOG: Duration = Duration::from_secs(60);
/// Upper bound of every wait for a published view or a started script.
const WAIT: Duration = Duration::from_secs(30);
const CONFIG_FILE_NAME: &str = "config.quotaBarWin.json";

const IDS: [&str; 4] = ["fixture-a", "fixture-b", "fixture-c", "fixture-d"];
const NAMES: [&str; 4] = ["Fixture A", "Fixture B", "Fixture C", "Fixture D"];
/// How many runs of each instance block on their own file barrier: A on every
/// run (held in all three rounds and as generation 2), B and D only on their
/// first, C never (the fast script).
const HOLD_RUNS: [usize; 4] = [usize::MAX, 1, 0, 1];
const RENAMED_B: &str = "Fixture B renamed";

/// `updatedAt` of the seeded legacy rows.
const SEED_ROW_AT: &str = "2026-11-30T09:50:00.000Z";
const SEED_REFRESHED_AT: &str = "2026-11-30T10:00:00.000Z";
// One round per minute (the UI prints "last refreshed" with minute
// precision, so round boundaries must differ in minutes to be visible);
// sub-second pacing inside a round.
// Round 1.
const T1: &str = "2026-11-30T10:01:00.000Z";
const T1_D: &str = "2026-11-30T10:01:00.200Z";
const T1_A: &str = "2026-11-30T10:01:00.400Z";
const T1_B: &str = "2026-11-30T10:01:00.600Z";
// Round 2.
const T2: &str = "2026-11-30T10:02:00.000Z";
const T2_A: &str = "2026-11-30T10:02:00.500Z";
// Round 3.
const T3: &str = "2026-11-30T10:03:00.000Z";
const T3_QUEUE: &str = "2026-11-30T10:03:00.200Z";
const T3_SUPERSEDED: &str = "2026-11-30T10:03:00.400Z";
const T3_GEN2: &str = "2026-11-30T10:03:00.600Z";

/// Every `updatedAt` a live row may carry: the seed plus the stamps the
/// Provider scripts read from their `stamp.txt`. Anything else means a script
/// leaked wall-clock time into the rows.
const KNOWN_ROW_STAMPS: [&str; 8] = [SEED_ROW_AT, T1, T1_D, T1_A, T2, T2_A, T3, T3_GEN2];

const FIXTURE_DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fixtures/expected/refresh-view/live"
);
const MANIFEST_FILE: &str = "manifest.json";
const RECORD_ENV: &str = "QBW_RECORD_LIVE_FIXTURES";

const NORMALIZED_SESSION: &str = "fixture-session-0001";
const NORMALIZED_CONTEXT: &str = "fixturectx00000001";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Runs a test body on its own thread and fails it when it does not finish in
/// time, so a forgotten barrier release can never hang the suite.
fn watchdog<F: FnOnce() + Send + 'static>(name: &'static str, body: F) {
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        body();
        let _ = tx.send(());
    });
    match rx.recv_timeout(WATCHDOG) {
        Ok(()) => {}
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!("watchdog: `{name}` did not finish within {WATCHDOG:?}")
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
    }
    if let Err(payload) = worker.join() {
        std::panic::resume_unwind(payload);
    }
}

/// Polls until `path` exists (bounded); the scripts announce themselves this
/// way because they run in other processes.
fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + WAIT;
    while !path.exists() {
        if Instant::now() >= deadline {
            panic!("{} did not appear within {WAIT:?}", path.display());
        }
        thread::sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------------------
// Recording publisher
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RecordingPublisher {
    views: Mutex<Vec<RefreshView>>,
    changed: Condvar,
}

impl ViewPublisher for RecordingPublisher {
    fn publish(&self, view: RefreshView) {
        lock(&self.views).push(view);
        self.changed.notify_all();
    }
}

impl RecordingPublisher {
    fn views(&self) -> Vec<RefreshView> {
        lock(&self.views).clone()
    }

    /// Index of the first published view at or after `from` that satisfies
    /// `ready`; waits (bounded) for it to arrive.
    fn wait_for_view(&self, from: usize, ready: impl Fn(&RefreshView) -> bool) -> usize {
        let deadline = Instant::now() + WAIT;
        let mut views = lock(&self.views);
        loop {
            if let Some(offset) = views.iter().skip(from).position(|view| ready(view)) {
                return from + offset;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, _) = self
                .changed
                .wait_timeout(views, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            views = next;
        }
        let dump: Vec<String> = views.iter().map(describe).collect();
        panic!(
            "no published view satisfied the step within {WAIT:?}; published so far:\n{}",
            dump.join("\n")
        );
    }
}

fn describe(view: &RefreshView) -> String {
    let instances: Vec<String> = view
        .instances
        .iter()
        .map(|instance| {
            format!(
                "{}=gen{}/{:?}/{:?}/rows{:?}",
                instance.instance_id,
                instance.generation,
                instance.phase,
                instance.outcome,
                instance.row_ids
            )
        })
        .collect();
    let rounds: Vec<String> = view
        .rounds
        .iter()
        .map(|round| {
            format!(
                "{}:{}/{}{}",
                round.refresh_id,
                round.terminal,
                round.total,
                if round.finished_at.is_some() {
                    "(done)"
                } else {
                    ""
                }
            )
        })
        .collect();
    format!(
        "  revision {} presentation {} refreshedAt={:?} rounds[{}] instances[{}]",
        view.revision,
        view.config_presentation_revision,
        view.snapshot
            .as_ref()
            .map(|snapshot| snapshot.refreshed_at.as_str()),
        rounds.join(", "),
        instances.join(", ")
    )
}

// ---------------------------------------------------------------------------
// View helpers
// ---------------------------------------------------------------------------

fn instance<'a>(view: &'a RefreshView, id: &str) -> &'a RefreshInstance {
    view.instances
        .iter()
        .find(|instance| instance.instance_id == id)
        .unwrap_or_else(|| panic!("{id} is in the view"))
}

fn round<'a>(view: &'a RefreshView, refresh_id: u64) -> &'a RefreshRound {
    view.rounds
        .iter()
        .find(|round| round.refresh_id == refresh_id)
        .unwrap_or_else(|| panic!("round {refresh_id} is in the view"))
}

fn phase(view: &RefreshView, id: &str) -> InstancePhase {
    instance(view, id).phase
}

fn outcome(view: &RefreshView, id: &str) -> Option<TerminalOutcome> {
    instance(view, id).outcome
}

fn generation(view: &RefreshView, id: &str) -> u64 {
    instance(view, id).generation
}

fn row<'a>(view: &'a RefreshView, id: &str) -> Option<&'a crate::quota::ProviderSnapshot> {
    view.snapshot
        .as_ref()?
        .providers
        .iter()
        .find(|row| row.id == id)
}

fn used_percent(view: &RefreshView, id: &str) -> Option<f64> {
    row(view, id)?
        .windows
        .first()
        .and_then(|window| window.used_percent)
}

fn row_ids(view: &RefreshView) -> Vec<&str> {
    view.snapshot
        .as_ref()
        .map(|snapshot| {
            snapshot
                .providers
                .iter()
                .map(|row| row.id.as_str())
                .collect()
        })
        .unwrap_or_default()
}

fn refreshed_at(view: &RefreshView) -> &str {
    view.snapshot
        .as_ref()
        .map(|snapshot| snapshot.refreshed_at.as_str())
        .unwrap_or_default()
}

fn round_finished(view: &RefreshView, refresh_id: u64) -> bool {
    round(view, refresh_id).finished_at.is_some()
}

// ---------------------------------------------------------------------------
// Normalization and manifest
// ---------------------------------------------------------------------------

/// Serializes a published view the way the Tauri event does and replaces the
/// values that legitimately differ between runs: the process session, the
/// config context, the runner's own wall-clock `checkedAt`, the measured
/// `durationMs` and the resolved `node` path. Row `updatedAt` values are not
/// masked: the scripts emit fixed stamps, and anything else fails the run.
fn normalize(view: &RefreshView) -> Value {
    let mut value = serde_json::to_value(view).expect("view serializes");
    normalize_node(&mut value, "");
    value
}

fn normalize_node(value: &mut Value, key: &str) {
    if key == "durationMs" {
        *value = Value::from(0);
        return;
    }
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                normalize_node(item, key);
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize_node(item, key);
            }
        }
        Value::String(text) => match key {
            "sessionId" => *text = NORMALIZED_SESSION.to_string(),
            "contextId" => *text = NORMALIZED_CONTEXT.to_string(),
            "checkedAt" => {
                assert!(
                    chrono::DateTime::parse_from_rfc3339(text).is_ok(),
                    "checkedAt must be an RFC 3339 stamp, got {text}"
                );
                *text = "<TS>".to_string();
            }
            "commandPath" => {
                assert!(!text.is_empty(), "commandPath is the resolved runtime");
                *text = "<NODE_EXE>".to_string();
            }
            "updatedAt" => assert!(
                KNOWN_ROW_STAMPS.contains(&text.as_str()),
                "row updatedAt must be the script's fixed stamp, got {text}"
            ),
            _ => {}
        },
        _ => {}
    }
}

/// Machine-readable summary of one envelope, derived from the normalized view,
/// that the frontend live tests replay against the real DOM.
fn assert_block(view: &Value) -> Value {
    let rows = view["snapshot"]["providers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut row_map = Map::new();
    for row in &rows {
        let id = row["id"].as_str().unwrap_or_default().to_string();
        let window = &row["windows"][0];
        row_map.insert(
            id,
            json!({
                "name": row["name"],
                "status": row["status"],
                "updatedAt": row["updatedAt"],
                "usedPercent": window["usedPercent"],
                "remainingPercent": window["remainingPercent"],
                "error": row["error"],
            }),
        );
    }
    let mut instance_map = Map::new();
    for instance in view["instances"].as_array().cloned().unwrap_or_default() {
        let id = instance["instanceId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let has_row = row_map.contains_key(&id);
        instance_map.insert(id, {
            let mut entry = Map::new();
            for key in ["generation", "phase", "outcome", "stale", "lastError"] {
                if let Some(value) = instance.get(key) {
                    entry.insert(key.to_string(), value.clone());
                }
            }
            entry.insert("hasRow".to_string(), Value::Bool(has_row));
            Value::Object(entry)
        });
    }
    let active = view["rounds"].as_array().is_some_and(|rounds| {
        rounds.iter().any(|round| {
            round["terminal"].as_u64().is_some_and(|terminal| {
                round["total"]
                    .as_u64()
                    .is_some_and(|total| terminal < total)
            })
        })
    });
    json!({
        "active": active,
        "refreshedAt": view["snapshot"]["refreshedAt"],
        "configPresentationRevision": view["configPresentationRevision"],
        "rowOrder": rows.iter().map(|row| row["id"].clone()).collect::<Vec<_>>(),
        "rows": row_map,
        "instanceOrder": view["instances"].as_array().map(|instances| instances.iter().map(|instance| instance["instanceId"].clone()).collect::<Vec<_>>()).unwrap_or_default(),
        "instances": instance_map,
    })
}

fn manifest_rounds(view: &Value) -> Value {
    Value::Array(
        view["rounds"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|round| {
                let mut entry = Map::new();
                for key in [
                    "refreshId",
                    "scope",
                    "targetId",
                    "total",
                    "terminal",
                    "accepted",
                    "failed",
                    "superseded",
                    "canceled",
                    "startedAt",
                    "finishedAt",
                ] {
                    if let Some(value) = round.get(key) {
                        entry.insert(key.to_string(), value.clone());
                    }
                }
                Value::Object(entry)
            })
            .collect(),
    )
}

struct Recording {
    step: &'static str,
    file: &'static str,
    title: &'static str,
    /// The envelope as published, before normalization (for Rust assertions).
    raw: RefreshView,
    normalized: Value,
}

struct Recorder {
    publisher: Arc<RecordingPublisher>,
    /// Publishes before this index were already consumed by an earlier step.
    cursor: usize,
    recordings: Vec<Recording>,
}

impl Recorder {
    /// Waits for the next published view satisfying `ready` and records it as
    /// `file`. Envelopes are selected by what they show, never by position:
    /// fast scripts may commit in any order between two barriers.
    fn record(
        &mut self,
        step: &'static str,
        file: &'static str,
        title: &'static str,
        ready: impl Fn(&RefreshView) -> bool,
    ) -> RefreshView {
        let index = self.publisher.wait_for_view(self.cursor, ready);
        let raw = self.publisher.views()[index].clone();
        self.cursor = index + 1;
        if let Some(previous) = self.recordings.last() {
            assert!(
                raw.revision > previous.raw.revision,
                "{file}: revision {} must follow {} of {}",
                raw.revision,
                previous.raw.revision,
                previous.file
            );
        }
        let normalized = normalize(&raw);
        self.recordings.push(Recording {
            step,
            file,
            title,
            raw: raw.clone(),
            normalized,
        });
        raw
    }

    /// Waits (without recording) until a published view satisfies `ready`.
    fn sync_until(&mut self, ready: impl Fn(&RefreshView) -> bool) -> RefreshView {
        let index = self.publisher.wait_for_view(self.cursor, ready);
        let view = self.publisher.views()[index].clone();
        self.cursor = index + 1;
        view
    }

    fn manifest(&self) -> Value {
        Value::Array(
            self.recordings
                .iter()
                .map(|recording| {
                    json!({
                        "file": recording.file,
                        "step": recording.step,
                        "title": recording.title,
                        "revision": recording.normalized["revision"],
                        "sessionId": recording.normalized["sessionId"],
                        "contextId": recording.normalized["contextId"],
                        "rounds": manifest_rounds(&recording.normalized),
                        "assert": assert_block(&recording.normalized),
                    })
                })
                .collect(),
        )
    }
}

// ---------------------------------------------------------------------------
// Provider scripts and barriers
// ---------------------------------------------------------------------------

fn provider_dir(config_dir: &Path, id: &str) -> PathBuf {
    crate::remote_provider_commands::remote_provider_dir_for_config_dir(config_dir, id)
}

/// The Provider source of every instance: one `weekly` window whose value and
/// `updatedAt` come from `stamp.txt` (written by the test before each run), so
/// the script never depends on wall-clock time. The first `HOLD_RUNS` runs
/// block until `release-<run>.txt` appears; `fail.txt` makes the script print
/// to stderr and exit non-zero. Every wait is bounded so a lost release can
/// never hang a child.
fn script_source(hold_runs: usize) -> String {
    r#""use strict";
const fs = require("node:fs");
const path = require("node:path");
const dir = __dirname;
const read = (name) => { try { return fs.readFileSync(path.join(dir, name), "utf8"); } catch { return ""; } };
const run = (parseInt(read("runs.txt").trim() || "0", 10) || 0) + 1;
fs.writeFileSync(path.join(dir, "runs.txt"), String(run));
fs.writeFileSync(path.join(dir, `started-${run}.txt`), String(process.pid));
if (run <= __HOLD_RUNS__) {
  const sleeper = new Int32Array(new SharedArrayBuffer(4));
  const deadline = Date.now() + 20000;
  while (!fs.existsSync(path.join(dir, `release-${run}.txt`))) {
    if (Date.now() > deadline) { process.stderr.write("fixture barrier timeout\n"); process.exit(3); }
    Atomics.wait(sleeper, 0, 0, 20);
  }
}
if (fs.existsSync(path.join(dir, "fail.txt"))) {
  process.stderr.write("FIXTURE_FAILURE: simulated upstream outage\n");
  process.exit(2);
}
const stamp = JSON.parse(read("stamp.txt"));
console.log(JSON.stringify({
  status: "ok",
  updatedAt: stamp.updatedAt,
  windows: [{ id: "weekly", label: "Weekly", usedPercent: stamp.usedPercent, remainingPercent: 100 - stamp.usedPercent, resetAt: "2026-12-07T00:00:00.000Z", confidence: "exact" }]
}));
"#
    .replace("__HOLD_RUNS__", &hold_runs.to_string())
}

// ---------------------------------------------------------------------------
// The live pipeline
// ---------------------------------------------------------------------------

struct Live {
    coordinator: Arc<RefreshCoordinator>,
    writer: Arc<FileSnapshotWriter>,
    events: Arc<TransitionEventRecorder>,
    gate: Arc<FileOwnershipGate>,
    publisher: Arc<RecordingPublisher>,
    clock: Arc<TestClock>,
    config_path: PathBuf,
    key: String,
    providers: Vec<ProviderConfig>,
    /// Dropped last: the pipeline above must be gone before its files are.
    temp: tempfile::TempDir,
}

impl Live {
    /// Production wiring (`refresh_runtime::pipeline`) with a temp config
    /// directory, a recording publisher and a settable clock.
    fn build() -> Self {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join(CONFIG_FILE_NAME);
        let key = context_key(&config_path);
        let providers: Vec<ProviderConfig> = IDS
            .iter()
            .zip(NAMES)
            .map(|(id, name)| remote_provider(&temp, id, name, true, 0.0))
            .collect();
        for (index, id) in IDS.iter().enumerate() {
            fs::write(
                provider_dir(temp.path(), id).join("provider.cjs"),
                script_source(HOLD_RUNS[index]),
            )
            .expect("write provider source");
        }
        save_config(temp.path(), &test_config(providers.clone()));
        seed_disk_cache(&config_path);

        let clock: Arc<TestClock> = Arc::new(TestClock::new());
        clock.set_now(SEED_REFRESHED_AT);
        let publisher = Arc::new(RecordingPublisher::default());
        // The writer resolves a context key to its cache location exactly
        // like the coordinator registry does for this single context.
        let writer = Arc::new(FileSnapshotWriter::new({
            let config_path = config_path.clone();
            move |_context_key: &str| config_path.clone()
        }));
        let events = Arc::new(TransitionEventRecorder::new());
        let gate = Arc::new(FileOwnershipGate::new());
        let store_clock: Arc<dyn RefreshClock> = clock.clone();
        let coordinator = RefreshCoordinator::new(CoordinatorDeps {
            runner: Arc::new(ProductionRunner),
            ownership: Arc::clone(&gate) as _,
            writer: Arc::clone(&writer) as _,
            events: Arc::clone(&events) as _,
            publisher: Arc::clone(&publisher) as _,
            disk: Arc::new(FileLegacyCacheReader) as _,
            clock: Arc::clone(&clock) as _,
            store_factory: Arc::new(move |path: &Path| {
                Box::new(SnapshotStore::new(store_clock.clone(), path)) as Box<dyn RefreshStore>
            }),
        });
        Self {
            coordinator,
            writer,
            events,
            gate,
            publisher,
            clock,
            config_path,
            key,
            providers,
            temp,
        }
    }

    fn provider_dir(&self, id: &str) -> PathBuf {
        provider_dir(self.temp.path(), id)
    }

    /// What a Provider run reports: its `updatedAt` and `usedPercent`.
    fn set_stamp(&self, id: &str, updated_at: &str, used_percent: f64) {
        fs::write(
            self.provider_dir(id).join("stamp.txt"),
            format!(r#"{{"updatedAt":"{updated_at}","usedPercent":{used_percent}}}"#),
        )
        .expect("write stamp");
    }

    fn set_fail_mode(&self, id: &str, on: bool) {
        let marker = self.provider_dir(id).join("fail.txt");
        if on {
            fs::write(&marker, "1").expect("write fail marker");
        } else if marker.exists() {
            fs::remove_file(&marker).expect("remove fail marker");
        }
    }

    /// Lets run number `run` of `id` past its barrier.
    fn release(&self, id: &str, run: u32) {
        fs::write(
            self.provider_dir(id).join(format!("release-{run}.txt")),
            "1",
        )
        .expect("write release");
    }

    /// Waits until run number `run` of `id` announced itself (it is now
    /// blocked on its barrier or past it).
    fn wait_started(&self, id: &str, run: u32) {
        wait_for_file(&self.provider_dir(id).join(format!("started-{run}.txt")));
    }

    fn runs(&self, id: &str) -> u32 {
        fs::read_to_string(self.provider_dir(id).join("runs.txt"))
            .expect("runs counter")
            .trim()
            .parse()
            .expect("run count")
    }

    fn set_now(&self, now: &str) {
        self.clock.set_now(now);
    }

    fn request_all(&self) -> Ticket {
        self.coordinator
            .request(&self.config_path, RequestScope::All, RefreshReason::Manual)
            .expect("register all-scope ticket")
    }

    fn request_single(&self, id: &str) -> Ticket {
        self.coordinator
            .request(
                &self.config_path,
                RequestScope::Single(id.to_string()),
                RefreshReason::Manual,
            )
            .expect("register provider ticket")
    }

    /// Saves `providers` the way a GUI config save does and notifies the
    /// coordinator (`refresh_runtime::config_changed`).
    fn save_and_notify(&mut self, providers: Vec<ProviderConfig>) {
        save_config_to_path(&self.config_path, &test_config(providers.clone()))
            .expect("save config");
        self.providers = providers;
        self.coordinator.config_changed(&self.config_path);
    }

    fn await_round(&self, ticket: Ticket) -> RefreshView {
        let finalized = self
            .coordinator
            .await_ticket(&self.config_path, ticket, Some(WAIT));
        assert_eq!(
            finalized.error, None,
            "round {} ended with an error",
            ticket.refresh_id
        );
        let view = self.read_view();
        let round = round(&view, ticket.refresh_id);
        assert_eq!(round.terminal, round.total, "every target is terminal");
        assert!(round.finished_at.is_some());
        view
    }

    fn read_view(&self) -> RefreshView {
        self.coordinator.read_view(&self.config_path).expect("view")
    }

    /// The legacy on-disk cache as the real writer left it.
    fn disk_cache(&self) -> AppSnapshot {
        let path = snapshot_cache_path_for_config_path(&self.config_path);
        serde_json::from_str(&fs::read_to_string(path).expect("disk cache")).expect("cache json")
    }
}

/// Seeds the legacy disk cache with the rows of `01-pending.json` (80/70/60/50),
/// so a cold store projects a snapshot immediately and every card has cache.
fn seed_disk_cache(config_path: &Path) {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../fixtures/expected/refresh-view/01-pending.json"
    ))
    .expect("01-pending.json parses");
    let snapshot: AppSnapshot =
        serde_json::from_value(fixture["snapshot"].clone()).expect("legacy AppSnapshot");
    assert_eq!(snapshot.refreshed_at, SEED_REFRESHED_AT);
    let path = snapshot_cache_path_for_config_path(config_path);
    fs::write(
        path,
        serde_json::to_string_pretty(&snapshot).expect("serialize"),
    )
    .expect("seed disk cache");
}

fn with_name(mut provider: ProviderConfig, name: &str) -> ProviderConfig {
    let ProviderConfig::Remote { name: label, .. } = &mut provider;
    *label = name.to_string();
    provider
}

fn with_env_var(mut provider: ProviderConfig, key: &str, value: &str) -> ProviderConfig {
    let ProviderConfig::Remote { env_vars, .. } = &mut provider;
    env_vars.insert(key.to_string(), value.to_string());
    provider
}

/// The value an instance's script reports from round 2 on (its round-1 value
/// except for A, which is held, and B, which fails).
fn later_round_value(id: &str) -> f64 {
    match id {
        "fixture-a" => 75.0,
        "fixture-b" => 70.0,
        "fixture-c" => 55.0,
        "fixture-d" => 45.0,
        other => panic!("no fixture instance {other}"),
    }
}

/// Round 2+: B, C and D run without a barrier and all report the same stamp.
fn stamp_fast_instances(live: &Live, stamp: &str) {
    for id in ["fixture-b", "fixture-c", "fixture-d"] {
        live.set_stamp(id, stamp, later_round_value(id));
    }
}

// ---------------------------------------------------------------------------
// The scenario
// ---------------------------------------------------------------------------

fn run_scenario(live: &mut Live) -> Recorder {
    let mut recorder = Recorder {
        publisher: Arc::clone(&live.publisher),
        cursor: 0,
        recordings: Vec::new(),
    };

    // ---- Round 1: C and D commit while A and B are held; B then fails ----
    live.set_now(T1);
    live.set_stamp("fixture-a", T1_A, 75.0);
    live.set_stamp("fixture-c", T1, 55.0);
    live.set_stamp("fixture-d", T1_D, 45.0);
    let first = live.request_all();
    for id in ["fixture-a", "fixture-b", "fixture-d"] {
        live.wait_started(id, 1);
    }
    let running = recorder.record(
        "01",
        "01-running.json",
        "Round 1: every instance runs on the legacy cache (80/70/60/50)",
        |view| {
            view.rounds.len() == 1
                && round(view, 1).terminal == 0
                && IDS
                    .iter()
                    .all(|id| phase(view, id) == InstancePhase::Running)
        },
    );
    assert_eq!(
        IDS.map(|id| used_percent(&running, id)),
        [Some(80.0), Some(70.0), Some(60.0), Some(50.0)],
        "cached values are drawn while every instance runs"
    );
    assert_eq!(refreshed_at(&running), SEED_REFRESHED_AT);
    for id in IDS {
        let instance = instance(&running, id);
        assert_eq!(instance.outcome, None, "{id}: no attempt finished yet");
        assert_eq!(
            instance.last_success_at.as_deref(),
            Some(SEED_ROW_AT),
            "{id}: the legacy row's time is the last success"
        );
    }

    let c_accepted = recorder.record(
        "02",
        "02-c-accepted.json",
        "C commits while A, B and D are held on their barriers",
        |view| {
            round(view, 1).terminal == 1
                && phase(view, "fixture-c") == InstancePhase::Idle
                && outcome(view, "fixture-c") == Some(TerminalOutcome::Accepted)
        },
    );
    assert_eq!(used_percent(&c_accepted, "fixture-c"), Some(55.0));
    for id in ["fixture-a", "fixture-b", "fixture-d"] {
        assert_eq!(phase(&c_accepted, id), InstancePhase::Running, "{id} held");
    }
    assert_eq!(
        refreshed_at(&c_accepted),
        SEED_REFRESHED_AT,
        "partial commit"
    );

    live.set_now(T1_D);
    live.release("fixture-d", 1);
    let d_accepted = recorder.record(
        "03",
        "03-d-accepted.json",
        "D commits; A and B are still held and the round is unfinished",
        |view| {
            round(view, 1).terminal == 2
                && phase(view, "fixture-d") == InstancePhase::Idle
                && outcome(view, "fixture-d") == Some(TerminalOutcome::Accepted)
        },
    );
    assert_eq!(used_percent(&d_accepted, "fixture-d"), Some(45.0));
    for id in ["fixture-a", "fixture-b"] {
        assert_eq!(phase(&d_accepted, id), InstancePhase::Running, "{id} held");
    }

    // M01: while A and B are still held, the authoritative read shows their
    // old values, C/D's new ones and an unfinished round — and it is exactly
    // the last published envelope (store and emit agree before the slow ones
    // release).
    let read = live.read_view();
    assert_eq!(
        IDS.map(|id| used_percent(&read, id)),
        [Some(80.0), Some(70.0), Some(55.0), Some(45.0)],
        "a/b old, c/d new"
    );
    assert_eq!(read, d_accepted, "read_view equals the last publish");
    assert!(!round_finished(&read, 1));
    assert_eq!(round(&read, 1).terminal, 2);
    assert_eq!(refreshed_at(&read), SEED_REFRESHED_AT);

    live.set_now(T1_A);
    live.release("fixture-a", 1);
    let a_accepted = recorder.record(
        "04",
        "04-a-accepted.json",
        "A commits; only B is still in flight",
        |view| {
            round(view, 1).terminal == 3
                && phase(view, "fixture-a") == InstancePhase::Idle
                && outcome(view, "fixture-a") == Some(TerminalOutcome::Accepted)
        },
    );
    assert_eq!(used_percent(&a_accepted, "fixture-a"), Some(75.0));
    assert_eq!(phase(&a_accepted, "fixture-b"), InstancePhase::Running);
    assert_eq!(refreshed_at(&a_accepted), SEED_REFRESHED_AT);
    assert!(!round_finished(&a_accepted, 1));

    // B's script now prints to stderr and exits non-zero; the real runner
    // retries it (1 s, 2 s back-off) and gives up with an error row, which
    // the store merges with B's own cached row as `stale`. The round finishes
    // in the same commit sequence: one envelope carries both.
    live.set_fail_mode("fixture-b", true);
    live.set_now(T1_B);
    live.release("fixture-b", 1);
    let finished = recorder.record(
        "05",
        "05-b-failed-stale.json",
        "B fails after the runner's retries: its cached row is kept stale and round 1 finishes (refreshedAt moves)",
        |view| round_finished(view, 1) && phase(view, "fixture-b") == InstancePhase::Idle,
    );
    assert_eq!(live.runs("fixture-b"), 3, "the real runner retried twice");
    let b = row(&finished, "fixture-b").expect("b keeps its row");
    assert_eq!(b.status, "stale");
    assert_eq!(b.windows[0].used_percent, Some(70.0));
    assert_eq!(
        b.updated_at.as_deref(),
        Some(SEED_ROW_AT),
        "original updatedAt"
    );
    assert_eq!(
        b.error.as_deref(),
        Some("Remote provider exited with a non-zero status")
    );
    let diagnostics = b.diagnostics.as_ref().expect("failure diagnostics");
    assert_eq!(diagnostics.exit_code, Some(2));
    assert_eq!(diagnostics.timed_out, Some(false));
    assert!(
        diagnostics
            .stderr
            .as_deref()
            .is_some_and(|stderr| stderr.contains("FIXTURE_FAILURE")),
        "redacted stderr of the last attempt"
    );
    let b_instance = instance(&finished, "fixture-b");
    assert_eq!(b_instance.outcome, Some(TerminalOutcome::Failed));
    assert!(b_instance.stale);
    assert_eq!(b_instance.last_success_at.as_deref(), Some(SEED_ROW_AT));
    let first_round = round(&finished, 1);
    assert_eq!(
        (
            first_round.terminal,
            first_round.accepted,
            first_round.failed
        ),
        (4, 3, 1)
    );
    assert_eq!(first_round.finished_at.as_deref(), Some(T1_B));
    assert_eq!(
        refreshed_at(&finished),
        T1_B,
        "refreshedAt moves with the round"
    );
    live.await_round(first);
    let disk = live.disk_cache();
    assert_eq!(
        disk.refreshed_at, T1_B,
        "the real writer persisted the round"
    );
    assert_eq!(disk.providers[1].status, "stale");

    // ---- Round 2: presentation-only change while A is held ----
    live.set_fail_mode("fixture-b", false);
    live.set_now(T2);
    live.set_stamp("fixture-a", T2_A, 75.0);
    stamp_fast_instances(live, T2);
    let second = live.request_all();
    live.wait_started("fixture-a", 2);
    let settled = recorder.sync_until(|view| {
        round(view, 2).terminal == 3 && phase(view, "fixture-a") == InstancePhase::Running
    });
    assert_eq!(
        IDS.map(|id| used_percent(&settled, id)),
        [Some(75.0), Some(70.0), Some(55.0), Some(45.0)]
    );
    assert_eq!(
        row(&settled, "fixture-b").unwrap().status,
        "ok",
        "B recovered"
    );
    assert!(!round_finished(&settled, 2));

    // Rename B and move it first: presentation only, so nothing is bumped or
    // dropped and the view is re-projected at once.
    let [a, b, c, d] = live.providers.clone().try_into().expect("four providers");
    live.save_and_notify(vec![with_name(b, RENAMED_B), a, c, d]);
    let presentation = recorder.record(
        "07",
        "07-presentation-change.json",
        "Round 2: B renamed and moved first while A is still running; rows kept",
        |view| view.config_presentation_revision == 2,
    );
    assert_eq!(
        row_ids(&presentation),
        ["fixture-b", "fixture-a", "fixture-c", "fixture-d"]
    );
    assert_eq!(row(&presentation, "fixture-b").unwrap().name, RENAMED_B);
    assert_eq!(phase(&presentation, "fixture-a"), InstancePhase::Running);
    assert_eq!(generation(&presentation, "fixture-a"), 1);
    assert_eq!(refreshed_at(&presentation), T1_B, "round 2 is still open");

    live.set_now(T2_A);
    live.release("fixture-a", 2);
    let second_finished = recorder.record(
        "08",
        "08-second-finished.json",
        "A commits: round 2 finishes with every instance accepted",
        |view| round_finished(view, 2),
    );
    assert_eq!(round(&second_finished, 2).accepted, 4);
    assert_eq!(refreshed_at(&second_finished), T2_A);
    assert!(IDS
        .iter()
        .all(|id| phase(&second_finished, id) == InstancePhase::Idle));
    live.await_round(second);

    // ---- Round 3: identity change of A while its old flight runs ----
    live.set_now(T3);
    live.set_stamp("fixture-a", T3, 75.0);
    stamp_fast_instances(live, T3);
    let third = live.request_all();
    live.wait_started("fixture-a", 3);
    let settled = recorder.sync_until(|view| {
        round(view, 3).terminal == 3 && phase(view, "fixture-a") == InstancePhase::Running
    });
    assert!(!round_finished(&settled, 3));
    assert_eq!(generation(&settled, "fixture-a"), 1);

    // An env binding of A changes: identity set → generation 2, rows dropped
    // (urgently flushed to disk before the view is published). A's running
    // generation-1 flight is not killed; it ends as superseded at commit.
    let [b, a, c, d] = live.providers.clone().try_into().expect("four providers");
    live.save_and_notify(vec![
        b,
        with_env_var(a, "FIXTURE_ACCOUNT", "fake-account-2"),
        c,
        d,
    ]);
    let generation_change = recorder.record(
        "09",
        "09-generation-change.json",
        "Round 3: A's env binding changed, so A moves to generation 2 and its rows are dropped (urgent flush) while its old flight still runs",
        |view| generation(view, "fixture-a") == 2,
    );
    assert_eq!(phase(&generation_change, "fixture-a"), InstancePhase::Idle);
    assert_eq!(
        outcome(&generation_change, "fixture-a"),
        Some(TerminalOutcome::Superseded)
    );
    assert!(instance(&generation_change, "fixture-a").row_ids.is_empty());
    assert!(instance(&generation_change, "fixture-a")
        .last_success_at
        .is_none());
    assert_eq!(
        row_ids(&generation_change),
        ["fixture-b", "fixture-c", "fixture-d"]
    );
    assert!(
        !round_finished(&generation_change, 3),
        "the old flight still runs"
    );
    assert_eq!(refreshed_at(&generation_change), T2_A);
    assert!(
        live.disk_cache()
            .providers
            .iter()
            .all(|row| row.id != "fixture-a"),
        "the dropped rows reached disk before the view was published"
    );
    assert!(
        live.gate.is_held(&live.key),
        "the owner lease spans the round"
    );

    // A provider ticket for A queues generation 2 behind the live generation-1
    // worker; the instance never overlaps with itself.
    live.set_now(T3_QUEUE);
    let fourth = live.request_single("fixture-a");
    let queued = recorder.record(
        "10",
        "10-requeued-behind-old-flight.json",
        "A provider ticket queues generation 2 of A behind its running generation 1; two rounds are open",
        |view| phase(view, "fixture-a") == InstancePhase::Queued,
    );
    assert_eq!(generation(&queued, "fixture-a"), 2);
    assert_eq!(
        outcome(&queued, "fixture-a"),
        Some(TerminalOutcome::Superseded)
    );
    assert!(instance(&queued, "fixture-a").row_ids.is_empty());
    assert_eq!(round(&queued, 3).terminal, 3);
    assert_eq!(
        (round(&queued, 4).total, round(&queued, 4).terminal),
        (1, 0)
    );
    assert_eq!(round(&queued, 4).target_id.as_deref(), Some("fixture-a"));
    assert_eq!(live.runs("fixture-a"), 3, "generation 2 did not start yet");

    // Release the old flight: its result is rejected as superseded, round 3
    // finishes, and A is still queued for generation 2.
    live.set_now(T3_SUPERSEDED);
    live.release("fixture-a", 3);
    let superseded = recorder.record(
        "11",
        "11-superseded-then-requeued.json",
        "A's generation-1 flight lands as superseded: round 3 finishes and generation 2 is still queued",
        |view| round_finished(view, 3),
    );
    let third_round = round(&superseded, 3);
    assert_eq!(
        (
            third_round.terminal,
            third_round.accepted,
            third_round.superseded
        ),
        (4, 3, 1)
    );
    assert_eq!(phase(&superseded, "fixture-a"), InstancePhase::Queued);
    assert_eq!(generation(&superseded, "fixture-a"), 2);
    assert!(
        row(&superseded, "fixture-a").is_none(),
        "old rows never land"
    );
    assert_eq!(refreshed_at(&superseded), T3_SUPERSEDED);
    live.await_round(third);

    // Only now does the worker exit and generation 2 start.
    let gen2_running = recorder.record(
        "12",
        "12-gen2-running.json",
        "Generation 2 starts once the old worker has exited; A is a placeholder again",
        |view| {
            phase(view, "fixture-a") == InstancePhase::Running && generation(view, "fixture-a") == 2
        },
    );
    assert!(row(&gen2_running, "fixture-a").is_none());
    live.wait_started("fixture-a", 4);
    assert_eq!(live.runs("fixture-a"), 4);

    live.set_now(T3_GEN2);
    live.set_stamp("fixture-a", T3_GEN2, 40.0);
    live.release("fixture-a", 4);
    let gen2_accepted = recorder.record(
        "13",
        "13-gen2-accepted.json",
        "Generation 2 of A is accepted with the new account's value; round 4 finishes",
        |view| round_finished(view, 4),
    );
    assert_eq!(generation(&gen2_accepted, "fixture-a"), 2);
    assert_eq!(
        outcome(&gen2_accepted, "fixture-a"),
        Some(TerminalOutcome::Accepted)
    );
    assert_eq!(used_percent(&gen2_accepted, "fixture-a"), Some(40.0));
    assert_eq!(
        row_ids(&gen2_accepted),
        ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
        "config order"
    );
    assert_eq!(refreshed_at(&gen2_accepted), T3_GEN2);
    live.await_round(fourth);

    // The real recorder saw the transitions (provider-error for B, then its
    // recovery) and the real writer persisted the final revision.
    let history = crate::quota_events::read_events(&live.config_path).expect("event history");
    assert!(history
        .iter()
        .any(|event| event.event_type == "provider-error"
            && event.provider_id.as_deref() == Some("fixture-b")));
    assert!(history
        .iter()
        .any(|event| event.event_type == "provider-recovered"
            && event.provider_id.as_deref() == Some("fixture-b")));
    assert!(live.events.last_recorded_revision(&live.key).is_some());
    assert_eq!(
        live.writer.last_persisted_revision(&live.key),
        Some(gen2_accepted.revision),
        "every accepted revision reached disk"
    );
    assert_eq!(live.runs("fixture-a"), 4);
    assert_eq!(
        live.runs("fixture-b"),
        5,
        "3 failed attempts, then two accepted runs"
    );
    assert_eq!(live.runs("fixture-c"), 3);
    assert_eq!(live.runs("fixture-d"), 3);
    recorder
}

/// Replays a recorded envelope from disk (the committed fixture) and checks
/// that it is exactly the normalized output of the live run.
fn verify_or_write(recordings: &[Recording], manifest: Value) {
    let record = std::env::var(RECORD_ENV).as_deref() == Ok("1");
    let dir = Path::new(FIXTURE_DIR);
    if record {
        fs::create_dir_all(dir).expect("create fixture dir");
        for entry in fs::read_dir(dir).expect("list fixture dir") {
            let path = entry.expect("entry").path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
                && path.file_name().is_some_and(|name| {
                    recordings.iter().all(|recording| name != recording.file)
                        && name != MANIFEST_FILE
                })
            {
                fs::remove_file(&path).expect("remove stale fixture");
            }
        }
    }
    let mut files: Vec<(&str, &Value)> = recordings
        .iter()
        .map(|recording| (recording.file, &recording.normalized))
        .collect();
    let manifest_value = manifest;
    files.push((MANIFEST_FILE, &manifest_value));
    let mut failures = Vec::new();
    for (file, expected) in files {
        let path = dir.join(file);
        let text = serde_json::to_string_pretty(expected).expect("pretty json") + "\n";
        if record {
            fs::write(&path, &text).expect("write fixture");
            continue;
        }
        let committed = fs::read_to_string(&path).unwrap_or_else(|error| {
            failures.push(format!("{file}: cannot read committed fixture ({error})"));
            return String::new();
        });
        if committed != text {
            let committed_value: Value = serde_json::from_str(&committed).unwrap_or(Value::Null);
            match first_difference(expected, &committed_value, "$") {
                Some(difference) => failures.push(format!("{file}: {difference}")),
                None => failures.push(format!("{file}: formatting differs")),
            }
        }
    }
    if !failures.is_empty() {
        panic!(
            "live envelopes drifted from the committed fixtures (set {RECORD_ENV}=1 to re-record):\n{}",
            failures.join("\n")
        );
    }
}

fn first_difference(expected: &Value, committed: &Value, path: &str) -> Option<String> {
    match (expected, committed) {
        (Value::Object(expected_map), Value::Object(committed_map)) => {
            for (key, value) in expected_map {
                match committed_map.get(key) {
                    Some(committed_value) => {
                        if let Some(difference) =
                            first_difference(value, committed_value, &format!("{path}.{key}"))
                        {
                            return Some(difference);
                        }
                    }
                    None => {
                        return Some(format!("{path}.{key}: missing from the committed fixture"))
                    }
                }
            }
            committed_map
                .keys()
                .find(|key| !expected_map.contains_key(*key))
                .map(|key| format!("{path}.{key}: not produced by the live run"))
        }
        (Value::Array(expected_items), Value::Array(committed_items)) => {
            if expected_items.len() != committed_items.len() {
                return Some(format!(
                    "{path}: live run has {} items, committed fixture {}",
                    expected_items.len(),
                    committed_items.len()
                ));
            }
            expected_items
                .iter()
                .zip(committed_items)
                .find_map(|(expected, committed)| first_difference(expected, committed, path))
        }
        _ if expected == committed => None,
        _ => Some(format!("{path}: live {expected}, committed {committed}")),
    }
}

#[test]
fn live_pipeline_reproduces_the_committed_refresh_view_envelopes() {
    watchdog("refresh_live_chain", || {
        let mut live = Live::build();
        let recorder = run_scenario(&mut live);
        assert_eq!(recorder.recordings.len(), 12);
        verify_or_write(&recorder.recordings, recorder.manifest());
    });
}
