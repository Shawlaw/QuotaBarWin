//! Watches the WebView2 processes behind the app's webviews and restores them
//! when they fail.
//!
//! The renderer owns part of the window behavior: it hides the main window on
//! close after resolving unsaved settings, and it draws both windows. When a
//! WebView2 process exits, the native windows stay alive but lose their
//! content, and nothing that depends on JavaScript runs any more. This module
//! subscribes to the WebView2 process events from Rust, records what failed,
//! and restores the webviews without help from the renderer:
//!
//! - a renderer process that exited, or stayed unresponsive, reloads its
//!   window;
//! - the shared browser process exiting rebuilds every webview in place, so
//!   background refresh, the scheduler and the Local API keep running;
//! - when rebuilding fails, the app restarts itself. When failures keep
//!   coming, automatic recovery stops and leaves the restart to the tray menu.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

use tauri::{AppHandle, Manager, WebviewWindow};

use crate::{
    app_restart, config,
    logger::{LogLevel, LogSink},
    tray,
};

pub(crate) const MAIN_WINDOW_LABEL: &str = "main";

/// Every webview this module watches.
const MANAGED_LABELS: [&str; 2] = [MAIN_WINDOW_LABEL, tray::TRAY_POPUP_LABEL];
/// Gives the exited browser process time to release its child processes and
/// the user data folder before the webviews are created again.
const BROWSER_EXIT_SETTLE_DELAY: Duration = Duration::from_millis(750);
const WINDOW_DESTROY_TIMEOUT: Duration = Duration::from_secs(5);
const WINDOW_DESTROY_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// WebView2 reports an unresponsive renderer about every 15 seconds. One
/// report can be a busy moment; this many in a row mean the page is stuck.
const UNRESPONSIVE_REPORTS_BEFORE_RELOAD: u32 = 2;
/// Failures the app recovers from automatically inside the budget window. Once
/// it is spent the app stops retrying instead of looping on a fault that keeps
/// coming back.
const MAX_RECOVERIES: usize = 3;
const RECOVERY_BUDGET_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Reports of the same kind from other windows that arrive within this gap
/// belong to one failure: a renderer process shared by both windows exits
/// once, but every window on it reports.
const SAME_INCIDENT_GAP: Duration = Duration::from_secs(2);
const BUDGET_EXHAUSTED_SUFFIX: &str =
    "action=skipped reason=recoveryBudgetExhausted (restart QuotaBarWin from the tray menu)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessFailureKind {
    /// The browser process every webview shares: all of them lost their
    /// content and stay blank until they are recreated.
    BrowserExited,
    /// The process rendering this window's main frame exited.
    RendererExited,
    /// The process rendering this window's main frame stopped responding.
    RendererUnresponsive,
    /// GPU, utility, subframe and other helper processes. WebView2 recreates
    /// them without help.
    HelperExited,
}

impl ProcessFailureKind {
    /// `COREWEBVIEW2_PROCESS_FAILED_KIND` as a raw value, so the policy below
    /// can be tested without a live WebView2.
    fn from_raw(value: i32) -> Self {
        match value {
            0 => Self::BrowserExited,
            1 => Self::RendererExited,
            2 => Self::RendererUnresponsive,
            _ => Self::HelperExited,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::BrowserExited => "browserProcessExited",
            Self::RendererExited => "renderProcessExited",
            Self::RendererUnresponsive => "renderProcessUnresponsive",
            Self::HelperExited => "helperProcessExited",
        }
    }

    fn log_level(self) -> LogLevel {
        match self {
            Self::BrowserExited => LogLevel::Error,
            Self::RendererExited | Self::RendererUnresponsive => LogLevel::Warn,
            Self::HelperExited => LogLevel::Info,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecoveryAction {
    LeaveToWebView2,
    ReloadWindow,
    RebuildWebviews,
}

fn recovery_action(kind: ProcessFailureKind, unresponsive_reports: u32) -> RecoveryAction {
    match kind {
        ProcessFailureKind::BrowserExited => RecoveryAction::RebuildWebviews,
        ProcessFailureKind::RendererExited => RecoveryAction::ReloadWindow,
        ProcessFailureKind::RendererUnresponsive
            if unresponsive_reports >= UNRESPONSIVE_REPORTS_BEFORE_RELOAD =>
        {
            RecoveryAction::ReloadWindow
        }
        ProcessFailureKind::RendererUnresponsive | ProcessFailureKind::HelperExited => {
            RecoveryAction::LeaveToWebView2
        }
    }
}

#[derive(Debug, Default)]
struct RecoveryBudget {
    attempts: VecDeque<Instant>,
}

impl RecoveryBudget {
    fn try_consume(&mut self, now: Instant) -> bool {
        while self
            .attempts
            .front()
            .is_some_and(|attempt| now.duration_since(*attempt) >= RECOVERY_BUDGET_WINDOW)
        {
            self.attempts.pop_front();
        }
        if self.attempts.len() >= MAX_RECOVERIES {
            return false;
        }
        self.attempts.push_back(now);
        true
    }
}

/// A failure the budget was charged for, and the windows that reported it.
#[derive(Debug)]
struct Incident {
    kind: ProcessFailureKind,
    at: Instant,
    reporters: HashSet<String>,
}

#[derive(Debug, Default)]
struct HealthState {
    /// Incremented whenever the webviews are replaced. An event reported for
    /// an older generation describes a webview that no longer exists.
    generation: u64,
    /// Labels whose WebView2 content is gone and will not come back by itself.
    dead_labels: HashSet<String>,
    /// Consecutive `RenderProcessUnresponsive` reports per label.
    unresponsive_reports: HashMap<String, u32>,
    /// The failure the budget was last charged for.
    incident: Option<Incident>,
    budget: RecoveryBudget,
    /// Set while the windows are being replaced, so that the exit the runtime
    /// requests when a window disappears is refused.
    rebuilding: bool,
}

impl HealthState {
    /// Whether a recovery may run for this report. A failure is charged once:
    /// another window reporting it right behind the first runs on that charge.
    /// A window reporting again is always a new failure, so a page that crashes
    /// its renderer on every load cannot loop for free.
    fn charge_incident(&mut self, kind: ProcessFailureKind, label: &str, now: Instant) -> bool {
        if let Some(incident) = self.incident.as_mut() {
            if incident.kind == kind
                && now.duration_since(incident.at) < SAME_INCIDENT_GAP
                && !incident.reporters.contains(label)
            {
                incident.reporters.insert(label.to_string());
                return true;
            }
        }
        if !self.budget.try_consume(now) {
            // Nothing was charged, so later reports of this failure must not
            // join an older, paid one.
            self.incident = None;
            return false;
        }
        self.incident = Some(Incident {
            kind,
            at: now,
            reporters: HashSet::from([label.to_string()]),
        });
        true
    }
}

#[derive(Debug, PartialEq, Eq)]
enum FailurePlan {
    /// The reporting webview was already replaced.
    Superseded,
    Record {
        level: LogLevel,
        message: String,
    },
    ReloadWindow {
        message: String,
    },
    RebuildWebviews {
        message: String,
    },
    /// The webviews are gone and the recovery budget is spent: leave the
    /// restart to the user.
    GiveUp {
        message: String,
    },
}

fn plan_failure(
    state: &mut HealthState,
    label: &str,
    generation: u64,
    kind: ProcessFailureKind,
    details: &str,
    now: Instant,
) -> FailurePlan {
    if state.generation != generation {
        return FailurePlan::Superseded;
    }

    let unresponsive_reports = match kind {
        ProcessFailureKind::RendererUnresponsive => {
            let reports = state
                .unresponsive_reports
                .entry(label.to_string())
                .or_default();
            *reports += 1;
            *reports
        }
        ProcessFailureKind::RendererExited => {
            state.unresponsive_reports.insert(label.to_string(), 0);
            0
        }
        _ => 0,
    };
    let failure = format!("webview process failure label={label} {details}");

    match recovery_action(kind, unresponsive_reports) {
        RecoveryAction::LeaveToWebView2 => FailurePlan::Record {
            level: kind.log_level(),
            message: format!("{failure} action=none (WebView2 restores this process on its own)"),
        },
        RecoveryAction::ReloadWindow => {
            if state.charge_incident(kind, label, now) {
                state.unresponsive_reports.insert(label.to_string(), 0);
                FailurePlan::ReloadWindow {
                    message: format!("{failure} action=reloadWindow"),
                }
            } else {
                FailurePlan::Record {
                    level: LogLevel::Error,
                    message: format!("{failure} {BUDGET_EXHAUSTED_SUFFIX}"),
                }
            }
        }
        RecoveryAction::RebuildWebviews => {
            state.generation += 1;
            state
                .dead_labels
                .extend(MANAGED_LABELS.iter().map(|label| (*label).to_string()));
            if state.charge_incident(kind, label, now) {
                state.rebuilding = true;
                FailurePlan::RebuildWebviews {
                    message: format!("{failure} action=rebuildWebviews"),
                }
            } else {
                FailurePlan::GiveUp {
                    message: format!("{failure} {BUDGET_EXHAUSTED_SUFFIX}"),
                }
            }
        }
    }
}

fn state() -> &'static Mutex<HealthState> {
    static STATE: OnceLock<Mutex<HealthState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(HealthState::default()))
}

fn lock_state() -> MutexGuard<'static, HealthState> {
    state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether the label's WebView2 content is known to be gone, so nothing that
/// depends on the renderer can run for it.
pub(crate) fn is_webview_dead(label: &str) -> bool {
    lock_state().dead_labels.contains(label)
}

/// Whether the webviews are being replaced right now.
pub(crate) fn is_rebuilding() -> bool {
    lock_state().rebuilding
}

/// Subscribes to the WebView2 process events of every webview.
pub(crate) fn attach_managed_webviews(app: &AppHandle) {
    for label in MANAGED_LABELS {
        attach_webview(app, label);
    }
}

fn attach_webview(app: &AppHandle, label: &'static str) {
    let Some(window) = app.get_webview_window(label) else {
        log(
            app,
            LogLevel::Warn,
            &format!("process monitor not attached label={label} reason=missingWindow"),
        );
        return;
    };
    let generation = lock_state().generation;
    let subscriber_app = app.clone();
    // Runs on the UI thread as soon as the webview is available.
    let dispatched = window.with_webview(move |webview| {
        match subscribe(&subscriber_app, label, generation, &webview) {
            Ok(()) => log(
                &subscriber_app,
                LogLevel::Info,
                &format!("process monitor attached label={label} generation={generation}"),
            ),
            Err(error) => log(
                &subscriber_app,
                LogLevel::Warn,
                &format!("process monitor not attached label={label} error={error}"),
            ),
        }
    });
    if let Err(error) = dispatched {
        log(
            app,
            LogLevel::Warn,
            &format!("process monitor not attached label={label} error={error}"),
        );
    }
}

/// Runs for every process failure WebView2 reports, on the UI thread.
fn handle_failure(
    app: &AppHandle,
    label: &'static str,
    generation: u64,
    kind: ProcessFailureKind,
    details: &str,
) {
    let plan = plan_failure(
        &mut lock_state(),
        label,
        generation,
        kind,
        details,
        Instant::now(),
    );
    match plan {
        FailurePlan::Superseded => {}
        FailurePlan::GiveUp { message } => log(app, LogLevel::Error, &message),
        FailurePlan::Record { level, message } => log(app, level, &message),
        FailurePlan::ReloadWindow { message } => {
            log(app, kind.log_level(), &message);
            reload_webview(app, label);
        }
        FailurePlan::RebuildWebviews { message } => {
            log(app, kind.log_level(), &message);
            schedule_webview_rebuild(app.clone());
        }
    }
}

fn log(app: &AppHandle, level: LogLevel, message: &str) {
    let Ok(path) = config::config_path_for_app(app) else {
        return;
    };
    let Ok(loaded) = config::load_or_create_config(&path) else {
        return;
    };
    let _ = LogSink::from_config_path(&path, &loaded.config).write(level, "webview", message);
}

fn reload_webview(app: &AppHandle, label: &str) {
    let Some(window) = app.get_webview_window(label) else {
        log(
            app,
            LogLevel::Warn,
            &format!("webview reload skipped label={label} reason=missingWindow"),
        );
        return;
    };
    match window.reload() {
        Ok(()) => log(
            app,
            LogLevel::Info,
            &format!("webview reload requested label={label}"),
        ),
        Err(error) => log(
            app,
            LogLevel::Warn,
            &format!("webview reload failed label={label} error={error}"),
        ),
    }
}

/// Rebuilds the webviews after the browser process exited.
///
/// Runs on its own thread: WebView2 reports process failures on the UI
/// thread, which has to return to its message loop for windows to be
/// replaced.
fn schedule_webview_rebuild(app: AppHandle) {
    // A second report can arrive while an earlier rebuild is still replacing
    // windows. Let them take turns instead of tearing the windows down
    // together.
    static REBUILD_TURN: Mutex<()> = Mutex::new(());
    std::thread::spawn(move || {
        let _turn = REBUILD_TURN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::thread::sleep(BROWSER_EXIT_SETTLE_DELAY);
        let outcome = rebuild_webviews(&app);
        lock_state().rebuilding = false;
        match outcome {
            Ok(()) => {
                lock_state().dead_labels.clear();
                log(
                    &app,
                    LogLevel::Info,
                    "webview rebuild succeeded: every window was recreated and is monitored again",
                );
            }
            Err(error) => {
                log(
                    &app,
                    LogLevel::Error,
                    &format!("webview rebuild failed error={error}; restarting the app"),
                );
                app_restart::restart_app(&app, &app_restart::launch_arguments());
            }
        }
    });
}

fn rebuild_webviews(app: &AppHandle) -> Result<(), String> {
    let snapshots: HashMap<&str, Option<WindowSnapshot>> = MANAGED_LABELS
        .iter()
        .map(|label| {
            let snapshot = app
                .get_webview_window(label)
                .map(|window| WindowSnapshot::capture(&window));
            (*label, snapshot)
        })
        .collect();

    // At least one window has to exist at all times: destroying the last one
    // makes the runtime exit the app. The tray popup is replaced first and is
    // back before the main window is touched.
    for label in MANAGED_LABELS.into_iter().rev() {
        destroy_webview(app, label)?;
        rebuild_webview(app, label, snapshots[label].as_ref())?;
        attach_webview(app, label);
    }
    Ok(())
}

fn destroy_webview(app: &AppHandle, label: &str) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(label) {
        window
            .destroy()
            .map_err(|error| format!("destroying {label} failed: {error}"))?;
    }
    let deadline = Instant::now() + WINDOW_DESTROY_TIMEOUT;
    while app.get_webview_window(label).is_some() {
        if Instant::now() >= deadline {
            return Err(format!(
                "{label} was not destroyed within {}ms",
                WINDOW_DESTROY_TIMEOUT.as_millis()
            ));
        }
        std::thread::sleep(WINDOW_DESTROY_POLL_INTERVAL);
    }
    Ok(())
}

fn rebuild_webview(
    app: &AppHandle,
    label: &'static str,
    snapshot: Option<&WindowSnapshot>,
) -> Result<(), String> {
    if label == MAIN_WINDOW_LABEL {
        rebuild_main_window(app, snapshot)
    } else {
        tray::create_tray_popup_window(app)
            .map_err(|error| format!("recreating {label} failed: {error}"))
    }
}

fn rebuild_main_window(app: &AppHandle, snapshot: Option<&WindowSnapshot>) -> Result<(), String> {
    use tauri::WebviewWindowBuilder;

    let window_config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window_config| window_config.label == MAIN_WINDOW_LABEL)
        .ok_or_else(|| "the main window configuration is missing".to_string())?;
    let visible = snapshot.map(|snapshot| snapshot.visible).unwrap_or(true);
    let window = WebviewWindowBuilder::from_config(app, window_config)
        .and_then(|builder| builder.visible(visible).build())
        .map_err(|error| format!("recreating {MAIN_WINDOW_LABEL} failed: {error}"))?;
    if let Err(error) = crate::apply_window_title(app, &window) {
        log(
            app,
            LogLevel::Warn,
            &format!("restoring the main window title failed error={error}"),
        );
    }
    if let Some(snapshot) = snapshot {
        snapshot.restore(&window);
    }
    Ok(())
}

/// What the user would lose when the main window is recreated: its place on
/// screen, and whether it was showing.
struct WindowSnapshot {
    visible: bool,
    maximized: bool,
    /// The inner size, which is what `set_size` restores.
    size: Option<tauri::PhysicalSize<u32>>,
    position: Option<tauri::PhysicalPosition<i32>>,
}

impl WindowSnapshot {
    fn capture(window: &WebviewWindow) -> Self {
        let maximized = window.is_maximized().unwrap_or(false);
        // A minimized window reports an off-screen parking position.
        let geometry = (!maximized && !window.is_minimized().unwrap_or(false))
            .then(|| (window.inner_size().ok(), window.outer_position().ok()));
        Self {
            visible: window.is_visible().unwrap_or(false),
            maximized,
            size: geometry.and_then(|geometry| geometry.0),
            position: geometry.and_then(|geometry| geometry.1),
        }
    }

    fn restore(&self, window: &WebviewWindow) {
        if self.maximized {
            let _ = window.maximize();
            return;
        }
        if let Some(size) = self.size {
            let _ = window.set_size(size);
        }
        if let Some(position) = self.position {
            let _ = window.set_position(position);
        }
    }
}

/// Hooks the native WebView2 events of one webview. WebView2 keeps the
/// handlers alive and releases them together with the webview.
#[cfg(windows)]
fn subscribe(
    app: &AppHandle,
    label: &'static str,
    generation: u64,
    webview: &tauri::webview::PlatformWebview,
) -> Result<(), String> {
    use webview2_com::{
        BrowserProcessExitedEventHandler,
        Microsoft::Web::WebView2::Win32::ICoreWebView2Environment5, ProcessFailedEventHandler,
    };
    use windows_core::Interface;

    let core = unsafe { webview.controller().CoreWebView2() }
        .map_err(|error| format!("CoreWebView2 is unavailable: {error}"))?;

    let process_failed_app = app.clone();
    let handler = ProcessFailedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            let (kind, details) = describe_process_failure(&args);
            handle_failure(&process_failed_app, label, generation, kind, &details);
        }
        Ok(())
    }));
    let mut token = 0i64;
    unsafe { core.add_ProcessFailed(&handler, &mut token) }
        .map_err(|error| format!("add_ProcessFailed failed: {error}"))?;

    // `ProcessFailed` already covers a crashed browser process. The
    // environment event stays as a second net: it is raised whenever the
    // browser process goes away, whatever WebView2 could report per webview.
    let environment: ICoreWebView2Environment5 = webview
        .environment()
        .cast()
        .map_err(|error| format!("the WebView2 runtime is too old: {error}"))?;
    let browser_exited_app = app.clone();
    let handler = BrowserProcessExitedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            handle_browser_process_exited(&browser_exited_app, label, generation, &args);
        }
        Ok(())
    }));
    let mut token = 0i64;
    unsafe { environment.add_BrowserProcessExited(&handler, &mut token) }
        .map_err(|error| format!("add_BrowserProcessExited failed: {error}"))?;
    Ok(())
}

#[cfg(not(windows))]
fn subscribe(
    _app: &AppHandle,
    _label: &'static str,
    _generation: u64,
    _webview: &tauri::webview::PlatformWebview,
) -> Result<(), String> {
    Err("WebView2 process events are only available on Windows".to_string())
}

/// Reads a failure report into the log fields of one line.
#[cfg(windows)]
fn describe_process_failure(
    args: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2ProcessFailedEventArgs,
) -> (ProcessFailureKind, String) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2ProcessFailedEventArgs2, COREWEBVIEW2_PROCESS_FAILED_KIND,
        COREWEBVIEW2_PROCESS_FAILED_REASON,
    };
    use windows_core::Interface;

    unsafe {
        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
        let _ = args.ProcessFailedKind(&mut kind);
        let failure = ProcessFailureKind::from_raw(kind.0);
        let mut details = format!("kind={}", failure.name());
        if let Ok(extended) = args.cast::<ICoreWebView2ProcessFailedEventArgs2>() {
            let mut reason = COREWEBVIEW2_PROCESS_FAILED_REASON::default();
            if extended.Reason(&mut reason).is_ok() {
                details.push_str(" reason=");
                details.push_str(reason_name(reason));
            }
            let mut exit_code = 0i32;
            if extended.ExitCode(&mut exit_code).is_ok() {
                details.push_str(&format!(" exitCode={exit_code}"));
            }
        }
        (failure, details)
    }
}

#[cfg(windows)]
fn reason_name(
    reason: webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_REASON,
) -> &'static str {
    match reason.0 {
        0 => "unexpected",
        1 => "unresponsive",
        2 => "terminated",
        3 => "crashed",
        4 => "launchFailed",
        5 => "outOfMemory",
        6 => "profileDeleted",
        _ => "unknown",
    }
}

/// The environment reports every browser process exit, orderly or not. While
/// the app still owns webviews, the browser process going away is always a
/// failure: the windows lose their content either way, and an exit without a
/// crash report is exactly the case that leaves no trace elsewhere. The exits
/// the app causes itself, while replacing webviews, come from webviews of an
/// older generation and are superseded.
#[cfg(windows)]
fn handle_browser_process_exited(
    app: &AppHandle,
    label: &'static str,
    generation: u64,
    args: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2BrowserProcessExitedEventArgs,
) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND, COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND_FAILED,
    };

    let (exit_kind, browser_pid) = unsafe {
        let mut exit_kind = COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND::default();
        let _ = args.BrowserProcessExitKind(&mut exit_kind);
        let mut browser_pid = 0u32;
        let _ = args.BrowserProcessId(&mut browser_pid);
        let failed = exit_kind == COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND_FAILED;
        (if failed { "failed" } else { "normal" }, browser_pid)
    };
    handle_failure(
        app,
        label,
        generation,
        ProcessFailureKind::BrowserExited,
        &format!("kind=browserProcessExited browserPid={browser_pid} exitKind={exit_kind}"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const GENERATION: u64 = 0;
    /// Well past `SAME_INCIDENT_GAP`, so every call is a failure of its own.
    const SECONDS_BETWEEN_FAILURES: u64 = 5;

    /// A moment `seconds` from now, far enough apart to tell failures by.
    fn at(seconds: u64) -> Instant {
        Instant::now() + Duration::from_secs(seconds)
    }

    fn plan(
        state: &mut HealthState,
        label: &str,
        kind: ProcessFailureKind,
        now: Instant,
    ) -> FailurePlan {
        plan_failure(
            state,
            label,
            GENERATION,
            kind,
            &format!("kind={}", kind.name()),
            now,
        )
    }

    fn every_label() -> HashSet<String> {
        MANAGED_LABELS
            .iter()
            .map(|label| (*label).to_string())
            .collect()
    }

    /// Spends the whole budget on separate failures. Returns the time of the
    /// last charge.
    fn spend_budget(state: &mut HealthState) -> Instant {
        let mut charged_at = at(0);
        for failure in 0..MAX_RECOVERIES as u64 {
            charged_at = at(failure * SECONDS_BETWEEN_FAILURES);
            assert_eq!(
                plan(
                    state,
                    MAIN_WINDOW_LABEL,
                    ProcessFailureKind::RendererExited,
                    charged_at
                ),
                FailurePlan::ReloadWindow {
                    message: "webview process failure label=main kind=renderProcessExited action=reloadWindow".to_string()
                }
            );
        }
        assert_eq!(state.budget.attempts.len(), MAX_RECOVERIES);
        charged_at
    }

    #[test]
    #[cfg(windows)]
    fn failure_kinds_match_the_webview2_constants() {
        use webview2_com::Microsoft::Web::WebView2::Win32::*;

        assert_eq!(
            ProcessFailureKind::from_raw(COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED.0),
            ProcessFailureKind::BrowserExited
        );
        assert_eq!(
            ProcessFailureKind::from_raw(COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED.0),
            ProcessFailureKind::RendererExited
        );
        assert_eq!(
            ProcessFailureKind::from_raw(
                COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE.0
            ),
            ProcessFailureKind::RendererUnresponsive
        );
        for helper in [
            COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED,
        ] {
            assert_eq!(
                ProcessFailureKind::from_raw(helper.0),
                ProcessFailureKind::HelperExited
            );
        }
    }

    #[test]
    fn helper_process_failures_are_recorded_without_spending_the_budget() {
        let mut state = HealthState::default();

        let plan = plan(
            &mut state,
            tray::TRAY_POPUP_LABEL,
            ProcessFailureKind::HelperExited,
            at(0),
        );

        assert_eq!(
            plan,
            FailurePlan::Record {
                level: LogLevel::Info,
                message: "webview process failure label=tray-popup kind=helperProcessExited action=none (WebView2 restores this process on its own)".to_string()
            }
        );
        assert!(state.budget.attempts.is_empty());
        assert!(!state.rebuilding);
    }

    #[test]
    fn a_renderer_exit_reloads_only_its_window() {
        let mut state = HealthState::default();

        let plan = plan(
            &mut state,
            tray::TRAY_POPUP_LABEL,
            ProcessFailureKind::RendererExited,
            at(0),
        );

        assert_eq!(
            plan,
            FailurePlan::ReloadWindow {
                message:
                    "webview process failure label=tray-popup kind=renderProcessExited action=reloadWindow"
                        .to_string()
            }
        );
        assert!(state.dead_labels.is_empty());
        assert_eq!(state.generation, GENERATION);
        assert!(!state.rebuilding);
    }

    #[test]
    fn an_unresponsive_renderer_is_reloaded_only_after_repeated_reports() {
        let mut state = HealthState::default();

        let first = plan(
            &mut state,
            MAIN_WINDOW_LABEL,
            ProcessFailureKind::RendererUnresponsive,
            at(0),
        );
        assert!(matches!(
            first,
            FailurePlan::Record {
                level: LogLevel::Warn,
                ..
            }
        ));

        // WebView2 reports again about every 15 seconds while the page is stuck.
        let other_window = plan(
            &mut state,
            tray::TRAY_POPUP_LABEL,
            ProcessFailureKind::RendererUnresponsive,
            at(15),
        );
        assert!(
            matches!(other_window, FailurePlan::Record { .. }),
            "reports are counted per window"
        );

        let second = plan(
            &mut state,
            MAIN_WINDOW_LABEL,
            ProcessFailureKind::RendererUnresponsive,
            at(30),
        );
        assert!(matches!(second, FailurePlan::ReloadWindow { .. }));
        assert_eq!(state.unresponsive_reports[MAIN_WINDOW_LABEL], 0);
    }

    fn renderer_exit(state: &mut HealthState, label: &str, now: Instant) -> FailurePlan {
        plan(state, label, ProcessFailureKind::RendererExited, now)
    }

    #[test]
    fn one_failure_is_charged_once_however_many_windows_report_it() {
        let mut state = HealthState::default();

        // Both windows often render in one process. When it exits, each
        // window reports the same failure moments later.
        assert!(matches!(
            renderer_exit(&mut state, MAIN_WINDOW_LABEL, at(0)),
            FailurePlan::ReloadWindow { .. }
        ));
        assert!(matches!(
            renderer_exit(
                &mut state,
                tray::TRAY_POPUP_LABEL,
                at(0) + Duration::from_millis(200)
            ),
            FailurePlan::ReloadWindow { .. }
        ));
        assert_eq!(state.budget.attempts.len(), 1);

        // Another kind of failure right after is charged on its own.
        assert!(matches!(
            plan(
                &mut state,
                MAIN_WINDOW_LABEL,
                ProcessFailureKind::BrowserExited,
                at(0) + Duration::from_millis(400)
            ),
            FailurePlan::RebuildWebviews { .. }
        ));
        assert_eq!(state.budget.attempts.len(), 2);
    }

    #[test]
    fn a_window_that_keeps_failing_is_charged_every_time() {
        let mut state = HealthState::default();

        // A page that crashes its renderer on every load reports again right
        // after each reload.
        for attempt in 0..MAX_RECOVERIES {
            assert!(matches!(
                renderer_exit(
                    &mut state,
                    MAIN_WINDOW_LABEL,
                    at(0) + Duration::from_millis(300 * attempt as u64)
                ),
                FailurePlan::ReloadWindow { .. }
            ));
        }
        assert_eq!(state.budget.attempts.len(), MAX_RECOVERIES);

        // The next crash is not recovered, and neither is the other window's
        // copy of it: nothing was charged that it could join.
        assert!(matches!(
            renderer_exit(
                &mut state,
                MAIN_WINDOW_LABEL,
                at(0) + Duration::from_millis(1200)
            ),
            FailurePlan::Record {
                level: LogLevel::Error,
                ..
            }
        ));
        assert!(matches!(
            renderer_exit(
                &mut state,
                tray::TRAY_POPUP_LABEL,
                at(0) + Duration::from_millis(1250)
            ),
            FailurePlan::Record {
                level: LogLevel::Error,
                ..
            }
        ));
        assert_eq!(state.budget.attempts.len(), MAX_RECOVERIES);
    }

    #[test]
    fn a_browser_exit_rebuilds_every_webview_and_supersedes_the_other_reports() {
        let mut state = HealthState::default();

        let plan = plan(
            &mut state,
            tray::TRAY_POPUP_LABEL,
            ProcessFailureKind::BrowserExited,
            at(0),
        );

        assert!(matches!(plan, FailurePlan::RebuildWebviews { .. }));
        assert!(state.rebuilding);
        assert_eq!(state.dead_labels, every_label());
        assert_eq!(state.generation, GENERATION + 1);

        // Both webviews report the same browser exit. The second report
        // describes webviews that are already being replaced.
        let duplicate = plan_failure(
            &mut state,
            MAIN_WINDOW_LABEL,
            GENERATION,
            ProcessFailureKind::BrowserExited,
            "kind=browserProcessExited",
            at(0) + Duration::from_millis(200),
        );
        assert_eq!(duplicate, FailurePlan::Superseded);
        assert_eq!(state.budget.attempts.len(), 1);
    }

    #[test]
    fn recovery_stops_once_the_budget_is_spent() {
        let mut state = HealthState::default();
        let last_charge = spend_budget(&mut state);

        let renderer_exit = plan(
            &mut state,
            MAIN_WINDOW_LABEL,
            ProcessFailureKind::RendererExited,
            last_charge + Duration::from_secs(SECONDS_BETWEEN_FAILURES),
        );
        assert_eq!(
            renderer_exit,
            FailurePlan::Record {
                level: LogLevel::Error,
                message: format!(
                    "webview process failure label=main kind=renderProcessExited {BUDGET_EXHAUSTED_SUFFIX}"
                )
            }
        );

        // The content is still gone: the close button must not wait for a
        // renderer that will never answer.
        let browser_exit = plan(
            &mut state,
            MAIN_WINDOW_LABEL,
            ProcessFailureKind::BrowserExited,
            last_charge + Duration::from_secs(2 * SECONDS_BETWEEN_FAILURES),
        );
        assert_eq!(
            browser_exit,
            FailurePlan::GiveUp {
                message: format!(
                    "webview process failure label=main kind=browserProcessExited {BUDGET_EXHAUSTED_SUFFIX}"
                )
            }
        );
        assert_eq!(state.dead_labels, every_label());
        assert!(!state.rebuilding);

        // Later reports change nothing: the other window's copy of the
        // browser exit is superseded, and another renderer exit stays
        // unanswered too.
        assert_eq!(
            plan_failure(
                &mut state,
                tray::TRAY_POPUP_LABEL,
                GENERATION,
                ProcessFailureKind::BrowserExited,
                "kind=browserProcessExited",
                last_charge
                    + Duration::from_secs(2 * SECONDS_BETWEEN_FAILURES)
                    + Duration::from_millis(200)
            ),
            FailurePlan::Superseded
        );
        let generation = state.generation;
        assert!(matches!(
            plan_failure(
                &mut state,
                tray::TRAY_POPUP_LABEL,
                generation,
                ProcessFailureKind::RendererExited,
                "kind=renderProcessExited",
                last_charge + Duration::from_secs(3 * SECONDS_BETWEEN_FAILURES)
            ),
            FailurePlan::Record {
                level: LogLevel::Error,
                ..
            }
        ));
        assert_eq!(state.budget.attempts.len(), MAX_RECOVERIES);
    }

    #[test]
    fn the_budget_refills_after_its_window() {
        let mut state = HealthState::default();
        let last_charge = spend_budget(&mut state);

        let later = last_charge + RECOVERY_BUDGET_WINDOW;
        let plan = plan_failure(
            &mut state,
            MAIN_WINDOW_LABEL,
            GENERATION,
            ProcessFailureKind::RendererExited,
            "kind=renderProcessExited",
            later,
        );

        assert!(matches!(plan, FailurePlan::ReloadWindow { .. }));
        assert_eq!(state.budget.attempts.len(), 1);
    }
}
