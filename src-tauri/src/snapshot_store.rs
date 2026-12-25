//! Authoritative per-context snapshot store for the refresh pipeline
//! (`docs/refresh-pipeline.md` §2, §3, §5): rows with owner mapping,
//! per-instance generation, monotonic revision and the legacy/progressive
//! projections.
//!
//! The store is the only authority for the accepted Provider rows of one
//! ContextKey. Every commit merges exactly one instance's complete output
//! group into the *latest* state (never a batch captured by a worker), row
//! order follows the current config order, and every change assigns the next
//! revision. A/B commits in any order never overwrite each other.
//!
//! Generation signatures (§3) are SHA-256 digests of canonical JSON over the
//! Provider's refresh-relevant config plus the `(len, mtime)` fingerprint of
//! the credential files its bindings reference. Only file metadata is stat'ed
//! (never contents) and the signature never leaves the store: it is redacted
//! in `Debug` and absent from views, transitions and logs.
#![allow(dead_code)] // Wired into the refresh coordinator (T03) and entries (T06).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::config::{AppConfig, ProviderConfig};
use crate::proxy::ProxyConfig;
use crate::quota::{AppSnapshot, ProviderSnapshot};
use crate::refresh_seams::{
    CommitResult, ConfigSync, FlightCommit, RefreshClock, RefreshStore, RejectReason, RunFailure,
    Transition,
};
use crate::refresh_types::{
    context_key, InstancePhase, RefreshInstance, RefreshRound, RefreshView, TerminalOutcome,
    REFRESH_VIEW_SCHEMA_VERSION,
};

/// `(len, mtime)` of a referenced credential file: metadata only, never
/// contents (§3). `None` when the file is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct FileStamp {
    len: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
}

/// Canonical identity-set inputs (§3 "身份集"): a change drops the rows.
#[derive(Serialize)]
struct IdentityInputs<'a> {
    version: Option<&'a str>,
    manifest_url: &'a str,
    source_url: &'a str,
    provider_dir: Option<&'a str>,
    runtime: &'a str,
    resolved_runtime: Option<&'a str>,
    trusted_checksum: Option<&'a str>,
    /// Binding expressions (never resolved values), sorted by key.
    env_vars: BTreeMap<&'a str, &'a str>,
    /// Referenced credential files keyed by the binding expression.
    credentials: BTreeMap<&'a str, Option<FileStamp>>,
}

/// Canonical proxy/timeout inputs (§3): a change keeps the rows as stale.
#[derive(Serialize)]
struct TransportInputs<'a> {
    proxy_url: Option<&'a str>,
    timeout_seconds: u64,
    network_proxy: Option<&'a ProxyConfig>,
}

/// The internal `(generation, signature)` pair's signature half. Kept as two
/// digests so a change can be classified as identity-set or transport-only.
#[derive(Clone, PartialEq, Eq)]
struct Signature {
    identity: String,
    transport: String,
}

impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Signature(<redacted>)")
    }
}

/// How a generation bump treats the instance's accepted rows (§3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BumpPolicy {
    /// Identity-set change: drop the rows (unknown until the new generation
    /// is accepted), forget the old identity's success time.
    DropRows,
    /// Proxy/timeout-only change: keep the rows, show them as stale.
    KeepRowsStale,
}

/// Per-instance progress state (§3, §5).
#[derive(Debug, Clone, PartialEq)]
struct InstanceState {
    generation: u64,
    signature: Signature,
    phase: InstancePhase,
    flight_id: Option<u64>,
    last_attempt_at: Option<String>,
    last_success_at: Option<String>,
    outcome: Option<TerminalOutcome>,
    stale: bool,
    row_ids: Vec<String>,
    /// Sticky for the process lifetime: legacy rows are never adopted again
    /// (they may belong to a previous account).
    generation_advanced_in_process: bool,
    /// Whether the instance was enabled in the config at the last sync.
    /// Disabled/deleted entries are tombstones; re-enabling bumps.
    enabled: bool,
    /// The config this instance was last synced under, for the
    /// `visibleWindowIds` expansion rule (§3): restoring a window the runner
    /// dropped needs fresh data.
    last_config: Option<ProviderConfig>,
    /// Redacted reason of the latest failed attempt without an error row.
    last_error: Option<String>,
}

impl InstanceState {
    fn fresh(signature: Signature, config: &ProviderConfig) -> Self {
        Self {
            generation: 1,
            signature,
            phase: InstancePhase::Idle,
            flight_id: None,
            last_attempt_at: None,
            last_success_at: None,
            outcome: None,
            stale: false,
            row_ids: Vec::new(),
            generation_advanced_in_process: false,
            enabled: true,
            last_config: Some(config.clone()),
            last_error: None,
        }
    }

    fn refresh_instance(&self, instance_id: &str) -> RefreshInstance {
        RefreshInstance {
            instance_id: instance_id.to_string(),
            generation: self.generation,
            phase: self.phase,
            flight_id: self.flight_id,
            last_attempt_at: self.last_attempt_at.clone(),
            last_success_at: self.last_success_at.clone(),
            outcome: self.outcome,
            stale: self.stale,
            row_ids: self.row_ids.clone(),
            last_error: self.last_error.clone(),
        }
    }
}

/// Authoritative per-context state behind the coordinator. Used behind the
/// coordinator's `Mutex`; every method is synchronous and performs no network
/// I/O. Not `Clone`: there is exactly one authority per ContextKey.
pub struct SnapshotStore {
    clock: Arc<dyn RefreshClock>,
    context_key: String,
    /// Config file of the context (carried on every `Transition`).
    config_path: PathBuf,
    config_dir: PathBuf,
    /// Accepted rows in config order (the authoritative set).
    rows: Vec<ProviderSnapshot>,
    /// `row id → instance id` for rows accepted (or adopted) in this process.
    owners: BTreeMap<String, String>,
    instances: BTreeMap<String, InstanceState>,
    /// Legacy `AppSnapshot.refreshedAt`: `""` until the first finished ticket
    /// (or adopted from a legacy snapshot when the store has none yet).
    refreshed_at: String,
    revision: u64,
    config_presentation_revision: u64,
    /// Presentation fingerprint of the last observed config.
    presentation: Option<String>,
    has_data: bool,
}

impl SnapshotStore {
    /// `config_path` locates the config directory (credential files, the
    /// ContextKey and the `Transition` path); the store never reads the
    /// config file itself — every method takes the config to apply.
    pub fn new(clock: Arc<dyn RefreshClock>, config_path: impl Into<PathBuf>) -> Self {
        let config_path = config_path.into();
        let config_dir = config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        Self {
            clock,
            context_key: context_key(&config_path),
            config_path,
            config_dir,
            rows: Vec::new(),
            owners: BTreeMap::new(),
            instances: BTreeMap::new(),
            refreshed_at: String::new(),
            revision: 0,
            config_presentation_revision: 0,
            presentation: None,
            has_data: false,
        }
    }

    /// The instance's committed rows in `row_ids` order (same generation).
    fn rows_of(&self, instance_id: &str) -> Vec<ProviderSnapshot> {
        let Some(state) = self.instances.get(instance_id) else {
            return Vec::new();
        };
        state
            .row_ids
            .iter()
            .filter_map(|row_id| self.rows.iter().find(|row| &row.id == row_id).cloned())
            .collect()
    }

    /// Records the config's presentation fingerprint; returns whether it
    /// changed (which advances `config_presentation_revision`).
    fn observe_presentation(&mut self, config: &AppConfig) -> bool {
        let fingerprint = presentation_fingerprint(config);
        if self.presentation.as_ref() == Some(&fingerprint) {
            return false;
        }
        self.presentation = Some(fingerprint);
        self.config_presentation_revision += 1;
        true
    }

    /// Re-sorts `rows` into the current config order by owner. Returns whether
    /// anything moved.
    fn reorder_rows(&mut self, config: &AppConfig) -> bool {
        let ranks = instance_ranks(config);
        let key = |row: &ProviderSnapshot| {
            self.owners
                .get(&row.id)
                .and_then(|owner| ranks.get(owner.as_str()).copied())
                .unwrap_or(usize::MAX)
        };
        let keys: Vec<usize> = self.rows.iter().map(key).collect();
        if keys.windows(2).all(|pair| pair[0] <= pair[1]) {
            return false;
        }
        let mut indexed: Vec<(usize, ProviderSnapshot)> =
            keys.into_iter().zip(self.rows.drain(..)).collect();
        indexed.sort_by_key(|(rank, _)| *rank);
        self.rows = indexed.into_iter().map(|(_, row)| row).collect();
        true
    }
}

impl fmt::Debug for SnapshotStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // No config path, no signatures.
        f.debug_struct("SnapshotStore")
            .field("revision", &self.revision)
            .field(
                "config_presentation_revision",
                &self.config_presentation_revision,
            )
            .field("has_data", &self.has_data)
            .field("refreshed_at", &self.refreshed_at)
            .field("rows", &self.rows)
            .field("instances", &self.instances)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Config helpers
// ---------------------------------------------------------------------------

fn remote_instances(config: &AppConfig) -> impl Iterator<Item = &ProviderConfig> {
    config
        .providers
        .iter()
        .filter(|provider| matches!(provider, ProviderConfig::Remote { .. }))
}

fn instance_id(provider: &ProviderConfig) -> &str {
    let ProviderConfig::Remote { id, .. } = provider;
    id
}

fn instance_enabled(provider: &ProviderConfig) -> bool {
    let ProviderConfig::Remote { enabled, .. } = provider;
    *enabled
}

fn find_instance<'a>(config: &'a AppConfig, id: &str) -> Option<&'a ProviderConfig> {
    remote_instances(config).find(|provider| instance_id(provider) == id)
}

/// Config position of every instance id (first occurrence wins).
fn instance_ranks(config: &AppConfig) -> HashMap<&str, usize> {
    remote_instances(config)
        .enumerate()
        .map(|(index, provider)| (instance_id(provider), index))
        .collect()
}

/// Canonical serialization of everything that changes how a row is
/// *presented*: the enabled instances in config order with their names,
/// visible windows, label overrides and tray/screenshot/notification flags.
fn presentation_fingerprint(config: &AppConfig) -> String {
    #[derive(Serialize)]
    struct Presented<'a> {
        id: &'a str,
        name: &'a str,
        visible_window_ids: &'a [String],
        window_label_overrides: BTreeMap<&'a str, &'a str>,
        show_in_tray: bool,
        show_in_screenshot: bool,
        notifications_enabled: bool,
    }

    let presented: Vec<Presented<'_>> = remote_instances(config)
        .filter(|provider| instance_enabled(provider))
        .map(|provider| {
            let ProviderConfig::Remote {
                id,
                name,
                visible_window_ids,
                window_label_overrides,
                show_in_tray,
                show_in_screenshot,
                notifications_enabled,
                ..
            } = provider;
            Presented {
                id,
                name,
                visible_window_ids,
                window_label_overrides: window_label_overrides
                    .iter()
                    .map(|(key, label)| (key.as_str(), label.as_str()))
                    .collect(),
                show_in_tray: *show_in_tray,
                show_in_screenshot: *show_in_screenshot,
                notifications_enabled: *notifications_enabled,
            }
        })
        .collect();
    serde_json::to_string(&presented).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Generation signature (§3)
// ---------------------------------------------------------------------------

fn sha256_hex<T: Serialize>(value: &T) -> String {
    // The inputs are plain structs/maps of strings and integers; serialization
    // cannot fail in practice. An empty digest would only ever make two
    // instances compare equal, which the explicit `bump_generation` still
    // overrides.
    let canonical = serde_json::to_string(value).unwrap_or_default();
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

/// The argument of a whole-value `${kind:...}` binding, mirroring
/// `config::resolve_secret_value` (embedded placeholders are not resolved).
fn placeholder_argument<'a>(value: &'a str, kind: &str) -> Option<&'a str> {
    let inner = value.strip_prefix("${")?.strip_suffix('}')?;
    let (prefix, argument) = inner.split_once(':')?;
    (prefix == kind).then_some(argument)
}

/// The file a `${secret:NAME}` / `${file:PATH}` binding reads, resolved with
/// the same path rules as the resolver (managed instance-isolated secrets,
/// user-managed `secrets/NAME.txt`, quoted file paths).
fn credential_path(config_dir: &Path, value: &str) -> Option<PathBuf> {
    if let Some(name) = placeholder_argument(value, "secret") {
        let name = name.trim();
        return match crate::managed_secret_store::managed_secret_path_from_reference(
            config_dir, name,
        ) {
            Some(Ok(path)) => Some(path),
            // Invalid managed reference: the expression itself is signed.
            Some(Err(_)) => None,
            None if crate::config::is_valid_secret_name(name) => {
                Some(config_dir.join("secrets").join(format!("{name}.txt")))
            }
            None => None,
        };
    }
    if let Some(raw_path) = placeholder_argument(value, "file") {
        let path = raw_path.trim();
        let unquoted = if path.len() >= 2 {
            let bytes = path.as_bytes();
            let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
            match (first, last) {
                (b'"', b'"') | (b'\'', b'\'') => &path[1..path.len() - 1],
                _ => path,
            }
        } else {
            path
        };
        return Some(PathBuf::from(unquoted));
    }
    None
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    let since_epoch = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(FileStamp {
        len: metadata.len(),
        mtime_secs: since_epoch.as_secs(),
        mtime_nanos: since_epoch.subsec_nanos(),
    })
}

/// Computes the generation signature of `provider` under `config`.
fn compute_signature(
    config_dir: &Path,
    config: &AppConfig,
    provider: &ProviderConfig,
) -> Signature {
    let ProviderConfig::Remote {
        version,
        manifest_url,
        source_url,
        provider_dir,
        runtime,
        resolved_runtime,
        proxy_url,
        timeout_seconds,
        trusted_checksum,
        env_vars,
        ..
    } = provider;

    let mut credentials: BTreeMap<&str, Option<FileStamp>> = BTreeMap::new();
    for value in env_vars.values().chain(proxy_url.iter()) {
        if let Some(path) = credential_path(config_dir, value) {
            credentials.insert(value.as_str(), file_stamp(&path));
        }
    }
    let provider_dir = provider_dir
        .as_ref()
        .map(|dir| dir.to_string_lossy().into_owned());

    let identity = sha256_hex(&IdentityInputs {
        version: version.as_deref(),
        manifest_url,
        source_url,
        provider_dir: provider_dir.as_deref(),
        runtime,
        resolved_runtime: resolved_runtime.as_deref(),
        trusted_checksum: trusted_checksum.as_deref(),
        env_vars: env_vars
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect(),
        credentials,
    });
    let transport = sha256_hex(&TransportInputs {
        proxy_url: proxy_url.as_deref(),
        timeout_seconds: *timeout_seconds,
        network_proxy: config.network_proxy.as_ref(),
    });
    Signature {
        identity,
        transport,
    }
}

// ---------------------------------------------------------------------------
// Row bookkeeping (§2)
// ---------------------------------------------------------------------------

/// Removes every row owned by the instance from the authoritative set.
/// Returns whether any accepted row was dropped.
fn drop_rows(
    state: &mut InstanceState,
    rows: &mut Vec<ProviderSnapshot>,
    owners: &mut BTreeMap<String, String>,
) -> bool {
    if state.row_ids.is_empty() {
        return false;
    }
    let removed: HashSet<String> = state.row_ids.drain(..).collect();
    for row_id in &removed {
        owners.remove(row_id);
    }
    rows.retain(|row| !removed.contains(&row.id));
    !removed.is_empty()
}

/// Disabled/deleted instance: rows are no longer projected, no fetch, the
/// entry stays as a tombstone. Returns `(visible change, accepted rows
/// dropped)`.
fn deactivate(
    state: &mut InstanceState,
    rows: &mut Vec<ProviderSnapshot>,
    owners: &mut BTreeMap<String, String>,
) -> (bool, bool) {
    let mut changed = false;
    let mut dropped = false;
    if !state.row_ids.is_empty() {
        dropped = drop_rows(state, rows, owners);
        changed = true;
    }
    state.stale = false;
    if state.phase != InstancePhase::Idle || state.flight_id.is_some() {
        state.phase = InstancePhase::Idle;
        state.flight_id = None;
        changed = true;
    }
    state.enabled = false;
    (changed, dropped)
}

/// Generation bump (never reusing the old generation): any in-flight result
/// of the old generation is superseded. Returns `(new generation, accepted
/// rows dropped)`.
fn bump(
    state: &mut InstanceState,
    policy: BumpPolicy,
    signature: Signature,
    config: &ProviderConfig,
    rows: &mut Vec<ProviderSnapshot>,
    owners: &mut BTreeMap<String, String>,
) -> (u64, bool) {
    state.generation += 1;
    state.signature = signature;
    state.phase = InstancePhase::Idle;
    state.flight_id = None;
    state.outcome = Some(TerminalOutcome::Superseded);
    state.generation_advanced_in_process = true;
    state.enabled = true;
    state.last_config = Some(config.clone());
    let dropped = match policy {
        BumpPolicy::DropRows => {
            let dropped = drop_rows(state, rows, owners);
            state.stale = false;
            state.last_success_at = None;
            dropped
        }
        BumpPolicy::KeepRowsStale => {
            state.stale = !state.row_ids.is_empty();
            false
        }
    };
    (state.generation, dropped)
}

/// Normalizes a freshly returned group for `instance_id`: rows whose id is
/// another configured instance's id (or currently owned by another instance)
/// are dropped, duplicate ids keep the first row. The group must still contain
/// its main row (`id == InstanceId`); otherwise the whole group is an
/// internal error (`Err`).
fn normalize_group(
    group: &[ProviderSnapshot],
    config: &AppConfig,
    owners: &BTreeMap<String, String>,
    id: &str,
) -> Result<Vec<ProviderSnapshot>, ()> {
    let other_instances: HashSet<&str> = remote_instances(config)
        .map(instance_id)
        .filter(|other| *other != id)
        .collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut normalized = Vec::with_capacity(group.len());
    let mut has_main_row = false;
    for row in group {
        if other_instances.contains(row.id.as_str())
            || owners.get(&row.id).is_some_and(|owner| owner != id)
            || !seen.insert(row.id.as_str())
        {
            continue;
        }
        has_main_row |= row.id == id;
        normalized.push(row.clone());
    }
    if !has_main_row {
        return Err(());
    }
    Ok(normalized)
}

/// `merge_failed_provider_with_cache` semantics on the instance's own
/// previous group, exactly as the legacy pipeline (golden
/// `cli-get-refresh-stale.json`): an `error` row with a previous row of the
/// same id — even an earlier error row with no windows — keeps that row's
/// `windows`/`updated_at`/`name` as `stale` and takes over the new
/// `error`/`diagnostics`. Only a failure without any same-id previous row
/// stays an `error` row.
fn apply_failed_fallback(
    group: Vec<ProviderSnapshot>,
    previous_group: &[ProviderSnapshot],
) -> Vec<ProviderSnapshot> {
    group
        .into_iter()
        .map(|row| {
            if row.status != "error" {
                return row;
            }
            match previous_group.iter().find(|cached| cached.id == row.id) {
                Some(cached) => {
                    let mut fallback = cached.clone();
                    fallback.status = "stale".to_string();
                    fallback.error = row.error;
                    fallback.diagnostics = row.diagnostics;
                    fallback
                }
                None => row,
            }
        })
        .collect()
}

/// Atomic group replace: the instance's previous rows are already gone;
/// the new group is inserted at the instance's config position (after the
/// rows of every preceding configured instance, before the following ones).
fn insert_group(
    rows: &mut Vec<ProviderSnapshot>,
    owners: &mut BTreeMap<String, String>,
    state: &mut InstanceState,
    instance_id: &str,
    group: &[ProviderSnapshot],
    config: &AppConfig,
) {
    let ranks = instance_ranks(config);
    let own_rank = ranks.get(instance_id).copied().unwrap_or(usize::MAX);
    let insert_at = rows
        .iter()
        .position(|row| {
            owners
                .get(&row.id)
                .and_then(|owner| ranks.get(owner.as_str()).copied())
                .unwrap_or(usize::MAX)
                > own_rank
        })
        .unwrap_or(rows.len());
    rows.splice(insert_at..insert_at, group.iter().cloned());
    owners.extend(
        group
            .iter()
            .map(|row| (row.id.clone(), instance_id.to_string())),
    );
    state.row_ids = group.iter().map(|row| row.id.clone()).collect();
}

/// After a validated commit the instance is idle again; the opaque flight id
/// is kept for the UI (fixture shape). Validation already proved this is the
/// instance's current generation, and single-flight allows one execution per
/// generation, so the finished flight is the latest one by definition.
fn settle_phase(state: &mut InstanceState, finished_flight_id: u64) {
    state.phase = InstancePhase::Idle;
    state.flight_id = Some(finished_flight_id);
}

impl RefreshStore for SnapshotStore {
    fn sync_config(&mut self, config: &AppConfig) -> ConfigSync {
        let mut sync = ConfigSync::default();
        let mut seen: HashSet<&str> = HashSet::new();
        let Self {
            rows,
            owners,
            instances,
            config_dir,
            ..
        } = self;

        for provider in remote_instances(config) {
            let id = instance_id(provider);
            if !seen.insert(id) {
                continue;
            }
            if !instance_enabled(provider) {
                if let Some(state) = instances.get_mut(id) {
                    let (changed, dropped) = deactivate(state, rows, owners);
                    sync.changed |= changed;
                    sync.urgent |= dropped;
                }
                continue;
            }

            let signature = compute_signature(config_dir, config, provider);
            match instances.get_mut(id) {
                // New instance: generation 1.
                None => {
                    instances.insert(id.to_string(), InstanceState::fresh(signature, provider));
                    sync.changed = true;
                }
                // Re-added / re-enabled tombstone: never reuse the old
                // generation, same policy as an identity-set change.
                Some(state) if !state.enabled => {
                    let (generation, dropped) = bump(
                        state,
                        BumpPolicy::DropRows,
                        signature,
                        provider,
                        rows,
                        owners,
                    );
                    sync.bumped.push((id.to_string(), generation));
                    sync.urgent |= dropped;
                    sync.changed = true;
                }
                Some(state) => {
                    let identity_changed = state.signature.identity != signature.identity;
                    let signature_changed = state.signature != signature;
                    // §3: restoring a window the runner dropped needs fresh
                    // data; shrinking/reordering stays presentation-only.
                    let windows_expanded = state.last_config.as_ref().is_some_and(|previous| {
                        crate::config::visible_windows_expanded(previous, provider)
                    });
                    if signature_changed || windows_expanded {
                        let policy = if identity_changed {
                            BumpPolicy::DropRows
                        } else {
                            BumpPolicy::KeepRowsStale
                        };
                        let (generation, dropped) =
                            bump(state, policy, signature, provider, rows, owners);
                        sync.bumped.push((id.to_string(), generation));
                        sync.urgent |= dropped;
                        sync.changed = true;
                    } else {
                        state.last_config = Some(provider.clone());
                    }
                }
            }
        }

        // Entries whose instance left the config become tombstones too.
        let absent: Vec<String> = instances
            .keys()
            .filter(|id| !seen.contains(id.as_str()))
            .cloned()
            .collect();
        for id in absent {
            if let Some(state) = instances.get_mut(&id) {
                let (changed, dropped) = deactivate(state, rows, owners);
                sync.changed |= changed;
                sync.urgent |= dropped;
            }
        }

        if self.reorder_rows(config) {
            sync.changed = true;
        }
        if self.observe_presentation(config) {
            sync.changed = true;
        }
        if sync.changed {
            self.revision += 1;
        }
        sync
    }

    fn bump_generation(&mut self, config: &AppConfig, instance_id: &str) -> bool {
        let Some(provider) = find_instance(config, instance_id) else {
            return false;
        };
        if !instance_enabled(provider) {
            return false;
        }
        let signature = compute_signature(&self.config_dir, config, provider);
        let Self {
            rows,
            owners,
            instances,
            ..
        } = self;
        let Some(state) = instances.get_mut(instance_id) else {
            return false;
        };
        // Identity-set policy: always drops the instance's accepted rows.
        bump(
            state,
            BumpPolicy::DropRows,
            signature,
            provider,
            rows,
            owners,
        );
        self.revision += 1;
        true
    }

    fn generation_of(&self, instance_id: &str) -> Option<u64> {
        self.instances
            .get(instance_id)
            .map(|state| state.generation)
    }

    fn previous_group(&self, instance_id: &str) -> Vec<ProviderSnapshot> {
        self.rows_of(instance_id)
    }

    fn set_phase(
        &mut self,
        instance_id: &str,
        phase: InstancePhase,
        flight_id: Option<u64>,
    ) -> bool {
        let Some(state) = self.instances.get_mut(instance_id) else {
            return false;
        };
        if state.phase != phase || state.flight_id != flight_id {
            state.phase = phase;
            state.flight_id = flight_id;
            self.revision += 1;
        }
        true
    }

    fn commit(&mut self, config: &AppConfig, commit: &FlightCommit) -> CommitResult {
        let id = commit.instance_id.as_str();
        // §3 validation against the config read at commit time and the
        // store's own record. Nothing is written on rejection.
        let Some(provider) = find_instance(config, id) else {
            return CommitResult::Rejected(RejectReason::Deleted);
        };
        if !instance_enabled(provider) {
            return CommitResult::Rejected(RejectReason::Disabled);
        }
        let Some(state) = self.instances.get(id) else {
            return CommitResult::Rejected(RejectReason::Superseded);
        };
        if !state.enabled || state.generation != commit.generation {
            return CommitResult::Rejected(RejectReason::Superseded);
        }
        // The generation is derived from the signature: a config/credential
        // change that was not synced yet must not be overwritten either.
        if state.signature != compute_signature(&self.config_dir, config, provider) {
            return CommitResult::Rejected(RejectReason::Superseded);
        }

        let now = self.clock.now_rfc3339();
        let generation = commit.generation;
        let before = self.rows_of(id);
        let failure_reason = commit.result.as_ref().err().map(|failure| match failure {
            RunFailure::Spawn(message)
            | RunFailure::Panic(message)
            | RunFailure::Internal(message) => message.clone(),
        });
        let merged: Result<(Vec<ProviderSnapshot>, bool), ()> = match &commit.result {
            Ok(group) => match normalize_group(group, config, &self.owners, id) {
                Ok(normalized) => {
                    let run_failed = normalized.iter().any(|row| row.status == "error");
                    Ok((apply_failed_fallback(normalized, &before), run_failed))
                }
                // The main row was dropped (or never present): internal error.
                Err(()) => Err(()),
            },
            // Worker panic / spawn failure: no group was produced.
            Err(_) => Err(()),
        };

        let Self {
            rows,
            owners,
            instances,
            ..
        } = self;
        let state = instances
            .get_mut(id)
            .expect("validated against the same instances map");
        let mut transition = Transition {
            context_key: self.context_key.clone(),
            config_path: self.config_path.clone(),
            instance_id: id.to_string(),
            generation,
            outcome: TerminalOutcome::Accepted,
            before: before.clone(),
            after: Vec::new(),
            revision: 0,
        };

        match merged {
            Ok((group, run_failed)) => {
                // `stale` rows are failed-with-cache fallbacks or an
                // "awaiting confirmation" preserved result.
                let stale = group.iter().any(|row| row.status == "stale");
                drop_rows(state, rows, owners);
                insert_group(rows, owners, state, id, &group, config);
                self.has_data = true;
                state.outcome = Some(if run_failed {
                    TerminalOutcome::Failed
                } else {
                    TerminalOutcome::Accepted
                });
                state.stale = stale;
                state.last_attempt_at = Some(now.clone());
                // Rows carry their own redacted error; the instance-level
                // reason only surfaces when no row does.
                state.last_error = match (
                    run_failed || stale,
                    group.iter().any(|row| row.error.is_some()),
                ) {
                    (true, false) => Some(
                        failure_reason.unwrap_or_else(|| "Provider refresh failed".to_string()),
                    ),
                    _ => None,
                };
                // A successful attempt with fresh data moves
                // `last_success_at`; a failed attempt or a preserved
                // (stale) result keeps the previous success time.
                if !run_failed && !stale {
                    state.last_success_at = Some(now);
                }
                settle_phase(state, commit.flight_id);
                transition.outcome = state.outcome.expect("set above");
                transition.after = group;
            }
            Err(()) => {
                state.outcome = Some(TerminalOutcome::InternalError);
                state.last_attempt_at = Some(now);
                state.stale = !state.row_ids.is_empty();
                state.last_error = Some(failure_reason.unwrap_or_else(|| {
                    "Provider output could not be attributed to its instance".to_string()
                }));
                settle_phase(state, commit.flight_id);
                transition.outcome = TerminalOutcome::InternalError;
                transition.after = before;
            }
        }
        self.revision += 1;
        transition.revision = self.revision;
        CommitResult::Committed(transition)
    }

    /// Adopts a legacy snapshot (cold start or external-process disk update).
    /// Rows are attributed by exact id to enabled instances whose generation
    /// never advanced in this process; `has_data` becomes true, so a cold
    /// start with a disk cache projects a snapshot immediately (like the
    /// legacy read path, an existing cache file always yields a snapshot,
    /// even with no adoptable rows).
    fn load_legacy(&mut self, config: &AppConfig, snapshot: AppSnapshot) {
        let mut changed = !self.has_data;
        let old_rows = std::mem::take(&mut self.rows);
        let mut new_rows: Vec<ProviderSnapshot> = Vec::new();
        let mut new_owners: BTreeMap<String, String> = BTreeMap::new();
        let mut seen: HashSet<&str> = HashSet::new();

        for provider in remote_instances(config) {
            let id = instance_id(provider);
            if !seen.insert(id) || !instance_enabled(provider) {
                continue;
            }
            let signature = compute_signature(&self.config_dir, config, provider);
            let state = self
                .instances
                .entry(id.to_string())
                .or_insert_with(|| InstanceState::fresh(signature, provider));
            state.enabled = true;
            state.last_config = Some(provider.clone());

            if state.generation_advanced_in_process {
                // Never adopt legacy rows for an identity that changed in
                // this process; the instance's own rows stay authoritative.
                for row_id in &state.row_ids {
                    if let Some(row) = old_rows.iter().find(|row| &row.id == row_id) {
                        new_owners.insert(row.id.clone(), id.to_string());
                        new_rows.push(row.clone());
                    }
                }
                continue;
            }

            // Exact-id attribution (the legacy read rule): the first row
            // with the instance's id, like `filter_snapshot_for_config`.
            let legacy_row = snapshot.providers.iter().find(|row| row.id == id);
            let row_ids: Vec<String> = legacy_row.iter().map(|row| row.id.clone()).collect();
            let stale = legacy_row.is_some_and(|row| row.status == "stale");
            let last_success_at = legacy_row
                .filter(|row| row.status != "error")
                .and_then(|row| row.updated_at.clone());
            if state.row_ids != row_ids {
                state.row_ids = row_ids;
                changed = true;
            }
            if state.stale != stale {
                state.stale = stale;
                changed = true;
            }
            if state.last_success_at != last_success_at {
                state.last_success_at = last_success_at;
                changed = true;
            }
            if let Some(row) = legacy_row {
                new_owners.insert(row.id.clone(), id.to_string());
                new_rows.push(row.clone());
            }
        }

        if new_rows != old_rows {
            changed = true;
        }
        self.rows = new_rows;
        self.owners = new_owners;
        if self.refreshed_at.is_empty() && !snapshot.refreshed_at.is_empty() {
            self.refreshed_at = snapshot.refreshed_at;
            changed = true;
        }
        if self.observe_presentation(config) {
            changed = true;
        }
        self.has_data = true;
        if changed {
            self.revision += 1;
        }
    }

    /// A ticket finished: moves the legacy `refreshedAt` to `now`. Like the
    /// legacy refresh, a finished round always yields a snapshot — a round
    /// with zero enabled instances produces `Some(AppSnapshot { providers: [] })`.
    fn mark_round_finished(&mut self, now: &str) {
        self.refreshed_at = now.to_string();
        self.has_data = true;
        self.revision += 1;
    }

    fn has_data(&self) -> bool {
        self.has_data
    }

    fn revision(&self) -> u64 {
        self.revision
    }

    fn project(&self, config: &AppConfig) -> Option<AppSnapshot> {
        if !self.has_data {
            return None;
        }
        let mut providers = Vec::new();
        for provider in remote_instances(config) {
            let ProviderConfig::Remote {
                id,
                name,
                enabled,
                visible_window_ids,
                window_label_overrides,
                ..
            } = provider;
            if !*enabled {
                continue;
            }
            let Some(state) = self.instances.get(id) else {
                continue;
            };
            for row_id in &state.row_ids {
                let Some(row) = self.rows.iter().find(|row| &row.id == row_id) else {
                    continue;
                };
                // Project a clone: stored rows are never mutated.
                let mut row = row.clone();
                if row.id == *id {
                    row.name = name.clone();
                }
                crate::remote_provider_runner::apply_visible_windows(&mut row, visible_window_ids);
                for window in &mut row.windows {
                    if let Some(label) = window_label_overrides.get(&window.id) {
                        window.label = label.clone();
                    }
                }
                providers.push(row);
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
        let instances = remote_instances(config)
            .filter(|provider| instance_enabled(provider))
            .map(|provider| {
                let id = instance_id(provider);
                // An instance the store has not synced yet appears as a fresh
                // generation-1 instance with no rows.
                self.instances.get(id).map_or_else(
                    || RefreshInstance {
                        instance_id: id.to_string(),
                        generation: 1,
                        phase: InstancePhase::Idle,
                        flight_id: None,
                        last_attempt_at: None,
                        last_success_at: None,
                        outcome: None,
                        stale: false,
                        row_ids: Vec::new(),
                        last_error: None,
                    },
                    |state| state.refresh_instance(id),
                )
            })
            .collect();
        RefreshView {
            schema_version: REFRESH_VIEW_SCHEMA_VERSION,
            session_id: session_id.to_string(),
            context_id: context_id.to_string(),
            revision: self.revision,
            snapshot: self.project(config),
            instances,
            rounds,
            config_presentation_revision: self.config_presentation_revision,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::ProxyKind;
    use crate::quota::ProviderDiagnostics;
    use crate::refresh_seams::RunFailure;
    use crate::refresh_test_support::{inline_remote_provider, ok_row, test_config, TestClock};
    use rand::{RngExt, SeedableRng};
    use serde_json::{json, Value};
    use std::collections::BTreeSet;

    const FIXTURES: [(&str, &str); 5] = [
        (
            "01-pending.json",
            include_str!("../../fixtures/expected/refresh-view/01-pending.json"),
        ),
        (
            "02-c-first.json",
            include_str!("../../fixtures/expected/refresh-view/02-c-first.json"),
        ),
        (
            "03-failed-stale.json",
            include_str!("../../fixtures/expected/refresh-view/03-failed-stale.json"),
        ),
        (
            "04-stale-revision.json",
            include_str!("../../fixtures/expected/refresh-view/04-stale-revision.json"),
        ),
        (
            "05-generation-change.json",
            include_str!("../../fixtures/expected/refresh-view/05-generation-change.json"),
        ),
    ];

    const T1: &str = "2026-02-01T00:00:01Z";
    const T2: &str = "2026-02-01T00:00:02Z";
    const T3: &str = "2026-02-01T00:00:03Z";

    // -----------------------------------------------------------------------
    // Harness
    // -----------------------------------------------------------------------

    struct Harness {
        temp: tempfile::TempDir,
        clock: Arc<TestClock>,
        config: AppConfig,
    }

    impl Harness {
        fn new(providers: Vec<ProviderConfig>) -> Self {
            Self {
                temp: tempfile::tempdir().expect("temp dir"),
                clock: Arc::new(TestClock::new()),
                config: test_config(providers),
            }
        }

        fn store(&self) -> SnapshotStore {
            SnapshotStore::new(
                Arc::clone(&self.clock) as Arc<dyn RefreshClock>,
                self.config_path(),
            )
        }

        fn config_path(&self) -> PathBuf {
            self.temp.path().join("config.quotaBarWin.json")
        }

        fn at(&self, now: &str) {
            self.clock.set_now(now);
        }
    }

    fn remote(id: &str, name: &str) -> ProviderConfig {
        inline_remote_provider(id, name)
    }

    fn enabled(provider: ProviderConfig, enabled: bool) -> ProviderConfig {
        let mut provider = provider;
        let ProviderConfig::Remote {
            enabled: target, ..
        } = &mut provider;
        *target = enabled;
        provider
    }

    fn named(provider: ProviderConfig, name: &str) -> ProviderConfig {
        let mut provider = provider;
        let ProviderConfig::Remote { name: target, .. } = &mut provider;
        *target = name.to_string();
        provider
    }

    fn with_env(provider: ProviderConfig, key: &str, value: &str) -> ProviderConfig {
        let mut provider = provider;
        let ProviderConfig::Remote { env_vars, .. } = &mut provider;
        env_vars.insert(key.to_string(), value.to_string());
        provider
    }

    fn with_proxy(provider: ProviderConfig, url: &str) -> ProviderConfig {
        let mut provider = provider;
        let ProviderConfig::Remote {
            proxy_url: target, ..
        } = &mut provider;
        *target = Some(url.to_string());
        provider
    }

    fn with_timeout(provider: ProviderConfig, seconds: u64) -> ProviderConfig {
        let mut provider = provider;
        let ProviderConfig::Remote {
            timeout_seconds: target,
            ..
        } = &mut provider;
        *target = seconds;
        provider
    }

    fn with_visible(provider: ProviderConfig, ids: &[&str]) -> ProviderConfig {
        let mut provider = provider;
        let ProviderConfig::Remote {
            visible_window_ids: target,
            ..
        } = &mut provider;
        *target = ids.iter().map(|id| id.to_string()).collect();
        provider
    }

    fn with_label(provider: ProviderConfig, window_id: &str, label: &str) -> ProviderConfig {
        let mut provider = provider;
        let ProviderConfig::Remote {
            window_label_overrides,
            ..
        } = &mut provider;
        window_label_overrides.insert(window_id.to_string(), label.to_string());
        provider
    }

    fn with_flags(provider: ProviderConfig, tray: bool, screenshot: bool) -> ProviderConfig {
        let mut provider = provider;
        let ProviderConfig::Remote {
            show_in_tray,
            show_in_screenshot,
            ..
        } = &mut provider;
        *show_in_tray = tray;
        *show_in_screenshot = screenshot;
        provider
    }

    fn http_proxy() -> ProxyConfig {
        ProxyConfig {
            kind: ProxyKind::Http,
            url: "http://127.0.0.1:8080".to_string(),
        }
    }

    fn config_with(providers: Vec<ProviderConfig>) -> AppConfig {
        test_config(providers)
    }

    // -----------------------------------------------------------------------
    // Rows and flights
    // -----------------------------------------------------------------------

    /// A healthy row with one `weekly` window at `used_percent`.
    fn ok_at(id: &str, used_percent: f64, updated_at: &str) -> ProviderSnapshot {
        let mut row = ok_row(id);
        row.updated_at = Some(updated_at.to_string());
        row.windows[0].used_percent = Some(used_percent);
        row.windows[0].remaining_percent = Some(100.0 - used_percent);
        row
    }

    /// A failed run: `error` row without windows, like the runner produces.
    fn error_at(id: &str, error: &str, checked_at: &str) -> ProviderSnapshot {
        ProviderSnapshot {
            id: id.to_string(),
            name: format!("Fake {id}"),
            status: "error".to_string(),
            source: "remote".to_string(),
            updated_at: None,
            windows: Vec::new(),
            error: Some(error.to_string()),
            diagnostics: Some(ProviderDiagnostics {
                checked_at: checked_at.to_string(),
                messages: Vec::new(),
                command_path: None,
                exit_code: None,
                duration_ms: None,
                timed_out: Some(false),
                stderr: None,
            }),
            metadata: None,
        }
    }

    fn flight(
        id: &str,
        generation: u64,
        flight_id: u64,
        rows: Vec<ProviderSnapshot>,
    ) -> FlightCommit {
        FlightCommit {
            instance_id: id.to_string(),
            generation,
            flight_id,
            result: Ok(rows),
        }
    }

    fn crash(id: &str, generation: u64, flight_id: u64) -> FlightCommit {
        FlightCommit {
            instance_id: id.to_string(),
            generation,
            flight_id,
            result: Err(RunFailure::Panic("worker panicked".to_string())),
        }
    }

    fn committed(result: CommitResult) -> Transition {
        match result {
            CommitResult::Committed(transition) => transition,
            CommitResult::Rejected(reason) => panic!("expected Committed, got {reason:?}"),
        }
    }

    fn rejected(result: CommitResult) -> RejectReason {
        match result {
            CommitResult::Committed(transition) => {
                panic!("expected Rejected, got Committed({transition:?})")
            }
            CommitResult::Rejected(reason) => reason,
        }
    }

    fn first_used(row: &ProviderSnapshot) -> Option<f64> {
        row.windows.first().and_then(|window| window.used_percent)
    }

    /// `(id, usedPercent of the first window)` of the projected rows.
    fn projected_values(store: &SnapshotStore, config: &AppConfig) -> Vec<(String, Option<f64>)> {
        row_values(&store.project(config).expect("store has data").providers)
    }

    fn row_values(group: &[ProviderSnapshot]) -> Vec<(String, Option<f64>)> {
        group
            .iter()
            .map(|row| (row.id.clone(), first_used(row)))
            .collect()
    }

    /// Expected value for [`projected_values`] / [`row_values`].
    fn vals(pairs: &[(&str, Option<f64>)]) -> Vec<(String, Option<f64>)> {
        pairs
            .iter()
            .map(|(id, used)| (id.to_string(), *used))
            .collect()
    }

    fn projected_ids(store: &SnapshotStore, config: &AppConfig) -> Vec<String> {
        store
            .project(config)
            .expect("store has data")
            .providers
            .into_iter()
            .map(|row| row.id)
            .collect()
    }

    fn stored_ids(store: &SnapshotStore) -> Vec<String> {
        store.rows.iter().map(|row| row.id.clone()).collect()
    }

    fn instance(store: &SnapshotStore, config: &AppConfig, id: &str) -> RefreshInstance {
        store
            .view(config, "session", "context", Vec::new())
            .instances
            .into_iter()
            .find(|instance| instance.instance_id == id)
            .unwrap_or_else(|| panic!("instance {id} is in the view"))
    }

    fn empty_sync() -> ConfigSync {
        ConfigSync {
            bumped: Vec::new(),
            changed: false,
            urgent: false,
        }
    }

    fn view_json(store: &SnapshotStore, config: &AppConfig) -> Value {
        serde_json::to_value(store.view(config, "session", "context", Vec::new()))
            .expect("view serializes")
    }

    fn normalize(value: Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .filter_map(|(key, value)| {
                        if value.is_null() {
                            None
                        } else {
                            Some((key, normalize(value)))
                        }
                    })
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
            Value::Number(number) => serde_json::Number::from_f64(number.as_f64().unwrap())
                .expect("finite number")
                .into(),
            other => other,
        }
    }

    fn without_diagnostics(value: Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(key, value)| {
                        let value = if key == "diagnostics" {
                            Value::Null
                        } else {
                            without_diagnostics(value)
                        };
                        (key, value)
                    })
                    .collect(),
            ),
            Value::Array(items) => {
                Value::Array(items.into_iter().map(without_diagnostics).collect())
            }
            other => other,
        }
    }

    fn key_set(value: &Value) -> BTreeSet<String> {
        value.as_object().expect("object").keys().cloned().collect()
    }

    fn fixture_rounds(fixture: &Value) -> Vec<RefreshRound> {
        serde_json::from_value(fixture["rounds"].clone()).expect("fixture rounds parse")
    }

    fn parse_fixture(raw: &str) -> Value {
        serde_json::from_str(raw).expect("fixture is valid JSON")
    }

    fn assert_invariants(store: &SnapshotStore) {
        let row_ids: HashSet<&str> = store.rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(row_ids.len(), store.rows.len(), "row ids are unique");
        assert_eq!(
            row_ids.len(),
            store.owners.len(),
            "every row has exactly one owner"
        );
        for row in &store.rows {
            assert!(
                store.owners.contains_key(&row.id),
                "row {} is owned",
                row.id
            );
        }
        for (row_id, owner) in &store.owners {
            let state = store
                .instances
                .get(owner)
                .unwrap_or_else(|| panic!("owner {owner} is a known instance"));
            assert!(state.row_ids.contains(row_id), "{owner} lists {row_id}");
            assert!(row_ids.contains(row_id.as_str()), "{row_id} exists");
        }
        for (id, state) in &store.instances {
            for row_id in &state.row_ids {
                assert_eq!(
                    store.owners.get(row_id).map(String::as_str),
                    Some(id.as_str()),
                    "{row_id} is owned by {id}"
                );
            }
            assert!(
                !state.stale || !state.row_ids.is_empty(),
                "{id}: stale requires rows"
            );
            assert!(state.generation >= 1, "{id}: generation starts at 1");
        }
    }

    fn assert_revision_step(store: &SnapshotStore, before: u64, result: &CommitResult) -> bool {
        match result {
            CommitResult::Committed(transition) => {
                assert_eq!(transition.revision, before + 1, "one revision per commit");
                assert_eq!(store.revision(), before + 1);
                assert_eq!(transition.config_path, store.config_path);
                assert_eq!(transition.context_key, store.context_key);
                true
            }
            CommitResult::Rejected(reason) => {
                assert_eq!(
                    store.revision(),
                    before,
                    "rejection {reason:?} changes nothing"
                );
                false
            }
        }
    }

    // -----------------------------------------------------------------------
    // Fresh store / sync
    // -----------------------------------------------------------------------

    #[test]
    fn a_fresh_store_has_no_data_and_starts_at_revision_zero() {
        let h = Harness::new(vec![remote("a", "A")]);
        let mut store = h.store();
        assert_eq!(store.revision(), 0);
        assert!(!store.has_data());
        assert_eq!(store.project(&h.config), None);
        assert_eq!(store.generation_of("a"), None);
        assert!(store.previous_group("a").is_empty());
        assert!(!store.set_phase("a", InstancePhase::Running, Some(1)));
        assert!(!store.bump_generation(&h.config, "a"));

        // An instance the store has not synced yet appears as a fresh
        // generation-1 instance with no rows.
        let view = store.view(&h.config, "session", "context", Vec::new());
        assert_eq!(view.revision, 0);
        assert!(view.snapshot.is_none());
        assert_eq!(view.config_presentation_revision, 0);
        assert_eq!(
            serde_json::to_value(&view).unwrap()["instances"],
            json!([{ "instanceId": "a", "generation": 1, "phase": "idle", "stale": false, "rowIds": [] }])
        );

        // Not synced: there is no generation to commit against.
        assert_eq!(
            store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 1.0, T1)])),
            CommitResult::Rejected(RejectReason::Superseded)
        );
        assert_eq!(store.revision(), 0);
    }

    #[test]
    fn first_sync_creates_generation_one_and_is_idempotent() {
        let h = Harness::new(vec![remote("a", "A"), remote("b", "B")]);
        let mut store = h.store();
        let sync = store.sync_config(&h.config);
        assert_eq!(
            sync,
            ConfigSync {
                bumped: Vec::new(),
                changed: true,
                urgent: false
            }
        );
        assert_eq!(store.revision(), 1);
        assert_eq!(store.generation_of("a"), Some(1));
        assert_eq!(store.generation_of("b"), Some(1));
        assert_eq!(store.generation_of("nope"), None);
        assert!(!store.has_data(), "entries alone are not data");
        assert_eq!(store.project(&h.config), None);

        let again = store.sync_config(&h.config);
        assert_eq!(again, empty_sync());
        assert_eq!(store.revision(), 1, "nothing changed, nothing published");
        assert_eq!(
            store
                .view(&h.config, "s", "c", Vec::new())
                .config_presentation_revision,
            1
        );
    }

    #[test]
    fn set_phase_tracks_phase_and_flight_and_bumps_only_on_change() {
        let h = Harness::new(vec![remote("a", "A")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        assert_eq!(store.revision(), 1);

        assert!(store.set_phase("a", InstancePhase::Queued, None));
        assert_eq!(store.revision(), 2);
        assert!(
            store.set_phase("a", InstancePhase::Queued, None),
            "known instance"
        );
        assert_eq!(store.revision(), 2, "same phase and flight: no revision");

        assert!(store.set_phase("a", InstancePhase::Running, Some(7)));
        assert_eq!(store.revision(), 3);
        assert!(
            store.set_phase("a", InstancePhase::Running, Some(8)),
            "flight change alone counts"
        );
        assert_eq!(store.revision(), 4);
        assert_eq!(instance(&store, &h.config, "a").flight_id, Some(8));
        assert_eq!(
            instance(&store, &h.config, "a").phase,
            InstancePhase::Running
        );
    }

    // -----------------------------------------------------------------------
    // §2 ownership
    // -----------------------------------------------------------------------

    #[test]
    fn a_group_replaces_all_rows_of_its_instance_atomically() {
        // M06: one execution returns several rows → one complete group.
        let h = Harness::new(vec![remote("multi-a", "Multi A"), remote("b", "B")]);
        let mut store = h.store();
        store.sync_config(&h.config);

        h.at(T1);
        let first = committed(store.commit(
            &h.config,
            &flight(
                "multi-a",
                1,
                1,
                vec![
                    ok_at("multi-a", 10.0, T1),
                    ok_at("multi-a-child-1", 11.0, T1),
                    ok_at("multi-a-child-2", 12.0, T1),
                ],
            ),
        ));
        assert!(first.before.is_empty());
        assert_eq!(
            row_values(&first.after),
            vals(&[
                ("multi-a", Some(10.0)),
                ("multi-a-child-1", Some(11.0)),
                ("multi-a-child-2", Some(12.0))
            ])
        );
        assert_eq!(first.outcome, TerminalOutcome::Accepted);
        assert_eq!(first.revision, 2);
        assert_eq!(first.context_key, context_key(&h.config_path()));
        assert_eq!(first.config_path, h.config_path());
        assert_eq!(store.previous_group("multi-a"), first.after);
        assert_eq!(store.owners["multi-a-child-1"], "multi-a");
        assert!(store.has_data());

        committed(store.commit(&h.config, &flight("b", 1, 2, vec![ok_at("b", 20.0, T1)])));

        // The next run returns only the main row and child-2: child-1 is
        // gone, nothing lingers.
        h.at(T2);
        let second = committed(store.commit(
            &h.config,
            &flight(
                "multi-a",
                1,
                3,
                vec![
                    ok_at("multi-a", 15.0, T2),
                    ok_at("multi-a-child-2", 16.0, T2),
                ],
            ),
        ));
        assert_eq!(second.before, first.after);
        assert_eq!(
            row_values(&second.after),
            vals(&[("multi-a", Some(15.0)), ("multi-a-child-2", Some(16.0))])
        );
        assert_eq!(store.previous_group("multi-a"), second.after);
        assert_eq!(
            projected_values(&store, &h.config),
            vals(&[
                ("multi-a", Some(15.0)),
                ("multi-a-child-2", Some(16.0)),
                ("b", Some(20.0))
            ])
        );
        let state = instance(&store, &h.config, "multi-a");
        assert_eq!(state.row_ids, vec!["multi-a", "multi-a-child-2"]);
        assert_eq!(state.outcome, Some(TerminalOutcome::Accepted));
        assert!(!state.stale);
        assert_eq!(state.phase, InstancePhase::Idle);
        assert_eq!(state.flight_id, Some(3));
        assert_eq!(state.last_attempt_at.as_deref(), Some(T2));
        assert_eq!(state.last_success_at.as_deref(), Some(T2));
        assert_eq!(store.revision(), 4);

        // Completion order never matters: A then B and B then A project
        // the very same snapshot.
        let group_a = vec![ok_at("multi-a", 1.0, T1), ok_at("multi-a-child-1", 2.0, T1)];
        let group_b = vec![ok_at("b", 3.0, T1)];
        let project_after = |order: Vec<(&str, Vec<ProviderSnapshot>)>| {
            let h = Harness::new(vec![remote("multi-a", "Multi A"), remote("b", "B")]);
            let mut store = h.store();
            store.sync_config(&h.config);
            for (id, group) in order {
                committed(store.commit(&h.config, &flight(id, 1, 1, group)));
            }
            store.project(&h.config).expect("data")
        };
        assert_eq!(
            project_after(vec![("b", group_b.clone()), ("multi-a", group_a.clone())]),
            project_after(vec![("multi-a", group_a), ("b", group_b)])
        );
    }

    #[test]
    fn row_ids_colliding_with_another_instance_are_dropped() {
        let h = Harness::new(vec![remote("a", "A"), remote("b", "B")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        committed(store.commit(&h.config, &flight("b", 1, 1, vec![ok_at("b", 20.0, T1)])));

        // A's group carries a row with B's id: that row is dropped, B's
        // row is untouched.
        let transition = committed(store.commit(
            &h.config,
            &flight("a", 1, 2, vec![ok_at("a", 10.0, T1), ok_at("b", 99.0, T1)]),
        ));
        assert_eq!(row_values(&transition.after), vals(&[("a", Some(10.0))]));
        assert_eq!(
            projected_values(&store, &h.config),
            vals(&[("a", Some(10.0)), ("b", Some(20.0))])
        );
        assert_eq!(store.owners["b"], "b");

        // A row owned by another instance (a child row) is not stolen either.
        committed(store.commit(
            &h.config,
            &flight(
                "b",
                1,
                3,
                vec![ok_at("b", 20.0, T1), ok_at("shared-child", 21.0, T1)],
            ),
        ));
        let transition = committed(store.commit(
            &h.config,
            &flight(
                "a",
                1,
                4,
                vec![ok_at("a", 11.0, T2), ok_at("shared-child", 99.0, T2)],
            ),
        ));
        assert_eq!(row_values(&transition.after), vals(&[("a", Some(11.0))]));
        assert_eq!(store.owners["shared-child"], "b");
        assert_eq!(
            store.previous_group("b")[1].windows[0].used_percent,
            Some(21.0)
        );

        // Duplicate ids inside one group keep the first row.
        let transition = committed(store.commit(
            &h.config,
            &flight("a", 1, 5, vec![ok_at("a", 1.0, T3), ok_at("a", 2.0, T3)]),
        ));
        assert_eq!(row_values(&transition.after), vals(&[("a", Some(1.0))]));
    }

    #[test]
    fn a_group_without_its_main_row_is_an_internal_error() {
        let h = Harness::new(vec![remote("a", "A")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        let accepted =
            committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        assert!(store.set_phase("a", InstancePhase::Running, Some(7)));
        let before_revision = store.revision();

        h.at(T2);
        for (attempt, group) in [vec![ok_at("a-child", 5.0, T2)], Vec::new()]
            .into_iter()
            .enumerate()
        {
            let transition = committed(store.commit(&h.config, &flight("a", 1, 7, group)));
            assert_eq!(transition.outcome, TerminalOutcome::InternalError);
            assert_eq!(transition.before, accepted.after);
            assert_eq!(transition.after, accepted.after, "previous rows are kept");
            assert_eq!(transition.revision, before_revision + attempt as u64 + 1);
        }
        let state = instance(&store, &h.config, "a");
        assert_eq!(state.outcome, Some(TerminalOutcome::InternalError));
        assert!(state.stale, "kept rows are shown as stale");
        assert_eq!(
            state.last_error.as_deref(),
            Some("Provider output could not be attributed to its instance")
        );
        assert_eq!(state.phase, InstancePhase::Idle);
        assert_eq!(state.flight_id, Some(7));
        assert_eq!(state.last_attempt_at.as_deref(), Some(T2));
        assert_eq!(
            state.last_success_at.as_deref(),
            Some(T1),
            "history is kept"
        );
        assert_eq!(
            projected_values(&store, &h.config),
            vals(&[("a", Some(10.0))])
        );
    }

    #[test]
    fn worker_crash_keeps_previous_rows_and_marks_the_instance_stale() {
        let h = Harness::new(vec![remote("a", "A"), remote("b", "B")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        assert!(store.set_phase("a", InstancePhase::Running, Some(2)));

        h.at(T2);
        let transition = committed(store.commit(&h.config, &crash("a", 1, 2)));
        assert_eq!(transition.outcome, TerminalOutcome::InternalError);
        assert_eq!(transition.after, transition.before);
        assert_eq!(row_values(&transition.after), vals(&[("a", Some(10.0))]));
        let state = instance(&store, &h.config, "a");
        assert_eq!(state.outcome, Some(TerminalOutcome::InternalError));
        assert_eq!(
            state.last_error.as_deref(),
            Some("worker panicked"),
            "the redacted runner failure is surfaced without a row"
        );
        assert!(state.stale);
        assert_eq!(state.phase, InstancePhase::Idle);
        assert_eq!(state.last_attempt_at.as_deref(), Some(T2));
        assert_eq!(state.last_success_at.as_deref(), Some(T1));

        // Without previous rows there is nothing to mark stale.
        let transition = committed(store.commit(&h.config, &crash("b", 1, 3)));
        assert!(transition.before.is_empty() && transition.after.is_empty());
        assert!(!instance(&store, &h.config, "b").stale);
        assert_eq!(
            instance(&store, &h.config, "b").row_ids,
            Vec::<String>::new()
        );
    }

    #[test]
    fn failed_commit_falls_back_to_the_same_instances_cache_only() {
        // M10: B fails with cache → stale with the original data; C fails
        // without cache → error, never 0 %; A is fine.
        let h = Harness::new(vec![remote("a", "A"), remote("b", "B"), remote("c", "C")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        committed(store.commit(&h.config, &flight("b", 1, 2, vec![ok_at("b", 20.0, T1)])));

        h.at(T2);
        let a = committed(store.commit(&h.config, &flight("a", 1, 3, vec![ok_at("a", 15.0, T2)])));
        let b = committed(store.commit(
            &h.config,
            &flight("b", 1, 4, vec![error_at("b", "boom-b", T2)]),
        ));
        let c = committed(store.commit(
            &h.config,
            &flight("c", 1, 5, vec![error_at("c", "boom-c", T2)]),
        ));

        assert_eq!(a.outcome, TerminalOutcome::Accepted);
        assert_eq!(b.outcome, TerminalOutcome::Failed);
        assert_eq!(c.outcome, TerminalOutcome::Failed);

        // B: only its own previous row is reused, as stale.
        assert_eq!(b.before, vec![ok_at("b", 20.0, T1)]);
        assert_eq!(b.after.len(), 1);
        assert_eq!(b.after[0].status, "stale");
        assert_eq!(
            b.after[0].updated_at.as_deref(),
            Some(T1),
            "original updatedAt"
        );
        assert_eq!(first_used(&b.after[0]), Some(20.0), "original windows");
        assert_eq!(b.after[0].name, "Fake b");
        assert_eq!(b.after[0].error.as_deref(), Some("boom-b"));
        assert_eq!(
            b.after[0]
                .diagnostics
                .as_ref()
                .map(|d| d.checked_at.as_str()),
            Some(T2)
        );

        // C: no cache of its own → an error row with empty windows.
        assert!(c.before.is_empty());
        assert_eq!(c.after.len(), 1);
        assert_eq!(c.after[0].status, "error");
        assert!(c.after[0].windows.is_empty(), "never 0 %");
        assert_eq!(c.after[0].updated_at, None, "no fabricated time");
        assert_eq!(c.after[0].error.as_deref(), Some("boom-c"));

        let b_state = instance(&store, &h.config, "b");
        assert_eq!(b_state.outcome, Some(TerminalOutcome::Failed));
        assert!(b_state.stale);
        assert_eq!(b_state.last_attempt_at.as_deref(), Some(T2));
        assert_eq!(b_state.last_success_at.as_deref(), Some(T1), "unchanged");
        assert_eq!(b_state.row_ids, vec!["b"]);
        let c_state = instance(&store, &h.config, "c");
        assert_eq!(c_state.outcome, Some(TerminalOutcome::Failed));
        assert!(!c_state.stale);
        assert_eq!(c_state.last_attempt_at.as_deref(), Some(T2));
        assert_eq!(c_state.last_success_at, None);
        let a_state = instance(&store, &h.config, "a");
        assert_eq!(a_state.outcome, Some(TerminalOutcome::Accepted));
        assert_eq!(a_state.last_success_at.as_deref(), Some(T2));

        let projected = store.project(&h.config).unwrap().providers;
        assert_eq!(
            projected
                .iter()
                .map(|row| (row.id.as_str(), row.status.as_str()))
                .collect::<Vec<_>>(),
            vec![("a", "ok"), ("b", "stale"), ("c", "error")]
        );
        assert_eq!(store.revision(), 6, "sync + 5 commits");

        // C fails again: its own previous error row is the "cache" now →
        // `stale` with empty windows (legacy M21), still never 0 %.
        h.at(T3);
        let c_again = committed(store.commit(
            &h.config,
            &flight("c", 1, 6, vec![error_at("c", "boom-c again", T3)]),
        ));
        assert_eq!(c_again.outcome, TerminalOutcome::Failed);
        assert_eq!(c_again.after[0].status, "stale");
        assert!(c_again.after[0].windows.is_empty());
        assert_eq!(c_again.after[0].updated_at, None, "nothing to preserve");
        assert_eq!(c_again.after[0].error.as_deref(), Some("boom-c again"));
        assert!(instance(&store, &h.config, "c").stale);
    }

    #[test]
    fn a_previous_error_row_is_a_stale_fallback_like_legacy() {
        // M21 / golden `cli-get-refresh-stale.json`: a Provider that failed
        // once (error row, empty windows) and fails again becomes `stale`
        // with empty windows — the previous row is merged by id regardless of
        // its status, exactly like `merge_failed_provider_with_cache`.
        let h = Harness::new(vec![remote("golden-broken", "Golden Broken")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        let mut cached_name = error_at("golden-broken", "first failure", T1);
        cached_name.name = "Golden Broken (cached)".to_string();
        let first =
            committed(store.commit(&h.config, &flight("golden-broken", 1, 1, vec![cached_name])));
        assert_eq!(first.outcome, TerminalOutcome::Failed);
        assert_eq!(
            first.after[0].status, "error",
            "no previous row of its own: stays error"
        );
        assert!(first.after[0].windows.is_empty());
        assert_eq!(first.after[0].updated_at, None);

        h.at(T2);
        let second = committed(store.commit(
            &h.config,
            &flight(
                "golden-broken",
                1,
                2,
                vec![error_at("golden-broken", "second failure", T2)],
            ),
        ));
        let row = &second.after[0];
        assert_eq!(second.outcome, TerminalOutcome::Failed);
        assert_eq!(
            row.status, "stale",
            "the previous error row is merged by id like any cache"
        );
        assert!(
            row.windows.is_empty(),
            "never 0 %: the preserved windows are empty"
        );
        assert_eq!(
            row.name, "Golden Broken (cached)",
            "name preserved from the previous row"
        );
        assert_eq!(
            row.updated_at, None,
            "the previous row's updatedAt is preserved"
        );
        assert_eq!(
            row.error.as_deref(),
            Some("second failure"),
            "the new failure"
        );
        assert_eq!(
            row.diagnostics.as_ref().map(|d| d.checked_at.as_str()),
            Some(T2)
        );
        let state = instance(&store, &h.config, "golden-broken");
        assert_eq!(state.outcome, Some(TerminalOutcome::Failed));
        assert!(state.stale);
        assert_eq!(state.row_ids, vec!["golden-broken"]);

        // The golden path itself: the previous error row was adopted from the
        // disk cache by exact id and carries the runner's failure timestamp,
        // which survives the merge.
        let mut cold = h.store();
        cold.sync_config(&h.config);
        let mut cached_error = error_at("golden-broken", "cached failure", T1);
        cached_error.updated_at = Some("2026-05-05T05:05:05+00:00".to_string());
        cold.load_legacy(
            &h.config,
            AppSnapshot {
                schema_version: 1,
                refreshed_at: T1.to_string(),
                providers: vec![cached_error],
            },
        );
        h.at(T3);
        let merged = committed(cold.commit(
            &h.config,
            &flight(
                "golden-broken",
                1,
                1,
                vec![error_at(
                    "golden-broken",
                    "Failed to load remote provider manifest",
                    T3,
                )],
            ),
        ));
        let projected = cold.project(&h.config).unwrap().providers.remove(0);
        assert_eq!(projected.status, "stale");
        assert_eq!(
            projected.updated_at.as_deref(),
            Some("2026-05-05T05:05:05+00:00")
        );
        assert!(projected.windows.is_empty());
        assert_eq!(
            projected.error.as_deref(),
            Some("Failed to load remote provider manifest")
        );
        assert_eq!(
            projected.name, "Golden Broken",
            "projected with the config name"
        );
        assert_eq!(
            merged.after[0].name, "Fake golden-broken",
            "the stored row keeps the cached name"
        );
        assert_eq!(merged.after[0].status, "stale");
        assert_eq!(merged.after[0].updated_at, projected.updated_at);
    }

    #[test]
    fn awaiting_confirmation_row_is_accepted_but_stale() {
        let h = Harness::new(vec![remote("a", "A")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));

        // `verification_pending_provider`: previous data preserved, status
        // stale, confidence unknown, awaiting a consistent confirmation.
        h.at(T2);
        let mut pending = ok_at("a", 10.0, T1);
        pending.status = "stale".to_string();
        pending.error = Some(
            "Latest quota result is awaiting a consistent confirmation (optimistic-percent-jump)"
                .to_string(),
        );
        pending.windows[0].confidence = "unknown".to_string();
        let transition = committed(store.commit(&h.config, &flight("a", 1, 2, vec![pending])));
        assert_eq!(
            transition.outcome,
            TerminalOutcome::Accepted,
            "no error row"
        );
        let state = instance(&store, &h.config, "a");
        assert!(state.stale);
        assert_eq!(state.last_attempt_at.as_deref(), Some(T2));
        assert_eq!(
            state.last_success_at.as_deref(),
            Some(T1),
            "preserved data keeps the old success time"
        );
    }

    #[test]
    fn out_of_order_commits_never_overwrite_each_other() {
        // M06/M09: legacy rows for A and B exist; each commit replaces only
        // its own rows, in either completion order.
        let snapshot = AppSnapshot {
            schema_version: 1,
            providers: vec![ok_at("a", 10.0, T1), ok_at("b", 20.0, T1)],
            refreshed_at: T1.to_string(),
        };
        let run = |order: [&str; 2]| {
            let h = Harness::new(vec![remote("a", "A"), remote("b", "B")]);
            let mut store = h.store();
            store.sync_config(&h.config);
            store.load_legacy(&h.config, snapshot.clone());
            assert_eq!(store.revision(), 2, "sync + legacy load");
            h.at(T2);
            for (index, id) in order.iter().enumerate() {
                let used = if *id == "a" { 75.0 } else { 65.0 };
                let transition = committed(store.commit(
                    &h.config,
                    &flight(id, 1, index as u64 + 10, vec![ok_at(id, used, T2)]),
                ));
                assert_eq!(transition.revision, store.revision());
            }
            assert_eq!(store.revision(), 4);
            store.project(&h.config).expect("data")
        };
        let b_then_a = run(["b", "a"]);
        assert_eq!(
            row_values(&b_then_a.providers),
            vals(&[("a", Some(75.0)), ("b", Some(65.0))]),
            "config order, not completion order"
        );
        assert_eq!(run(["a", "b"]), b_then_a);
    }

    // -----------------------------------------------------------------------
    // §3 generations
    // -----------------------------------------------------------------------

    #[test]
    fn presentation_only_changes_keep_the_generation_and_reproject() {
        let mut h = Harness::new(vec![remote("a", "A"), remote("b", "B")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        committed(store.commit(&h.config, &flight("b", 1, 2, vec![ok_at("b", 20.0, T1)])));
        let revision = store.revision();

        // Rename, reorder, label overrides, hide a window, tray/screenshot flags.
        h.config.providers = vec![
            with_flags(
                with_label(
                    with_visible(remote("b", "Bee"), &["weekly"]),
                    "weekly",
                    "Bee Weekly",
                ),
                false,
                true,
            ),
            remote("a", "A renamed"),
        ];
        let sync = store.sync_config(&h.config);
        assert_eq!(
            sync,
            ConfigSync {
                bumped: Vec::new(),
                changed: true,
                urgent: false
            }
        );
        assert_eq!(store.revision(), revision + 1);
        assert_eq!(store.generation_of("a"), Some(1));
        assert_eq!(store.generation_of("b"), Some(1));
        assert_eq!(store.previous_group("a").len(), 1, "rows are kept");
        assert_eq!(store.previous_group("b").len(), 1);
        assert_eq!(
            stored_ids(&store),
            vec!["b", "a"],
            "rows follow the config order"
        );
        assert_eq!(
            store
                .view(&h.config, "s", "c", Vec::new())
                .config_presentation_revision,
            2
        );
        let projected = store.project(&h.config).unwrap().providers;
        assert_eq!(projected[0].id, "b");
        assert_eq!(projected[0].name, "Bee");
        assert_eq!(projected[0].windows[0].label, "Bee Weekly");
        assert_eq!(projected[1].id, "a");
        assert_eq!(projected[1].name, "A renamed");
        assert_eq!(
            instance(&store, &h.config, "a").outcome,
            Some(TerminalOutcome::Accepted),
            "no bump"
        );
        assert_eq!(
            instance(&store, &h.config, "a").last_success_at.as_deref(),
            Some(T1)
        );
    }

    #[test]
    fn credential_change_bumps_generation_and_drops_rows() {
        let mut h = Harness::new(vec![
            with_env(remote("a", "A"), "API_KEY", "account-1"),
            remote("b", "B"),
        ]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        committed(store.commit(&h.config, &flight("b", 1, 2, vec![ok_at("b", 20.0, T1)])));
        assert!(store.set_phase("a", InstancePhase::Running, Some(3)));
        let revision = store.revision();

        h.config.providers[0] = with_env(remote("a", "A"), "API_KEY", "account-2");
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, vec![("a".to_string(), 2)]);
        assert_eq!(sync.changed, true);
        assert!(sync.urgent, "accepted rows were dropped");
        assert_eq!(store.revision(), revision + 1);
        assert_eq!(store.generation_of("a"), Some(2));
        assert_eq!(
            store.generation_of("b"),
            Some(1),
            "only the changed instance"
        );
        assert_eq!(projected_ids(&store, &h.config), vec!["b"]);
        let state = instance(&store, &h.config, "a");
        assert!(state.row_ids.is_empty());
        assert!(!state.stale, "no rows, nothing stale");
        assert_eq!(state.outcome, Some(TerminalOutcome::Superseded));
        assert_eq!(state.phase, InstancePhase::Idle);
        assert_eq!(state.flight_id, None);
        assert_eq!(
            state.last_success_at, None,
            "the old identity's success is not the new one's"
        );
        assert_eq!(state.last_attempt_at.as_deref(), Some(T1), "history");
        assert_eq!(store.previous_group("a"), Vec::<ProviderSnapshot>::new());
        assert!(store.has_data(), "other instances still have data");

        // The new generation's result lands normally.
        h.at(T2);
        let transition =
            committed(store.commit(&h.config, &flight("a", 2, 4, vec![ok_at("a", 30.0, T2)])));
        assert_eq!(transition.generation, 2);
        assert_eq!(row_values(&transition.after), vals(&[("a", Some(30.0))]));
        assert_eq!(
            projected_values(&store, &h.config),
            vals(&[("a", Some(30.0)), ("b", Some(20.0))])
        );
    }

    #[test]
    fn proxy_only_change_bumps_generation_but_keeps_rows_stale() {
        let h = Harness::new(vec![remote("a", "A")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        let revision = store.revision();

        let mut config = h.config.clone();
        config.providers[0] = with_proxy(remote("a", "A"), "http://127.0.0.1:8080");
        let sync = store.sync_config(&config);
        assert_eq!(sync.bumped, vec![("a".to_string(), 2)]);
        assert_eq!(sync.changed, true);
        assert!(!sync.urgent, "rows are kept");
        assert_eq!(store.revision(), revision + 1);
        assert_eq!(
            projected_values(&store, &config),
            vals(&[("a", Some(10.0))])
        );
        let state = instance(&store, &config, "a");
        assert_eq!(state.row_ids, vec!["a"]);
        assert!(state.stale, "waiting for the new generation");
        assert_eq!(state.outcome, Some(TerminalOutcome::Superseded));
        assert_eq!(
            state.last_success_at.as_deref(),
            Some(T1),
            "same identity: history kept"
        );
        assert_eq!(state.phase, InstancePhase::Idle);

        // Timeout and the global proxy follow the same policy.
        config.providers[0] = with_timeout(remote("a", "A"), 45);
        assert_eq!(
            store.sync_config(&config).bumped,
            vec![("a".to_string(), 3)]
        );
        config.network_proxy = Some(http_proxy());
        let sync = store.sync_config(&config);
        assert_eq!(sync.bumped, vec![("a".to_string(), 4)]);
        assert!(!sync.urgent);
        assert_eq!(store.previous_group("a").len(), 1);
        assert!(instance(&store, &config, "a").stale);
    }

    #[test]
    fn visible_window_expansion_bumps_but_keeps_rows_stale() {
        let mut h = Harness::new(vec![with_visible(remote("a", "A"), &["weekly"])]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        let revision = store.revision();

        // Restoring a window the runner dropped needs fresh data.
        h.config.providers[0] = with_visible(remote("a", "A"), &["weekly", "daily"]);
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, vec![("a".to_string(), 2)]);
        assert!(sync.changed);
        assert!(!sync.urgent, "rows are kept");
        assert_eq!(store.revision(), revision + 1);
        assert_eq!(store.previous_group("a").len(), 1);
        let state = instance(&store, &h.config, "a");
        assert!(state.stale);
        assert_eq!(state.outcome, Some(TerminalOutcome::Superseded));
        assert_eq!(state.last_success_at.as_deref(), Some(T1));
        assert_eq!(store.config_presentation_revision, 2);

        // The same config again does not bump twice.
        assert_eq!(store.sync_config(&h.config), empty_sync());

        // Shrinking / reordering is presentation-only.
        h.config.providers[0] = with_visible(remote("a", "A"), &["daily", "weekly"]);
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, Vec::<(String, u64)>::new());
        assert_eq!(store.generation_of("a"), Some(2));
        assert!(
            instance(&store, &h.config, "a").stale,
            "still waiting for generation 2's result"
        );
        h.config.providers[0] = with_visible(remote("a", "A"), &["daily"]);
        assert_eq!(
            store.sync_config(&h.config).bumped,
            Vec::<(String, u64)>::new()
        );

        // An empty list shows every window: the widest state.
        h.config.providers[0] = with_visible(remote("a", "A"), &[]);
        assert_eq!(
            store.sync_config(&h.config).bumped,
            vec![("a".to_string(), 3)]
        );
        assert_eq!(store.previous_group("a").len(), 1);
    }

    #[test]
    fn deleting_then_re_adding_the_same_id_never_reuses_the_generation() {
        let mut h = Harness::new(vec![remote("a", "A")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));

        h.config.providers = Vec::new();
        let sync = store.sync_config(&h.config);
        assert_eq!(
            sync.bumped,
            Vec::<(String, u64)>::new(),
            "deleting keeps the count"
        );
        assert!(sync.changed && sync.urgent, "rows were dropped");
        assert_eq!(
            store.generation_of("a"),
            Some(1),
            "tombstone keeps the count"
        );
        assert_eq!(projected_ids(&store, &h.config), Vec::<String>::new());
        assert_eq!(store.previous_group("a"), Vec::<ProviderSnapshot>::new());

        h.config.providers = vec![remote("a", "A again")];
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, vec![("a".to_string(), 2)]);
        assert!(!sync.urgent, "nothing left to drop");
        assert_eq!(store.generation_of("a"), Some(2));
        assert_eq!(
            store.commit(&h.config, &flight("a", 1, 2, vec![ok_at("a", 99.0, T2)])),
            CommitResult::Rejected(RejectReason::Superseded),
            "the old generation is never reused"
        );
        h.at(T2);
        committed(store.commit(&h.config, &flight("a", 2, 3, vec![ok_at("a", 20.0, T2)])));
        assert_eq!(
            projected_values(&store, &h.config),
            vals(&[("a", Some(20.0))])
        );
    }

    #[test]
    fn disabling_drops_rows_without_a_fetch() {
        let mut h = Harness::new(vec![remote("a", "A"), remote("b", "B")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        committed(store.commit(&h.config, &flight("b", 1, 2, vec![ok_at("b", 20.0, T1)])));
        assert!(store.set_phase("a", InstancePhase::Running, Some(3)));
        let revision = store.revision();

        h.config.providers[0] = enabled(remote("a", "A"), false);
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, Vec::<(String, u64)>::new());
        assert_eq!(sync.changed, true);
        assert!(sync.urgent);
        assert_eq!(store.revision(), revision + 1);
        assert_eq!(projected_ids(&store, &h.config), vec!["b"]);
        assert_eq!(
            store.generation_of("a"),
            Some(1),
            "entry kept as a tombstone"
        );
        assert_eq!(store.previous_group("a"), Vec::<ProviderSnapshot>::new());
        let view = store.view(&h.config, "s", "c", Vec::new());
        assert_eq!(
            view.instances
                .iter()
                .map(|i| i.instance_id.as_str())
                .collect::<Vec<_>>(),
            vec!["b"],
            "disabled instances are not in the view"
        );
        assert!(
            !store.bump_generation(&h.config, "a"),
            "no bump for a disabled id"
        );
        assert_eq!(store.revision(), revision + 1);
        assert_eq!(
            store.commit(&h.config, &flight("a", 1, 3, vec![ok_at("a", 1.0, T2)])),
            CommitResult::Rejected(RejectReason::Disabled),
            "no fetch result is accepted for a disabled instance"
        );

        // Re-enabling never reuses the generation.
        h.config.providers[0] = remote("a", "A");
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, vec![("a".to_string(), 2)]);
        assert_eq!(store.generation_of("a"), Some(2));
    }

    #[test]
    fn managed_secret_bump_uses_the_identity_policy() {
        let h = Harness::new(vec![
            with_env(
                remote("a", "A"),
                "API_TOKEN",
                "${secret:providers/a/API_TOKEN}",
            ),
            enabled(remote("off", "Off"), false),
        ]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        assert!(store.set_phase("a", InstancePhase::Running, Some(2)));
        let revision = store.revision();

        assert!(store.bump_generation(&h.config, "a"));
        assert_eq!(store.revision(), revision + 1);
        assert_eq!(store.generation_of("a"), Some(2));
        assert_eq!(
            projected_ids(&store, &h.config),
            Vec::<String>::new(),
            "rows dropped"
        );
        let state = instance(&store, &h.config, "a");
        assert!(!state.stale);
        assert_eq!(state.last_success_at, None);
        assert_eq!(state.outcome, Some(TerminalOutcome::Superseded));
        assert_eq!(state.phase, InstancePhase::Idle);
        assert_eq!(state.flight_id, None);

        for unknown in ["nope", "off"] {
            assert!(!store.bump_generation(&h.config, unknown));
        }
        assert_eq!(
            store.revision(),
            revision + 1,
            "rejected bumps change nothing"
        );
        assert_eq!(
            store.commit(&h.config, &flight("a", 1, 2, vec![ok_at("a", 1.0, T2)])),
            CommitResult::Rejected(RejectReason::Superseded)
        );

        // The signature is refreshed from the config: a following sync of the
        // unchanged config does not bump again.
        assert_eq!(store.sync_config(&h.config), empty_sync());
    }

    #[test]
    fn a_stale_generation_commit_is_rejected_as_superseded() {
        // M07
        let mut h = Harness::new(vec![remote("a", "A"), remote("b", "B")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        h.config.providers[0] = with_env(remote("a", "A"), "API_KEY", "account-2");
        store.sync_config(&h.config);
        committed(store.commit(&h.config, &flight("b", 1, 2, vec![ok_at("b", 20.0, T1)])));
        let revision = store.revision();
        let before = store.project(&h.config);
        let instance_before = instance(&store, &h.config, "a");

        assert_eq!(
            store.commit(&h.config, &flight("a", 1, 3, vec![ok_at("a", 99.0, T2)])),
            CommitResult::Rejected(RejectReason::Superseded)
        );
        assert_eq!(store.revision(), revision, "no revision bump");
        assert_eq!(store.project(&h.config), before, "nothing changed");
        assert_eq!(instance(&store, &h.config, "a"), instance_before);
        assert_eq!(store.previous_group("a"), Vec::<ProviderSnapshot>::new());
        assert_eq!(
            projected_values(&store, &h.config),
            vals(&[("b", Some(20.0))])
        );
    }

    #[test]
    fn disabled_commit_is_rejected() {
        let mut h = Harness::new(vec![remote("a", "A")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.config.providers[0] = enabled(remote("a", "A"), false);
        let revision = store.revision();

        // With or without a sync in between: the config at commit time wins.
        assert_eq!(
            store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 1.0, T1)])),
            CommitResult::Rejected(RejectReason::Disabled)
        );
        assert_eq!(store.revision(), revision);
        store.sync_config(&h.config);
        let revision = store.revision();
        assert_eq!(
            store.commit(&h.config, &flight("a", 1, 2, vec![ok_at("a", 1.0, T1)])),
            CommitResult::Rejected(RejectReason::Disabled)
        );
        assert_eq!(store.revision(), revision);
        assert!(!store.has_data());
    }

    #[test]
    fn deleted_commit_is_rejected() {
        let mut h = Harness::new(vec![remote("a", "A")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.config.providers = Vec::new();
        let revision = store.revision();
        assert_eq!(
            store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 1.0, T1)])),
            CommitResult::Rejected(RejectReason::Deleted)
        );
        assert_eq!(
            store.commit(
                &h.config,
                &flight("never-existed", 1, 1, vec![ok_at("x", 1.0, T1)])
            ),
            CommitResult::Rejected(RejectReason::Deleted)
        );
        assert_eq!(store.revision(), revision);
        assert!(!store.has_data());
    }

    #[test]
    fn commit_rejects_a_config_change_that_was_never_synced() {
        // The signature is re-derived at commit time: a config save that
        // bypassed `sync_config` still cannot be overwritten.
        let mut h = Harness::new(vec![with_env(remote("a", "A"), "API_KEY", "account-1")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        let revision = store.revision();

        h.config.providers[0] = with_env(remote("a", "A"), "API_KEY", "account-2");
        assert_eq!(
            store.commit(&h.config, &flight("a", 1, 2, vec![ok_at("a", 99.0, T2)])),
            CommitResult::Rejected(RejectReason::Superseded),
            "same generation number, but the identity changed"
        );
        assert_eq!(store.revision(), revision);
        assert_eq!(
            projected_values(&store, &h.config),
            vals(&[("a", Some(10.0))])
        );

        // A presentation-only edit does not reject.
        h.config.providers[0] = named(
            with_env(remote("a", "A"), "API_KEY", "account-1"),
            "A renamed",
        );
        committed(store.commit(&h.config, &flight("a", 1, 3, vec![ok_at("a", 11.0, T2)])));
    }

    #[test]
    fn external_secret_edit_between_sync_and_commit_is_rejected_as_superseded() {
        let h = Harness::new(vec![with_env(remote("a", "A"), "TOKEN", "${secret:FAKE}")]);
        let secrets = h.temp.path().join("secrets");
        std::fs::create_dir_all(&secrets).expect("secrets dir");
        let secret = secrets.join("FAKE.txt");
        std::fs::write(&secret, "fixture-value-1").expect("secret file");
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        assert!(store.set_phase("a", InstancePhase::Running, Some(2)));
        let revision = store.revision();

        // Hand-edited (different length → different stat) while a flight
        // is running; no `sync_config` in between.
        std::fs::write(&secret, "fixture-value-2-longer").expect("rewrite secret");
        assert_eq!(
            store.commit(&h.config, &flight("a", 1, 2, vec![ok_at("a", 99.0, T2)])),
            CommitResult::Rejected(RejectReason::Superseded)
        );
        assert_eq!(store.revision(), revision, "nothing changed");
        assert_eq!(
            instance(&store, &h.config, "a").phase,
            InstancePhase::Running,
            "rejections never touch the phase"
        );

        // The next sync catches up with the generation.
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, vec![("a".to_string(), 2)]);
        assert!(sync.urgent);
    }

    #[test]
    fn env_vars_order_does_not_bump_the_generation() {
        // `env_vars` is a `HashMap`: the signature is canonicalized with
        // sorted keys, so insertion/iteration order is irrelevant.
        let keys = [
            "Z_KEY", "A_KEY", "M_KEY", "B_KEY", "Y_KEY", "C_KEY", "X_KEY", "D_KEY",
        ];
        let build = |reverse: bool| {
            let mut provider = remote("a", "A");
            let mut order: Vec<&str> = keys.to_vec();
            if reverse {
                order.reverse();
            }
            for key in order {
                provider = with_env(provider, key, "literal");
            }
            provider
        };
        let forward = build(false);
        let backward = build(true);
        let ProviderConfig::Remote {
            env_vars: forward_map,
            ..
        } = &forward;
        let ProviderConfig::Remote {
            env_vars: backward_map,
            ..
        } = &backward;
        assert_eq!(forward_map, backward_map, "same bindings");
        let h = Harness::new(vec![forward.clone()]);
        let config_dir = h.temp.path();
        assert_eq!(
            compute_signature(config_dir, &h.config, &forward),
            compute_signature(config_dir, &config_with(vec![backward.clone()]), &backward),
            "sorted keys: the map's iteration order is irrelevant"
        );

        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        let revision = store.revision();
        let other = config_with(vec![backward]);
        assert_eq!(store.sync_config(&other), empty_sync());
        assert_eq!(store.revision(), revision);
        assert_eq!(store.generation_of("a"), Some(1));
        assert_eq!(store.previous_group("a").len(), 1);

        // A renamed key or a changed binding still bumps.
        let other = config_with(vec![with_env(remote("a", "A"), "A_KEY", "other")]);
        let sync = store.sync_config(&other);
        assert_eq!(sync.bumped, vec![("a".to_string(), 2)]);
    }

    #[test]
    fn secret_file_metadata_change_bumps_the_generation() {
        let mut h = Harness::new(vec![
            with_env(remote("a", "A"), "TOKEN", "${secret:FAKE}"),
            remote("b", "B"),
        ]);
        // A quoted `${file:PATH}` target (the resolver reads the path as
        // written, so an absolute one is fingerprinted wherever the cwd is).
        let cookie_path = h.temp.path().join("cookies.txt");
        h.config.providers[0] = with_env(
            h.config.providers[0].clone(),
            "COOKIE",
            &format!("${{file:\"{}\"}}", cookie_path.display()),
        );
        let secrets = h.temp.path().join("secrets");
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        committed(store.commit(&h.config, &flight("b", 1, 2, vec![ok_at("b", 20.0, T1)])));
        assert_eq!(
            store.generation_of("a"),
            Some(1),
            "missing files are part of the signature"
        );

        // A previously missing user-managed secret appears.
        std::fs::create_dir_all(&secrets).expect("secrets dir");
        std::fs::write(secrets.join("FAKE.txt"), "fixture-secret-1").expect("secret file");
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, vec![("a".to_string(), 2)]);
        assert!(sync.urgent);
        assert_eq!(store.generation_of("b"), Some(1));
        assert_eq!(projected_ids(&store, &h.config), vec!["b"]);
        assert_eq!(
            store.sync_config(&h.config),
            empty_sync(),
            "stable until the file changes again"
        );

        // Its metadata changes (length).
        std::fs::write(secrets.join("FAKE.txt"), "fixture-secret-2-longer").expect("rewrite");
        assert_eq!(
            store.sync_config(&h.config).bumped,
            vec![("a".to_string(), 3)]
        );

        // The quoted `${file:...}` target is fingerprinted the same way.
        std::fs::write(&cookie_path, "session=1").expect("cookie file");
        assert_eq!(
            store.sync_config(&h.config).bumped,
            vec![("a".to_string(), 4)]
        );
        std::fs::write(&cookie_path, "session=1; expanded").expect("rewrite");
        assert_eq!(
            store.sync_config(&h.config).bumped,
            vec![("a".to_string(), 5)]
        );
        assert_eq!(store.sync_config(&h.config), empty_sync());
        assert_eq!(store.generation_of("b"), Some(1));

        // Signatures are digests of metadata only and never leak contents.
        let debug = format!("{store:?}");
        for secret in ["fixture-secret-2-longer", "session=1; expanded"] {
            assert!(
                !debug.contains(secret),
                "Debug never contains secret contents"
            );
        }
        let state = &store.instances["a"];
        assert!(
            !debug.contains(&state.signature.identity)
                && !debug.contains(&state.signature.transport)
        );
        assert_eq!(state.signature.identity.len(), 64);
        assert_eq!(state.signature.transport.len(), 64);
        let view = view_json(&store, &h.config);
        assert!(!view.to_string().contains(&state.signature.identity));
    }

    #[test]
    fn managed_secret_file_changes_bump_the_generation() {
        // `${secret:providers/INSTANCE/PARAM}` is fingerprinted like any
        // other credential file, in addition to the explicit bump.
        let h = Harness::new(vec![with_env(
            remote("a", "A"),
            "API_TOKEN",
            "${secret:providers/a/API_TOKEN}",
        )]);
        let mut store = h.store();
        store.sync_config(&h.config);
        assert_eq!(store.generation_of("a"), Some(1));
        let managed = h.temp.path().join("secrets").join("providers").join("a");
        std::fs::create_dir_all(&managed).expect("managed dir");
        std::fs::write(managed.join("API_TOKEN.txt"), "fixture").expect("managed secret");
        assert_eq!(
            store.sync_config(&h.config).bumped,
            vec![("a".to_string(), 2)]
        );
    }

    #[test]
    fn identity_set_bump_is_urgent_and_a_cold_start_never_readopts_the_old_rows() {
        let mut h = Harness::new(vec![
            with_env(remote("a", "A"), "API_KEY", "account-1"),
            remote("b", "B"),
        ]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.at(T1);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 10.0, T1)])));
        committed(store.commit(&h.config, &flight("b", 1, 2, vec![ok_at("b", 20.0, T1)])));

        h.config.providers[0] = with_env(remote("a", "A"), "API_KEY", "account-2");
        let sync = store.sync_config(&h.config);
        assert!(
            sync.urgent,
            "the writer must flush before the view is published"
        );

        // The flushed projection (what a cold start finds on disk) has no
        // row for the old account, so it is never re-adopted by exact id.
        let flushed = store.project(&h.config).expect("data");
        assert_eq!(
            flushed
                .providers
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b"]
        );
        let mut cold = h.store();
        cold.load_legacy(&h.config, flushed);
        assert_eq!(projected_ids(&cold, &h.config), vec!["b"]);
        assert_eq!(cold.previous_group("a"), Vec::<ProviderSnapshot>::new());
        assert_eq!(
            cold.generation_of("a"),
            Some(1),
            "a fresh process starts a fresh counter"
        );
        assert_eq!(cold.sync_config(&h.config), empty_sync());

        // Rows kept → nothing to flush urgently.
        h.config.providers[1] = with_proxy(remote("b", "B"), "http://127.0.0.1:8080");
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, vec![("b".to_string(), 2)]);
        assert!(!sync.urgent);

        // Deleting or disabling an instance with rows is urgent; an identity
        // change on an instance without rows is not.
        h.config.providers[1] = enabled(remote("b", "B"), false);
        assert!(store.sync_config(&h.config).urgent);
        h.config.providers[0] = with_env(remote("a", "A"), "API_KEY", "account-3");
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, vec![("a".to_string(), 3)]);
        assert!(!sync.urgent, "a had no rows left to drop");
        h.config.providers = Vec::new();
        let sync = store.sync_config(&h.config);
        assert!(!sync.urgent && sync.changed);
    }

    // -----------------------------------------------------------------------
    // Legacy adoption and refreshedAt
    // -----------------------------------------------------------------------

    #[test]
    fn load_legacy_attributes_rows_by_exact_id_only() {
        // M24
        let mut h = Harness::new(vec![remote("a", "A"), remote("b", "B"), remote("c", "C")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        h.config.providers[2] = with_env(remote("c", "C"), "API_KEY", "account-2");
        store.sync_config(&h.config);
        let revision = store.revision();

        let snapshot = AppSnapshot {
            schema_version: 1,
            refreshed_at: "2026-01-20T08:00:00Z".to_string(),
            providers: vec![
                ok_at("orphan", 1.0, T1),
                ok_at("a", 10.0, "2026-01-20T07:00:00Z"),
                ok_at("A", 11.0, T1),
                ok_at("b", 20.0, "2026-01-20T07:30:00Z"),
                ok_at("c", 30.0, T1),
                ok_at("a", 12.0, T1),
            ],
        };
        store.load_legacy(&h.config, snapshot);
        assert!(store.has_data());
        assert_eq!(store.revision(), revision + 1, "rows were adopted");
        assert_eq!(
            projected_ids(&store, &h.config),
            vec!["a", "b"],
            "orphan, case-mismatched, advanced and duplicate rows stay out"
        );
        assert_eq!(
            store.previous_group("a"),
            vec![ok_at("a", 10.0, "2026-01-20T07:00:00Z")],
            "the first exact match, like the legacy read rule"
        );
        assert_eq!(
            store.previous_group("c"),
            Vec::<ProviderSnapshot>::new(),
            "c's generation advanced in this process"
        );
        assert_eq!(
            store.owners.keys().cloned().collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        let projected = store.project(&h.config).unwrap();
        assert_eq!(
            projected.refreshed_at, "2026-01-20T08:00:00Z",
            "taken when the store has none yet"
        );
        let a = instance(&store, &h.config, "a");
        assert_eq!(a.row_ids, vec!["a"]);
        assert_eq!(
            a.last_success_at.as_deref(),
            Some("2026-01-20T07:00:00Z"),
            "from the row's updatedAt"
        );
        assert_eq!(a.outcome, None);
        assert_eq!(a.phase, InstancePhase::Idle);
        assert!(!a.stale);

        // The same baseline again → no revision.
        let before = store.project(&h.config);
        let revision = store.revision();
        store.load_legacy(
            &h.config,
            AppSnapshot {
                schema_version: 1,
                refreshed_at: "2026-01-20T08:00:00Z".to_string(),
                providers: vec![
                    ok_at("a", 10.0, "2026-01-20T07:00:00Z"),
                    ok_at("b", 20.0, "2026-01-20T07:30:00Z"),
                ],
            },
        );
        assert_eq!(store.revision(), revision);
        assert_eq!(store.project(&h.config), before);

        // A stale legacy row marks the instance stale; an error row has no
        // success time.
        let mut stale_b = ok_at("b", 20.0, "2026-01-20T07:30:00Z");
        stale_b.status = "stale".to_string();
        store.load_legacy(
            &h.config,
            AppSnapshot {
                schema_version: 1,
                refreshed_at: "2026-01-21T08:00:00Z".to_string(),
                providers: vec![stale_b, error_at("a", "legacy failure", T1)],
            },
        );
        assert!(instance(&store, &h.config, "b").stale);
        let a = instance(&store, &h.config, "a");
        assert_eq!(a.row_ids, vec!["a"]);
        assert_eq!(a.last_success_at, None);
        assert!(!a.stale);
        assert_eq!(
            store.project(&h.config).unwrap().refreshed_at,
            "2026-01-20T08:00:00Z",
            "the store already has one"
        );
    }

    #[test]
    fn load_legacy_before_any_sync_creates_generation_one_entries() {
        let h = Harness::new(vec![remote("a", "A")]);
        let mut store = h.store();
        store.load_legacy(
            &h.config,
            AppSnapshot {
                schema_version: 1,
                refreshed_at: T1.to_string(),
                providers: vec![ok_at("a", 10.0, T1)],
            },
        );
        assert_eq!(store.revision(), 1);
        assert_eq!(store.generation_of("a"), Some(1));
        assert_eq!(
            store
                .view(&h.config, "s", "c", Vec::new())
                .config_presentation_revision,
            1
        );
        // The following sync of the same config is a no-op.
        assert_eq!(store.sync_config(&h.config), empty_sync());
        assert_eq!(store.revision(), 1);
        assert_eq!(
            serde_json::to_value(store.view(&h.config, "s", "c", Vec::new())).unwrap()["instances"]
                [0]["lastSuccessAt"],
            json!(T1)
        );
    }

    #[test]
    fn mark_round_finished_moves_refreshed_at_only_then() {
        // M01/M14: a partial commit never impersonates a finished round.
        let h = Harness::new(vec![remote("a", "A"), remote("b", "B")]);
        let mut store = h.store();
        store.load_legacy(
            &h.config,
            AppSnapshot {
                schema_version: 1,
                refreshed_at: "2026-01-20T08:00:00Z".to_string(),
                providers: vec![ok_at("a", 10.0, T1), ok_at("b", 20.0, T1)],
            },
        );
        assert_eq!(
            store.project(&h.config).unwrap().refreshed_at,
            "2026-01-20T08:00:00Z"
        );
        let revision = store.revision();

        h.at(T2);
        committed(store.commit(&h.config, &flight("a", 1, 1, vec![ok_at("a", 15.0, T2)])));
        assert_eq!(store.revision(), revision + 1);
        assert_eq!(
            store.project(&h.config).unwrap().refreshed_at,
            "2026-01-20T08:00:00Z",
            "partial: unchanged"
        );

        store.mark_round_finished(T3);
        assert_eq!(store.revision(), revision + 2);
        assert_eq!(store.project(&h.config).unwrap().refreshed_at, T3);
        assert_eq!(
            store
                .view(&h.config, "s", "c", Vec::new())
                .snapshot
                .unwrap()
                .refreshed_at,
            T3
        );
    }

    #[test]
    fn mark_round_finished_makes_a_zero_enabled_round_a_snapshot() {
        // A full refresh with no enabled instance must return an empty
        // snapshot (legacy behaviour), not `None`.
        let h = Harness::new(vec![
            enabled(remote("off", "Off"), false),
            enabled(remote("later", "Later"), false),
        ]);
        let mut store = h.store();
        store.sync_config(&h.config);
        assert!(!store.has_data());
        assert_eq!(
            store.project(&h.config),
            None,
            "before the first finished ticket"
        );

        store.mark_round_finished(T1);
        assert!(store.has_data());
        assert_eq!(
            store.project(&h.config),
            Some(AppSnapshot {
                schema_version: 1,
                providers: Vec::new(),
                refreshed_at: T1.to_string()
            })
        );
        let view = store.view(&h.config, "s", "c", Vec::new());
        assert_eq!(
            view.snapshot.as_ref().map(|s| s.providers.len()),
            Some(0),
            "snapshot is Some(empty), not null"
        );
        assert_eq!(
            serde_json::to_value(&view).unwrap()["snapshot"]["providers"],
            json!([])
        );
    }

    #[test]
    fn load_legacy_adopts_rows_and_makes_the_store_have_data() {
        // Cold start with a disk cache: rows are adopted by exact id and the
        // store projects immediately (never `None` after adopting rows).
        let h = Harness::new(vec![remote("a", "A"), remote("b", "B")]);
        let mut store = h.store();
        store.sync_config(&h.config);
        assert!(!store.has_data());
        store.load_legacy(
            &h.config,
            AppSnapshot {
                schema_version: 1,
                refreshed_at: "2026-01-20T08:00:00Z".to_string(),
                providers: vec![ok_at("b", 20.0, "2026-01-20T07:30:00Z")],
            },
        );
        assert!(store.has_data());
        assert_eq!(projected_ids(&store, &h.config), vec!["b"]);
        assert_eq!(
            store
                .view(&h.config, "s", "c", Vec::new())
                .snapshot
                .is_some(),
            true
        );

        // An existing cache file without adoptable rows still yields a
        // snapshot, like the legacy read path.
        let mut empty = h.store();
        empty.sync_config(&h.config);
        empty.load_legacy(
            &h.config,
            AppSnapshot {
                schema_version: 1,
                refreshed_at: T1.to_string(),
                providers: vec![ok_at("orphan", 1.0, T1)],
            },
        );
        assert!(empty.has_data());
        assert_eq!(
            empty.project(&h.config),
            Some(AppSnapshot {
                schema_version: 1,
                providers: Vec::new(),
                refreshed_at: T1.to_string()
            })
        );
    }

    // -----------------------------------------------------------------------
    // Projection and view
    // -----------------------------------------------------------------------

    #[test]
    fn project_applies_config_order_names_labels_and_visible_windows() {
        // The `cached_snapshot_filter_applies_visible_window_order` scenario
        // through the store.
        let window = |id: &str| crate::quota::QuotaWindow {
            id: id.to_string(),
            label: id.to_string(),
            remaining: None,
            used: None,
            limit: None,
            unit: None,
            used_percent: Some(10.0),
            remaining_percent: Some(90.0),
            warning_remaining: None,
            reset_at: None,
            reset_text: None,
            confidence: "exact".to_string(),
        };
        let mut h = Harness::new(vec![with_label(
            with_visible(remote("remote-a", "Remote A"), &["weekly", "daily"]),
            "weekly",
            "Renamed Weekly",
        )]);
        let mut store = h.store();
        store.sync_config(&h.config);
        let mut row = ok_at("remote-a", 10.0, T1);
        row.windows = vec![window("daily"), window("weekly"), window("monthly")];
        h.at(T1);
        committed(store.commit(&h.config, &flight("remote-a", 1, 1, vec![row])));

        let projected = store.project(&h.config).unwrap();
        assert_eq!(projected.schema_version, 1);
        assert_eq!(
            projected.providers[0].name, "Remote A",
            "config name overrides the row name"
        );
        assert_eq!(
            projected.providers[0]
                .windows
                .iter()
                .map(|w| w.id.as_str())
                .collect::<Vec<_>>(),
            vec!["weekly", "daily"]
        );
        assert_eq!(projected.providers[0].windows[0].label, "Renamed Weekly");
        // The stored rows are never mutated by projecting.
        assert_eq!(store.previous_group("remote-a")[0].windows.len(), 3);
        assert_eq!(store.previous_group("remote-a")[0].name, "Fake remote-a");
        assert_eq!(
            store.previous_group("remote-a")[0].windows[0].label,
            "daily"
        );

        // Rename/reorder/disable apply immediately to the same rows.
        h.config.providers = vec![
            with_label(remote("remote-b", "Renamed B"), "weekly", "Renamed Weekly"),
            enabled(remote("remote-a", "Remote A"), false),
        ];
        store.sync_config(&h.config);
        committed(store.commit(
            &h.config,
            &flight("remote-b", 1, 2, vec![ok_at("remote-b", 10.0, T1)]),
        ));
        let projected = store.project(&h.config).unwrap();
        assert_eq!(
            projected
                .providers
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            vec!["remote-b"]
        );
        assert_eq!(projected.providers[0].name, "Renamed B");
        assert_eq!(projected.providers[0].windows[0].label, "Renamed Weekly");
        assert_eq!(
            projected_ids(&store, &h.config),
            vec!["remote-b"],
            "disabled rows are not projected"
        );
        // Stored rows never carry the projection's name.
        assert_eq!(store.previous_group("remote-b")[0].name, "Fake remote-b");
    }

    #[test]
    fn view_serializes_the_fixture_envelope_shape() {
        let f01 = parse_fixture(FIXTURES[0].1);
        let f02 = parse_fixture(FIXTURES[1].1);
        let f03 = parse_fixture(FIXTURES[2].1);
        let f04 = parse_fixture(FIXTURES[3].1);
        let f05 = parse_fixture(FIXTURES[4].1);
        let legacy: AppSnapshot =
            serde_json::from_value(f01["snapshot"].clone()).expect("legacy AppSnapshot");

        let mut h = Harness::new(vec![
            remote("fixture-a", "Fixture A"),
            remote("fixture-b", "Fixture B"),
            remote("fixture-c", "Fixture C"),
            remote("fixture-d", "Fixture D"),
        ]);
        let mut store = h.store();
        let (session, context) = ("fixture-session-0001", "fixturectx00000001");
        let mut last_revision = 0_u64;
        let mut last_presentation = 0_u64;
        let mut check =
            |store: &SnapshotStore, config: &AppConfig, fixture: &Value, label: &str| {
                let view = store.view(config, session, context, fixture_rounds(fixture));
                let emitted = serde_json::to_value(&view).expect("view serializes");
                assert_eq!(
                    key_set(&emitted),
                    key_set(fixture),
                    "{label}: top-level keys"
                );
                for key in ["schemaVersion", "sessionId", "contextId"] {
                    assert_eq!(emitted[key], fixture[key], "{label}: {key}");
                }
                assert_eq!(
                    emitted["rounds"], fixture["rounds"],
                    "{label}: rounds are byte-exact"
                );
                assert_eq!(
                    emitted.get("snapshot").is_some(),
                    true,
                    "{label}: snapshot key present"
                );
                assert_eq!(
                    view.revision,
                    store.revision(),
                    "{label}: the store's revision"
                );
                assert!(
                    view.revision > last_revision,
                    "{label}: revision is monotonic"
                );
                assert!(
                    view.config_presentation_revision >= last_presentation,
                    "{label}: presentation revision is monotonic"
                );
                last_revision = view.revision;
                last_presentation = view.config_presentation_revision;
                (view, emitted)
            };

        // 01: legacy data adopted, round 100 started, all four running.
        store.load_legacy(&h.config, legacy);
        assert_eq!(store.revision(), 1, "the legacy load is revision 1");
        for (id, flight_id) in [
            ("fixture-a", 11),
            ("fixture-b", 12),
            ("fixture-c", 13),
            ("fixture-d", 14),
        ] {
            assert!(store.set_phase(id, InstancePhase::Running, Some(flight_id)));
        }
        let (view, emitted) = check(&store, &h.config, &f01, "01-pending");
        assert_eq!(
            emitted["instances"], f01["instances"],
            "01: instances are byte-exact"
        );
        assert_eq!(view.revision, 5, "one revision per phase change");
        assert_eq!(
            emitted["configPresentationRevision"],
            f01["configPresentationRevision"]
        );
        assert_eq!(
            normalize(emitted["snapshot"].clone()),
            normalize(f01["snapshot"].clone()),
            "01: snapshot"
        );
        let pending_refreshed_at = view.snapshot.as_ref().unwrap().refreshed_at.clone();

        // 04 → 02: C then D accepted while A and B run (revision 6, 7).
        let commit =
            |store: &mut SnapshotStore, id: &str, flight_id: u64, used: f64, updated_at: &str| {
                committed(store.commit(
                    &h.config,
                    &flight(
                        id,
                        1,
                        flight_id,
                        vec![fixture_row(
                            id,
                            &format!("Fixture {}", id.to_uppercase().chars().last().unwrap()),
                            used,
                            updated_at,
                        )],
                    ),
                ))
            };
        h.at("2026-11-30T10:00:01.100Z");
        let c = commit(
            &mut store,
            "fixture-c",
            13,
            55.0,
            "2026-11-30T10:00:01.200Z",
        );
        assert_eq!(c.revision, 6);
        let (_, emitted) = check(&store, &h.config, &f04, "04-stale-revision");
        assert_eq!(
            emitted["instances"], f04["instances"],
            "04: instances are byte-exact"
        );
        // (The fixture's D row carries a copy-pasted `resetAt`; every other
        // snapshot field matches.)
        for (emitted_row, expected_row) in normalize(emitted["snapshot"]["providers"].clone())
            .as_array()
            .unwrap()
            .iter()
            .zip(
                normalize(f04["snapshot"]["providers"].clone())
                    .as_array()
                    .unwrap(),
            )
        {
            assert_eq!(emitted_row["id"], expected_row["id"]);
            assert_eq!(emitted_row["updatedAt"], expected_row["updatedAt"]);
            assert_eq!(
                emitted_row["windows"][0]["usedPercent"],
                expected_row["windows"][0]["usedPercent"]
            );
        }
        assert_eq!(
            emitted["snapshot"]["refreshedAt"],
            f04["snapshot"]["refreshedAt"]
        );
        h.at("2026-11-30T10:00:01.300Z");
        commit(
            &mut store,
            "fixture-d",
            14,
            45.0,
            "2026-11-30T10:00:01.400Z",
        );
        let (view, emitted) = check(&store, &h.config, &f02, "02-c-first");
        assert_eq!(
            emitted["instances"], f02["instances"],
            "02: instances are byte-exact"
        );
        assert_eq!(view.revision, 7);
        assert_eq!(
            normalize(emitted["snapshot"].clone()),
            normalize(f02["snapshot"].clone()),
            "02: snapshot"
        );
        assert_eq!(
            view.snapshot.as_ref().unwrap().refreshed_at,
            pending_refreshed_at,
            "refreshedAt moves only when the round finishes"
        );

        // 03: A accepted, B failed with cache (revision 8, 9); the round
        // finishes (revision 10).
        h.at("2026-11-30T10:00:01.700Z");
        commit(
            &mut store,
            "fixture-a",
            11,
            75.0,
            "2026-11-30T10:00:01.800Z",
        );
        h.at("2026-11-30T10:00:03.900Z");
        let b =
            committed(store.commit(&h.config, &flight("fixture-b", 1, 12, vec![timed_out_b()])));
        assert_eq!(b.outcome, TerminalOutcome::Failed);
        let (view, emitted) = check(&store, &h.config, &f03, "03-failed-stale (before finish)");
        assert_eq!(
            emitted["instances"], f03["instances"],
            "03: instances are byte-exact"
        );
        assert_eq!(
            normalize(emitted["snapshot"]["providers"].clone()),
            normalize(f03["snapshot"]["providers"].clone()),
            "03: providers"
        );
        assert_eq!(
            view.snapshot.as_ref().unwrap().refreshed_at,
            pending_refreshed_at,
            "a commit alone never moves refreshedAt"
        );
        store.mark_round_finished("2026-11-30T10:00:04.000Z");
        let (view, emitted) = check(&store, &h.config, &f03, "03-failed-stale (finished)");
        assert_eq!(view.revision, 10);
        assert_eq!(
            normalize(emitted["snapshot"].clone()),
            normalize(f03["snapshot"].clone()),
            "03: snapshot after the round finished"
        );
        assert_eq!(
            store.project(&h.config).unwrap().refreshed_at,
            "2026-11-30T10:00:04.000Z"
        );

        // 05: B renamed; A's credentials changed → generation 2, rows dropped
        // (revision 11); the coordinator queues the new generation (12).
        let ProviderConfig::Remote { name, .. } = &mut h.config.providers[1];
        *name = "Fixture B renamed".to_string();
        h.config.providers[0] = with_env(
            remote("fixture-a", "Fixture A"),
            "API_KEY",
            "fixture-account-2",
        );
        let sync = store.sync_config(&h.config);
        assert_eq!(sync.bumped, vec![("fixture-a".to_string(), 2)]);
        assert!(sync.urgent);
        let (view, emitted) = check(&store, &h.config, &f05, "05-generation-change");
        assert_eq!(view.revision, 11);
        assert_eq!(
            emitted["configPresentationRevision"], f05["configPresentationRevision"],
            "05: the rename advanced the presentation revision"
        );
        assert_eq!(
            normalize(without_diagnostics(emitted["snapshot"].clone())),
            normalize(without_diagnostics(f05["snapshot"].clone())),
            "05: snapshot without A, B renamed"
        );
        assert_eq!(view.config_presentation_revision, 2);
        assert!(
            store.set_phase("fixture-a", InstancePhase::Queued, None),
            "the coordinator queues the new generation"
        );
        let emitted =
            serde_json::to_value(store.view(&h.config, session, context, fixture_rounds(&f05)))
                .unwrap();
        assert_eq!(
            emitted["instances"], f05["instances"],
            "05: instances are byte-exact"
        );
        assert_eq!(store.revision(), 12);
        assert_eq!(last_revision, 11);
    }

    fn fixture_row(id: &str, name: &str, used_percent: f64, updated_at: &str) -> ProviderSnapshot {
        let mut row = ok_at(id, used_percent, updated_at);
        row.name = name.to_string();
        row.windows[0].reset_at = Some("2026-12-07T00:00:00.000Z".to_string());
        row
    }

    fn timed_out_b() -> ProviderSnapshot {
        ProviderSnapshot {
            id: "fixture-b".to_string(),
            name: "Fixture B".to_string(),
            status: "error".to_string(),
            source: "remote".to_string(),
            updated_at: None,
            windows: Vec::new(),
            error: Some("Remote provider timed out after 30 seconds".to_string()),
            diagnostics: Some(ProviderDiagnostics {
                checked_at: "2026-11-30T10:00:03.900Z".to_string(),
                messages: Vec::new(),
                command_path: Some(r"C:\\fake\\node.exe".to_string()),
                exit_code: None,
                duration_ms: Some(30000),
                timed_out: Some(true),
                stderr: None,
            }),
            metadata: None,
        }
    }

    #[test]
    fn two_contexts_with_the_same_instance_id_do_not_share_rows() {
        let h1 = Harness::new(vec![remote("shared", "One")]);
        let h2 = Harness::new(vec![remote("shared", "Two")]);
        let mut one = h1.store();
        let mut two = h2.store();
        assert_ne!(
            context_key(&h1.config_path()),
            context_key(&h2.config_path())
        );
        one.sync_config(&h1.config);
        h1.at(T1);
        let transition = committed(one.commit(
            &h1.config,
            &flight("shared", 1, 1, vec![ok_at("shared", 10.0, T1)]),
        ));
        assert_eq!(transition.context_key, context_key(&h1.config_path()));

        two.sync_config(&h2.config);
        assert_eq!(two.revision(), 1);
        assert!(!two.has_data());
        assert_eq!(two.previous_group("shared"), Vec::<ProviderSnapshot>::new());
        assert_eq!(two.project(&h2.config), None);
        assert_eq!(one.revision(), 2);
        assert_eq!(
            projected_values(&one, &h1.config),
            vals(&[("shared", Some(10.0))])
        );
        assert_eq!(
            one.project(&h2.config).unwrap().providers[0].name,
            "Two",
            "the same rows projected under another config/name, nothing shared"
        );
    }

    // -----------------------------------------------------------------------
    // Property test
    // -----------------------------------------------------------------------

    #[test]
    fn random_operations_keep_the_revision_strictly_increasing() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x5eed_0001);
        let mut h = Harness::new(vec![
            remote("pa", "PA"),
            remote("pb", "PB"),
            remote("pc", "PC"),
        ]);
        let mut store = h.store();
        assert!(store.sync_config(&h.config).changed);
        let mut last = store.revision();
        let mut rejected_count = 0_u32;
        let mut committed_count = 0_u32;

        for step in 0..200_u32 {
            h.at(&format!(
                "2026-03-{:02}T{:02}:{:02}:{:02}Z",
                1 + step / 50 % 28,
                step / 60 % 24,
                step % 60,
                step % 60
            ));
            let before = store.revision();
            let now = h.clock.now_rfc3339();
            let id = ["pa", "pb", "pc"][rng.random_range(0..3)];
            let generation = store.generation_of(id).unwrap_or(1);
            // Sometimes deliberately stale.
            let generation = if rng.random_bool(0.2) {
                generation.saturating_sub(1)
            } else {
                generation
            };
            let flight_id = u64::from(step) + 1;

            match rng.random_range(0..7) {
                0 | 1 => {
                    let mut group = vec![ok_at(id, rng.random_range(0.0..=100.0), &now)];
                    if rng.random_bool(0.3) {
                        group.push(ok_at(&format!("{id}-child"), 1.0, &now));
                    }
                    if rng.random_bool(0.1) {
                        group.push(error_at("pb", "collides", &now));
                    }
                    let result = store.commit(&h.config, &flight(id, generation, flight_id, group));
                    if assert_revision_step(&store, before, &result) {
                        committed_count += 1
                    } else {
                        rejected_count += 1
                    }
                }
                2 => {
                    let result = store.commit(
                        &h.config,
                        &flight(id, generation, flight_id, vec![error_at(id, "boom", &now)]),
                    );
                    if assert_revision_step(&store, before, &result) {
                        committed_count += 1
                    } else {
                        rejected_count += 1
                    }
                }
                3 => {
                    let result = store.commit(&h.config, &crash(id, generation, flight_id));
                    if assert_revision_step(&store, before, &result) {
                        committed_count += 1
                    } else {
                        rejected_count += 1
                    }
                }
                4 => {
                    let index = rng.random_range(0..h.config.providers.len());
                    let provider = h.config.providers[index].clone();
                    let was_enabled = instance_enabled(&provider);
                    h.config.providers[index] = match rng.random_range(0..5) {
                        0 => named(provider, &format!("{step}")),
                        1 => enabled(provider, !was_enabled),
                        2 => with_env(provider, "K", &format!("v{step}")),
                        3 => with_proxy(provider, &format!("http://127.0.0.1:{step}")),
                        _ => with_visible(
                            provider,
                            match step % 4 {
                                0 => vec![],
                                1 => vec!["weekly"],
                                2 => vec!["weekly", "daily"],
                                _ => vec!["daily"],
                            }
                            .as_slice(),
                        ),
                    };
                    let sync = store.sync_config(&h.config);
                    if sync.changed {
                        assert_eq!(store.revision(), before + 1, "one revision per sync");
                    } else {
                        assert_eq!(store.revision(), before);
                    }
                    for (bumped, generation) in &sync.bumped {
                        assert_eq!(store.generation_of(bumped), Some(*generation));
                    }
                }
                5 => {
                    assert_eq!(
                        store.sync_config(&h.config),
                        empty_sync(),
                        "an unchanged config changes nothing"
                    );
                    assert_eq!(store.revision(), before);
                }
                6 => {
                    store.mark_round_finished(&now);
                    assert_eq!(store.revision(), before + 1);
                }
                _ => unreachable!(),
            }
            assert!(store.revision() >= last, "revision never decreases");
            assert!(
                store.revision() <= before + 1,
                "at most one revision per operation"
            );
            last = store.revision();
            assert_invariants(&store);
            let view = store.view(&h.config, "s", "c", Vec::new());
            assert_eq!(view.revision, store.revision());
            assert_eq!(view.snapshot.is_some(), store.has_data());
            if let Some(snapshot) = view.snapshot {
                assert_eq!(
                    snapshot.refreshed_at,
                    store.project(&h.config).unwrap().refreshed_at
                );
            }
        }
        assert!(last >= 2);
        assert!(
            committed_count > 0 && rejected_count > 0,
            "both paths were exercised: {committed_count} committed, {rejected_count} rejected"
        );
    }
}
