//! Integration tests that drive the production pipeline end to end with real
//! child processes (stress, fairness, cross-process ownership). Test-only.
//!
//! Every scenario runs the real pipeline: the process-wide coordinator of
//! `refresh_runtime` with the real `ProductionRunner` spawning `node`
//! processes, the real `.refresh.quotaBarWin.lock` file lease and the real
//! `last_snapshot.quotaBarWin.json` writer. A genuine second process is
//! either the built `quotabarwin-cli.exe` (resolved from the test binary's
//! directory) or a spawned copy of this test binary (`#[ignore]` helper
//! tests, started explicitly with `--exact` and never part of a normal run).
//!
//! Ordering is established only by barriers — files, process exit, stdout
//! lines — and every wait is bounded. The only sleeps are the simulated
//! Provider latency inside the node scripts and the polling interval of
//! `wait_until`.
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use chrono::{DateTime, FixedOffset};
use rand::{rngs::StdRng, RngExt, SeedableRng};
use serde_json::json;

use crate::config::ProviderConfig;
use crate::quota::{AppSnapshot, ProviderSnapshot};
use crate::refresh_coordinator::{
    FinalizedRefresh, RefreshCoordinator, RefreshReason, RequestScope, Ticket,
};
use crate::refresh_durability::FileLegacyCacheReader;
use crate::refresh_runtime::{self, RefreshRequestPayload};
use crate::refresh_seams::LegacyCacheReader;
use crate::refresh_test_support::{inline_remote_provider, save_config, test_config};
use crate::refresh_types::{InstancePhase, RefreshRound, MAX_CONCURRENT_PROVIDER_RUNS};

const CONFIG_FILE_NAME: &str = "config.quotaBarWin.json";
const LOCK_FILE_NAME: &str = ".refresh.quotaBarWin.lock";
/// Startup of a spawned copy of the test binary (dynamic linking, harness init).
const CHILD_STARTUP: Duration = Duration::from_secs(30);
/// Error of every request made after [`refresh_runtime::shutdown`].
const SHUTDOWN_MESSAGE: &str = "refresh canceled: application is shutting down";
const OWNER_TEST_NAME: &str = "refresh_pipeline_tests::child_gui_owner";
const SHUTDOWN_TEST_NAME: &str = "refresh_pipeline_tests::child_shutdown_after_a_timed_out_round";

/// Set while the M18 stress drives the process-wide budget. The fairness
/// scenario needs all eight permits to itself, so under a parallel test run
/// it waits (bounded) for this to clear before each attempt.
static STRESS_RUNNING: AtomicBool = AtomicBool::new(false);

/// Sets [`STRESS_RUNNING`] and clears it again when dropped, including on a
/// panic inside the stress test.
struct StressMarker;

impl StressMarker {
    fn arm() -> Self {
        STRESS_RUNNING.store(true, Ordering::Release);
        Self
    }
}

impl Drop for StressMarker {
    fn drop(&mut self) {
        STRESS_RUNNING.store(false, Ordering::Release);
    }
}

fn stress_running() -> bool {
    STRESS_RUNNING.load(Ordering::Acquire)
}

// ---------------------------------------------------------------------------
// Bounded waits
// ---------------------------------------------------------------------------

/// Polls `ready` every 5 ms until it holds; `false` at the deadline. Only used
/// to observe a state another thread or process produces.
fn wait_until(timeout: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !ready() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Runs a test body on its own thread and fails the test when the body does
/// not finish within `limit` (a deadlock or a lost release can never hang the
/// suite). A panic inside the body is re-raised on the test thread.
fn watchdog<F: FnOnce() + Send + 'static>(name: &'static str, limit: Duration, body: F) {
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        body();
        let _ = tx.send(());
    });
    match rx.recv_timeout(limit) {
        Ok(()) => {}
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("watchdog: `{name}` did not finish within {limit:?}")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {}
    }
    if let Err(payload) = worker.join() {
        std::panic::resume_unwind(payload);
    }
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

fn config_path(temp: &tempfile::TempDir) -> PathBuf {
    temp.path().join(CONFIG_FILE_NAME)
}

fn provider_dir(config_dir: &Path, id: &str) -> PathBuf {
    crate::remote_provider_commands::remote_provider_dir_for_config_dir(config_dir, id)
}

fn provider_file(config_dir: &Path, id: &str, name: &str) -> PathBuf {
    provider_dir(config_dir, id).join(name)
}

fn write_source(config_dir: &Path, id: &str, source: &str) {
    fs::write(provider_dir(config_dir, id).join("provider.cjs"), source)
        .expect("write provider.cjs");
}

/// Non-empty lines of a file; 0 when it does not exist.
fn line_count(path: &Path) -> usize {
    fs::read_to_string(path)
        .map(|text| text.lines().filter(|line| !line.trim().is_empty()).count())
        .unwrap_or(0)
}

/// The first whitespace-separated token of every non-empty line, parsed as
/// the unix-millisecond stamp the scripts write.
fn stamps(path: &Path) -> Vec<u128> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            line.split_whitespace()
                .next()
                .and_then(|token| token.parse::<u128>().ok())
                .unwrap_or_else(|| panic!("malformed stamp line {line:?} in {}", path.display()))
        })
        .collect()
}

/// Unix-ms stamps of the `F <ms> <exit>` trace lines: when each execution
/// of the script ended.
fn finish_stamps(trace: &Path) -> Vec<u128> {
    fs::read_to_string(trace)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("F "))
        .filter_map(|line| line.split_whitespace().nth(1))
        .map(|stamp| stamp.parse().expect("finish stamp"))
        .collect()
}

/// The latest complete on-disk snapshot cache (`None` when absent or corrupt).
fn read_disk(config_path: &Path) -> Option<AppSnapshot> {
    FileLegacyCacheReader.read(config_path)
}

fn disk_row<'a>(snapshot: &'a AppSnapshot, id: &str) -> &'a ProviderSnapshot {
    snapshot
        .providers
        .iter()
        .find(|row| row.id == id)
        .unwrap_or_else(|| panic!("row {id} missing from {:?}", snapshot.providers))
}

fn used_percent(row: &ProviderSnapshot) -> f64 {
    row.windows[0].used_percent.expect("used percent")
}

fn parse_time(text: &str) -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(text)
        .unwrap_or_else(|error| panic!("invalid RFC 3339 stamp {text:?}: {error}"))
}

// ---------------------------------------------------------------------------
// Processes
// ---------------------------------------------------------------------------

/// `<target>/<profile>/quotabarwin-cli.exe`, the binary `cargo test` builds
/// for integration tests (it is a `[[bin]]` of this package). Resolved from
/// `OUT_DIR` (`<target>/<profile>/build/<pkg>-<hash>/out`), which is stable
/// for any target directory and does not depend on where the test executable
/// itself lives (on the GitHub runner the unit-test binary runs from under
/// `build/`, not from `deps/`). Falls back to the test executable's location.
fn cli_binary_path() -> PathBuf {
    let from_out_dir = std::env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .and_then(|out_dir| {
            out_dir
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .map(|profile_dir| profile_dir.join("quotabarwin-cli.exe"))
        })
        .filter(|path| path.is_file());
    let from_test_exe = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.parent()
                .and_then(Path::parent)
                .map(|dir| dir.join("quotabarwin-cli.exe"))
        })
        .filter(|path| path.is_file());
    let path = from_out_dir
        .or(from_test_exe)
        .unwrap_or_else(|| {
            panic!(
                "quotabarwin-cli.exe not found next to OUT_DIR ({:?}) or the test executable; build it first with `cargo build --manifest-path src-tauri/Cargo.toml --bin quotabarwin-cli`",
                std::env::var_os("OUT_DIR")
            )
        });
    path
}

/// A spawned process with its stdout lines on a channel (and logged) and its
/// stderr collected for diagnostics. Killed on drop, so a failing parent never
/// leaves a blocked helper behind.
struct ChildProcess {
    child: Child,
    lines: mpsc::Receiver<String>,
    log: Arc<Mutex<Vec<String>>>,
    stderr: Arc<Mutex<Vec<String>>>,
}

impl ChildProcess {
    fn spawn(mut command: Command) -> Self {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: the helper never flashes a console.
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn().expect("spawn child process");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (tx, rx) = mpsc::channel();
        let log = Arc::new(Mutex::new(Vec::new()));
        let logged = Arc::clone(&log);
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                logged
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(line.clone());
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let collected = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&collected);
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                sink.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(line);
            }
        });
        Self {
            child,
            lines: rx,
            log,
            stderr: collected,
        }
    }

    /// A spawned copy of this test binary running only the `#[ignore]` helper
    /// `test_name`, with the given environment.
    fn helper(test_name: &str, env: &[(&str, &str)]) -> Self {
        let mut command = Command::new(std::env::current_exe().expect("path of the test binary"));
        command.args([
            "--exact",
            test_name,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ]);
        for (key, value) in env {
            command.env(key, value);
        }
        Self::spawn(command)
    }

    /// The built CLI (`quotabarwin-cli.exe <args...>`).
    fn cli(args: &[&str]) -> Self {
        let mut command = Command::new(cli_binary_path());
        command.args(args);
        Self::spawn(command)
    }

    /// Next stdout line containing `marker` within `timeout`. The harness
    /// prefixes a helper's first line with its own `test ... ` text, so the
    /// payload is read with [`ChildProcess::payload`].
    fn next_line(&self, marker: &str, timeout: Duration) -> Option<String> {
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

    /// Everything after `marker` on a stdout line (trimmed).
    fn payload<'a>(line: &'a str, marker: &str) -> &'a str {
        line.split_once(marker)
            .map(|(_, rest)| rest.trim())
            .unwrap_or_default()
    }

    fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    /// Blocks until the process exits or `timeout` elapses (`None`).
    fn wait_exit(&mut self, timeout: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {}
                Err(error) => panic!("wait for child process: {error}"),
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Every stdout line received so far.
    fn stdout_so_far(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn stderr_text(&self) -> String {
        self.stderr
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .join("\n")
    }

    /// Waits for the exit and for stdout to reach EOF (the reader thread ends
    /// when the pipe closes). Panics with both streams when the process does
    /// not exit in time.
    fn finish(mut self, timeout: Duration) -> (ExitStatus, Vec<String>) {
        let status = self.wait_exit(timeout).unwrap_or_else(|| {
            panic!(
                "child process did not exit within {timeout:?}; stdout={:?} stderr={}",
                self.stdout_so_far(),
                self.stderr_text()
            )
        });
        let _ = status;
        loop {
            match self.lines.recv_timeout(CHILD_STARTUP) {
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!(
                        "stdout of the exited child never reached EOF; stderr={}",
                        self.stderr_text()
                    )
                }
            }
        }
        (status, self.stdout_so_far())
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The single JSON line the CLI wrote to stdout.
fn cli_json(lines: &[String]) -> serde_json::Value {
    let stdout: Vec<&str> = lines
        .iter()
        .map(String::as_str)
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(
        stdout.len(),
        1,
        "the CLI writes exactly one line: {stdout:?}"
    );
    serde_json::from_str(stdout[0]).expect("the CLI line is JSON")
}

fn cli_used_percent(json: &serde_json::Value, id: &str) -> f64 {
    let provider = json["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["id"] == json!(id))
        .unwrap_or_else(|| panic!("CLI output has no provider {id}: {json}"));
    provider["windows"][0]["usedPercent"]
        .as_f64()
        .expect("usedPercent")
}

fn cli_status<'a>(json: &'a serde_json::Value, id: &str) -> &'a str {
    json["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["id"] == json!(id))
        .unwrap_or_else(|| panic!("CLI output has no provider {id}: {json}"))["status"]
        .as_str()
        .expect("status")
}

/// Whether the process that was spawned around `spawned_at_unix_ms` is still
/// alive. A pid Windows handed to an unrelated process in the meantime (pid
/// reuse) does not count: the creation time must match the recorded spawn.
#[cfg(windows)]
fn process_alive(pid: u32, spawned_at_unix_ms: u128) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let filetime = || FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) =
        (filetime(), filetime(), filetime(), filetime());
    let mut exit_code: u32 = 0;
    // SAFETY: plain Win32 queries on a pid; the handle is closed again.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let queried =
        unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0 };
    let exit_queried = unsafe { GetExitCodeProcess(handle, &mut exit_code) } != 0;
    unsafe { CloseHandle(handle) };
    if !queried || !exit_queried || exit_code != STILL_ACTIVE as u32 {
        return false;
    }
    // 100 ns since 1601-01-01 → unix milliseconds.
    let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let created_unix_ms = (ticks as i128 - 116_444_736_000_000_000) / 10_000;
    created_unix_ms.abs_diff(spawned_at_unix_ms as i128) < 10_000
}

#[cfg(not(windows))]
fn process_alive(_pid: u32, _spawned_at_unix_ms: u128) -> bool {
    false
}

/// `(pid, spawn time unix ms)` of every grandchild the tree Provider spawned.
fn grandchildren(pid_file: &Path) -> Vec<(u32, u128)> {
    fs::read_to_string(pid_file)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let (pid, at) = line
                .split_once(' ')
                .unwrap_or_else(|| panic!("malformed grandchild record {line:?}"));
            (
                pid.trim().parse().expect("pid"),
                at.trim().parse().expect("spawn stamp"),
            )
        })
        .collect()
}

fn every_grandchild_gone(pid_file: &Path) -> bool {
    grandchildren(pid_file)
        .iter()
        .all(|(pid, at)| !process_alive(*pid, *at))
}

/// `KEY=value` observations a helper printed as `M20 KEY=value`.
fn observations(lines: &[String]) -> HashMap<String, String> {
    lines
        .iter()
        .filter_map(|line| line.split_once("M20 ").map(|(_, rest)| rest.trim()))
        .filter_map(|rest| rest.split_once('='))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect()
}

// ---------------------------------------------------------------------------
// Provider scripts
// ---------------------------------------------------------------------------

/// What a healthy script reports as `usedPercent`.
#[derive(Clone, Copy)]
enum Value {
    /// The same number on every execution (never triggers the optimistic-jump
    /// confirmation, which would run a second execution).
    Constant(f64),
    /// `10 + <executions of this script>`: strictly increasing, so a row
    /// tells which process produced it and a later process never confirms.
    Counter,
}

/// A `node` Provider script. Every execution first appends its start to
/// `started.txt` (one line per execution) and `S <unix-ms>` to `trace.txt`,
/// then optionally blocks on the `release.txt` barrier (bounded), sleeps
/// `delay_ms` (simulated latency) and either exits with status 1 or prints
/// one `weekly` window and appends `F <unix-ms> 0` to `trace.txt`.
struct Script {
    delay_ms: u64,
    barrier: bool,
    fail: bool,
    value: Value,
}

impl Script {
    fn source(&self) -> String {
        let barrier = if self.barrier {
            r#"
const deadline = Date.now() + 30000;
while (!fs.existsSync(path.join(dir, "release.txt"))) {
  if (Date.now() > deadline) { process.stderr.write("barrier timeout\n"); process.exit(3); }
  Atomics.wait(sleeper, 0, 0, 10);
}
"#
        } else {
            ""
        };
        let fail = if self.fail {
            r#"fs.appendFileSync(path.join(dir, "trace.txt"), "F " + Date.now() + " 1\n");
process.exit(1);"#
        } else {
            ""
        };
        let value = match self.value {
            Value::Constant(used) => format!("const used = {used};"),
            Value::Counter => r#"const counterFile = path.join(dir, "runs.txt");
const runs = Number(fs.existsSync(counterFile) ? fs.readFileSync(counterFile, "utf8") : "0") + 1;
fs.writeFileSync(counterFile, String(runs));
const used = Math.min(95, 10 + runs);"#
                .to_string(),
        };
        format!(
            r#"const fs = require("node:fs");
const path = require("node:path");
const dir = __dirname;
const sleeper = new Int32Array(new SharedArrayBuffer(4));
fs.appendFileSync(path.join(dir, "started.txt"), Date.now() + "\n");
fs.appendFileSync(path.join(dir, "trace.txt"), "S " + Date.now() + "\n");{barrier}
Atomics.wait(sleeper, 0, 0, {});
{fail}
{value}
console.log(JSON.stringify({{status:"ok",updatedAt:null,windows:[{{id:"weekly",label:"Weekly",usedPercent:used,confidence:"exact"}}]}}));
fs.appendFileSync(path.join(dir, "trace.txt"), "F " + Date.now() + " 0\n");
"#,
            self.delay_ms
        )
    }
}

/// A Provider whose script spawns a grandchild that inherits the pipes and
/// beats every 50 ms; the parent records `(pid, spawn time)` and then idles
/// until the host timeout tears the whole tree down.
const TREE_SOURCE: &str = r#"const { spawn } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");
const dir = __dirname;
const sleeper = new Int32Array(new SharedArrayBuffer(4));
fs.appendFileSync(path.join(dir, "started.txt"), Date.now() + "\n");
const grandchild = spawn(process.execPath, ["-e",
  "const fs = require('node:fs'); const path = require('node:path'); const beat = () => { try { fs.appendFileSync(path.join(process.cwd(), 'heartbeat.txt'), 'x'); } catch {} }; beat(); setInterval(beat, 50);"
], { stdio: "inherit" });
fs.appendFileSync(path.join(dir, "grandchild.pid"), grandchild.pid + " " + Date.now() + "\n");
const deadline = Date.now() + 60000;
while (Date.now() < deadline) { Atomics.wait(sleeper, 0, 0, 100); }
"#;

/// An installed `node` Provider whose cache lives beside `config_dir`.
fn node_provider(
    config_dir: &Path,
    id: &str,
    name: &str,
    enabled: bool,
    script: &Script,
) -> ProviderConfig {
    let dir = provider_dir(config_dir, id);
    fs::create_dir_all(&dir).expect("create provider dir");
    fs::write(
        dir.join("provider.json"),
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
    fs::write(dir.join("provider.cjs"), script.source()).expect("write provider source");
    let mut provider = inline_remote_provider(id, name);
    set_enabled(&mut provider, enabled);
    provider
}

fn set_enabled(provider: &mut ProviderConfig, enabled: bool) {
    let ProviderConfig::Remote { enabled: flag, .. } = provider;
    *flag = enabled;
}

fn set_timeout_seconds(provider: &mut ProviderConfig, seconds: u64) {
    let ProviderConfig::Remote {
        timeout_seconds, ..
    } = provider;
    *timeout_seconds = seconds;
}

fn provider_id(provider: &ProviderConfig) -> &str {
    match provider {
        ProviderConfig::Remote { id, .. } => id,
    }
}

fn is_enabled(provider: &ProviderConfig) -> bool {
    match provider {
        ProviderConfig::Remote { enabled, .. } => *enabled,
    }
}

fn provider_mut<'a>(providers: &'a mut [ProviderConfig], id: &str) -> &'a mut ProviderConfig {
    providers
        .iter_mut()
        .find(|provider| provider_id(provider) == id)
        .unwrap_or_else(|| panic!("provider {id} is configured"))
}

fn shuffle<T>(items: &mut [T], rng: &mut StdRng) {
    for index in (1..items.len()).rev() {
        items.swap(index, rng.random_range(0..=index));
    }
}

fn round_in<'a>(finalized: &'a FinalizedRefresh, ticket: Ticket) -> &'a RefreshRound {
    finalized
        .view
        .rounds
        .iter()
        .find(|round| round.refresh_id == ticket.refresh_id)
        .unwrap_or_else(|| panic!("round {} is in the view", ticket.refresh_id))
}

fn release(config_dir: &Path, id: &str) {
    fs::write(provider_file(config_dir, id, "release.txt"), "go").expect("release barrier");
}

/// Every execution of `id` started only after the previous one finished: the
/// trace alternates `S`/`F` and each `S` is later than the last `F`. Returns
/// the number of executions in the trace.
fn assert_never_overlapped(config_dir: &Path, id: &str) -> usize {
    let trace = provider_file(config_dir, id, "trace.txt");
    let text = fs::read_to_string(&trace).unwrap_or_else(|_| panic!("{id} has no trace"));
    let mut last_finish: Option<u128> = None;
    let mut executions = 0;
    for (index, line) in text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
    {
        let mut parts = line.split_whitespace();
        match (parts.next(), parts.next(), parts.next()) {
            (Some("S"), Some(stamp), None) if index % 2 == 0 => {
                let start: u128 = stamp.parse().expect("start stamp");
                if let Some(finish) = last_finish {
                    assert!(
                        start > finish,
                        "{id}: an execution started before the previous one finished"
                    );
                }
                executions += 1;
            }
            (Some("F"), Some(stamp), Some(_)) if index % 2 == 1 => {
                last_finish = Some(stamp.parse().expect("finish stamp"));
            }
            other => panic!("{id}: unexpected trace line {other:?}"),
        }
    }
    assert!(
        last_finish.is_some() || text.trim().is_empty(),
        "{id}: the last execution never finished"
    );
    executions
}

// ---------------------------------------------------------------------------
// M18 — real stress through the production pipeline
// ---------------------------------------------------------------------------

#[test]
fn m18_real_pipeline_stress_24_instances_50_rounds_stays_bounded() {
    watchdog("m18-real-stress", Duration::from_secs(150), || {
        let _marker = StressMarker::arm();
        const SEED: u64 = 0x5EED_1018;
        const DELAY_SEED: u64 = 0x0D31_A7C0;
        println!("m18 seed {SEED:#010x} (script delays seeded {DELAY_SEED:#010x})");
        let started = Instant::now();
        let temp = tempfile::tempdir().expect("temp dir");
        let config_dir = temp.path().to_path_buf();
        let path = config_path(&temp);
        let ids: Vec<String> = (1..=24).map(|index| format!("s{index:02}")).collect();
        let used = |index: usize| 5.0 + (index % 60) as f64;
        let mut delays = StdRng::seed_from_u64(DELAY_SEED);
        let delays_ms: Vec<u64> = (0..ids.len())
            .map(|_| delays.random_range(20..=80))
            .collect();
        let source = |index: usize, fail: bool| {
            Script {
                delay_ms: delays_ms[index],
                barrier: false,
                fail,
                value: Value::Constant(used(index)),
            }
            .source()
        };
        let mut providers: Vec<ProviderConfig> = ids
            .iter()
            .enumerate()
            .map(|(index, id)| {
                node_provider(
                    &config_dir,
                    id,
                    &format!("Stress {id}"),
                    true,
                    &Script {
                        delay_ms: delays_ms[index],
                        barrier: false,
                        fail: false,
                        value: Value::Constant(used(index)),
                    },
                )
            })
            .collect();
        let mut rng = StdRng::seed_from_u64(SEED);
        let mut enabled = vec![true; ids.len()];
        let mut healthy_rounds = vec![0usize; ids.len()];
        let mut failing_rounds = vec![0usize; ids.len()];
        let mut previous_refreshed_at: Option<DateTime<FixedOffset>> = None;
        let (mut reorders, mut toggles, mut failed_rounds) = (0, 0, 0);
        save_config(&path, &test_config(providers.clone()));
        let coordinator = refresh_runtime::coordinator();
        let peak_before = coordinator.peak_running();

        for round in 0..50 {
            let mut toggled: Option<usize> = None;
            if round > 0 && rng.random_bool(0.35) {
                shuffle(&mut providers, &mut rng);
                save_config(&path, &test_config(providers.clone()));
                refresh_runtime::config_changed(&path);
                reorders += 1;
            }
            if round > 0 && rng.random_bool(0.3) {
                let index = rng.random_range(0..ids.len());
                enabled[index] = !enabled[index];
                set_enabled(provider_mut(&mut providers, &ids[index]), enabled[index]);
                save_config(&path, &test_config(providers.clone()));
                refresh_runtime::config_changed(&path);
                toggles += 1;
                toggled = Some(index);
            }
            // One random enabled instance fails for this round: its
            // script exits 1 and the production runner retries it.
            let failing = if round > 0 && rng.random_bool(0.12) {
                let candidates: Vec<usize> = (0..ids.len())
                    .filter(|index| enabled[*index] && toggled != Some(*index))
                    .collect();
                let index = candidates[rng.random_range(0..candidates.len())];
                write_source(&config_dir, &ids[index], &source(index, true));
                failed_rounds += 1;
                Some(index)
            } else {
                None
            };

            refresh_runtime::refresh_and_wait(&path, RequestScope::All, RefreshReason::Manual)
                .unwrap_or_else(|error| panic!("round {round}: {error}"));

            if let Some(index) = failing {
                write_source(&config_dir, &ids[index], &source(index, false));
            }

            // The ticket ended terminal with exactly one outcome per target.
            let view = refresh_runtime::read_view(&path).expect("view");
            let state = view
                .rounds
                .iter()
                .max_by_key(|round| round.refresh_id)
                .expect("the round is kept in the view");
            let enabled_count = enabled.iter().filter(|flag| **flag).count();
            assert_eq!(
                (state.total, state.terminal),
                (enabled_count, enabled_count),
                "round {round}"
            );
            assert_eq!(
                (state.accepted, state.failed),
                (
                    enabled_count - failing.iter().count(),
                    failing.iter().count()
                ),
                "round {round}"
            );
            assert_eq!((state.superseded, state.canceled), (0, 0), "round {round}");
            assert!(state.finished_at.is_some(), "round {round}");

            // The disk cache is a complete snapshot of exactly the enabled
            // instances, in config order, each with this round's outcome.
            let disk = read_disk(&path).unwrap_or_else(|| panic!("round {round}: no disk cache"));
            assert_eq!(disk.schema_version, 1, "round {round}");
            let expected: Vec<&str> = providers
                .iter()
                .filter(|provider| is_enabled(provider))
                .map(|provider| provider_id(provider))
                .collect();
            let actual: Vec<&str> = disk.providers.iter().map(|row| row.id.as_str()).collect();
            assert_eq!(actual, expected, "round {round}: disk provider set");
            for row in &disk.providers {
                let index = ids.iter().position(|id| id == &row.id).expect("configured");
                assert!(
                    row.metadata.is_none(),
                    "round {round}: metadata is stripped"
                );
                assert_eq!(used_percent(row), used(index), "round {round}: {}", row.id);
                if Some(index) == failing {
                    assert_eq!(
                        row.status, "stale",
                        "round {round}: {} failed with cache",
                        row.id
                    );
                    assert!(
                        row.error.is_some(),
                        "round {round}: {} carries the error",
                        row.id
                    );
                } else {
                    assert_eq!(row.status, "ok", "round {round}: {}", row.id);
                    assert!(row.error.is_none(), "round {round}: {}", row.id);
                }
            }
            let refreshed_at = parse_time(&disk.refreshed_at);
            if let Some(previous) = previous_refreshed_at {
                assert!(refreshed_at > previous, "round {round}: refreshedAt moved");
            }
            previous_refreshed_at = Some(refreshed_at);
            for (index, is_enabled) in enabled.iter().enumerate() {
                if *is_enabled {
                    if Some(index) == failing {
                        failing_rounds[index] += 1;
                    } else {
                        healthy_rounds[index] += 1;
                    }
                }
            }
        }

        let peak = coordinator.peak_running();
        println!(
                "m18: 50 rounds in {:?}; {reorders} reorders, {toggles} enable toggles, {failed_rounds} failing rounds; peak_running {peak_before} -> {peak}",
                started.elapsed()
            );
        assert!(peak <= MAX_CONCURRENT_PROVIDER_RUNS, "peak_running {peak}");
        assert!(
            wait_until(Duration::from_secs(30), || coordinator.running_now() == 0),
            "permits leaked: running_now {}",
            coordinator.running_now()
        );
        // Exactly one flight per instance per enabled round: a healthy
        // flight is one execution, a failed flight is the initial attempt
        // plus one execution per retry delay of the production runner.
        let attempts = 1 + crate::provider_execution::RETRY_DELAYS.len();
        for (index, id) in ids.iter().enumerate() {
            let starts = line_count(&provider_file(&config_dir, id, "started.txt"));
            let expected = healthy_rounds[index] + attempts * failing_rounds[index];
            assert_eq!(
                starts, expected,
                "{id}: {starts} executions for {} healthy + {} failing rounds",
                healthy_rounds[index], failing_rounds[index]
            );
            let traced = assert_never_overlapped(&config_dir, id);
            assert_eq!(traced, starts, "{id}: every execution is in the trace");
        }
        let view = refresh_runtime::read_view(&path).expect("view");
        assert!(view.rounds.len() <= 16, "{} rounds kept", view.rounds.len());
        assert_eq!(
            view.instances.len(),
            enabled.iter().filter(|flag| **flag).count(),
            "the view lists exactly the enabled instances"
        );
        for instance in &view.instances {
            assert_eq!(
                instance.phase,
                InstancePhase::Idle,
                "{}",
                instance.instance_id
            );
            assert!(instance.outcome.is_some(), "{}", instance.instance_id);
        }
        assert_eq!(
            refresh_runtime::writer_last_error(&path),
            None,
            "writer error"
        );
        assert!(
            wait_until(Duration::from_secs(10), || {
                !refresh_runtime::ownership_is_held(&path)
            }),
            "the lease was not released after the last round"
        );
        assert!(
            started.elapsed() < Duration::from_secs(150),
            "m18 took {:?}",
            started.elapsed()
        );
    });
}

// ---------------------------------------------------------------------------
// M04 — real fairness across contexts
// ---------------------------------------------------------------------------

/// One run of the fairness scenario. `Err(())` when another test using the
/// shared coordinator took the freed permit (the budget is process-wide);
/// the caller then retries on fresh contexts.
fn fairness_attempt(coordinator: &Arc<RefreshCoordinator>) -> Result<(), ()> {
    const RUNNING: usize = 8;
    let temp_x = tempfile::tempdir().expect("temp dir");
    let temp_y = tempfile::tempdir().expect("temp dir");
    let (path_x, path_y) = (config_path(&temp_x), config_path(&temp_y));
    let x_ids: Vec<String> = (1..=10).map(|index| format!("x{index:02}")).collect();
    let held = Script {
        delay_ms: 0,
        barrier: true,
        fail: false,
        value: Value::Constant(30.0),
    };
    let providers_x: Vec<ProviderConfig> = x_ids
        .iter()
        .map(|id| node_provider(temp_x.path(), id, &format!("X {id}"), true, &held))
        .collect();
    let y = node_provider(
        temp_y.path(),
        "y01",
        "Y fast",
        true,
        &Script {
            delay_ms: 50,
            barrier: false,
            fail: false,
            value: Value::Constant(60.0),
        },
    );
    save_config(&path_x, &test_config(providers_x));
    save_config(&path_y, &test_config(vec![y]));
    let dir_x = temp_x.path();
    let started = |id: &str| line_count(&provider_file(dir_x, id, "started.txt"));
    let y_started = provider_file(temp_y.path(), "y01", "started.txt");

    // Context X: eight flights take the whole budget (the other two are not
    // requested yet).
    let mut x_tickets = Vec::new();
    for id in &x_ids[..RUNNING] {
        x_tickets.push(
            coordinator
                .request(
                    &path_x,
                    RequestScope::Single(id.clone()),
                    RefreshReason::Manual,
                )
                .expect("ticket"),
        );
    }
    assert!(
        wait_until(Duration::from_secs(60), || {
            x_ids[..RUNNING].iter().all(|id| started(id) == 1)
        }),
        "X's first eight never ran at the same time"
    );
    assert_eq!(
        coordinator.running_now(),
        MAX_CONCURRENT_PROVIDER_RUNS,
        "the process-wide budget is full, and every permit is X's"
    );
    assert!(refresh_runtime::ownership_is_held(&path_x));
    for (index, id) in x_ids.iter().enumerate() {
        assert_eq!(started(id), usize::from(index < RUNNING), "{id}");
    }

    // Context Y queues while the budget is full ...
    let ticket_y = coordinator
        .request(&path_y, RequestScope::All, RefreshReason::Api)
        .expect("ticket Y");
    // ... and only afterwards do X's ninth and tenth (the scheduler is FIFO
    // by queue time, `docs/refresh-pipeline.md` §4).
    for id in &x_ids[RUNNING..] {
        x_tickets.push(
            coordinator
                .request(
                    &path_x,
                    RequestScope::Single(id.clone()),
                    RefreshReason::Manual,
                )
                .expect("ticket"),
        );
    }
    assert!(
        wait_until(CHILD_STARTUP, || refresh_runtime::ownership_is_held(
            &path_y
        )),
        "Y never took its own ownership"
    );
    assert!(!y_started.exists(), "Y waits while every permit is taken");
    for id in &x_ids[RUNNING..] {
        assert_eq!(started(id), 0, "{id} waits while every permit is taken");
    }

    // One permit frees: FIFO by queue time hands it to Y. When another test's
    // flight took it instead, the budget was not ours alone: tear down and
    // let the caller retry.
    release(dir_x, &x_ids[0]);
    if !wait_until(Duration::from_millis(1500), || y_started.exists()) {
        for id in &x_ids[1..] {
            release(dir_x, id);
        }
        for ticket in &x_tickets {
            let _ = coordinator.await_ticket(&path_x, *ticket, Some(Duration::from_secs(30)));
        }
        let _ = coordinator.await_ticket(&path_y, ticket_y, Some(Duration::from_secs(30)));
        return Err(());
    }
    let finalized = coordinator.await_ticket(&path_y, ticket_y, Some(Duration::from_secs(2)));
    assert!(finalized.error.is_none(), "Y: {:?}", finalized.error);
    assert_eq!(round_in(&finalized, ticket_y).accepted, 1);
    for id in &x_ids[RUNNING..] {
        assert_eq!(started(id), 0, "Y finished before {id} started");
    }

    // Let X finish (the ninth and tenth too: they started on Y's freed
    // permit and the next one): every instance runs exactly once.
    for id in &x_ids[1..] {
        release(dir_x, id);
    }
    for ticket in x_tickets {
        let finalized = coordinator.await_ticket(&path_x, ticket, None);
        assert!(finalized.error.is_none(), "X: {:?}", finalized.error);
        assert_eq!(round_in(&finalized, ticket).accepted, 1);
    }
    for id in &x_ids {
        assert_eq!(started(id), 1, "{id} ran exactly once");
    }
    assert_eq!(line_count(&y_started), 1, "Y ran exactly once");
    // Causally: Y's execution finished before X's ninth and tenth began.
    let y_finished = finish_stamps(&provider_file(temp_y.path(), "y01", "trace.txt"))[0];
    for id in &x_ids[RUNNING..] {
        let x_start = stamps(&provider_file(dir_x, id, "started.txt"))[0];
        assert!(
            y_finished < x_start,
            "Y finished at {y_finished} before {id} started at {x_start}"
        );
    }
    assert!(coordinator.peak_running() <= MAX_CONCURRENT_PROVIDER_RUNS);
    assert!(wait_until(Duration::from_secs(30), || coordinator
        .running_now()
        == 0));
    assert!(wait_until(Duration::from_secs(10), || {
        !refresh_runtime::ownership_is_held(&path_x) && !refresh_runtime::ownership_is_held(&path_y)
    }));
    Ok(())
}

#[test]
fn m04_real_runner_shares_the_budget_fairly_across_contexts() {
    watchdog("m04-real-fairness", Duration::from_secs(200), || {
        let coordinator = refresh_runtime::coordinator();
        let peak_before = coordinator.peak_running();
        let mut attempt = 0;
        loop {
            attempt += 1;
            // Under a parallel test run the M18 stress may hold the budget.
            let stress = Instant::now();
            let _ = wait_until(Duration::from_secs(150), || !stress_running());
            if stress.elapsed() > Duration::from_secs(1) {
                println!(
                    "m04: waited {:?} for the stress test to release the budget",
                    stress.elapsed()
                );
            }
            match fairness_attempt(&coordinator) {
                Ok(()) => break,
                Err(()) if attempt < 5 => {
                    println!("m04: the shared budget was contended (attempt {attempt}); retrying");
                    let _ = wait_until(Duration::from_secs(2), || coordinator.running_now() == 0);
                }
                Err(()) => {
                    panic!("could not get an uncontended permit budget in {attempt} attempts")
                }
            }
        }
        println!(
            "m04: uncontended on attempt {attempt}; peak_running {peak_before} -> {}",
            coordinator.peak_running()
        );
    });
}

// ---------------------------------------------------------------------------
// M17 — two processes, one owner
// ---------------------------------------------------------------------------

/// Helper *process*: the GUI owner. Uses the production coordinator to
/// request all on a thread (`gui-slow` blocks on its file barrier while
/// `gui-fast` commits), reports through `QBW_TEST_READY` once this process
/// holds the owner lease and the barrier is engaged, waits for
/// `QBW_TEST_RELEASE`, then exits after its round finished and after
/// printing the cache it committed. A no-op without `QBW_TEST_CONFIG`;
/// spawned by the M17 tests, never part of a normal run.
#[test]
#[ignore]
fn child_gui_owner() {
    let Some(config) = std::env::var_os("QBW_TEST_CONFIG") else {
        return;
    };
    let release = PathBuf::from(std::env::var_os("QBW_TEST_RELEASE").expect("QBW_TEST_RELEASE"));
    let ready = PathBuf::from(std::env::var_os("QBW_TEST_READY").expect("QBW_TEST_READY"));
    let path = PathBuf::from(config);
    let config_dir = path.parent().expect("config dir").to_path_buf();
    let refresh_path = path.clone();
    let round = thread::spawn(move || {
        refresh_runtime::refresh_and_wait(&refresh_path, RequestScope::All, RefreshReason::Manual)
    });
    assert!(
        wait_until(CHILD_STARTUP, || refresh_runtime::ownership_is_held(&path)),
        "the owner never took the lease"
    );
    assert!(
        wait_until(CHILD_STARTUP, || provider_file(
            &config_dir,
            "gui-slow",
            "started.txt"
        )
        .exists()),
        "gui-slow never reached its barrier"
    );
    fs::write(&ready, "held").expect("write the ready file");
    assert!(
        wait_until(Duration::from_secs(60), || release.exists()),
        "the parent never released the owner"
    );
    let result = round.join().expect("round thread");
    // What this process committed, read from disk right after its round.
    let disk = read_disk(&path).expect("the owner wrote the cache");
    println!(
        "CHILD_ROUND {}",
        match &result {
            Ok(_) => "ok".to_string(),
            Err(error) => format!("error {error}"),
        }
    );
    println!(
        "CHILD_CACHE {}",
        serde_json::to_string(&disk).expect("serialize the cache")
    );
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn m17_cli_waits_for_the_gui_owner_then_starts_from_the_latest_disk() {
    watchdog("m17-cli-waits", Duration::from_secs(90), || {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_dir = temp.path().to_path_buf();
        let path = config_path(&temp);
        let counter = |delay_ms: u64, barrier: bool| Script {
            delay_ms,
            barrier,
            fail: false,
            value: Value::Counter,
        };
        let slow = node_provider(
            &config_dir,
            "gui-slow",
            "GUI slow",
            true,
            &counter(300, true),
        );
        let fast = node_provider(
            &config_dir,
            "gui-fast",
            "GUI fast",
            true,
            &counter(300, false),
        );
        save_config(&path, &test_config(vec![slow, fast]));
        let release = provider_file(&config_dir, "gui-slow", "release.txt");
        let ready = config_dir.join("child-ready.txt");
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let path_text = text(&path);
        let (release_text, ready_text) = (text(&release), text(&ready));
        let starts = |id: &str| line_count(&provider_file(&config_dir, id, "started.txt"));
        assert!(!refresh_runtime::ownership_is_held(&path));

        // The GUI owner (a second process) holds the lease with its slow
        // Provider on the barrier; its fast row is already on disk.
        let mut owner = ChildProcess::helper(
            OWNER_TEST_NAME,
            &[
                ("QBW_TEST_CONFIG", &path_text),
                ("QBW_TEST_RELEASE", &release_text),
                ("QBW_TEST_READY", &ready_text),
            ],
        );
        assert!(!owner.has_exited());
        assert!(
            wait_until(CHILD_STARTUP, || ready.exists()),
            "the GUI owner never signalled; stderr: {}",
            owner.stderr_text()
        );
        assert!(
            wait_until(CHILD_STARTUP, || {
                read_disk(&path)
                    .is_some_and(|disk| disk.providers.iter().any(|row| row.id == "gui-fast"))
            }),
            "the owner's fast row never reached the disk"
        );
        assert_eq!((starts("gui-slow"), starts("gui-fast")), (1, 1));
        let committed = read_disk(&path).expect("owner cache");
        assert_eq!(
            committed.providers.len(),
            1,
            "only gui-fast committed so far"
        );
        assert_eq!(used_percent(disk_row(&committed, "gui-fast")), 11.0);
        assert!(
            !refresh_runtime::ownership_is_held(&path),
            "the parent never owns the lease"
        );

        // The CLI (a third process) refreshes the same profile: it must wait
        // for the owner instead of running anything.
        let cli_started = Instant::now();
        let mut cli = ChildProcess::cli(&["get", "--refresh", "--config", &path_text]);
        assert!(
            cli.wait_exit(Duration::from_millis(1500)).is_none(),
            "the CLI ran while the owner held the lease"
        );
        assert_eq!(
            (starts("gui-slow"), starts("gui-fast")),
            (1, 1),
            "the CLI executed nothing while it was blocked"
        );
        assert!(!refresh_runtime::ownership_is_held(&path));
        assert!(!owner.has_exited());
        let still = read_disk(&path).expect("owner cache");
        assert_eq!(used_percent(disk_row(&still, "gui-fast")), 11.0);

        // Release the owner: its slow row commits, its round finishes and it
        // exits; only then does the CLI get the lease.
        fs::write(&release, "go").expect("release the owner");
        let (owner_status, owner_lines) = owner.finish(CHILD_STARTUP);
        assert!(
            owner_status.success(),
            "owner exited {owner_status}; stdout {owner_lines:?}"
        );
        let cache_line = owner_lines
            .iter()
            .find(|line| line.contains("CHILD_CACHE "))
            .expect("the owner reported its cache");
        let owner_cache: AppSnapshot =
            serde_json::from_str(ChildProcess::payload(cache_line, "CHILD_CACHE "))
                .expect("cache JSON");
        assert_eq!(owner_cache.providers.len(), 2);
        for id in ["gui-slow", "gui-fast"] {
            assert_eq!(used_percent(disk_row(&owner_cache, id)), 11.0, "{id}");
        }
        let (cli_status, cli_lines) = cli.finish(CHILD_STARTUP);
        let cli_wait = cli_started.elapsed();
        assert!(cli_status.success(), "CLI stdout {cli_lines:?}");
        let json = cli_json(&cli_lines);
        assert_eq!(json["dataSource"], json!("refresh"));
        assert!(
            parse_time(json["refreshedAt"].as_str().expect("refreshedAt"))
                > parse_time(&owner_cache.refreshed_at),
            "the CLI's refreshedAt {:?} must be later than the owner's committed cache {:?}",
            json["refreshedAt"],
            owner_cache.refreshed_at
        );
        // Its values come from its own run (one execution later than the
        // owner's), not copied from the owner's cache.
        assert_eq!(cli_used_percent(&json, "gui-slow"), 12.0);
        assert_eq!(cli_used_percent(&json, "gui-fast"), 12.0);
        assert_eq!((starts("gui-slow"), starts("gui-fast")), (2, 2));
        // Single owner at any moment: the owner's executions all finished
        // before the CLI's began.
        let owner_finished = ["gui-slow", "gui-fast"]
            .iter()
            .map(|id| finish_stamps(&provider_file(&config_dir, id, "trace.txt"))[0])
            .max()
            .unwrap();
        let cli_began = ["gui-slow", "gui-fast"]
            .iter()
            .map(|id| stamps(&provider_file(&config_dir, id, "started.txt"))[1])
            .min()
            .unwrap();
        assert!(
            owner_finished < cli_began,
            "owner finished at {owner_finished}, CLI began at {cli_began}"
        );

        // The parent never owned the lease: its store adopts the CLI's disk
        // baseline on the first read, without waiting for anything.
        let read_started = Instant::now();
        let snapshot = refresh_runtime::cached_snapshot(&path)
            .expect("cached read")
            .expect("the CLI's cache was adopted");
        let read_elapsed = read_started.elapsed();
        assert!(read_elapsed < Duration::from_secs(1), "{read_elapsed:?}");
        assert_eq!(used_percent(disk_row(&snapshot, "gui-slow")), 12.0);
        assert_eq!(used_percent(disk_row(&snapshot, "gui-fast")), 12.0);
        assert_eq!(snapshot.refreshed_at, json["refreshedAt"].as_str().unwrap());
        assert!(!refresh_runtime::ownership_is_held(&path));
        assert_eq!(
            (starts("gui-slow"), starts("gui-fast")),
            (2, 2),
            "the parent ran nothing"
        );
        println!(
            "m17: CLI blocked for {cli_wait:?} in total (>= 1.5 s on the lease); owner finished at {owner_finished}, CLI began {cli_began} ms later; parent adopted the disk in {read_elapsed:?}"
        );
    });
}

#[test]
fn m17_gui_cache_read_never_waits_for_the_cli() {
    watchdog("m17-cache-read", Duration::from_secs(90), || {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_dir = temp.path().to_path_buf();
        let path = config_path(&temp);
        let counter = |delay_ms: u64| Script {
            delay_ms,
            barrier: false,
            fail: false,
            value: Value::Counter,
        };
        let fast = node_provider(&config_dir, "gui-fast", "GUI fast", true, &counter(50));
        let slow = node_provider(&config_dir, "gui-slow", "GUI slow", true, &counter(3000));
        save_config(&path, &test_config(vec![slow, fast]));
        let path_text = path.to_string_lossy().into_owned();
        let starts = |id: &str| line_count(&provider_file(&config_dir, id, "started.txt"));
        let values = |snapshot: &AppSnapshot| {
            (
                used_percent(disk_row(snapshot, "gui-fast")),
                used_percent(disk_row(snapshot, "gui-slow")),
            )
        };

        // The parent's store has data of its own.
        let first =
            refresh_runtime::refresh_and_wait(&path, RequestScope::All, RefreshReason::Manual)
                .expect("first refresh");
        assert_eq!(values(&first), (11.0, 11.0));
        let first_refreshed_at = parse_time(&first.refreshed_at);
        assert!(
            wait_until(Duration::from_secs(10), || {
                !refresh_runtime::ownership_is_held(&path)
            }),
            "the parent did not release the lease after its round"
        );

        // The CLI owns the refresh and runs a 3 s Provider.
        let mut cli = ChildProcess::cli(&["get", "--refresh", "--config", &path_text]);
        assert!(
            wait_until(CHILD_STARTUP, || starts("gui-slow") == 2
                && starts("gui-fast") == 2),
            "the CLI never started its run; stderr: {}",
            cli.stderr_text()
        );
        assert!(!cli.has_exited());
        assert!(
            !refresh_runtime::ownership_is_held(&path),
            "the GUI holds no lease while the CLI owns the refresh"
        );
        let mut slowest = Duration::ZERO;
        for _ in 0..25 {
            let read_started = Instant::now();
            let snapshot = refresh_runtime::cached_snapshot(&path)
                .expect("cached read")
                .expect("the previous data");
            slowest = slowest.max(read_started.elapsed());
            assert_eq!(
                values(&snapshot),
                (11.0, 11.0),
                "the previous values while the CLI runs"
            );
        }
        let view_started = Instant::now();
        let _ = refresh_runtime::read_view(&path).expect("view");
        slowest = slowest.max(view_started.elapsed());
        assert!(
            !cli.has_exited(),
            "the reads must happen while the CLI still runs"
        );
        assert!(
            slowest < Duration::from_millis(500),
            "slowest read {slowest:?}"
        );

        let (status, lines) = cli.finish(CHILD_STARTUP);
        assert!(status.success(), "CLI stdout {lines:?}");
        let json = cli_json(&lines);
        assert_eq!(json["dataSource"], json!("refresh"));
        assert_eq!(cli_used_percent(&json, "gui-fast"), 12.0);
        assert_eq!(cli_used_percent(&json, "gui-slow"), 12.0);
        assert!(
            parse_time(json["refreshedAt"].as_str().unwrap()) > first_refreshed_at,
            "the CLI's round is later than the parent's"
        );
        let disk = read_disk(&path).expect("the CLI wrote the cache");
        assert_eq!(values(&disk), (12.0, 12.0));
        let view = refresh_runtime::read_view(&path).expect("view");
        println!(
            "m17: values right after the CLI exited: fast {} slow {} (a read never reloads another process's baseline)",
            used_percent(disk_row(view.snapshot.as_ref().expect("snapshot"), "gui-fast")),
            used_percent(disk_row(view.snapshot.as_ref().expect("snapshot"), "gui-slow"))
        );

        // The parent's next acquisition compares the disk stamp, finds it
        // changed and rebuilds the store from the CLI's rows. A
        // single-Provider round re-runs only `gui-fast`, so `gui-slow` can
        // only have changed through that reload.
        refresh_runtime::refresh_and_wait(
            &path,
            RequestScope::Single("gui-fast".to_string()),
            RefreshReason::Manual,
        )
        .expect("single refresh");
        let view = refresh_runtime::read_view(&path).expect("view");
        let snapshot = view.snapshot.as_ref().expect("snapshot");
        assert_eq!(
            values(snapshot),
            (13.0, 12.0),
            "the reloaded baseline carries the CLI's rows; only gui-fast was re-run"
        );
        assert_eq!(starts("gui-slow"), 2, "the parent never re-ran gui-slow");
        assert_eq!(starts("gui-fast"), 3);
        assert!(wait_until(Duration::from_secs(10), || {
            !refresh_runtime::ownership_is_held(&path)
        }));
        println!(
            "m17: slowest cached read while the CLI ran {slowest:?}; after the next acquisition fast {} slow {}",
            values(snapshot).0,
            values(snapshot).1
        );
    });
}

// ---------------------------------------------------------------------------
// M20 — real shutdown and cleanup
// ---------------------------------------------------------------------------

/// Helper *process*: runs a real round whose tree Provider times out, then
/// shuts the production pipeline down while holding the owner lease with a
/// live worker and process tree. Reports stamped `M20 KEY=value`
/// observations on stdout and exits once `QBW_TEST_EXIT` appears, so the
/// parent can inspect this process while it is still alive. A no-op without
/// `QBW_TEST_CONFIG`; spawned by the M20 test, never part of a normal run.
#[test]
#[ignore]
fn child_shutdown_after_a_timed_out_round() {
    let Some(config) = std::env::var_os("QBW_TEST_CONFIG") else {
        return;
    };
    let exit_signal = PathBuf::from(std::env::var_os("QBW_TEST_EXIT").expect("QBW_TEST_EXIT"));
    let path = PathBuf::from(config);
    let config_dir = path.parent().expect("config dir").to_path_buf();
    let coordinator = refresh_runtime::coordinator();
    let report = |key: &str, value: &str| println!("M20 {key}={value}");
    let pids = provider_file(&config_dir, "tree", "grandchild.pid");
    let heartbeat = provider_file(&config_dir, "tree", "heartbeat.txt");
    let tree_starts = || line_count(&provider_file(&config_dir, "tree", "started.txt"));

    // Phase 1: one real round; the tree Provider times out on every attempt
    // and the whole tree is torn down each time.
    let round_started = Instant::now();
    let snapshot =
        refresh_runtime::refresh_and_wait(&path, RequestScope::All, RefreshReason::Manual)
            .expect("the timed-out round still returns its snapshot");
    let tree = disk_row(&snapshot, "tree");
    report("ROUND1_TREE_STATUS", &tree.status);
    report(
        "ROUND1_MS",
        &round_started.elapsed().as_millis().to_string(),
    );
    assert_eq!(tree.status, "error", "{:?}", tree.error);
    assert!(
        tree.error
            .as_deref()
            .unwrap_or_default()
            .contains("timed out"),
        "{:?}",
        tree.error
    );
    assert!(
        wait_until(Duration::from_secs(10), || every_grandchild_gone(&pids)),
        "a grandchild survived the timed-out round"
    );
    report(
        "ROUND1_GRANDCHILDREN",
        &grandchildren(&pids).len().to_string(),
    );
    println!("M20 ROUND1_DONE=1");

    // Phase 2: shutdown while this process holds the owner lease and a real
    // worker with a live process tree is running.
    let refresh_path = path.clone();
    let round = thread::spawn(move || {
        refresh_runtime::refresh_and_wait(&refresh_path, RequestScope::All, RefreshReason::Manual)
    });
    assert!(
        wait_until(CHILD_STARTUP, || {
            refresh_runtime::ownership_is_held(&path) && tree_starts() >= 2
        }),
        "the second round never took the lease and started the tree"
    );
    let beats = fs::metadata(&heartbeat).map(|meta| meta.len()).unwrap_or(0);
    assert!(
        wait_until(Duration::from_secs(10), || {
            fs::metadata(&heartbeat).map(|meta| meta.len()).unwrap_or(0) > beats
        }),
        "the grandchild never beat"
    );
    report("HELD_BEFORE_SHUTDOWN", "1");
    refresh_runtime::shutdown();
    let stamp_after_shutdown = FileLegacyCacheReader.stamp(&path);
    assert!(!refresh_runtime::ownership_is_held(&path));
    report("HELD_AFTER_SHUTDOWN", "0");
    let error = refresh_runtime::request(&path, RefreshRequestPayload::All).err();
    report("REQUEST_ERROR", error.as_deref().unwrap_or("none"));
    assert_eq!(error.as_deref(), Some(SHUTDOWN_MESSAGE));
    let awaited = Instant::now();
    let finalized = round.join().expect("round thread");
    report("AWAIT_MS", &awaited.elapsed().as_millis().to_string());
    assert_eq!(
        finalized.as_ref().err().map(String::as_str),
        Some(SHUTDOWN_MESSAGE),
        "the interrupted round must end with the shutdown error"
    );
    assert!(
        awaited.elapsed() < Duration::from_secs(2),
        "the waiter hung for {:?}",
        awaited.elapsed()
    );
    // The real worker winds down on its own; nothing it produces is committed.
    assert!(
        wait_until(Duration::from_secs(60), || coordinator.running_now() == 0),
        "the worker never wound down (running_now {})",
        coordinator.running_now()
    );
    report("RUNNING_NOW", "0");
    assert!(!refresh_runtime::writer_alive(&path));
    assert!(
        wait_until(Duration::from_secs(10), || every_grandchild_gone(&pids)),
        "a grandchild survived the shutdown"
    );
    assert_eq!(
        FileLegacyCacheReader.stamp(&path),
        stamp_after_shutdown,
        "something was committed after the shutdown"
    );
    report("CACHE_UNCHANGED", "1");
    println!("M20 SHUTDOWN_DONE=1");
    assert!(
        wait_until(Duration::from_secs(120), || exit_signal.exists()),
        "the parent never signalled"
    );
}

#[test]
fn m20_shutdown_releases_the_owner_lock_and_no_orphan_remains() {
    watchdog("m20-shutdown", Duration::from_secs(150), || {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_dir = temp.path().to_path_buf();
        let path = config_path(&temp);
        let healthy = node_provider(
            &config_dir,
            "healthy",
            "Healthy",
            true,
            &Script {
                delay_ms: 50,
                barrier: false,
                fail: false,
                value: Value::Constant(40.0),
            },
        );
        let mut tree = node_provider(
            &config_dir,
            "tree",
            "Tree",
            true,
            &Script {
                delay_ms: 0,
                barrier: false,
                fail: false,
                value: Value::Constant(70.0),
            },
        );
        write_source(&config_dir, "tree", TREE_SOURCE);
        set_timeout_seconds(&mut tree, 2);
        save_config(&path, &test_config(vec![healthy, tree]));
        let exit_signal = config_dir.join("parent-done.txt");
        let path_text = path.to_string_lossy().into_owned();
        let exit_text = exit_signal.to_string_lossy().into_owned();
        let pids = provider_file(&config_dir, "tree", "grandchild.pid");

        // The helper runs the pipeline in its own process (shutdown is
        // process-wide and irreversible, so it must not run here).
        let helper = ChildProcess::helper(
            SHUTDOWN_TEST_NAME,
            &[
                ("QBW_TEST_CONFIG", &path_text),
                ("QBW_TEST_EXIT", &exit_text),
            ],
        );
        let reported = |helper: &ChildProcess, key: &str| -> String {
            observations(&helper.stdout_so_far())
                .get(key)
                .cloned()
                .unwrap_or_else(|| panic!("the helper did not report {key}"))
        };
        assert!(
            helper
                .next_line("M20 ROUND1_DONE=1", Duration::from_secs(120))
                .is_some(),
            "the helper never finished its timed-out round; stderr: {}",
            helper.stderr_text()
        );
        // Phase 1, re-checked from this process: the round timed out, the
        // tree is gone and its outcome is on disk.
        assert_eq!(reported(&helper, "ROUND1_TREE_STATUS"), "error");
        let phase1 = grandchildren(&pids);
        assert!(
            !phase1.is_empty() && phase1.iter().all(|(pid, at)| !process_alive(*pid, *at)),
            "a grandchild of the timed-out round is still alive: {phase1:?}"
        );
        let disk = read_disk(&path).expect("cache after the timed-out round");
        let ids: Vec<&str> = disk.providers.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["healthy", "tree"]);
        assert_eq!(
            (
                disk_row(&disk, "healthy").status.as_str(),
                used_percent(disk_row(&disk, "healthy"))
            ),
            ("ok", 40.0)
        );
        // A failure without previous data is an `error` row with no window:
        // never a fabricated percentage.
        let tree = disk_row(&disk, "tree");
        assert_eq!(tree.status, "error");
        assert!(tree.windows.is_empty(), "{:?}", tree.windows);
        assert_eq!(
            tree.diagnostics
                .as_ref()
                .and_then(|diagnostics| diagnostics.timed_out),
            Some(true)
        );

        // Phase 2: the helper shut the pipeline down while holding the lease.
        assert!(
            helper
                .next_line("M20 SHUTDOWN_DONE=1", Duration::from_secs(120))
                .is_some(),
            "the helper never finished shutting down; stderr: {}",
            helper.stderr_text()
        );
        let observed = observations(&helper.stdout_so_far());
        for (key, value) in [
            ("HELD_BEFORE_SHUTDOWN", "1"),
            ("HELD_AFTER_SHUTDOWN", "0"),
            ("REQUEST_ERROR", SHUTDOWN_MESSAGE),
            ("RUNNING_NOW", "0"),
            ("CACHE_UNCHANGED", "1"),
        ] {
            assert_eq!(
                observed.get(key).map(String::as_str),
                Some(value),
                "{key}: {observed:?}"
            );
        }
        let await_ms: u128 = observed["AWAIT_MS"].parse().expect("AWAIT_MS");
        assert!(await_ms < 2000, "the ticket wait hung for {await_ms} ms");
        let round1_ms: u128 = observed["ROUND1_MS"].parse().expect("ROUND1_MS");
        // Right after the shutdown: the timed-out row is still the one the
        // first round committed (the second round's tree never committed).
        let after_shutdown = read_disk(&path).expect("cache readable after shutdown");
        assert_eq!(disk_row(&after_shutdown, "tree"), tree, "the tree row");
        assert_eq!(used_percent(disk_row(&after_shutdown, "healthy")), 40.0);

        // While the shut-down helper is still alive its lease is free: this
        // process can take the owner lock ...
        let lock_path = config_dir.join(LOCK_FILE_NAME);
        let lease = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&lock_path)
            .expect("open the lock file");
        fs2::FileExt::try_lock_exclusive(&lease)
            .expect("the shut-down process still holds the owner lock");
        // ... and a second process reads the cache without needing it.
        let cli_started = Instant::now();
        let (status, lines) =
            ChildProcess::cli(&["get", "--cached", "--config", &path_text]).finish(CHILD_STARTUP);
        let cached_ms = cli_started.elapsed().as_millis();
        assert!(status.success(), "CLI stdout {lines:?}");
        let json = cli_json(&lines);
        assert_eq!(json["dataSource"], json!("cache"));
        assert_eq!(
            json["refreshedAt"].as_str(),
            Some(after_shutdown.refreshed_at.as_str()),
            "the second process reads the same cache"
        );
        assert_eq!(cli_used_percent(&json, "healthy"), 40.0);
        assert_eq!(cli_status(&json, "tree"), "error");
        let tree_windows = &json["providers"]
            .as_array()
            .expect("providers")
            .iter()
            .find(|provider| provider["id"] == json!("tree"))
            .expect("tree row")["windows"];
        assert_eq!(
            tree_windows.as_array().map(Vec::len),
            Some(0),
            "the timed-out row survived the shutdown unchanged"
        );
        fs2::FileExt::unlock(&lease).expect("unlock");
        drop(lease);
        fs::write(&exit_signal, "go").expect("signal the helper");
        let (status, lines) = helper.finish(CHILD_STARTUP);
        assert!(status.success(), "helper stdout {lines:?}");

        // No orphan remains and the cache is readable after the shutdown.
        let all = grandchildren(&pids);
        assert!(
            all.len() > phase1.len(),
            "the second round spawned its own tree: {} then {} grandchild records",
            phase1.len(),
            all.len()
        );
        assert!(
            all.iter().all(|(pid, at)| !process_alive(*pid, *at)),
            "a grandchild survived: {all:?}"
        );
        let disk_after = read_disk(&path).expect("cache readable after shutdown");
        assert_eq!(
            disk_after, after_shutdown,
            "the cache changed after the shutdown"
        );
        let lease = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .expect("open the lock file");
        fs2::FileExt::try_lock_exclusive(&lease).expect("the lease is free");
        println!(
            "m20: timed-out round {round1_ms} ms with {} grandchildren torn down; shutdown wait {await_ms} ms; {} grandchild records all gone; CLI --cached {cached_ms} ms while this process held the lock",
            phase1.len(),
            all.len()
        );
    });
}
