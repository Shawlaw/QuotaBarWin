//! Main-window close requests.
//!
//! The renderer owns the close flow so it can resolve unsaved settings before
//! the window hides. That only works while the renderer can run JavaScript:
//! once its WebView2 process is gone, the window can no longer be closed.
//!
//! Every request therefore carries a token that the renderer acknowledges as
//! soon as it arrives, before any dialog opens. A request for a webview known
//! to be gone is honored by the backend at once. A request that is not
//! acknowledged in time is honored when the timeout expires. Hiding a live
//! window keeps its page and any draft, so a renderer that answers late finds
//! everything as it left it.

use std::{
    collections::HashMap,
    sync::{
        mpsc::{self, RecvTimeoutError},
        Mutex, MutexGuard, OnceLock,
    },
    time::Duration,
};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

use crate::{
    config,
    logger::{LogLevel, LogSink},
    webview_health::{self, MAIN_WINDOW_LABEL},
};

/// How long the renderer has to acknowledge a close request.
const ACK_TIMEOUT: Duration = Duration::from_millis(2000);
const CLOSE_REQUESTED_EVENT: &str = "main-window-close-requested";

/// Sent to the renderer. The token comes back through
/// [`acknowledge_main_window_close`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct CloseRequest {
    token: u64,
}

#[derive(Debug, Default)]
struct CloseRequestTracker {
    pending: HashMap<u64, mpsc::Sender<()>>,
    next_token: u64,
}

impl CloseRequestTracker {
    /// Registers a request and returns its token together with the receiver
    /// that wakes up when the request is resolved.
    fn begin(&mut self) -> (u64, mpsc::Receiver<()>) {
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);
        let (sender, receiver) = mpsc::channel();
        self.pending.insert(token, sender);
        (token, receiver)
    }

    /// Resolves a request. Returns whether the token named a request that was
    /// still waiting.
    fn resolve(&mut self, token: u64) -> bool {
        self.pending.remove(&token).is_some()
    }
}

fn lock_tracker() -> MutexGuard<'static, CloseRequestTracker> {
    static TRACKER: OnceLock<Mutex<CloseRequestTracker>> = OnceLock::new();
    TRACKER
        .get_or_init(|| Mutex::new(CloseRequestTracker::default()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, PartialEq, Eq)]
enum AckOutcome {
    Acknowledged,
    TimedOut,
}

fn wait_for_ack(receiver: mpsc::Receiver<()>, timeout: Duration) -> AckOutcome {
    match receiver.recv_timeout(timeout) {
        // Resolving drops the request's sender, which wakes the waiter.
        Err(RecvTimeoutError::Timeout) => AckOutcome::TimedOut,
        _ => AckOutcome::Acknowledged,
    }
}

/// Handles a close request on the main window after the caller prevented the
/// native close: the renderer gets its turn, then the window hides.
pub(crate) fn request_close(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        return;
    };
    if webview_health::is_webview_dead(MAIN_WINDOW_LABEL) {
        log(
            app,
            LogLevel::Warn,
            "main window close requested while its webview is gone; hiding it directly",
        );
        hide_window(app, &window);
        return;
    }

    let (token, receiver) = lock_tracker().begin();
    let emit_result = app.emit(CLOSE_REQUESTED_EVENT, CloseRequest { token });
    log(
        app,
        LogLevel::Info,
        &format!(
            "main window close requested, forwarded to renderer emitOk={} requestId={token} ackTimeoutMs={}",
            emit_result.is_ok(),
            ACK_TIMEOUT.as_millis()
        ),
    );

    let app = app.clone();
    let window = window.clone();
    std::thread::spawn(move || {
        if wait_for_ack(receiver, ACK_TIMEOUT) == AckOutcome::TimedOut {
            lock_tracker().resolve(token);
            log(
                &app,
                LogLevel::Warn,
                &format!(
                    "main window close was not acknowledged within {}ms requestId={token}; hiding it directly",
                    ACK_TIMEOUT.as_millis()
                ),
            );
            hide_window(&app, &window);
        }
    });
}

fn hide_window(app: &AppHandle, window: &WebviewWindow) {
    let hidden = window.hide().and_then(|()| {
        // Called from a background thread, the hide reaches the window
        // later; report the state it settles on.
        for _ in 0..40 {
            if !window.is_visible().unwrap_or(false) {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        window.is_visible()
    });
    match hidden {
        Ok(visible_after) => log(
            app,
            LogLevel::Info,
            &format!("main window hidden by backend visibleAfter={visible_after}"),
        ),
        Err(error) => log(
            app,
            LogLevel::Warn,
            &format!("main window hide by backend failed error={error}"),
        ),
    }
}

/// Called by the renderer as soon as a close request arrives, before it
/// resolves unsaved changes.
#[tauri::command]
pub fn acknowledge_main_window_close(app: AppHandle, token: u64) -> bool {
    let acknowledged = lock_tracker().resolve(token);
    if acknowledged {
        log(
            &app,
            LogLevel::Info,
            &format!("main window close acknowledged by renderer requestId={token}"),
        );
    }
    acknowledged
}

fn log(app: &AppHandle, level: LogLevel, message: &str) {
    let Ok(path) = config::config_path_for_app(app) else {
        return;
    };
    let Ok(loaded) = config::load_or_create_config(&path) else {
        return;
    };
    let _ = LogSink::from_config_path(&path, &loaded.config).write(level, "app", message);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_acknowledged_request_wakes_its_waiter() {
        let mut tracker = CloseRequestTracker::default();
        let (token, receiver) = tracker.begin();

        assert!(tracker.resolve(token));
        assert_eq!(
            wait_for_ack(receiver, Duration::from_secs(5)),
            AckOutcome::Acknowledged
        );
        assert!(!tracker.resolve(token), "a request resolves only once");
    }

    #[test]
    fn an_unanswered_request_times_out_and_is_dropped() {
        let mut tracker = CloseRequestTracker::default();
        let (token, receiver) = tracker.begin();

        assert_eq!(
            wait_for_ack(receiver, Duration::from_millis(20)),
            AckOutcome::TimedOut
        );
        assert!(
            tracker.resolve(token),
            "the waiter drops the request it gave up on"
        );
        assert!(tracker.pending.is_empty());
    }

    #[test]
    fn requests_get_distinct_tokens_and_unknown_tokens_are_rejected() {
        let mut tracker = CloseRequestTracker::default();
        let (first, _first_receiver) = tracker.begin();
        let (second, _second_receiver) = tracker.begin();

        assert_ne!(first, second);
        assert!(!tracker.resolve(first + 10_000));
    }

    #[test]
    fn the_close_request_payload_carries_its_token() {
        assert_eq!(
            serde_json::to_value(CloseRequest { token: 7 }).expect("serializable"),
            serde_json::json!({ "token": 7 })
        );
    }
}
