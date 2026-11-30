use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    thread,
    time::Duration,
};

use tauri::{AppHandle, Emitter};

use crate::config::{config_path_for_app, load_or_create_config};

const MIN_REFRESH_INTERVAL_SECONDS: u64 = 10;
const INITIAL_REFRESH_DELAY: Duration = Duration::from_millis(750);
pub const SNAPSHOT_REFRESHED_EVENT: &str = "snapshot-refreshed";

static STARTED: AtomicBool = AtomicBool::new(false);
static WAKE_STATE: OnceLock<Arc<SchedulerWakeState>> = OnceLock::new();

struct SchedulerWakeState {
    generation: Mutex<u64>,
    /// Set by [`signal_config_changed`]: the next wake must run providers.
    /// Presentation-only changes use [`signal_schedule_changed`] instead and
    /// only recompute the interval.
    refresh_pending: AtomicBool,
    wake: Condvar,
}

struct WaitOutcome {
    generation: u64,
    timed_out: bool,
}

fn wake_state() -> Arc<SchedulerWakeState> {
    WAKE_STATE
        .get_or_init(|| {
            Arc::new(SchedulerWakeState {
                generation: Mutex::new(0),
                refresh_pending: AtomicBool::new(false),
                wake: Condvar::new(),
            })
        })
        .clone()
}

fn refresh_interval_delay(seconds: u64) -> Duration {
    Duration::from_secs(seconds.max(MIN_REFRESH_INTERVAL_SECONDS))
}

fn wake_scheduler(refresh_now: bool) {
    let Some(state) = WAKE_STATE.get() else {
        return;
    };
    if refresh_now {
        // A pending refresh must never be downgraded by a later
        // presentation-only save.
        state.refresh_pending.store(true, Ordering::SeqCst);
    }
    if let Ok(mut generation) = state.generation.lock() {
        *generation = generation.wrapping_add(1);
        state.wake.notify_one();
    }
}

/// Signals a config change that can affect provider output. The scheduler
/// refreshes all Providers immediately.
pub fn signal_config_changed() {
    wake_scheduler(true);
}

/// Signals a config change that only affects presentation (window order,
/// labels, tray/screenshot flags, theme, ...). The scheduler re-reads the
/// configured interval without running any Provider, so display updates never
/// wait for a quota refresh.
pub fn signal_schedule_changed() {
    wake_scheduler(false);
}

pub fn start(app: AppHandle) {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }

    let state = wake_state();
    thread::Builder::new()
        .name("quotabarwin-refresh-scheduler".to_string())
        .spawn(move || run_scheduler(app, state))
        .expect("failed to start refresh scheduler");
}

fn run_scheduler(app: AppHandle, state: Arc<SchedulerWakeState>) {
    let mut observed_generation = current_generation(&state);
    observed_generation =
        wait_for_next_tick(&state, INITIAL_REFRESH_DELAY, observed_generation).generation;
    loop {
        if let Err(error) = refresh_once(&app) {
            eprintln!("Background refresh failed: {error}");
        }

        loop {
            let delay = refresh_delay_for_app(&app).unwrap_or_else(|error| {
                eprintln!("Unable to load refresh interval: {error}");
                refresh_interval_delay(MIN_REFRESH_INTERVAL_SECONDS)
            });
            let outcome = wait_for_next_tick(&state, delay, observed_generation);
            observed_generation = outcome.generation;
            if outcome.timed_out {
                break;
            }
            if state.refresh_pending.swap(false, Ordering::SeqCst) {
                break;
            }
            // Presentation-only signal: loop again so the new interval is
            // applied without running any Provider.
        }
    }
}

fn refresh_once(app: &AppHandle) -> Result<(), String> {
    let path = config_path_for_app(app)?;
    // Same coordinator as every other entry: a tick joins the active round
    // instead of starting a second one, and waits for all targets so the
    // legacy event is emitted exactly once per completed round.
    let snapshot = crate::refresh_runtime::refresh_and_wait(
        &path,
        crate::refresh_coordinator::RequestScope::All,
        crate::refresh_coordinator::RefreshReason::Scheduled,
    )?;
    app.emit(SNAPSHOT_REFRESHED_EVENT, snapshot)
        .map_err(|error| error.to_string())
}

fn refresh_delay_for_app(app: &AppHandle) -> Result<Duration, String> {
    let path = config_path_for_app(app)?;
    let config = load_or_create_config(&path)?.config;
    Ok(refresh_interval_delay(config.refresh_interval_seconds))
}

fn current_generation(state: &SchedulerWakeState) -> u64 {
    state
        .generation
        .lock()
        .map(|generation| *generation)
        .unwrap_or(0)
}

fn wait_for_next_tick(
    state: &SchedulerWakeState,
    delay: Duration,
    observed_generation: u64,
) -> WaitOutcome {
    let Ok(generation) = state.generation.lock() else {
        thread::sleep(delay);
        return WaitOutcome {
            generation: observed_generation,
            timed_out: true,
        };
    };

    if *generation != observed_generation {
        return WaitOutcome {
            generation: *generation,
            timed_out: false,
        };
    }

    state
        .wake
        .wait_timeout_while(generation, delay, |generation| {
            *generation == observed_generation
        })
        .map(|(generation, timeout)| WaitOutcome {
            generation: *generation,
            timed_out: timeout.timed_out(),
        })
        .unwrap_or(WaitOutcome {
            generation: observed_generation,
            timed_out: true,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_interval_delay_clamps_to_minimum() {
        assert_eq!(refresh_interval_delay(0), Duration::from_secs(10));
        assert_eq!(refresh_interval_delay(5), Duration::from_secs(10));
        assert_eq!(refresh_interval_delay(120), Duration::from_secs(120));
    }
}
