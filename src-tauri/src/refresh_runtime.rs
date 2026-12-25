//! Production wiring of the refresh pipeline (`docs/refresh-pipeline.md` §9).
//!
//! One `RefreshCoordinator` per process serves every refresh entry: Tauri
//! commands, the background scheduler, the tray/main webviews, the in-process
//! Local Integration API, and the standalone CLI (which runs this same
//! coordinator in its own process with a no-op publisher). The legacy
//! functions in `quota.rs` are thin wrappers over it; there is no second
//! fetch path.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use serde::Deserialize;
use tauri::AppHandle;

use crate::provider_execution::ProductionRunner;
use crate::refresh_coordinator::{
    CoordinatorDeps, FinalizedRefresh, RefreshCoordinator, RefreshReason, RequestScope, Ticket,
};
use crate::refresh_durability::{
    FileLegacyCacheReader, FileOwnershipGate, FileSnapshotWriter, TransitionEventRecorder,
};
use crate::refresh_seams::{RefreshClock, RefreshStore, SystemClock, ViewPublisher};
use crate::refresh_types::RefreshView;
use crate::snapshot_store::SnapshotStore;

/// Tauri event carrying the authoritative `RefreshView` envelope.
pub const REFRESH_VIEW_UPDATED_EVENT: &str = "refresh-view-updated";

/// Payload of the `request_refresh` command (TypeScript
/// `RefreshRequestScope`): `{ scope: "all" }` or
/// `{ scope: "provider", providerId }`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", tag = "scope")]
pub enum RefreshRequestPayload {
    All,
    Provider {
        #[serde(rename = "providerId")]
        provider_id: String,
    },
}

impl From<RefreshRequestPayload> for RequestScope {
    fn from(payload: RefreshRequestPayload) -> Self {
        match payload {
            RefreshRequestPayload::All => Self::All,
            RefreshRequestPayload::Provider { provider_id } => Self::Single(provider_id),
        }
    }
}

/// Publishes views to the webviews. The handle is attached during app setup;
/// the CLI never attaches one, so publishing is a no-op there.
///
/// The Tauri event path is only compiled into the application (not into the
/// unit-test binary): it is the one reference that would otherwise link the
/// windowing runtime into `cargo test`, whose executable has no comctl32 v6
/// manifest and fails to start with `STATUS_ENTRYPOINT_NOT_FOUND`.
#[cfg(not(test))]
mod app_publisher {
    use super::*;
    use tauri::Emitter;

    pub(super) struct AppViewPublisher {
        pub app: OnceLock<AppHandle>,
    }

    impl ViewPublisher for AppViewPublisher {
        fn publish(&self, view: RefreshView) {
            if let Some(app) = self.app.get() {
                if let Err(error) = app.emit(REFRESH_VIEW_UPDATED_EVENT, view) {
                    eprintln!("Failed to publish refresh view: {error}");
                }
            }
        }
    }

    /// Connects the Tauri app so views are published to the webviews. Called
    /// once during setup, before any refresh can run.
    pub(super) fn attach(publisher: &AppViewPublisher, app: &AppHandle) {
        let _ = publisher.app.set(app.clone());
    }
}

#[cfg(test)]
mod app_publisher {
    use super::*;

    /// Test builds never publish anywhere.
    pub(super) struct AppViewPublisher;

    impl ViewPublisher for AppViewPublisher {
        fn publish(&self, _view: RefreshView) {}
    }
}

use app_publisher::AppViewPublisher;

struct Pipeline {
    coordinator: Arc<RefreshCoordinator>,
    writer: Arc<FileSnapshotWriter>,
    events: Arc<TransitionEventRecorder>,
    ownership: Arc<FileOwnershipGate>,
    publisher: Arc<AppViewPublisher>,
}

static PIPELINE: OnceLock<Pipeline> = OnceLock::new();

#[cfg(not(test))]
fn new_publisher() -> AppViewPublisher {
    AppViewPublisher {
        app: OnceLock::new(),
    }
}

#[cfg(test)]
fn new_publisher() -> AppViewPublisher {
    AppViewPublisher
}

fn pipeline() -> &'static Pipeline {
    PIPELINE.get_or_init(|| {
        let publisher = Arc::new(new_publisher());
        let ownership = Arc::new(FileOwnershipGate::new());
        let events = Arc::new(TransitionEventRecorder::new());
        // The writer resolves the cache location through the coordinator's
        // context registry, which is created after the writer (the
        // coordinator owns the writer through its dependencies).
        let registry: Arc<OnceLock<Arc<RefreshCoordinator>>> = Arc::new(OnceLock::new());
        let writer = Arc::new(FileSnapshotWriter::new({
            let registry = Arc::clone(&registry);
            move |context_key: &str| {
                registry
                    .get()
                    .and_then(|coordinator| coordinator.config_path_for_key(context_key))
                    .unwrap_or_else(|| PathBuf::from(context_key))
            }
        }));
        let store_clock: Arc<dyn RefreshClock> = Arc::new(SystemClock);
        let coordinator = RefreshCoordinator::new(CoordinatorDeps {
            runner: Arc::new(ProductionRunner),
            ownership: Arc::clone(&ownership) as _,
            writer: Arc::clone(&writer) as _,
            events: Arc::clone(&events) as _,
            publisher: Arc::clone(&publisher) as _,
            disk: Arc::new(FileLegacyCacheReader) as _,
            clock: Arc::new(SystemClock) as _,
            store_factory: Arc::new(move |config_path: &Path| {
                Box::new(SnapshotStore::new(
                    Arc::clone(&store_clock) as Arc<dyn RefreshClock>,
                    config_path,
                )) as Box<dyn RefreshStore>
            }),
        });
        let _ = registry.set(Arc::clone(&coordinator));
        Pipeline {
            coordinator,
            writer,
            events,
            ownership,
            publisher,
        }
    })
}

/// The process-wide coordinator.
pub fn coordinator() -> Arc<RefreshCoordinator> {
    Arc::clone(&pipeline().coordinator)
}

/// Connects the Tauri app so views are published to the webviews. Called once
/// during setup, before any refresh can run.
#[cfg(not(test))]
pub fn attach_app(app: &AppHandle) {
    app_publisher::attach(&pipeline().publisher, app);
}

#[cfg(test)]
pub fn attach_app(_app: &AppHandle) {}

/// Read-only authoritative view; no network, never waits for the refresh
/// owner lock (§9 `get_refresh_view`).
pub fn read_view(config_path: &Path) -> Result<RefreshView, String> {
    coordinator().read_view(config_path)
}

/// `get_refresh_view` Tauri command (synchronous, returns immediately).
#[tauri::command]
pub fn get_refresh_view(app: AppHandle) -> Result<RefreshView, String> {
    let path = crate::config::config_path_for_app(&app)?;
    read_view(&path)
}

/// `request_refresh` Tauri command: registers a ticket and answers with the
/// current view right away; the UI follows `refresh-view-updated`.
#[tauri::command]
pub fn request_refresh(
    app: AppHandle,
    scope: RefreshRequestPayload,
) -> Result<RefreshView, String> {
    let path = crate::config::config_path_for_app(&app)?;
    request(&path, scope)
}

/// Registers a refresh ticket and answers with the current view immediately
/// (§9 `request_refresh`).
pub fn request(config_path: &Path, payload: RefreshRequestPayload) -> Result<RefreshView, String> {
    let coordinator = coordinator();
    let ticket = coordinator.request(config_path, payload.into(), RefreshReason::Manual)?;
    let _ = ticket;
    coordinator.read_view(config_path)
}

/// Legacy full/single refresh entry: blocks until the ticket's targets are all
/// terminal and the legacy durability/side effects are done. Must run off the
/// UI and async-reactor threads.
pub fn refresh_and_wait(
    config_path: &Path,
    scope: RequestScope,
    reason: RefreshReason,
) -> Result<crate::quota::AppSnapshot, String> {
    let coordinator = coordinator();
    let ticket: Ticket = coordinator.request(config_path, scope, reason)?;
    let FinalizedRefresh {
        snapshot, error, ..
    } = coordinator.await_ticket(config_path, ticket, None);
    match (error, snapshot) {
        (Some(error), _) => Err(error),
        (None, Some(snapshot)) => Ok(snapshot),
        (None, None) => Err("No quota snapshot is available".to_string()),
    }
}

/// Legacy cached read: the latest accepted (possibly mixed old/new) snapshot,
/// or `None` before any data exists.
pub fn cached_snapshot(config_path: &Path) -> Result<Option<crate::quota::AppSnapshot>, String> {
    coordinator()
        .read_view(config_path)
        .map(|view| view.snapshot)
}

/// Config writers call this after a save, outside `CONFIG_WRITE_MUTEX`.
pub fn config_changed(config_path: &Path) {
    coordinator().config_changed(config_path);
}

/// A managed secret of `instance_id` was written. The store invalidates the
/// instance's generation (its rows are dropped at once), and the instance is
/// re-requested right away — otherwise its card would stay unknown until the
/// next scheduler tick. Joins an active round for that instance.
pub fn credentials_changed(config_path: &Path, instance_id: &str) {
    let coordinator = coordinator();
    coordinator.credentials_changed(config_path, instance_id);
    match coordinator.request(
        config_path,
        RequestScope::Single(instance_id.to_string()),
        RefreshReason::Manual,
    ) {
        Ok(_) => {}
        Err(error) => eprintln!("Refresh after a credential change was not scheduled: {error}"),
    }
}

/// Application shutdown: stop accepting work, wake waiters, drain the writer
/// and the event recorder (bounded), release the refresh owner lock.
pub fn shutdown() {
    crate::provider_execution::SHUTDOWN_REQUESTED.store(true, std::sync::atomic::Ordering::Relaxed);
    let pipeline = pipeline();
    pipeline.coordinator.shutdown();
    pipeline.writer.shutdown();
    pipeline.events.shutdown();
    Arc::clone(&pipeline.ownership).release_all();
}

/// Test diagnostics: whether this process currently holds the cross-process
/// refresh owner lock of the given config's context.
#[cfg(test)]
pub fn ownership_is_held(config_path: &Path) -> bool {
    let key = crate::refresh_types::context_key(config_path);
    pipeline().ownership.is_held(&key)
}

/// Test diagnostics: whether a writer thread is alive for the context.
#[cfg(test)]
pub fn writer_alive(config_path: &Path) -> bool {
    let key = crate::refresh_types::context_key(config_path);
    pipeline().writer.writer_alive(&key)
}

/// Test diagnostics: redacted last write error of the context.
#[cfg(test)]
pub fn writer_last_error(config_path: &Path) -> Option<String> {
    let key = crate::refresh_types::context_key(config_path);
    pipeline().writer.last_error(&key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_payload_maps_to_the_coordinator_scope() {
        assert_eq!(
            RequestScope::from(RefreshRequestPayload::All),
            RequestScope::All
        );
        assert_eq!(
            RequestScope::from(RefreshRequestPayload::Provider {
                provider_id: "remote-a".to_string()
            }),
            RequestScope::Single("remote-a".to_string())
        );
    }

    #[test]
    fn request_payload_accepts_the_typescript_shapes() {
        assert_eq!(
            serde_json::from_str::<RefreshRequestPayload>(r#"{"scope":"all"}"#).unwrap(),
            RefreshRequestPayload::All
        );
        assert_eq!(
            serde_json::from_str::<RefreshRequestPayload>(
                r#"{"scope":"provider","providerId":"remote-a"}"#
            )
            .unwrap(),
            RefreshRequestPayload::Provider {
                provider_id: "remote-a".to_string()
            }
        );
        assert!(serde_json::from_str::<RefreshRequestPayload>(r#"{"scope":"bogus"}"#).is_err());
        assert!(serde_json::from_str::<RefreshRequestPayload>(r#"{}"#).is_err());
    }

    #[test]
    fn the_pipeline_is_one_process_wide_coordinator() {
        assert!(Arc::ptr_eq(&coordinator(), &coordinator()));
    }
}
