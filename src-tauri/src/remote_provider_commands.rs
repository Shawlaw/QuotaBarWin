use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::{
    config::{
        config_path_for_app, load_or_create_config, save_config_to_path, AppConfig, ProviderConfig,
        ProviderInstallSource, RemoteProviderRegistrySettings,
        DEFAULT_REMOTE_PROVIDER_TIMEOUT_SECONDS,
    },
    logger::{LogLevel, LogSink},
    proxy::ProxyConfig,
    remote_provider::{
        compute_checksum, evaluate_update, fetch_manifest, fetch_manifest_text,
        fetch_provider_registry, fetch_source, is_builtin_js_runtime, load_cached_manifest,
        load_remote_provider_catalog_cache, parse_manifest, remote_provider_catalog_cache_path,
        resolve_provider_url, resolve_runtime, resolve_source_url,
        save_remote_provider_catalog_cache, source_file_name, validate_cached_catalog_entry,
        validate_runtime_executable, verify_checksum, CachedRemoteProviderCatalog,
        CachedRemoteProviderCatalogEntry, ProviderManifest, ProviderRegistry, UpdateInfo,
    },
};

const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const REMOTE_PROVIDERS_DIR: &str = "providers/remote";

pub(crate) fn remote_provider_dir(config_path: &Path, id: &str) -> Result<PathBuf, String> {
    let config_dir = config_path
        .parent()
        .ok_or_else(|| "Unable to resolve config directory for provider cache".to_string())?;
    Ok(remote_provider_dir_for_config_dir(config_dir, id))
}

pub(crate) fn remote_provider_dir_for_config_dir(config_dir: &Path, id: &str) -> PathBuf {
    config_dir.join(REMOTE_PROVIDERS_DIR).join(id)
}

/// Resolves the on-disk cache directory for an installed Provider. The
/// persisted `providerDir` is only migration bookkeeping; the cache always
/// lives beside the active config so copied or relocated installs never
/// read, overwrite, or delete another install's cache.
pub(crate) fn cached_provider_dir(
    config_path: &Path,
    provider: &ProviderConfig,
) -> Result<PathBuf, String> {
    remote_provider_dir(config_path, provider_id(provider))
}

fn remote_provider_cache_is_healthy(provider_dir: &Path) -> bool {
    let Ok(cache_root) = crate::provider_cache_generation::resolve_cache_root(provider_dir) else {
        return false;
    };
    let Ok(manifest) = load_cached_manifest(&cache_root) else {
        return false;
    };
    cache_root.join(source_file_name(&manifest.entry)).is_file()
}

/// Publishes a cache generation and commits the matching config entry under one
/// provider write lock.
///
/// Order: prepare generation → field-level config commit → activate pointer.
/// If activation fails, the previously captured provider entry is restored
/// field-by-field (or removed for a first install), then the prepared
/// generation is discarded. Returns an error string that mentions both the
/// activation failure and a restore failure when applicable.
fn commit_cache_files<F>(
    config_path: &Path,
    provider_dir: &Path,
    provider_instance_id: &str,
    files: &crate::remote_provider::CacheFiles,
    apply_config: F,
) -> Result<(), String>
where
    F: FnOnce(&mut AppConfig) -> Result<String, String>,
{
    crate::provider_op_lock::with_provider_write(provider_instance_id, || {
        let prepared = crate::provider_cache_generation::prepare_generation(
            provider_dir,
            &[
                ("provider.json", files.manifest_json.as_bytes()),
                (files.source_name.as_str(), files.source.as_bytes()),
                (".meta.json", files.meta_json.as_bytes()),
            ],
        )?;

        // The previous entry is captured under the config write lock (inside
        // the same transaction that applies the change), so the restore below
        // can never resurrect an older snapshot over a concurrent commit.
        let (fingerprint, previous) =
            match crate::config::update_config_at_path(config_path, |config| {
                let previous = config
                    .providers
                    .iter()
                    .find(|provider| provider_id(provider) == provider_instance_id)
                    .cloned();
                let fingerprint = apply_config(config)?;
                Ok((fingerprint, previous))
            }) {
                Ok(result) => result,
                Err(error) => {
                    let _ = crate::provider_cache_generation::discard_generation(
                        provider_dir,
                        &prepared,
                    );
                    return Err(error);
                }
            };

        match crate::provider_cache_generation::activate_generation_with_fingerprint(
            provider_dir,
            &prepared,
            Some(&fingerprint),
        ) {
            Ok(_) => Ok(()),
            Err(error) => {
                let restore = crate::config::update_config_at_path(config_path, |config| {
                    match &previous {
                        Some(previous) => {
                            if let Some(slot) = config
                                .providers
                                .iter_mut()
                                .find(|provider| provider_id(provider) == provider_instance_id)
                            {
                                *slot = previous.clone();
                            }
                        }
                        None => {
                            config
                                .providers
                                .retain(|provider| provider_id(provider) != provider_instance_id);
                        }
                    }
                    Ok(())
                });
                let _ =
                    crate::provider_cache_generation::discard_generation(provider_dir, &prepared);
                match restore {
                    Ok(()) => Err(format!("cache activation failed: {error}")),
                    Err(restore_error) => Err(format!(
                        "cache activation failed: {error}; config restore failed: {restore_error}"
                    )),
                }
            }
        }
    })
}

/// One-time startup migration of legacy caches into immutable generations.
///
/// Legacy files stay in place for one release; readers prefer `current.json`
/// once it exists. A failed provider migration is logged and skipped so startup
/// never fails because of one broken cache.
pub(crate) fn migrate_provider_caches(
    config_path: &Path,
    log: Option<&LogSink>,
) -> Result<usize, String> {
    let loaded = load_or_create_config(config_path)?;
    let mut migrated = 0;
    for provider in &loaded.config.providers {
        let id = provider_id(provider).to_string();
        let provider_dir = remote_provider_dir(config_path, &id)?;
        let outcome = crate::provider_op_lock::with_provider_write(&id, || {
            let _ = crate::provider_cache_generation::cleanup_staging_generations(&provider_dir);
            crate::provider_cache_generation::migrate_legacy_cache(&provider_dir)
        });
        match outcome {
            Ok(crate::provider_cache_generation::LegacyMigration::Migrated { generation }) => {
                migrated += 1;
                if let Some(log) = log {
                    log_remote(
                        log,
                        LogLevel::Info,
                        &format!(
                            "provider cache migrated to generation id={} generation={} dir={}",
                            id,
                            generation,
                            provider_dir.display()
                        ),
                    );
                }
            }
            Ok(_) => {}
            Err(error) => {
                if let Some(log) = log {
                    log_remote(
                        log,
                        LogLevel::Warn,
                        &format!(
                            "provider cache migration failed id={} dir={} error={}",
                            id,
                            provider_dir.display(),
                            error
                        ),
                    );
                }
            }
        }
    }
    Ok(migrated)
}

/// Ensures an installed Provider's cache can actually run: a readable cached
/// manifest plus the source file it references. A missing or corrupted cache
/// (for example a deleted cache directory) is re-downloaded from the
/// configured manifest URL so the Provider recovers without a manual
/// reinstall. Returns `Ok(true)` when a repair was performed.
pub(crate) fn ensure_remote_provider_cache(
    config_path: &Path,
    provider: &ProviderConfig,
    global_proxy: Option<&ProxyConfig>,
    log: Option<&LogSink>,
) -> Result<bool, String> {
    let id = provider_id(provider).to_string();
    let provider_dir = remote_provider_dir(config_path, &id)?;
    if remote_provider_cache_is_healthy(&provider_dir) {
        return Ok(false);
    }

    let ProviderConfig::Remote {
        manifest_url,
        trusted_checksum,
        install_source,
        version: installed_version,
        ..
    } = provider;

    if let Some(log) = log {
        log_remote(
            log,
            LogLevel::Warn,
            &format!(
                "provider cache heal started id={} dir={} manifestUrl={}",
                id,
                provider_dir.display(),
                manifest_url
            ),
        );
    }

    let heal = || -> Result<bool, String> {
        let cached_manifest_id = load_cached_manifest(&provider_dir)
            .ok()
            .map(|manifest| manifest.id)
            .or_else(|| {
                install_source
                    .as_ref()
                    .map(|source| source.manifest_id.clone())
                    .filter(|id| !id.is_empty())
            });
        let manifest = fetch_manifest(manifest_url, None, global_proxy, FETCH_TIMEOUT)
            .map_err(|error| error.to_string())?;
        if let Some(cached_id) = cached_manifest_id.as_deref() {
            if cached_id != manifest.id {
                return Err(format!(
                    "manifest id '{}' no longer matches the cached Provider id '{}'",
                    manifest.id, cached_id
                ));
            }
        }

        let source_url = resolve_source_url(manifest_url, &manifest.entry);
        let source = fetch_source(&source_url, None, global_proxy, FETCH_TIMEOUT)
            .map_err(|error| error.to_string())?;
        let expected_checksum = manifest
            .checksums
            .source
            .as_deref()
            .ok_or_else(|| "manifest does not contain a source checksum".to_string())?;
        verify_checksum(&source, expected_checksum).map_err(|error| error.to_string())?;
        let actual_checksum = compute_checksum(&source);

        match (trusted_checksum.as_deref(), cached_manifest_id.as_deref()) {
            (Some(trusted), _) if trusted == actual_checksum => {
                // Byte-identical restore of what the config already trusts.
            }
            // Repair must never apply a script update, even when a cached
            // manifest still identifies the account.
            (Some(_), _) => {
                return Err(
                    "the upstream Provider source changed since install; use check for updates and apply the update manually"
                        .to_string(),
                );
            }
            (None, Some(_)) => {}
            (None, None) => {
                if manifest.id != id {
                    return Err(format!(
                        "manifest id '{}' does not match installed Provider id '{}'",
                        manifest.id, id
                    ));
                }
            }
        }

        let resolved_runtime = resolve_manifest_runtime(&manifest)?;
        let files = crate::remote_provider::build_cache_files(
            &provider_dir,
            manifest_url,
            &manifest,
            &source,
            resolved_runtime.as_deref(),
        )
        .map_err(|error| error.to_string())?;

        commit_cache_files(config_path, &provider_dir, &id, &files, |config| {
            let ProviderConfig::Remote {
                manifest_url: config_manifest_url,
                provider_dir: config_provider_dir,
                trusted_checksum: config_trusted_checksum,
                install_source: current_source,
                source_url: config_source_url,
                version,
                runtime,
                resolved_runtime: config_resolved_runtime,
                updated_at,
                ..
            } = find_provider_config_mut(config, &id)
                .ok_or_else(|| "provider not found".to_string())?;
            if config_manifest_url != manifest_url
                || current_source != install_source
                || config_trusted_checksum != trusted_checksum
                || version != installed_version
            {
                return Err("Provider changed during cache repair. Refresh again.".to_string());
            }
            *config_provider_dir = Some(provider_dir.clone());
            *config_trusted_checksum = Some(actual_checksum.clone());
            *config_source_url = source_url.clone();
            *version = manifest.version.clone();
            *runtime = manifest.runtime.clone();
            *config_resolved_runtime = resolved_runtime
                .as_ref()
                .map(|path| path.display().to_string());
            *updated_at = Some(Utc::now().to_rfc3339());
            let updated = find_provider_config(config, &id)
                .ok_or_else(|| "provider not found".to_string())?;
            Ok(crate::remote_provider::provider_cache_fingerprint(updated))
        })?;
        Ok(true)
    };

    match heal() {
        Ok(healed) => {
            if let Some(log) = log {
                log_remote(
                    log,
                    LogLevel::Info,
                    &format!(
                        "provider cache heal finished id={} dir={}",
                        id,
                        provider_dir.display()
                    ),
                );
            }
            Ok(healed)
        }
        Err(error) => {
            if let Some(log) = log {
                log_remote(
                    log,
                    LogLevel::Warn,
                    &format!("provider cache heal failed id={} error={}", id, error),
                );
            }
            Err(error)
        }
    }
}

fn provider_id(provider: &ProviderConfig) -> &str {
    match provider {
        ProviderConfig::Remote { id, .. } => id,
    }
}

fn provider_manifest_url(provider: &ProviderConfig) -> &str {
    match provider {
        ProviderConfig::Remote { manifest_url, .. } => manifest_url,
    }
}

fn provider_name(provider: &ProviderConfig) -> &str {
    match provider {
        ProviderConfig::Remote { name, .. } => name,
    }
}

/// Accounts belong to a catalog entry only when they use the same manifest
/// address. Different registries or direct installs may serve the same
/// manifest id at different addresses; those are separate instances, and
/// matching by id alone would mis-count an account after its source changed.
/// The manifest id parameter is kept for call-site compatibility.
fn provider_matches_manifest(
    provider: &ProviderConfig,
    _manifest_id: &str,
    manifest_url: &str,
) -> bool {
    let target = manifest_url.trim();
    !target.is_empty() && provider_manifest_url(provider).trim() == target
}

fn installed_provider_instance_count(
    config: &AppConfig,
    manifest_id: &str,
    manifest_url: &str,
) -> usize {
    config
        .providers
        .iter()
        .filter(|provider| provider_matches_manifest(provider, manifest_id, manifest_url))
        .count()
}

fn unique_provider_id(config: &AppConfig, base_id: &str) -> (String, usize) {
    if !config
        .providers
        .iter()
        .any(|provider| provider_id(provider) == base_id)
    {
        return (base_id.to_string(), 1);
    }

    for index in 2.. {
        let candidate = format!("{base_id}-{index}");
        if !config
            .providers
            .iter()
            .any(|provider| provider_id(provider) == candidate)
        {
            return (candidate, index);
        }
    }

    unreachable!("unbounded provider id search should always return")
}

fn unique_provider_name(config: &AppConfig, base_name: &str, preferred_index: usize) -> String {
    let candidate = if preferred_index <= 1 {
        base_name.to_string()
    } else {
        format!("{base_name} {preferred_index}")
    };
    if !config
        .providers
        .iter()
        .any(|provider| provider_name(provider) == candidate)
    {
        return candidate;
    }

    for index in preferred_index.max(2).. {
        let candidate = format!("{base_name} {index}");
        if !config
            .providers
            .iter()
            .any(|provider| provider_name(provider) == candidate)
        {
            return candidate;
        }
    }

    unreachable!("unbounded provider name search should always return")
}

fn log_remote(log: &LogSink, level: LogLevel, message: &str) {
    let _ = log.write(level, "remote_provider_commands", message);
}

fn resolve_manifest_runtime(manifest: &ProviderManifest) -> Result<Option<PathBuf>, String> {
    if is_builtin_js_runtime(&manifest.runtime) {
        return Ok(None);
    }
    resolve_runtime(&manifest.runtime)
        .and_then(|path| {
            validate_runtime_executable(&path)?;
            Ok(path)
        })
        .map(Some)
        .map_err(|error| error.to_string())
}

#[derive(Debug, Clone)]
struct RegistryUpdateSource {
    url: String,
    proxy_url: Option<String>,
}

fn configured_registry_update_sources(
    settings: &RemoteProviderRegistrySettings,
) -> Vec<RegistryUpdateSource> {
    if !settings.sources.is_empty() {
        return settings
            .sources
            .iter()
            .filter(|source| source.enabled && !source.url.trim().is_empty())
            .map(|source| RegistryUpdateSource {
                url: source.url.trim().to_string(),
                proxy_url: source
                    .provider_proxy_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
            })
            .collect();
    }

    settings
        .registry_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(|url| RegistryUpdateSource {
            url: url.to_string(),
            proxy_url: settings
                .provider_proxy_url
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
        })
        .into_iter()
        .collect()
}

/// The enabled registry source bound to an installed account, if any.
///
/// Only the registry URL recorded in the account's `install_source` is
/// considered; a missing URL never binds by manifest or source id.
/// Disabled or deleted sources, direct-URL/local installs, and unknown
/// historical installs return `None`: they are checked against the account's
/// saved manifest URL directly and never fall back to whichever registry
/// happens to be enabled first. A bound registry is only used to verify a
/// same-URL entry's manifest checksum; it never changes the update target.
fn bound_update_registry_source(
    settings: &RemoteProviderRegistrySettings,
    install_source: Option<&ProviderInstallSource>,
) -> Option<RegistryUpdateSource> {
    let install_source = install_source?;
    if !install_source.kind.eq_ignore_ascii_case("registry") {
        return None;
    }
    let registry_url = install_source
        .registry_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    // The registry URL is the only binding key. Without it (or when it no
    // longer matches an enabled source) the account is checked at its saved
    // manifest URL directly; the same id on another registry must not bind.
    let registry_url = registry_url?;
    configured_registry_update_sources(settings)
        .into_iter()
        .find(|candidate| candidate.url == registry_url)
}

#[derive(Debug, Clone, Default)]
struct RegistryManifestProtection {
    /// Registry checksums of the manifest text (`provider.json`) for entries
    /// that resolve to the account's exact saved manifest URL. These protect
    /// the manifest itself and are never compared with the installed script
    /// checksum (`manifest.checksums.source` / `trustedChecksum`).
    manifest_checksums: Vec<String>,
    /// Download proxy configured on the bound enabled source. It is not a
    /// registry request and never changes which manifest URL is checked.
    proxy_url: Option<String>,
}

#[derive(Debug, Clone)]
struct UpdateCheckAccount {
    id: String,
    manifest_url: String,
    trusted_checksum: Option<String>,
    version: Option<String>,
    last_checked_at: Option<String>,
    install_source: Option<ProviderInstallSource>,
}

fn update_error_message(error: impl std::fmt::Display) -> String {
    crate::redact::redact_sensitive(&error.to_string())
}

fn installed_provider_manifest_id(
    provider_dir: &Path,
    instance_id: &str,
    install_source: Option<&ProviderInstallSource>,
) -> String {
    load_cached_manifest(provider_dir)
        .map(|manifest| manifest.id)
        .ok()
        .or_else(|| {
            install_source
                .map(|source| source.manifest_id.trim().to_string())
                .filter(|id| !id.is_empty())
        })
        .unwrap_or_else(|| instance_id.to_string())
}

fn load_update_registry(
    source: &RegistryUpdateSource,
    global_proxy: Option<&ProxyConfig>,
    log: &LogSink,
    cache: &mut HashMap<String, Option<ProviderRegistry>>,
) -> Option<ProviderRegistry> {
    if let Some(cached) = cache.get(&source.url) {
        return cached.clone();
    }
    log_remote(
        log,
        LogLevel::Info,
        &format!(
            "provider update source fetch started registryUrl={}",
            source.url
        ),
    );
    let registry = match fetch_provider_registry(
        &source.url,
        source.proxy_url.as_deref(),
        global_proxy,
        FETCH_TIMEOUT,
    ) {
        Ok(registry) => {
            log_remote(
                log,
                LogLevel::Info,
                &format!(
                    "provider update source fetched registryUrl={} providers={}",
                    source.url,
                    registry.providers.len()
                ),
            );
            Some(registry)
        }
        Err(error) => {
            // A registry failure only removes the extra manifest-checksum
            // protection for its own accounts. It never aborts the batch and
            // never changes the manifest URL those accounts are checked at.
            log_remote(
                log,
                LogLevel::Warn,
                &format!(
                    "provider update source fetch failed registryUrl={} error={}; falling back to the installed manifest URLs",
                    source.url,
                    update_error_message(&error)
                ),
            );
            None
        }
    };
    cache.insert(source.url.clone(), registry.clone());
    registry
}

/// Resolves the extra manifest-integrity protection for one account. The
/// bound registry is fetched at most once per check (cached by URL). Only an
/// entry whose id and resolved manifest URL both match the installed account
/// contributes its checksum; a same-id entry on another URL is ignored, never
/// followed. Registry unavailability or a removed entry simply falls back to
/// checking the saved manifest URL directly.
fn resolve_registry_manifest_protection(
    manifest_url: &str,
    installed_manifest_id: &str,
    install_source: Option<&ProviderInstallSource>,
    settings: &RemoteProviderRegistrySettings,
    global_proxy: Option<&ProxyConfig>,
    log: &LogSink,
    registry_cache: &mut HashMap<String, Option<ProviderRegistry>>,
) -> Option<RegistryManifestProtection> {
    // Without a saved manifest URL there is nothing a registry could protect;
    // the direct fetch reports the missing URL instead of binding by id.
    if manifest_url.trim().is_empty() {
        return None;
    }
    let source = bound_update_registry_source(settings, install_source)?;
    let mut protection = RegistryManifestProtection {
        manifest_checksums: Vec::new(),
        proxy_url: source.proxy_url.clone(),
    };
    let Some(registry) = load_update_registry(&source, global_proxy, log, registry_cache) else {
        return Some(protection);
    };
    for entry in &registry.providers {
        if entry.id != installed_manifest_id {
            continue;
        }
        if resolve_provider_url(&source.url, &entry.provider_url).trim() != manifest_url.trim() {
            continue;
        }
        if let Some(checksum) = entry
            .checksum
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if !protection
                .manifest_checksums
                .iter()
                .any(|existing| existing == checksum)
            {
                protection.manifest_checksums.push(checksum.to_string());
            }
        }
    }
    Some(protection)
}

/// Checks one account at its saved manifest URL. The registry (when bound and
/// enabled) only adds a manifest-text checksum gate; update availability is
/// always decided from the manifest's script checksum and version.
fn check_account_update(
    path: &Path,
    account: &UpdateCheckAccount,
    settings: &RemoteProviderRegistrySettings,
    global_proxy: Option<&ProxyConfig>,
    log: &LogSink,
    registry_cache: &mut HashMap<String, Option<ProviderRegistry>>,
) -> Result<UpdateInfo, String> {
    let provider_dir = remote_provider_dir(path, &account.id)?;
    let installed_manifest_id =
        installed_provider_manifest_id(&provider_dir, &account.id, account.install_source.as_ref());
    let protection = resolve_registry_manifest_protection(
        &account.manifest_url,
        &installed_manifest_id,
        account.install_source.as_ref(),
        settings,
        global_proxy,
        log,
        registry_cache,
    );
    let fetch_proxy = protection
        .as_ref()
        .and_then(|protection| protection.proxy_url.as_deref());
    let manifest_text = fetch_manifest_text(
        &account.manifest_url,
        fetch_proxy,
        global_proxy,
        FETCH_TIMEOUT,
    )
    .map_err(update_error_message)?;
    if let Some(protection) = protection.as_ref() {
        for expected_manifest_checksum in &protection.manifest_checksums {
            // The registry entry checksum verifies the manifest text. A
            // mismatch is an error for this account, never "no update" and
            // never silently downgraded to an unverified fetch.
            verify_checksum(&manifest_text, expected_manifest_checksum).map_err(|error| {
                update_error_message(format!("registry manifest checksum mismatch: {error}"))
            })?;
        }
    }
    let manifest = parse_manifest(&manifest_text).map_err(update_error_message)?;
    if manifest.id != installed_manifest_id {
        return Err(format!(
            "update source manifest id '{}' does not match installed Provider id '{}'",
            manifest.id, installed_manifest_id
        ));
    }
    if manifest
        .checksums
        .source
        .as_deref()
        .unwrap_or_default()
        .trim()
        .is_empty()
    {
        return Err("manifest does not contain a source checksum".into());
    }
    let mut update = evaluate_update(
        &provider_dir,
        &manifest,
        account.trusted_checksum.as_deref(),
        account.version.as_deref(),
    )
    .map_err(update_error_message)?;
    update.id = account.id.clone();
    // Pin the exact saved manifest URL this result was checked against. Apply
    // rejects a different target, so a concurrent rebind cannot turn a stale
    // check result into an update of the newly bound source.
    update.update_manifest_url = Some(account.manifest_url.clone());
    Ok(update)
}

fn find_provider_config_mut<'a>(
    config: &'a mut AppConfig,
    id: &str,
) -> Option<&'a mut ProviderConfig> {
    config
        .providers
        .iter_mut()
        .find(|provider| provider_id(provider) == id)
}

fn find_provider_config<'a>(config: &'a AppConfig, id: &str) -> Option<&'a ProviderConfig> {
    config
        .providers
        .iter()
        .find(|provider| provider_id(provider) == id)
}

#[tauri::command]
pub async fn get_network_proxy(app: AppHandle) -> Result<Option<ProxyConfig>, String> {
    let path = config_path_for_app(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        load_or_create_config(&path).map(|loaded| loaded.config.network_proxy)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn set_network_proxy(app: AppHandle, proxy: Option<ProxyConfig>) -> Result<(), String> {
    let path = config_path_for_app(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut loaded = load_or_create_config(&path)?;
        loaded.config.network_proxy = proxy;
        save_config_to_path(&path, &loaded.config)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_installed_remote_provider_manifest(
    app: AppHandle,
    id: String,
) -> Result<ProviderManifest, String> {
    let path = config_path_for_app(&app)?;

    tauri::async_runtime::spawn_blocking(move || {
        let loaded = load_or_create_config(&path)?;
        let provider = find_provider_config(&loaded.config, &id)
            .ok_or_else(|| "provider not found".to_string())?;
        let provider_dir = cached_provider_dir(&path, provider)
            .map_err(|e| format!("failed to resolve cache directory: {e}"))?;
        load_cached_manifest(&provider_dir).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
fn install_remote_provider_from_manifest(
    path: &Path,
    url: &str,
    proxy_url: Option<&str>,
    auto_update: bool,
    manifest: ProviderManifest,
    log: &LogSink,
) -> Result<ProviderConfig, String> {
    install_remote_provider_from_manifest_with_source(
        path,
        url,
        proxy_url,
        auto_update,
        manifest,
        None,
        log,
    )
}

/// Manifest install that also carries a known registry origin. A non-empty
/// `registry_url` records a registry source even when no catalog snapshot is
/// available (for example adding an account after its source was deleted);
/// otherwise the origin is derived from the manifest URL itself (`url` for
/// HTTP(S) or `local` for a file path).
fn install_remote_provider_from_manifest_with_source(
    path: &Path,
    url: &str,
    proxy_url: Option<&str>,
    auto_update: bool,
    manifest: ProviderManifest,
    registry_url: Option<&str>,
    log: &LogSink,
) -> Result<ProviderConfig, String> {
    let loaded = load_or_create_config(path)?;
    let global_proxy = loaded.config.network_proxy.clone();
    log_remote(
        log,
        LogLevel::Info,
        &format!(
            "provider install started manifestId={} manifestUrl={} autoUpdateRequested={} proxyConfigured={}",
            manifest.id,
            url,
            auto_update,
            proxy_url.map(|value| !value.trim().is_empty()).unwrap_or(false)
        ),
    );

    let source_url = resolve_source_url(url, &manifest.entry);
    log_remote(
        log,
        LogLevel::Info,
        &format!(
            "provider source fetch started manifestId={} sourceUrl={}",
            manifest.id, source_url
        ),
    );
    let source = fetch_source(&source_url, proxy_url, global_proxy.as_ref(), FETCH_TIMEOUT)
        .map_err(|e| e.to_string())?;
    log_remote(
        log,
        LogLevel::Info,
        &format!(
            "provider source fetched manifestId={} bytes={}",
            manifest.id,
            source.len()
        ),
    );

    install_remote_provider_from_source(path, url, auto_update, manifest, source, registry_url, log)
}

pub(crate) fn install_remote_provider_from_source(
    path: &Path,
    url: &str,
    auto_update: bool,
    manifest: ProviderManifest,
    source: String,
    registry_url: Option<&str>,
    log: &LogSink,
) -> Result<ProviderConfig, String> {
    let loaded = load_or_create_config(path)?;
    let install_source = crate::provider_origin::install_source_for_manifest(
        &loaded.config,
        url,
        &manifest.id,
        registry_url,
    );
    let (instance_id, instance_index) = unique_provider_id(&loaded.config, &manifest.id);
    let default_name = manifest
        .default_config
        .name
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(&manifest.display_name);
    let instance_name = unique_provider_name(&loaded.config, default_name, instance_index);
    log_remote(
        log,
        LogLevel::Info,
        &format!(
            "provider install instance selected manifestId={} providerId={} providerName={}",
            manifest.id, instance_id, instance_name
        ),
    );

    let source_url = resolve_source_url(url, &manifest.entry);
    let actual_auto_update = manifest.checksums.source.is_some() && auto_update;

    if let Some(expected) = manifest.checksums.source.as_ref() {
        crate::remote_provider::verify_checksum(&source, expected).map_err(|e| e.to_string())?;
        log_remote(
            log,
            LogLevel::Info,
            &format!(
                "provider source checksum verified providerId={} manifestId={}",
                instance_id, manifest.id
            ),
        );
    }

    log_remote(
        log,
        LogLevel::Info,
        &format!(
            "provider runtime resolve started providerId={} manifestId={} runtime={}",
            instance_id, manifest.id, manifest.runtime
        ),
    );
    let resolved_runtime_path = resolve_manifest_runtime(&manifest)?;
    match &resolved_runtime_path {
        Some(path) => log_remote(
            log,
            LogLevel::Info,
            &format!(
                "provider runtime resolved providerId={} manifestId={} path={}",
                instance_id,
                manifest.id,
                path.display()
            ),
        ),
        None => log_remote(
            log,
            LogLevel::Info,
            &format!(
                "provider runtime resolved providerId={} manifestId={} runtime=builtin-js embedded=true",
                instance_id, manifest.id
            ),
        ),
    }

    let provider_dir = remote_provider_dir(path, &instance_id)
        .map_err(|e| format!("failed to resolve cache directory: {e}"))?;

    let cache_files = crate::remote_provider::build_cache_files(
        &provider_dir,
        url,
        &manifest,
        &source,
        resolved_runtime_path.as_deref(),
    )
    .map_err(|e| e.to_string())?;

    let now = Utc::now().to_rfc3339();
    let config = ProviderConfig::Remote {
        id: instance_id.clone(),
        name: instance_name,
        enabled: false,
        version: manifest.version.clone(),
        manifest_url: url.to_string(),
        source_url,
        provider_dir: Some(provider_dir.clone()),
        runtime: manifest.runtime.clone(),
        resolved_runtime: resolved_runtime_path
            .as_ref()
            .map(|path| path.display().to_string()),
        // This proxy is scoped to downloading the registry/manifest/source.
        // Runtime proxy selection belongs to the Provider environment instead.
        proxy_url: None,
        auto_update: actual_auto_update,
        update_interval_seconds: 3600,
        timeout_seconds: manifest
            .default_config
            .timeout_seconds
            .unwrap_or(DEFAULT_REMOTE_PROVIDER_TIMEOUT_SECONDS),
        trusted_checksum: Some(compute_checksum(&source)),
        installed_at: Some(now.clone()),
        updated_at: Some(now.clone()),
        last_checked_at: Some(now),
        window_label_overrides: manifest.default_config.window_label_overrides.clone(),
        visible_window_ids: manifest.default_config.visible_window_ids.clone(),
        show_in_tray: true,
        // The manifest default only seeds the first install; later changes are
        // the user's, so updates never re-apply it.
        notifications_enabled: manifest
            .default_config
            .notifications_enabled
            .unwrap_or(true),
        show_in_screenshot: manifest.default_config.show_in_screenshot.unwrap_or(true),
        env_vars: manifest.default_config.env_vars.clone(),
        setup_state: crate::config::ProviderSetupState::Pending,
        setup_last_tested_at: None,
        install_source: Some(install_source),
    };

    commit_cache_files(
        path,
        &provider_dir,
        &instance_id,
        &cache_files,
        |config_root| {
            config_root.providers.push(config.clone());
            let updated = find_provider_config(config_root, &instance_id)
                .ok_or_else(|| "provider not found".to_string())?;
            Ok(crate::remote_provider::provider_cache_fingerprint(updated))
        },
    )?;
    log_remote(
        log,
        LogLevel::Info,
        &format!(
            "provider install finished providerId={} manifestId={} autoUpdate={} dir={}",
            instance_id,
            manifest.id,
            actual_auto_update,
            provider_dir.display()
        ),
    );
    Ok(config)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryInstallFailure {
    pub id: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryInstallResult {
    pub installed: Vec<ProviderConfig>,
    pub skipped: Vec<String>,
    pub failed: Vec<RegistryInstallFailure>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryMigrationResult {
    pub migrated: Vec<String>,
    pub skipped: Vec<String>,
    pub failed: Vec<RegistryInstallFailure>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteProviderCatalogEntry {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub provider_url: String,
    #[serde(default)]
    pub checksum: Option<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    pub installed: bool,
    pub installed_count: usize,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteProviderCatalogResult {
    pub entries: Vec<RemoteProviderCatalogEntry>,
    pub from_cache: bool,
    #[serde(default)]
    pub cached_at: Option<String>,
    #[serde(default)]
    pub refresh_error: Option<String>,
}

fn catalog_result_from_cache(
    config: &AppConfig,
    cache: &CachedRemoteProviderCatalog,
    refresh_error: Option<String>,
) -> Result<RemoteProviderCatalogResult, String> {
    let mut entries = Vec::with_capacity(cache.entries.len());
    for cached_entry in &cache.entries {
        let validated = validate_cached_catalog_entry(cached_entry)?;
        let installed_count =
            installed_provider_instance_count(config, &cached_entry.id, &cached_entry.provider_url);
        let checksum = cached_entry
            .checksum
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| compute_checksum(&cached_entry.manifest_text));
        entries.push(RemoteProviderCatalogEntry {
            id: cached_entry.id.clone(),
            display_name: validated.manifest.display_name,
            version: validated.manifest.version,
            description: validated.manifest.description,
            permissions: validated.manifest.permissions,
            provider_url: cached_entry.provider_url.clone(),
            checksum: Some(checksum),
            installed: installed_count > 0,
            installed_count,
            error: None,
        });
    }
    Ok(RemoteProviderCatalogResult {
        entries,
        from_cache: true,
        cached_at: Some(cache.refreshed_at.clone()),
        refresh_error,
    })
}

fn fetch_catalog_preview(
    config: &AppConfig,
    url: &str,
    proxy_url: Option<&str>,
    global_proxy: Option<&ProxyConfig>,
    registry: crate::remote_provider::ProviderRegistry,
) -> (
    CachedRemoteProviderCatalog,
    Vec<RemoteProviderCatalogEntry>,
    Vec<String>,
) {
    let refreshed_at = Utc::now().to_rfc3339();
    let mut cache = CachedRemoteProviderCatalog::new(url, refreshed_at.clone());
    let mut entries = Vec::new();
    let mut errors = Vec::new();

    for entry in registry.providers {
        let provider_url = resolve_provider_url(url, &entry.provider_url);
        let installed_count = installed_provider_instance_count(config, &entry.id, &provider_url);
        let mut catalog_entry = RemoteProviderCatalogEntry {
            id: entry.id.clone(),
            display_name: entry.id.clone(),
            version: None,
            description: None,
            permissions: Vec::new(),
            provider_url: provider_url.clone(),
            checksum: entry.checksum.clone(),
            installed: installed_count > 0,
            installed_count,
            error: None,
        };

        let prepared = (|| -> Result<_, String> {
            let manifest_text =
                fetch_manifest_text(&provider_url, proxy_url, global_proxy, FETCH_TIMEOUT)
                    .map_err(|error| error.to_string())?;
            if let Some(expected) = entry.checksum.as_deref() {
                verify_checksum(&manifest_text, expected.trim())
                    .map_err(|error| error.to_string())?;
            }
            let manifest = parse_manifest(&manifest_text).map_err(|error| error.to_string())?;
            if manifest.id != entry.id {
                return Err(format!(
                    "registry id '{}' does not match manifest id '{}'",
                    entry.id, manifest.id
                ));
            }

            let source_url = resolve_source_url(&provider_url, &manifest.entry);
            let source = fetch_source(&source_url, proxy_url, global_proxy, FETCH_TIMEOUT)
                .map_err(|error| error.to_string())?;
            if let Some(expected) = manifest.checksums.source.as_deref() {
                verify_checksum(&source, expected).map_err(|error| error.to_string())?;
            }
            let source_checksum = compute_checksum(&source);
            Ok((manifest_text, manifest, source_url, source, source_checksum))
        })();

        match prepared {
            Ok((manifest_text, manifest, source_url, source, source_checksum)) => {
                catalog_entry.display_name = manifest.display_name.clone();
                catalog_entry.version = manifest.version.clone();
                catalog_entry.description = manifest.description.clone();
                catalog_entry.permissions = manifest.permissions.clone();
                // A registry entry may omit the manifest checksum. Return the
                // computed value so the renderer can confirm migration targets;
                // the cached entry keeps its original `checksum: None`.
                if catalog_entry
                    .checksum
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty)
                {
                    catalog_entry.checksum = Some(compute_checksum(&manifest_text));
                }
                cache.entries.push(CachedRemoteProviderCatalogEntry {
                    id: entry.id,
                    provider_url,
                    checksum: entry.checksum,
                    manifest_text,
                    source_url,
                    source,
                    source_checksum,
                    fetched_at: refreshed_at.clone(),
                });
            }
            Err(error) => {
                catalog_entry.error = Some(error.clone());
                errors.push(format!("{}: {error}", entry.id));
            }
        }
        entries.push(catalog_entry);
    }

    (cache, entries, errors)
}

fn preview_remote_provider_registry_inner(
    path: &Path,
    url: &str,
    proxy_url: Option<&str>,
    force_refresh: bool,
) -> Result<RemoteProviderCatalogResult, String> {
    let loaded = load_or_create_config(path)?;
    let log = LogSink::from_config_path(path, &loaded.config);
    let global_proxy = loaded.config.network_proxy.clone();
    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "registry preview started url={} forceRefresh={} proxyConfigured={}",
            url,
            force_refresh,
            proxy_url
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false)
        ),
    );

    let cached = match load_remote_provider_catalog_cache(path, url) {
        Ok(cache) => cache,
        Err(error) => {
            log_remote(
                &log,
                LogLevel::Warn,
                &format!("registry cache load failed url={} error={}", url, error),
            );
            None
        }
    };
    if !force_refresh {
        if let Some(cache) = cached.as_ref() {
            let result = catalog_result_from_cache(&loaded.config, cache, None)?;
            log_remote(
                &log,
                LogLevel::Info,
                &format!(
                    "registry cache hit url={} entries={}",
                    url,
                    result.entries.len()
                ),
            );
            return Ok(result);
        }
    }

    let registry =
        match fetch_provider_registry(url, proxy_url, global_proxy.as_ref(), FETCH_TIMEOUT) {
            Ok(registry) => registry,
            Err(error) => {
                let error = error.to_string();
                if let Some(cache) = cached.as_ref() {
                    log_remote(
                        &log,
                        LogLevel::Warn,
                        &format!(
                            "registry refresh failed; using cache url={} error={}",
                            url, error
                        ),
                    );
                    return catalog_result_from_cache(&loaded.config, cache, Some(error));
                }
                return Err(error);
            }
        };

    let (cache, entries, errors) = fetch_catalog_preview(
        &loaded.config,
        url,
        proxy_url,
        global_proxy.as_ref(),
        registry,
    );
    if !errors.is_empty() {
        if let Some(cached) = cached.as_ref() {
            let refresh_error = errors.join("; ");
            log_remote(
                &log,
                LogLevel::Warn,
                &format!(
                    "registry package refresh failed; using cache url={} error={}",
                    url, refresh_error
                ),
            );
            return catalog_result_from_cache(&loaded.config, cached, Some(refresh_error));
        }
        return Ok(RemoteProviderCatalogResult {
            entries,
            from_cache: false,
            cached_at: None,
            refresh_error: None,
        });
    }

    if let Err(error) = save_remote_provider_catalog_cache(path, &cache) {
        log_remote(
            &log,
            LogLevel::Warn,
            &format!("registry cache save failed url={} error={}", url, error),
        );
    } else if let Ok(cache_path) = remote_provider_catalog_cache_path(path, url) {
        log_remote(
            &log,
            LogLevel::Info,
            &format!(
                "registry cache saved url={} entries={} path={}",
                url,
                cache.entries.len(),
                cache_path.display()
            ),
        );
    }

    log_remote(
        &log,
        LogLevel::Info,
        &format!("registry preview finished entries={}", entries.len()),
    );
    Ok(RemoteProviderCatalogResult {
        entries,
        from_cache: false,
        cached_at: Some(cache.refreshed_at),
        refresh_error: None,
    })
}

#[tauri::command]
pub async fn preview_remote_provider_registry(
    app: AppHandle,
    url: String,
    proxy_url: Option<String>,
    force_refresh: Option<bool>,
) -> Result<RemoteProviderCatalogResult, String> {
    let path = config_path_for_app(&app)?;
    let proxy_url_ref = proxy_url.clone();

    tauri::async_runtime::spawn_blocking(move || {
        preview_remote_provider_registry_inner(
            &path,
            &url,
            proxy_url_ref.as_deref(),
            force_refresh.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

fn install_remote_provider_manifest_inner(
    path: &Path,
    url: &str,
    checksum: Option<&str>,
    proxy_url: Option<&str>,
    auto_update: bool,
    registry_url: Option<&str>,
    catalog_cached_at: Option<&str>,
) -> Result<ProviderConfig, String> {
    let loaded = load_or_create_config(path)?;
    let log = LogSink::from_config_path(path, &loaded.config);
    let global_proxy = loaded.config.network_proxy.clone();
    // An empty registry URL or catalog snapshot token means "not supplied":
    // adding an account may pass the original registry URL with an empty
    // timestamp, which fetches online but still records the registry origin.
    let registry_url = registry_url
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let catalog_cached_at = catalog_cached_at
        .map(str::trim)
        .filter(|value| !value.is_empty());

    if let (Some(registry_url), Some(expected_cached_at)) = (registry_url, catalog_cached_at) {
        match load_remote_provider_catalog_cache(path, registry_url) {
            Ok(Some(cache)) if cache.refreshed_at == expected_cached_at => {
                let expected_checksum = checksum.map(str::trim).filter(|value| !value.is_empty());
                let cached_entry = cache.entries.iter().find(|entry| {
                    if entry.provider_url.trim() != url.trim() {
                        return false;
                    }
                    let Some(expected) = expected_checksum else {
                        return true;
                    };
                    match entry
                        .checksum
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                    {
                        Some(cached) => cached == expected,
                        // Registries may omit the manifest checksum. A computed
                        // checksum returned to the renderer still confirms the
                        // exact cached manifest, so valid offline installs keep
                        // working without rewriting the cached entry.
                        None => verify_checksum(&entry.manifest_text, expected).is_ok(),
                    }
                });
                if let Some(entry) = cached_entry {
                    match validate_cached_catalog_entry(entry) {
                        Ok(validated) => {
                            log_remote(
                                &log,
                                LogLevel::Info,
                                &format!(
                                    "provider catalog cache hit manifestId={} manifestUrl={} sourceUrl={} registryUrl={}",
                                    validated.manifest.id, url, validated.source_url, registry_url
                                ),
                            );
                            log_remote(
                                &log,
                                LogLevel::Info,
                                &format!(
                                    "provider install started manifestId={} manifestUrl={} autoUpdateRequested={} fromCatalogCache=true",
                                    validated.manifest.id, url, auto_update
                                ),
                            );
                            return install_remote_provider_from_source(
                                path,
                                &entry.provider_url,
                                auto_update,
                                validated.manifest,
                                validated.source,
                                Some(registry_url),
                                &log,
                            );
                        }
                        Err(error) => {
                            log_remote(
                                &log,
                                LogLevel::Warn,
                                &format!(
                                    "provider catalog cache validation failed; using network manifestUrl={} error={}",
                                    url, error
                                ),
                            );
                        }
                    }
                }
            }
            Ok(Some(_)) => {
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!(
                        "provider catalog cache snapshot changed; using network manifestUrl={} registryUrl={}",
                        url, registry_url
                    ),
                );
            }
            Ok(None) => {}
            Err(error) => {
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!(
                        "provider catalog cache load failed; using network manifestUrl={} error={}",
                        url, error
                    ),
                );
            }
        }
    }

    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "provider manifest install started url={} autoUpdate={} proxyConfigured={}",
            url,
            auto_update,
            proxy_url
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false)
        ),
    );

    let manifest_text = fetch_manifest_text(url, proxy_url, global_proxy.as_ref(), FETCH_TIMEOUT)
        .map_err(|e| e.to_string())?;

    if let Some(expected) = checksum.filter(|value| !value.trim().is_empty()) {
        verify_checksum(&manifest_text, expected.trim()).map_err(|e| e.to_string())?;
    }

    let manifest = parse_manifest(&manifest_text).map_err(|e| e.to_string())?;
    install_remote_provider_from_manifest_with_source(
        path,
        url,
        proxy_url,
        auto_update,
        manifest,
        registry_url,
        &log,
    )
}

#[tauri::command]
pub async fn install_remote_provider_manifest(
    app: AppHandle,
    url: String,
    checksum: Option<String>,
    proxy_url: Option<String>,
    auto_update: bool,
    registry_url: Option<String>,
    catalog_cached_at: Option<String>,
) -> Result<ProviderConfig, String> {
    let path = config_path_for_app(&app)?;
    let proxy_url_ref = proxy_url.clone();

    tauri::async_runtime::spawn_blocking(move || {
        install_remote_provider_manifest_inner(
            &path,
            &url,
            checksum.as_deref(),
            proxy_url_ref.as_deref(),
            auto_update,
            registry_url.as_deref(),
            catalog_cached_at.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn install_remote_provider_registry(
    app: AppHandle,
    url: String,
    proxy_url: Option<String>,
    auto_update: bool,
) -> Result<RegistryInstallResult, String> {
    let path = config_path_for_app(&app)?;
    let proxy_url_ref = proxy_url.clone();

    tauri::async_runtime::spawn_blocking(move || {
        install_remote_provider_registry_inner(&path, &url, proxy_url_ref.as_deref(), auto_update)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn install_remote_provider_registry_inner(
    path: &Path,
    url: &str,
    proxy_url: Option<&str>,
    auto_update: bool,
) -> Result<RegistryInstallResult, String> {
    let loaded = load_or_create_config(path)?;
    let log = LogSink::from_config_path(path, &loaded.config);
    let global_proxy = loaded.config.network_proxy.clone();
    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "registry install started url={} autoUpdate={} proxyConfigured={}",
            url,
            auto_update,
            proxy_url
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false)
        ),
    );
    let registry = fetch_provider_registry(url, proxy_url, global_proxy.as_ref(), FETCH_TIMEOUT)
        .map_err(|e| e.to_string())?;
    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "registry fetched url={} providers={}",
            url,
            registry.providers.len()
        ),
    );

    let mut persisted = load_or_create_config(path)?;
    let existing_sources = persisted.config.remote_provider_registry.sources.clone();
    persisted.config.remote_provider_registry = RemoteProviderRegistrySettings {
        registry_url: Some(url.to_string()),
        provider_proxy_url: proxy_url
            .map(str::to_string)
            .filter(|value| !value.trim().is_empty()),
        auto_update,
        sources: existing_sources,
    };
    save_config_to_path(path, &persisted.config)?;
    log_remote(&log, LogLevel::Info, "registry settings persisted");

    let mut result = RegistryInstallResult {
        installed: Vec::new(),
        skipped: Vec::new(),
        failed: Vec::new(),
    };

    for entry in registry.providers {
        let provider_url = resolve_provider_url(url, &entry.provider_url);
        if loaded
            .config
            .providers
            .iter()
            .any(|p| provider_matches_manifest(p, &entry.id, &provider_url))
        {
            log_remote(
                &log,
                LogLevel::Info,
                &format!(
                    "registry entry skipped id={} reason=already-installed",
                    entry.id
                ),
            );
            result.skipped.push(entry.id);
            continue;
        }

        log_remote(
            &log,
            LogLevel::Info,
            &format!(
                "registry entry manifest fetch started id={} providerUrl={}",
                entry.id, provider_url
            ),
        );

        let manifest_text = match fetch_manifest_text(
            &provider_url,
            proxy_url,
            global_proxy.as_ref(),
            FETCH_TIMEOUT,
        ) {
            Ok(text) => {
                log_remote(
                    &log,
                    LogLevel::Info,
                    &format!(
                        "registry entry manifest fetched id={} bytes={}",
                        entry.id,
                        text.len()
                    ),
                );
                text
            }
            Err(error) => {
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!(
                        "registry entry manifest fetch failed id={} error={}",
                        entry.id, error
                    ),
                );
                result.failed.push(RegistryInstallFailure {
                    id: entry.id,
                    error: error.to_string(),
                });
                continue;
            }
        };

        if let Some(expected) = entry.checksum.as_ref() {
            if let Err(error) = crate::remote_provider::verify_checksum(&manifest_text, expected) {
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!(
                        "registry entry checksum failed id={} error={}",
                        entry.id, error
                    ),
                );
                result.failed.push(RegistryInstallFailure {
                    id: entry.id,
                    error: error.to_string(),
                });
                continue;
            }
            log_remote(
                &log,
                LogLevel::Info,
                &format!("registry entry checksum verified id={}", entry.id),
            );
        }

        let manifest = match parse_manifest(&manifest_text) {
            Ok(manifest) => {
                log_remote(
                    &log,
                    LogLevel::Info,
                    &format!(
                        "registry entry manifest parsed id={} manifestId={} version={}",
                        entry.id,
                        manifest.id,
                        manifest.version.as_deref().unwrap_or("none")
                    ),
                );
                manifest
            }
            Err(error) => {
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!(
                        "registry entry manifest parse failed id={} error={}",
                        entry.id, error
                    ),
                );
                result.failed.push(RegistryInstallFailure {
                    id: entry.id,
                    error: error.to_string(),
                });
                continue;
            }
        };

        match install_remote_provider_from_manifest_with_source(
            path,
            &provider_url,
            proxy_url,
            auto_update,
            manifest,
            Some(url),
            &log,
        ) {
            Ok(config) => {
                log_remote(
                    &log,
                    LogLevel::Info,
                    &format!("registry entry installed id={}", provider_id(&config)),
                );
                result.installed.push(config)
            }
            Err(error) => {
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!(
                        "registry entry install failed id={} error={}",
                        entry.id, error
                    ),
                );
                result.failed.push(RegistryInstallFailure {
                    id: entry.id,
                    error,
                })
            }
        }
    }

    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "registry install finished installed={} skipped={} failed={}",
            result.installed.len(),
            result.skipped.len(),
            result.failed.len()
        ),
    );
    Ok(result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryMigrationTarget {
    id: String,
    from_manifest_url: String,
    manifest_url: String,
    checksum: String,
}

fn check_migration_registry(config: &AppConfig, url: &str) -> Result<(), String> {
    let settings = &config.remote_provider_registry;
    let enabled = if settings.sources.is_empty() {
        settings.registry_url.as_deref().map(str::trim) == Some(url)
    } else {
        settings
            .sources
            .iter()
            .any(|source| source.enabled && source.url.trim() == url)
    };
    if !enabled || url.is_empty() {
        return Err("The selected registry is no longer enabled".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn migrate_remote_providers_to_registry(
    app: AppHandle,
    url: String,
    proxy_url: Option<String>,
    targets: Vec<RegistryMigrationTarget>,
) -> Result<RegistryMigrationResult, String> {
    let path = config_path_for_app(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        migrate_selected_providers(path, url, proxy_url, targets)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn migrate_selected_providers(
    path: PathBuf,
    url: String,
    proxy_url_ref: Option<String>,
    targets: Vec<RegistryMigrationTarget>,
) -> Result<RegistryMigrationResult, String> {
    let mut ids = std::collections::HashSet::new();
    if targets.is_empty() || targets.iter().any(|item| !ids.insert(&item.id)) {
        return Err("Select one or more distinct accounts to migrate".into());
    }
    let loaded = load_or_create_config(&path)?;
    check_migration_registry(&loaded.config, &url)?;
    let log = LogSink::from_config_path(&path, &loaded.config);
    let global_proxy = loaded.config.network_proxy.clone();
    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "provider source migration started accounts={} proxyConfigured={}",
            targets.len(),
            proxy_url_ref
                .as_deref()
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false)
        ),
    );
    let registry = fetch_provider_registry(
        &url,
        proxy_url_ref.as_deref(),
        global_proxy.as_ref(),
        FETCH_TIMEOUT,
    )
    .map_err(|error| crate::redact::redact_sensitive(&error.to_string()))?;
    let mut result = RegistryMigrationResult {
        migrated: Vec::new(),
        skipped: Vec::new(),
        failed: Vec::new(),
    };

    for target in targets {
        let instance_id = target.id;
        let provider = match find_provider_config(&loaded.config, &instance_id) {
            Some(provider) if provider_manifest_url(provider) == target.from_manifest_url => {
                provider
            }
            _ => {
                result.skipped.push(instance_id);
                continue;
            }
        };
        let provider_dir = match cached_provider_dir(&path, provider) {
            Ok(path) => path,
            Err(error) => {
                result.failed.push(RegistryInstallFailure {
                    id: instance_id,
                    error,
                });
                continue;
            }
        };
        let installed_manifest = match load_cached_manifest(&provider_dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                result.failed.push(RegistryInstallFailure {
                    id: instance_id,
                    error: format!("could not load the installed Provider manifest: {error}"),
                });
                continue;
            }
        };
        let Some(entry) = registry.providers.iter().find(|entry| {
            entry.id == installed_manifest.id
                && resolve_provider_url(&url, &entry.provider_url) == target.manifest_url
        }) else {
            result.skipped.push(instance_id);
            continue;
        };

        let manifest_url = resolve_provider_url(&url, &entry.provider_url);
        let migration = (|| -> Result<(), String> {
            let manifest_text = fetch_manifest_text(
                &manifest_url,
                proxy_url_ref.as_deref(),
                global_proxy.as_ref(),
                FETCH_TIMEOUT,
            )
            .map_err(|error| error.to_string())?;
            // Bind the commit to the exact version and permissions shown for approval.
            verify_checksum(&manifest_text, &target.checksum).map_err(|error| error.to_string())?;
            if let Some(expected) = entry.checksum.as_deref() {
                crate::remote_provider::verify_checksum(&manifest_text, expected)
                    .map_err(|error| error.to_string())?;
            }
            let manifest = parse_manifest(&manifest_text).map_err(|error| error.to_string())?;
            if manifest.id != installed_manifest.id {
                return Err(format!(
                    "registry entry '{}' resolved to manifest id '{}' instead of '{}'",
                    entry.id, manifest.id, installed_manifest.id
                ));
            }
            let source_url = resolve_source_url(&manifest_url, &manifest.entry);
            let source = fetch_source(
                &source_url,
                proxy_url_ref.as_deref(),
                global_proxy.as_ref(),
                FETCH_TIMEOUT,
            )
            .map_err(|error| error.to_string())?;
            let expected_checksum = manifest
                .checksums
                .source
                .as_deref()
                .ok_or_else(|| "manifest does not contain a source checksum".to_string())?;
            crate::remote_provider::verify_checksum(&source, expected_checksum)
                .map_err(|error| error.to_string())?;
            let resolved_runtime = resolve_manifest_runtime(&manifest)?;
            let files = crate::remote_provider::build_cache_files(
                &provider_dir,
                &manifest_url,
                &manifest,
                &source,
                resolved_runtime.as_deref(),
            )
            .map_err(|error| error.to_string())?;

            commit_cache_files(&path, &provider_dir, &instance_id, &files, |config| {
                check_migration_registry(config, &url)?;
                let current = find_provider_config(config, &instance_id)
                    .ok_or_else(|| "provider not found".to_string())?;
                if current != provider {
                    return Err("Account changed during migration. Refresh and try again.".into());
                }
                let origin = crate::provider_origin::install_source_for_registry(
                    config,
                    &url,
                    &manifest.id,
                    &manifest_url,
                );
                let ProviderConfig::Remote {
                    install_source,
                    manifest_url: current_manifest_url,
                    source_url: current_source_url,
                    trusted_checksum,
                    version,
                    runtime,
                    resolved_runtime: current_resolved_runtime,
                    updated_at,
                    last_checked_at,
                    ..
                } = find_provider_config_mut(config, &instance_id)
                    .ok_or_else(|| "provider not found".to_string())?;
                *install_source = Some(origin);
                *current_manifest_url = manifest_url.clone();
                *current_source_url = source_url.clone();
                *trusted_checksum = Some(compute_checksum(&source));
                *version = manifest.version.clone();
                *runtime = manifest.runtime.clone();
                *current_resolved_runtime = resolved_runtime
                    .as_ref()
                    .map(|path| path.display().to_string());
                let now = Utc::now().to_rfc3339();
                *updated_at = Some(now.clone());
                *last_checked_at = Some(now);
                let updated = find_provider_config(config, &instance_id)
                    .ok_or_else(|| "provider not found".to_string())?;
                Ok(crate::remote_provider::provider_cache_fingerprint(updated))
            })?;
            Ok(())
        })();

        match migration {
            Ok(()) => {
                log_remote(
                    &log,
                    LogLevel::Info,
                    &format!(
                        "provider source migration finished providerId={} manifestId={}",
                        instance_id, installed_manifest.id
                    ),
                );
                result.migrated.push(instance_id);
            }
            Err(error) => {
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!(
                        "provider source migration failed providerId={}",
                        instance_id
                    ),
                );
                result.failed.push(RegistryInstallFailure {
                    id: instance_id,
                    error: crate::redact::redact_sensitive(&error),
                });
            }
        }
    }

    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "provider source migration finished migrated={} skipped={} failed={}",
            result.migrated.len(),
            result.skipped.len(),
            result.failed.len()
        ),
    );
    Ok(result)
}

#[tauri::command]
pub async fn remove_remote_provider(
    app: AppHandle,
    id: String,
    delete_managed_secrets: Option<bool>,
) -> Result<(), String> {
    let path = config_path_for_app(&app)?;

    tauri::async_runtime::spawn_blocking(move || {
        crate::provider_op_lock::with_provider_write(&id, || {
            let loaded = load_or_create_config(&path)?;
            let log = LogSink::from_config_path(&path, &loaded.config);
            log_remote(
                &log,
                LogLevel::Info,
                &format!("provider remove started id={id}"),
            );

            // Field-level commit: only this provider's entry is removed, so a
            // concurrent adopt / update / renderer save can never be reverted
            // by a stale whole-file snapshot.
            crate::config::update_config_at_path(&path, |config| {
                config.providers.retain(|provider| provider_id(provider) != id);
                Ok(())
            })?;
            log_remote(
                &log,
                LogLevel::Info,
                &format!("provider removed from config id={id}"),
            );

            // The cache always resolves beside the active config; the persisted
            // providerDir is migration bookkeeping only.
            let provider_dir = remote_provider_dir(&path, &id)?;
            if provider_dir.exists() {
                // Best-effort: the config commit above is the single source of
                // truth for removal. A cleanup failure only leaves an orphan
                // directory behind.
                match fs::remove_dir_all(&provider_dir) {
                    Ok(()) => log_remote(
                        &log,
                        LogLevel::Info,
                        &format!(
                            "provider cache removed id={} dir={}",
                            id,
                            provider_dir.display()
                        ),
                    ),
                    Err(error) => log_remote(
                        &log,
                        LogLevel::Warn,
                        &format!(
                            "provider cache cleanup failed id={} dir={} error={}",
                            id,
                            provider_dir.display(),
                            error
                        ),
                    ),
                }
            } else {
                log_remote(
                    &log,
                    LogLevel::Info,
                    &format!(
                        "provider cache absent id={} dir={}",
                        id,
                        provider_dir.display()
                    ),
                );
            }
            if delete_managed_secrets.unwrap_or(true) {
                let config_dir = path
                    .parent()
                    .ok_or_else(|| "Unable to resolve config directory".to_string())?;
                let secret_dir =
                    crate::managed_secret_store::managed_provider_secret_dir(config_dir, &id)?;
                // Best-effort like the cache cleanup above; the config entry is
                // already gone and orphaned secret files are inert.
                match crate::managed_secret_store::ManagedSecretStore::new(
                    config_dir,
                    crate::config::SecretStorageMode::Plaintext,
                )
                .delete_provider_secrets(&id)
                {
                    Ok(()) => log_remote(
                        &log,
                        LogLevel::Info,
                        &format!("managed provider secrets removed id={id}"),
                    ),
                    Err(error) => log_remote(
                        &log,
                        LogLevel::Warn,
                        &format!(
                            "managed provider secret cleanup failed id={} error={error}; files may remain at {}",
                            id,
                            secret_dir.display()
                        ),
                    ),
                }
            }
            log_remote(
                &log,
                LogLevel::Info,
                &format!("provider remove finished id={id}"),
            );
            Ok::<(), String>(())
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    // The removed instance's rows must leave every view at once; remaining
    // Providers keep their accepted data (no network refresh is needed).
    if let Ok(path) = config_path_for_app(&app) {
        crate::refresh_runtime::config_changed(&path);
    }
    Ok(())
}

#[tauri::command]
pub async fn refresh_remote_provider(
    app: AppHandle,
    id: String,
) -> Result<crate::remote_provider::UpdateInfo, String> {
    check_remote_updates_inner(app, Some(id), false)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| "provider not found".to_string())
}

#[tauri::command]
pub async fn check_remote_updates(
    app: AppHandle,
    installed_manifest_only: Option<bool>,
) -> Result<Vec<UpdateInfo>, String> {
    check_remote_updates_inner(app, None, installed_manifest_only.unwrap_or(false)).await
}

async fn check_remote_updates_inner(
    app: AppHandle,
    only_id: Option<String>,
    installed_manifest_only: bool,
) -> Result<Vec<UpdateInfo>, String> {
    let path = config_path_for_app(&app)?;

    tauri::async_runtime::spawn_blocking(move || {
        check_remote_updates_at_path(&path, only_id.as_deref(), installed_manifest_only)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Checks every selected account at its own saved manifest URL.
///
/// `installed_manifest_only` is retained for Tauri command compatibility; both
/// the main providers view and the Add page now check the saved manifest URL of
/// each account, so the flag no longer changes the source selection.
///
/// Failures are isolated per account: a batch returns one `UpdateInfo` per
/// account with `error` set on failures, while a single-account check returns
/// the error directly (the previous `refresh_remote_provider` behaviour).
fn check_remote_updates_at_path(
    path: &Path,
    only_id: Option<&str>,
    installed_manifest_only: bool,
) -> Result<Vec<UpdateInfo>, String> {
    let loaded = load_or_create_config(path)?;
    let log = LogSink::from_config_path(path, &loaded.config);
    let global_proxy = loaded.config.network_proxy.clone();
    // Network requests below are long; committing a whole stale snapshot
    // afterwards would revert concurrent adopt/setup/renderer saves. Only
    // each provider's `lastCheckedAt` is committed, field-level.
    let accounts: Vec<UpdateCheckAccount> = loaded
        .config
        .providers
        .iter()
        .filter_map(|provider| {
            let ProviderConfig::Remote {
                id,
                manifest_url,
                trusted_checksum,
                version,
                last_checked_at,
                install_source,
                ..
            } = provider;
            if only_id.is_some_and(|only| only != id) {
                return None;
            }
            Some(UpdateCheckAccount {
                id: id.clone(),
                manifest_url: manifest_url.clone(),
                trusted_checksum: trusted_checksum.clone(),
                version: version.clone(),
                last_checked_at: last_checked_at.clone(),
                install_source: install_source.clone(),
            })
        })
        .collect();
    let single_account = only_id.is_some();
    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "remote update check started onlyId={} providers={} installedManifestOnly={}",
            only_id.unwrap_or("all"),
            accounts.len(),
            installed_manifest_only
        ),
    );

    let mut registry_cache: HashMap<String, Option<ProviderRegistry>> = HashMap::new();
    let mut updates = Vec::new();
    for account in accounts {
        log_remote(
            &log,
            LogLevel::Info,
            &format!(
                "remote update check provider started id={} manifestUrl={}",
                account.id, account.manifest_url
            ),
        );
        match check_account_update(
            path,
            &account,
            &loaded.config.remote_provider_registry,
            global_proxy.as_ref(),
            &log,
            &mut registry_cache,
        ) {
            Ok(update) => {
                log_remote(
                    &log,
                    LogLevel::Info,
                    &format!(
                        "remote update check provider finished id={} available={} currentVersion={} newVersion={} checkedAt={}",
                        account.id,
                        update.available,
                        update.current_version.as_deref().unwrap_or("none"),
                        update.new_version.as_deref().unwrap_or("none"),
                        update.checked_at.as_deref().unwrap_or("none")
                    ),
                );

                if update.checked_at != account.last_checked_at {
                    let checked_at = update.checked_at.clone();
                    let persisted = crate::config::update_config_at_path(path, |config| {
                        if let Some(ProviderConfig::Remote {
                            manifest_url,
                            last_checked_at,
                            ..
                        }) = config
                            .providers
                            .iter_mut()
                            .find(|provider| provider_id(provider) == account.id)
                        {
                            // Only record the check on the same saved manifest
                            // address it was performed against; a concurrent
                            // rebind must not inherit the old source's mark.
                            if manifest_url.trim() == account.manifest_url.trim() {
                                *last_checked_at = checked_at;
                            }
                        }
                        Ok(())
                    });
                    match persisted {
                        Ok(()) => log_remote(
                            &log,
                            LogLevel::Info,
                            &format!(
                                "remote update check persisted lastCheckedAt id={}",
                                account.id
                            ),
                        ),
                        Err(error) => {
                            let message = update_error_message(format!(
                                "failed to persist lastCheckedAt: {error}"
                            ));
                            log_remote(
                                &log,
                                LogLevel::Warn,
                                &format!(
                                    "remote update check persisted lastCheckedAt failed id={} error={}",
                                    account.id, message
                                ),
                            );
                            if single_account {
                                return Err(message);
                            }
                        }
                    }
                }

                updates.push(update);
            }
            Err(error) => {
                let error = update_error_message(error);
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!(
                        "remote update check provider failed id={} error={}",
                        account.id, error
                    ),
                );
                if single_account {
                    return Err(error);
                }
                // One unreachable account or a bad checksum must not discard the
                // results of the other accounts. The failed entry carries a
                // redacted, user-facing error and never claims an update.
                updates.push(UpdateInfo {
                    id: account.id.clone(),
                    available: false,
                    new_checksum: None,
                    // Keep the checked manifest URL on failures too, so the UI
                    // can drop a stale failure after the account is rebound.
                    update_manifest_url: Some(account.manifest_url.clone()),
                    current_version: account.version.clone(),
                    new_version: None,
                    checked_at: None,
                    error: Some(error),
                });
            }
        }
    }
    log_remote(
        &log,
        LogLevel::Info,
        &format!("remote update check finished updates={}", updates.len()),
    );
    Ok(updates)
}

#[tauri::command]
pub async fn apply_remote_update(
    app: AppHandle,
    id: String,
    update_manifest_url: Option<String>,
) -> Result<(), String> {
    let path = config_path_for_app(&app)?;

    tauri::async_runtime::spawn_blocking(move || {
        apply_remote_update_at_path(&path, &id, update_manifest_url.as_deref())
    })
    .await
    .map_err(|e| e.to_string())??;
    // The plugin content changed (version/checksum): the instance's rows are
    // dropped and the scheduler refreshes with the new generation.
    if let Ok(path) = config_path_for_app(&app) {
        crate::refresh_runtime::config_changed(&path);
    }
    crate::refresh_scheduler::signal_config_changed();
    Ok(())
}

/// Applies an update to one account from its saved manifest URL.
///
/// The update target is always the account's saved `manifestUrl`; the optional
/// `update_manifest_url` argument (kept for Tauri command compatibility) may
/// only repeat that exact URL. Any other address is rejected so an update can
/// never silently rebind the account to another source. A bound, enabled
/// registry adds only its same-URL manifest checksum; the manifest's own
/// `checksums.source` verifies the downloaded script, and the manifest id,
/// current target and availability are checked again before committing.
fn apply_remote_update_at_path(
    path: &Path,
    id: &str,
    update_manifest_url: Option<&str>,
) -> Result<(), String> {
    let loaded = load_or_create_config(path)?;
    let log = LogSink::from_config_path(path, &loaded.config);
    let global_proxy = loaded.config.network_proxy.clone();
    log_remote(
        &log,
        LogLevel::Info,
        &format!("remote update apply started id={id}"),
    );

    let provider = find_provider_config(&loaded.config, id).ok_or("provider not found")?;
    let provider_dir = cached_provider_dir(path, provider)
        .map_err(|e| format!("failed to resolve cache directory: {e}"))?;
    let ProviderConfig::Remote {
        manifest_url: saved_manifest_url,
        install_source,
        ..
    } = provider;
    let saved_manifest_url = saved_manifest_url.trim().to_string();
    if saved_manifest_url.is_empty() {
        return Err(
            "the installed Provider does not have a saved manifest URL; check for updates again"
                .to_string(),
        );
    }
    if let Some(requested_url) = update_manifest_url
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        if requested_url != saved_manifest_url.as_str() {
            log_remote(
                &log,
                LogLevel::Warn,
                &format!(
                    "remote update apply rejected id={id} reason=target-manifest-url-mismatch"
                ),
            );
            return Err(
                "the selected Provider update target does not match the saved manifest URL; check for updates again"
                    .to_string(),
            );
        }
    }
    let installed_manifest_id =
        installed_provider_manifest_id(&provider_dir, id, install_source.as_ref());
    // Keep the previous manifest around so presentation defaults can distinguish
    // newly introduced windows from windows the user hid after an earlier update.
    let previous_manifest = load_cached_manifest(&provider_dir)
        .ok()
        .filter(|manifest| manifest.id == installed_manifest_id);
    let mut registry_cache: HashMap<String, Option<ProviderRegistry>> = HashMap::new();
    let protection = resolve_registry_manifest_protection(
        &saved_manifest_url,
        &installed_manifest_id,
        install_source.as_ref(),
        &loaded.config.remote_provider_registry,
        global_proxy.as_ref(),
        &log,
        &mut registry_cache,
    );
    let fetch_proxy_url = protection
        .as_ref()
        .and_then(|protection| protection.proxy_url.clone());

    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "remote update apply manifest fetch started id={} manifestUrl={}",
            id, saved_manifest_url
        ),
    );
    let manifest_text = fetch_manifest_text(
        &saved_manifest_url,
        fetch_proxy_url.as_deref(),
        global_proxy.as_ref(),
        FETCH_TIMEOUT,
    )
    .map_err(|error| {
        let message = update_error_message(&error);
        log_remote(
            &log,
            LogLevel::Warn,
            &format!(
                "remote update apply manifest fetch failed id={} error={}",
                id, message
            ),
        );
        message
    })?;
    if let Some(protection) = protection.as_ref() {
        for expected_manifest_checksum in &protection.manifest_checksums {
            verify_checksum(&manifest_text, expected_manifest_checksum).map_err(|error| {
                let message =
                    update_error_message(format!("registry manifest checksum mismatch: {error}"));
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!(
                        "remote update apply manifest checksum failed id={} error={}",
                        id, message
                    ),
                );
                message
            })?;
        }
    }
    let manifest = parse_manifest(&manifest_text).map_err(|error| {
        let message = update_error_message(error);
        log_remote(
            &log,
            LogLevel::Warn,
            &format!(
                "remote update apply manifest parse failed id={} error={}",
                id, message
            ),
        );
        message
    })?;
    if manifest.id != installed_manifest_id {
        log_remote(
            &log,
            LogLevel::Warn,
            &format!("remote update apply failed id={id} reason=manifest-id-mismatch"),
        );
        return Err(format!(
            "update target manifest id '{}' does not match installed Provider id '{}'",
            manifest.id, installed_manifest_id
        ));
    }
    // The script address is resolved from the saved manifest's own entry; no
    // registry candidate can substitute another manifest or source.
    let new_source_url = resolve_source_url(&saved_manifest_url, &manifest.entry);
    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "remote update apply source fetch started id={} sourceUrl={}",
            id, new_source_url
        ),
    );
    let source = fetch_source(
        &new_source_url,
        fetch_proxy_url.as_deref(),
        global_proxy.as_ref(),
        FETCH_TIMEOUT,
    )
    .map_err(|error| {
        let message = update_error_message(&error);
        log_remote(
            &log,
            LogLevel::Warn,
            &format!(
                "remote update apply source fetch failed id={} error={}",
                id, message
            ),
        );
        message
    })?;

    let expected_source_checksum = manifest
        .checksums
        .source
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            log_remote(
                &log,
                LogLevel::Warn,
                &format!("remote update apply failed id={id} reason=missing-source-checksum"),
            );
            "manifest does not contain a source checksum".to_string()
        })?;
    verify_checksum(&source, expected_source_checksum).map_err(|error| {
        let message = update_error_message(error);
        log_remote(
            &log,
            LogLevel::Warn,
            &format!(
                "remote update apply source checksum failed id={} error={}",
                id, message
            ),
        );
        message
    })?;
    log_remote(
        &log,
        LogLevel::Info,
        &format!("remote update apply source checksum verified id={id}"),
    );

    let new_resolved_runtime = resolve_manifest_runtime(&manifest)?;
    let files = crate::remote_provider::build_cache_files(
        &provider_dir,
        &saved_manifest_url,
        &manifest,
        &source,
        new_resolved_runtime.as_deref(),
    )
    .map_err(|error| error.to_string())?;

    commit_cache_files(path, &provider_dir, id, &files, |config| {
        let (
            current_manifest_url,
            current_trusted_checksum,
            current_version,
            current_install_source,
        ) = {
            let current =
                find_provider_config(config, id).ok_or_else(|| "provider not found".to_string())?;
            let ProviderConfig::Remote {
                manifest_url,
                trusted_checksum,
                version,
                install_source,
                ..
            } = current;
            (
                manifest_url.clone(),
                trusted_checksum.clone(),
                version.clone(),
                install_source.clone(),
            )
        };
        // The account must still point at the same manifest and source binding
        // used for this download; never commit over a concurrent rebind.
        if current_manifest_url.trim() != saved_manifest_url.as_str()
            || current_install_source.as_ref() != install_source.as_ref()
        {
            return Err(
                "Account changed while applying the update. Check for updates again.".to_string(),
            );
        }
        // Re-check against the freshest committed state: a manifest that is no
        // longer newer (downgrade, rollback, or already applied) is refused.
        let current_version = crate::remote_provider::installed_provider_version(
            &provider_dir,
            current_version.as_deref(),
        )
        .map_err(update_error_message)?;
        if !crate::remote_provider::update_is_available(
            manifest.checksums.source.as_deref(),
            current_trusted_checksum.as_deref(),
            current_version.as_deref(),
            manifest.version.as_deref(),
        ) {
            return Err(
                "The Provider update is no longer available. Check for updates again.".to_string(),
            );
        }
        let provider =
            find_provider_config_mut(config, id).ok_or_else(|| "provider not found".to_string())?;
        apply_manifest_window_defaults(provider, previous_manifest.as_ref(), &manifest);
        let ProviderConfig::Remote {
            trusted_checksum,
            source_url: config_source_url,
            version,
            runtime,
            resolved_runtime,
            updated_at,
            last_checked_at,
            ..
        } = provider;
        // `manifest_url` and `install_source` are intentionally untouched:
        // applying an update never rebinds the account to another source.
        *trusted_checksum = Some(compute_checksum(&source));
        *config_source_url = new_source_url.clone();
        *version = manifest.version.clone();
        *runtime = manifest.runtime.clone();
        *resolved_runtime = new_resolved_runtime
            .as_ref()
            .map(|path| path.display().to_string());
        let now = Utc::now().to_rfc3339();
        *updated_at = Some(now.clone());
        *last_checked_at = Some(now);
        let updated =
            find_provider_config(config, id).ok_or_else(|| "provider not found".to_string())?;
        Ok(crate::remote_provider::provider_cache_fingerprint(updated))
    })
    .map_err(|error| {
        log_remote(
            &log,
            LogLevel::Warn,
            &format!(
                "remote update apply commit failed id={} error={}",
                id,
                update_error_message(&error)
            ),
        );
        error
    })?;
    let manifest_version = manifest.version.as_deref().unwrap_or("unknown");
    let source_checksum = manifest.checksums.source.as_deref().unwrap_or("missing");
    let visible_window_ids = if manifest.default_config.visible_window_ids.is_empty() {
        "<all>".to_string()
    } else {
        manifest.default_config.visible_window_ids.join(",")
    };
    let account_visible_window_ids = match load_or_create_config(path) {
        Ok(loaded) => match find_provider_config(&loaded.config, id) {
            Some(ProviderConfig::Remote {
                visible_window_ids, ..
            }) if visible_window_ids.is_empty() => "<all>".to_string(),
            Some(ProviderConfig::Remote {
                visible_window_ids, ..
            }) => visible_window_ids.join(","),
            _ => "<unavailable>".to_string(),
        },
        Err(_) => "<unavailable>".to_string(),
    };
    let cache_healthy = remote_provider_cache_is_healthy(&provider_dir);
    log_remote(
        &log,
        LogLevel::Info,
        &format!(
            "remote provider script update succeeded id={} manifestId={} version={} runtime={} entry={} sourceChecksum={} cacheHealthy={} manifestVisibleWindowIds={} accountVisibleWindowIds={}",
            id,
            manifest.id,
            manifest_version,
            manifest.runtime,
            manifest.entry,
            source_checksum,
            cache_healthy,
            visible_window_ids,
            account_visible_window_ids,
        ),
    );
    log_remote(
        &log,
        LogLevel::Info,
        &format!("remote update apply finished id={id}"),
    );
    Ok(())
}

/// Merge presentation defaults introduced by a Provider update.
///
/// Existing ordering, labels, and hidden choices belong to the account and are
/// preserved. A window is added automatically only when it is new relative to
/// the cached manifest. Legacy manifests did not persist window defaults, so a
/// missing previous default list is treated as the first update that can seed
/// the manifest's new windows. Once a window has appeared in a manifest, a
/// later manual hide is respected.
fn apply_manifest_window_defaults(
    provider: &mut ProviderConfig,
    previous_manifest: Option<&ProviderManifest>,
    manifest: &ProviderManifest,
) {
    let ProviderConfig::Remote {
        window_label_overrides,
        visible_window_ids,
        ..
    } = provider;

    for (window_id, label) in &manifest.default_config.window_label_overrides {
        window_label_overrides
            .entry(window_id.clone())
            .or_insert_with(|| label.clone());
    }

    // An empty list means "show every window", so it already includes newly
    // introduced windows and does not need to be rewritten.
    if visible_window_ids.is_empty() || manifest.default_config.visible_window_ids.is_empty() {
        return;
    }

    let previous_default_ids = previous_manifest
        .map(|previous| &previous.default_config.visible_window_ids)
        .cloned()
        .unwrap_or_default();

    for window_id in &manifest.default_config.visible_window_ids {
        let is_new_default = !previous_default_ids
            .iter()
            .any(|previous| previous == window_id);
        if is_new_default
            && !window_id.trim().is_empty()
            && !visible_window_ids
                .iter()
                .any(|current| current == window_id)
        {
            visible_window_ids.push(window_id.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn embedded_runtime_requires_no_external_executable() {
        let manifest = crate::remote_provider::parse_manifest(
            r#"{"schemaVersion":2,"id":"builtin","displayName":"Builtin","minAppVersion":"1.1.0","runtime":"builtin-js","entry":"provider.js","output":"provider-snapshot-v1"}"#,
        )
        .expect("builtin manifest");
        assert_eq!(resolve_manifest_runtime(&manifest).expect("runtime"), None);
    }

    #[test]
    fn update_sources_use_enabled_sources_or_the_legacy_registry() {
        let settings = RemoteProviderRegistrySettings {
            registry_url: Some("https://legacy.example.com/registry.json".to_string()),
            provider_proxy_url: Some("http://legacy-proxy.example.com".to_string()),
            auto_update: true,
            sources: vec![
                crate::config::RemoteProviderRegistrySource {
                    id: "disabled".to_string(),
                    name: "Disabled".to_string(),
                    url: "https://disabled.example.com/registry.json".to_string(),
                    provider_proxy_url: None,
                    auto_update: true,
                    enabled: false,
                },
                crate::config::RemoteProviderRegistrySource {
                    id: "selected".to_string(),
                    name: "Selected".to_string(),
                    url: " https://selected.example.com/registry.json ".to_string(),
                    provider_proxy_url: Some(" http://source-proxy.example.com ".to_string()),
                    auto_update: true,
                    enabled: true,
                },
            ],
        };

        let sources = configured_registry_update_sources(&settings);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].url, "https://selected.example.com/registry.json");
        assert_eq!(
            sources[0].proxy_url.as_deref(),
            Some("http://source-proxy.example.com")
        );

        let legacy_sources = configured_registry_update_sources(&RemoteProviderRegistrySettings {
            sources: Vec::new(),
            ..settings
        });
        assert_eq!(legacy_sources.len(), 1);
        assert_eq!(
            legacy_sources[0].url,
            "https://legacy.example.com/registry.json"
        );
        assert_eq!(
            legacy_sources[0].proxy_url.as_deref(),
            Some("http://legacy-proxy.example.com")
        );
    }

    fn update_account(
        id: &str,
        manifest_url: &str,
        version: &str,
        trusted_checksum: Option<&str>,
        install_source: Option<ProviderInstallSource>,
    ) -> ProviderConfig {
        let mut provider = remote_provider(id, id, manifest_url);
        let ProviderConfig::Remote {
            version: provider_version,
            trusted_checksum: provider_checksum,
            install_source: provider_source,
            ..
        } = &mut provider;
        *provider_version = Some(version.to_string());
        *provider_checksum = trusted_checksum.map(str::to_string);
        *provider_source = install_source;
        provider
    }

    fn registry_install_source(
        manifest_id: &str,
        registry_url: Option<&str>,
    ) -> Option<ProviderInstallSource> {
        Some(ProviderInstallSource {
            kind: "registry".to_string(),
            manifest_id: manifest_id.to_string(),
            registry_id: None,
            registry_name: None,
            registry_url: registry_url.map(str::to_string),
        })
    }

    fn url_install_source(manifest_id: &str) -> Option<ProviderInstallSource> {
        Some(ProviderInstallSource {
            kind: "url".to_string(),
            manifest_id: manifest_id.to_string(),
            registry_id: None,
            registry_name: None,
            registry_url: None,
        })
    }

    fn registry_source(
        id: &str,
        url: &str,
        proxy_url: Option<&str>,
        enabled: bool,
    ) -> crate::config::RemoteProviderRegistrySource {
        crate::config::RemoteProviderRegistrySource {
            id: id.to_string(),
            name: id.to_string(),
            url: url.to_string(),
            provider_proxy_url: proxy_url.map(str::to_string),
            auto_update: false,
            enabled,
        }
    }

    fn save_update_config(
        config_path: &Path,
        providers: Vec<ProviderConfig>,
        sources: Vec<crate::config::RemoteProviderRegistrySource>,
    ) {
        let mut config = crate::config::default_config();
        config.providers = providers;
        config.remote_provider_registry = RemoteProviderRegistrySettings {
            registry_url: None,
            provider_proxy_url: None,
            auto_update: false,
            sources,
        };
        save_config_to_path(config_path, &config).expect("save update config");
    }

    fn write_update_registry(dir: &Path, entries: &[(&str, &str, Option<String>)]) -> String {
        fs::create_dir_all(dir).expect("create registry dir");
        let providers: Vec<serde_json::Value> = entries
            .iter()
            .map(|(id, provider_url, checksum)| match checksum {
                Some(checksum) => serde_json::json!({
                    "id": id,
                    "providerUrl": provider_url,
                    "checksum": checksum,
                }),
                None => serde_json::json!({ "id": id, "providerUrl": provider_url }),
            })
            .collect();
        let registry = serde_json::json!({ "schemaVersion": 1, "providers": providers });
        let registry_path = dir.join("registry.json");
        fs::write(
            &registry_path,
            serde_json::to_string_pretty(&registry).expect("registry json"),
        )
        .expect("write update registry");
        registry_path.to_string_lossy().to_string()
    }

    /// Checksum of the manifest text (`provider.json`), as a registry entry's
    /// `checksum` field describes it. Never a script checksum.
    fn manifest_text_checksum(dir: &Path) -> String {
        compute_checksum(&fs::read_to_string(dir.join("provider.json")).expect("read manifest"))
    }

    /// Serves the same registry body to every request for a short window and
    /// counts how often it was actually fetched.
    fn spawn_registry_server(
        registry_json: String,
    ) -> (
        String,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        std::thread::JoinHandle<()>,
    ) {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("registry server");
        let url = format!("http://{}/registry.json", server.server_addr());
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker_hits = hits.clone();
        let worker = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_millis(400);
            while std::time::Instant::now() < deadline {
                match server.recv_timeout(Duration::from_millis(50)) {
                    Ok(Some(request)) => {
                        worker_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let _ = request
                            .respond(tiny_http::Response::from_string(registry_json.clone()));
                    }
                    _ => {}
                }
            }
        });
        (url, hits, worker)
    }

    #[test]
    fn update_checks_follow_the_saved_manifest_not_the_first_same_id_registry() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source_a = temp.path().join("source-a");
        let source_b = temp.path().join("source-b");
        let new_source_a = "// updated script from source A";
        let _ = write_upstream_manifest(&source_a, "shared", "2.0.0", new_source_a);
        let _ = write_upstream_manifest(&source_b, "shared", "9.0.0", "// other source B");
        let registry_a = write_update_registry(
            &source_a,
            &[(
                "shared",
                "provider.json",
                Some(manifest_text_checksum(&source_a)),
            )],
        );
        let registry_b = write_update_registry(
            &source_b,
            &[(
                "shared",
                "provider.json",
                Some(manifest_text_checksum(&source_b)),
            )],
        );
        let saved_url = source_a.join("provider.json").to_string_lossy().to_string();
        let config_path = temp.path().join("config.json");
        // Source B is listed first and enabled, yet the account is bound to
        // source A: the saved manifest URL decides, not source order or the
        // shared manifest id.
        save_update_config(
            &config_path,
            vec![update_account(
                "shared",
                &saved_url,
                "1.0.0",
                Some(&compute_checksum("// installed script")),
                registry_install_source("shared", Some(&registry_a)),
            )],
            vec![
                registry_source("b", &registry_b, None, true),
                registry_source("a", &registry_a, None, true),
            ],
        );

        let updates = check_remote_updates_at_path(&config_path, None, false).expect("check");
        assert_eq!(updates.len(), 1);
        let update = &updates[0];
        assert_eq!(update.error, None);
        assert!(update.available, "{update:?}");
        assert_eq!(update.id, "shared");
        assert_eq!(update.current_version.as_deref(), Some("1.0.0"));
        assert_eq!(update.new_version.as_deref(), Some("2.0.0"));
        assert_eq!(
            update.new_checksum.as_deref(),
            Some(compute_checksum(new_source_a).as_str())
        );
        assert_eq!(
            update.update_manifest_url.as_deref(),
            Some(saved_url.as_str())
        );
    }

    #[test]
    fn registry_manifest_checksum_mismatch_is_an_account_error_not_a_fallback() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let script = "// installed and offered script";
        let _ = write_upstream_manifest(&source, "shared", "2.0.0", script);
        let saved_url = source.join("provider.json").to_string_lossy().to_string();
        // The registry checksum protects the manifest text. It is deliberately
        // wrong while the manifest's own script checksum matches the installed
        // one, so only the version bump could make this an update.
        let wrong_manifest_checksum = compute_checksum("tampered manifest bytes");
        let registry = write_update_registry(
            &source,
            &[(
                "shared",
                "provider.json",
                Some(wrong_manifest_checksum.clone()),
            )],
        );
        let config_path = temp.path().join("config.json");
        save_update_config(
            &config_path,
            vec![update_account(
                "shared",
                &saved_url,
                "1.0.0",
                Some(&compute_checksum(script)),
                registry_install_source("shared", Some(&registry)),
            )],
            vec![registry_source("a", &registry, None, true)],
        );

        let updates = check_remote_updates_at_path(&config_path, None, false).expect("check");
        assert_eq!(updates.len(), 1);
        let update = &updates[0];
        assert!(!update.available);
        assert_eq!(
            update.update_manifest_url.as_deref(),
            Some(saved_url.as_str())
        );
        let error = update.error.as_deref().expect("per-account checksum error");
        assert!(
            error.contains("registry manifest checksum mismatch"),
            "{error}"
        );
        // The raw expected/actual checksum values are redacted before reaching
        // the UI; the error still says what failed.
        assert!(!error.contains(&wrong_manifest_checksum), "{error}");
        assert!(error.contains("Checksum mismatch"), "{error}");
    }

    #[test]
    fn update_checks_fall_back_to_the_saved_manifest_when_a_registry_is_missing_or_has_no_same_url_entry(
    ) {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let _ = write_upstream_manifest(&source, "shared", "2.0.0", "// updated script");
        let saved_url = source.join("provider.json").to_string_lossy().to_string();
        let installed_checksum = compute_checksum("// installed script");

        let unavailable_registry = temp
            .path()
            .join("missing-registry.json")
            .to_string_lossy()
            .to_string();
        let empty_registry = write_update_registry(&temp.path().join("empty"), &[]);
        let other_url_registry = write_update_registry(
            &temp.path().join("other-url"),
            &[(
                "shared",
                &source
                    .join("some-other-manifest.json")
                    .to_string_lossy()
                    .to_string(),
                Some(manifest_text_checksum(&source)),
            )],
        );

        for (index, registry) in [unavailable_registry, empty_registry, other_url_registry]
            .into_iter()
            .enumerate()
        {
            let config_path = temp.path().join(format!("config-{index}.json"));
            save_update_config(
                &config_path,
                vec![update_account(
                    "shared",
                    &saved_url,
                    "1.0.0",
                    Some(&installed_checksum),
                    registry_install_source("shared", Some(&registry)),
                )],
                vec![registry_source("a", &registry, None, true)],
            );
            let updates = check_remote_updates_at_path(&config_path, None, false).expect("check");
            assert_eq!(updates.len(), 1, "case {index}");
            let update = &updates[0];
            assert_eq!(update.error, None, "case {index}: {update:?}");
            assert!(update.available, "case {index}: {update:?}");
            // The account still updates from its own saved manifest URL; the
            // registry entry that points elsewhere was ignored.
            assert_eq!(update.new_version.as_deref(), Some("2.0.0"));
            assert_eq!(
                update.update_manifest_url.as_deref(),
                Some(saved_url.as_str())
            );
        }
    }

    #[test]
    fn disabled_or_deleted_sources_do_not_fetch_a_registry_but_still_check_the_saved_manifest() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let _ = write_upstream_manifest(&source, "shared", "2.0.0", "// updated script");
        let saved_url = source.join("provider.json").to_string_lossy().to_string();
        let registry_json = serde_json::json!({
            "schemaVersion": 1,
            "providers": [{
                "id": "shared",
                "providerUrl": saved_url,
                "checksum": compute_checksum("this checksum would fail if fetched"),
            }],
        })
        .to_string();

        for disabled in [true, false] {
            let (registry_url, hits, worker) = spawn_registry_server(registry_json.clone());
            let config_path = temp.path().join(if disabled {
                "config-disabled.json"
            } else {
                "config-deleted.json"
            });
            let sources = if disabled {
                vec![registry_source("disabled", &registry_url, None, false)]
            } else {
                // The recorded source no longer exists in the configuration.
                Vec::new()
            };
            save_update_config(
                &config_path,
                vec![update_account(
                    "shared",
                    &saved_url,
                    "1.0.0",
                    Some(&compute_checksum("// installed script")),
                    registry_install_source("shared", Some(&registry_url)),
                )],
                sources,
            );
            let updates = check_remote_updates_at_path(&config_path, None, false).expect("check");
            worker.join().expect("registry server worker");
            assert_eq!(
                hits.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "disabled={disabled} must not request the registry"
            );
            assert_eq!(updates.len(), 1);
            let update = &updates[0];
            assert_eq!(update.error, None, "{update:?}");
            assert!(update.available, "{update:?}");
            assert_eq!(update.new_version.as_deref(), Some("2.0.0"));
        }
    }

    #[test]
    fn update_checks_fetch_a_bound_registry_once_for_all_its_accounts() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let _ = write_upstream_manifest(&source, "shared", "2.0.0", "// updated script");
        let saved_url = source.join("provider.json").to_string_lossy().to_string();
        let registry_json = serde_json::json!({
            "schemaVersion": 1,
            "providers": [{
                "id": "shared",
                "providerUrl": "provider.json",
                "checksum": manifest_text_checksum(&source),
            }],
        })
        .to_string();
        // The registry is served from an HTTP server so the manifest URL must
        // resolve relative to it; use the source file through an absolute
        // provider URL that still resolves to the same saved path.
        let registry_json = registry_json.replace(
            "\"provider.json\"",
            &serde_json::to_string(&saved_url).expect("json url"),
        );
        let (registry_url, hits, worker) = spawn_registry_server(registry_json);
        let config_path = temp.path().join("config.json");
        save_update_config(
            &config_path,
            vec![
                update_account(
                    "shared",
                    &saved_url,
                    "1.0.0",
                    Some(&compute_checksum("// installed script")),
                    registry_install_source("shared", Some(&registry_url)),
                ),
                update_account(
                    "shared-2",
                    &saved_url,
                    "1.0.0",
                    Some(&compute_checksum("// installed script")),
                    registry_install_source("shared", Some(&registry_url)),
                ),
            ],
            vec![registry_source("a", &registry_url, None, true)],
        );
        let updates = check_remote_updates_at_path(&config_path, None, false).expect("check");
        worker.join().expect("registry server worker");
        assert_eq!(updates.len(), 2);
        assert!(updates
            .iter()
            .all(|update| update.available && update.error.is_none()));
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "one registry fetch per check, shared by all bound accounts"
        );
    }

    #[test]
    fn batch_update_check_isolates_account_failures_while_single_refresh_keeps_erroring() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("good-source");
        let _ = write_upstream_manifest(&source, "good", "2.0.0", "// updated good script");
        let good_url = source.join("provider.json").to_string_lossy().to_string();
        let missing_url = temp
            .path()
            .join("missing")
            .join("provider.json")
            .to_string_lossy()
            .to_string();
        let config_path = temp.path().join("config.json");
        save_update_config(
            &config_path,
            vec![
                update_account(
                    "bad",
                    &missing_url,
                    "1.0.0",
                    Some(&compute_checksum("// installed bad script")),
                    url_install_source("bad"),
                ),
                update_account(
                    "good",
                    &good_url,
                    "1.0.0",
                    Some(&compute_checksum("// installed good script")),
                    url_install_source("good"),
                ),
            ],
            Vec::new(),
        );

        let updates = check_remote_updates_at_path(&config_path, None, false).expect("batch check");
        assert_eq!(
            updates.len(),
            2,
            "one account failure must not drop the batch"
        );
        let failed = &updates[0];
        assert_eq!(failed.id, "bad");
        assert!(!failed.available);
        assert_eq!(failed.new_checksum, None);
        assert_eq!(
            failed.update_manifest_url.as_deref(),
            Some(missing_url.as_str()),
            "failures still carry the saved manifest URL for stale-result filtering"
        );
        assert!(failed.error.as_deref().is_some(), "{failed:?}");
        let succeeded = &updates[1];
        assert_eq!(succeeded.id, "good");
        assert!(succeeded.available, "{succeeded:?}");
        assert_eq!(succeeded.error, None);
        assert_eq!(
            succeeded.update_manifest_url.as_deref(),
            Some(good_url.as_str())
        );

        // Single-account refresh keeps the previous contract: it errors rather
        // than returning an UpdateInfo carrying `error`.
        let single_error = check_remote_updates_at_path(&config_path, Some("bad"), false)
            .expect_err("single-account failure must stay an error");
        assert!(!single_error.is_empty());
        let single_good = check_remote_updates_at_path(&config_path, Some("good"), false)
            .expect("single-account success");
        assert_eq!(single_good.len(), 1);
        assert!(single_good[0].available);

        // lastCheckedAt is persisted only for the account that succeeded.
        let reloaded = load_or_create_config(&config_path).expect("reload config");
        let ProviderConfig::Remote {
            last_checked_at: bad_checked,
            ..
        } = &reloaded.config.providers[0];
        let ProviderConfig::Remote {
            last_checked_at: good_checked,
            ..
        } = &reloaded.config.providers[1];
        assert_eq!(bad_checked, &None);
        assert!(good_checked.is_some());
    }

    #[test]
    fn apply_update_uses_the_saved_manifest_and_rejects_any_other_target() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source_a = temp.path().join("source-a");
        let source_b = temp.path().join("source-b");
        let script_a = "// v2 from source A";
        let _ = write_upstream_manifest(&source_a, "shared", "2.0.0", script_a);
        let _ = write_upstream_manifest(&source_b, "shared", "9.0.0", "// v9 from source B");
        let saved_url = source_a.join("provider.json").to_string_lossy().to_string();
        let other_url = source_b.join("provider.json").to_string_lossy().to_string();
        let registry_b = write_update_registry(
            &source_b,
            &[(
                "shared",
                "provider.json",
                Some(manifest_text_checksum(&source_b)),
            )],
        );
        let old_checksum = compute_checksum("// installed script");
        let config_path = temp.path().join("config.json");
        save_update_config(
            &config_path,
            vec![
                update_account(
                    "shared",
                    &saved_url,
                    "1.0.0",
                    Some(&old_checksum),
                    registry_install_source("shared", None),
                ),
                update_account(
                    "shared-2",
                    &saved_url,
                    "1.0.0",
                    Some(&old_checksum),
                    registry_install_source("shared", None),
                ),
            ],
            vec![registry_source("b", &registry_b, None, true)],
        );
        let before = load_or_create_config(&config_path)
            .expect("load before")
            .config;
        let provider_dir = remote_provider_dir(&config_path, "shared").expect("provider dir");

        // A target that differs from the saved manifest URL is refused before
        // any download; the registry's same-id entry for another URL cannot
        // rebind the account.
        let error = apply_remote_update_at_path(&config_path, "shared", Some(&other_url))
            .expect_err("different update target must be rejected");
        assert!(
            error.contains("does not match the saved manifest URL"),
            "{error}"
        );
        assert!(
            !provider_dir.exists(),
            "rejected update must not touch the cache"
        );
        let after_rejection = load_or_create_config(&config_path).expect("load").config;
        assert_eq!(after_rejection.providers, before.providers);

        // The old optional argument is still accepted when it repeats the saved
        // manifest URL; omitting it uses the saved URL as well.
        apply_remote_update_at_path(&config_path, "shared", Some(&saved_url))
            .expect("same saved target applies");
        apply_remote_update_at_path(&config_path, "shared-2", None)
            .expect("missing argument applies the saved manifest");

        let after = load_or_create_config(&config_path)
            .expect("load after")
            .config;
        let expected_checksum = compute_checksum(script_a);
        for (provider, instance_id) in after.providers.iter().zip(["shared", "shared-2"]) {
            let ProviderConfig::Remote {
                version,
                manifest_url,
                source_url,
                trusted_checksum,
                install_source,
                ..
            } = provider;
            assert_eq!(version.as_deref(), Some("2.0.0"), "{instance_id}");
            assert_eq!(manifest_url, &saved_url, "{instance_id}");
            assert_eq!(
                source_url,
                &source_a.join("provider.cjs").to_string_lossy().to_string(),
                "{instance_id}"
            );
            assert_eq!(
                trusted_checksum.as_deref(),
                Some(expected_checksum.as_str())
            );
            assert_eq!(
                *install_source,
                registry_install_source("shared", None),
                "{instance_id}"
            );
        }
        let cache_root = crate::provider_cache_generation::resolve_cache_root(&provider_dir)
            .expect("cache root");
        assert_eq!(
            fs::read_to_string(cache_root.join("provider.cjs")).expect("cached source"),
            script_a
        );
        assert_eq!(
            load_cached_manifest(&provider_dir)
                .expect("cached manifest")
                .version
                .as_deref(),
            Some("2.0.0")
        );

        // A stale mirror advertising a lower version with a different script
        // must neither be offered by check nor applied over the installed one.
        let _ = write_upstream_manifest(
            &source_a,
            "shared",
            "1.9.0",
            "// older script from a stale mirror",
        );
        let downgrade_check =
            check_remote_updates_at_path(&config_path, Some("shared"), false).expect("check");
        assert_eq!(downgrade_check.len(), 1);
        assert!(!downgrade_check[0].available, "{:?}", downgrade_check[0]);
        assert_eq!(downgrade_check[0].new_version.as_deref(), Some("1.9.0"));
        assert_eq!(
            downgrade_check[0].update_manifest_url.as_deref(),
            Some(saved_url.as_str())
        );
        // The check above persists lastCheckedAt; capture that state so the
        // failed apply can be compared byte-for-byte against it.
        let before_downgrade_apply = load_or_create_config(&config_path).expect("load").config;
        let error = apply_remote_update_at_path(&config_path, "shared", Some(&saved_url))
            .expect_err("version downgrade must be refused even with a different script");
        assert!(error.contains("no longer available"), "{error}");
        let after_downgrade = load_or_create_config(&config_path).expect("load").config;
        assert_eq!(after_downgrade.providers, before_downgrade_apply.providers);
        assert_eq!(
            load_cached_manifest(&provider_dir)
                .expect("cached manifest")
                .version
                .as_deref(),
            Some("2.0.0")
        );
        let _ = write_upstream_manifest(&source_a, "shared", "2.0.0", script_a);

        // Re-applying the already installed manifest is refused (no downgrade
        // or same-version rewrite), leaving config and cache untouched.
        let cached_root = crate::provider_cache_generation::resolve_cache_root(&provider_dir)
            .expect("cache root before reapply");
        let cached_manifest =
            fs::read(cached_root.join("provider.json")).expect("cached manifest before reapply");
        let before_reapply = load_or_create_config(&config_path).expect("load").config;
        let error = apply_remote_update_at_path(&config_path, "shared", Some(&saved_url))
            .expect_err("already applied update must be refused");
        assert!(error.contains("no longer available"), "{error}");
        let after_reapply = load_or_create_config(&config_path).expect("load").config;
        assert_eq!(after_reapply.providers, before_reapply.providers);
        assert_eq!(
            fs::read(cached_root.join("provider.json")).expect("cached manifest after reapply"),
            cached_manifest
        );
    }

    #[test]
    fn check_and_apply_use_the_same_cached_version_for_legacy_accounts() {
        let temp = tempfile::tempdir().unwrap();
        let upstream = temp.path().join("upstream");
        let path = temp.path().join("config.json");
        let url = upstream.join("provider.json").to_string_lossy().to_string();
        let script = "// unchanged";
        write_upstream_manifest(&upstream, "shared", "2.0.0", script);
        save_update_config(
            &path,
            vec![update_account("shared", &url, "1.0.0", None, None)],
            vec![],
        );
        apply_remote_update_at_path(&path, "shared", Some(&url)).unwrap();
        crate::config::update_config_at_path(&path, |config| {
            let ProviderConfig::Remote { version, .. } = &mut config.providers[0];
            *version = None;
            Ok(())
        })
        .unwrap();

        write_upstream_manifest(&upstream, "shared", "1.9.0", "// stale mirror");
        assert!(apply_remote_update_at_path(&path, "shared", Some(&url)).is_err());
        write_upstream_manifest(&upstream, "shared", "2.1.0", script);
        let check = check_remote_updates_at_path(&path, Some("shared"), false).unwrap();
        assert_eq!(check[0].current_version.as_deref(), Some("2.0.0"));
        assert!(check[0].available);
        apply_remote_update_at_path(&path, "shared", Some(&url)).unwrap();
        let check = check_remote_updates_at_path(&path, Some("shared"), true).unwrap();
        assert_eq!(check[0].current_version.as_deref(), Some("2.1.0"));
        assert!(!check[0].available);

        let mut manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&url).unwrap()).unwrap();
        manifest["checksums"]["source"] = serde_json::Value::Null;
        fs::write(&url, manifest.to_string()).unwrap();
        let check = check_remote_updates_at_path(&path, None, false).unwrap();
        assert!(
            check[0].error.is_some(),
            "unverifiable updates cannot be reported as current"
        );
    }

    #[test]
    fn apply_update_verifies_manifest_id_script_checksum_and_registry_manifest_checksum() {
        let temp = tempfile::tempdir().expect("temp dir");
        let old_checksum = compute_checksum("// installed script");

        // 1) The saved manifest now serves a different Provider id.
        let wrong_id_dir = temp.path().join("wrong-id");
        let _ = write_upstream_manifest(&wrong_id_dir, "other", "2.0.0", "// other script");
        let wrong_id_url = wrong_id_dir
            .join("provider.json")
            .to_string_lossy()
            .to_string();
        let config_path = temp.path().join("wrong-id-config.json");
        save_update_config(
            &config_path,
            vec![update_account(
                "shared",
                &wrong_id_url,
                "1.0.0",
                Some(&old_checksum),
                url_install_source("shared"),
            )],
            Vec::new(),
        );
        let before = load_or_create_config(&config_path).expect("load").config;
        let error = apply_remote_update_at_path(&config_path, "shared", None)
            .expect_err("manifest id mismatch must be rejected");
        assert!(
            error.contains("does not match installed Provider id"),
            "{error}"
        );
        assert_eq!(
            load_or_create_config(&config_path)
                .expect("load")
                .config
                .providers,
            before.providers
        );
        assert!(!remote_provider_dir(&config_path, "shared")
            .expect("dir")
            .exists());

        // 2) The manifest text passes the registry checksum, but the downloaded
        // script does not match the manifest's own `checksums.source`.
        let script_dir = temp.path().join("bad-script");
        fs::create_dir_all(&script_dir).expect("create script dir");
        fs::write(script_dir.join("provider.cjs"), "// tampered script").expect("write script");
        let declared_script_checksum = compute_checksum("// declared script");
        let manifest = serde_json::json!({
            "schemaVersion": 1,
            "id": "shared",
            "displayName": "shared",
            "version": "2.0.0",
            "runtime": "node",
            "entry": "provider.cjs",
            "requiredEnvVars": [],
            "output": "provider-snapshot-v1",
            "checksums": { "source": declared_script_checksum },
        });
        let manifest_text = serde_json::to_string_pretty(&manifest).expect("manifest json");
        fs::write(script_dir.join("provider.json"), &manifest_text).expect("write manifest");
        let script_url = script_dir
            .join("provider.json")
            .to_string_lossy()
            .to_string();
        let registry = write_update_registry(
            &script_dir,
            &[(
                "shared",
                "provider.json",
                Some(compute_checksum(&manifest_text)),
            )],
        );
        let config_path = temp.path().join("bad-script-config.json");
        save_update_config(
            &config_path,
            vec![update_account(
                "shared",
                &script_url,
                "1.0.0",
                Some(&old_checksum),
                registry_install_source("shared", Some(&registry)),
            )],
            vec![registry_source("a", &registry, None, true)],
        );
        let before = load_or_create_config(&config_path).expect("load").config;
        let error = apply_remote_update_at_path(&config_path, "shared", None)
            .expect_err("script checksum mismatch must be rejected");
        assert!(error.contains("Checksum mismatch"), "{error}");
        assert!(!error.contains("registry manifest checksum"), "{error}");
        assert_eq!(
            load_or_create_config(&config_path)
                .expect("load")
                .config
                .providers,
            before.providers
        );
        assert!(!remote_provider_dir(&config_path, "shared")
            .expect("dir")
            .exists());

        // 3) The manifest and script are individually consistent, but the
        // registry's checksum of the manifest text does not match: apply must
        // refuse instead of accepting the unverified manifest.
        let valid_dir = temp.path().join("valid-script");
        let _ = write_upstream_manifest(&valid_dir, "shared", "2.0.0", "// valid new script");
        let valid_url = valid_dir
            .join("provider.json")
            .to_string_lossy()
            .to_string();
        let stale_registry = write_update_registry(
            &valid_dir,
            &[(
                "shared",
                "provider.json",
                Some(compute_checksum("stale manifest text")),
            )],
        );
        let config_path = temp.path().join("stale-registry-config.json");
        save_update_config(
            &config_path,
            vec![update_account(
                "shared",
                &valid_url,
                "1.0.0",
                Some(&old_checksum),
                registry_install_source("shared", Some(&stale_registry)),
            )],
            vec![registry_source("a", &stale_registry, None, true)],
        );
        let before = load_or_create_config(&config_path).expect("load").config;
        let error = apply_remote_update_at_path(&config_path, "shared", None)
            .expect_err("registry manifest checksum mismatch must be rejected");
        assert!(
            error.contains("registry manifest checksum mismatch"),
            "{error}"
        );
        assert_eq!(
            load_or_create_config(&config_path)
                .expect("load")
                .config
                .providers,
            before.providers
        );
        assert!(!remote_provider_dir(&config_path, "shared")
            .expect("dir")
            .exists());
    }

    fn remote_provider(id: &str, name: &str, manifest_url: &str) -> ProviderConfig {
        ProviderConfig::Remote {
            id: id.to_string(),
            name: name.to_string(),
            enabled: true,
            version: Some("1.0.0".to_string()),
            manifest_url: manifest_url.to_string(),
            source_url: manifest_url.replace("provider.json", "provider.cjs"),
            provider_dir: None,
            runtime: "node".to_string(),
            resolved_runtime: None,
            proxy_url: None,
            auto_update: true,
            update_interval_seconds: 3600,
            timeout_seconds: DEFAULT_REMOTE_PROVIDER_TIMEOUT_SECONDS,
            trusted_checksum: None,
            installed_at: None,
            updated_at: None,
            last_checked_at: None,
            window_label_overrides: HashMap::new(),
            visible_window_ids: Vec::new(),
            show_in_tray: true,
            notifications_enabled: true,
            show_in_screenshot: true,
            env_vars: HashMap::new(),
            setup_state: crate::config::ProviderSetupState::Ready,
            setup_last_tested_at: None,
            install_source: None,
        }
    }

    fn manifest_with_windows(version: &str, windows: &[(&str, &str)]) -> ProviderManifest {
        let labels = windows
            .iter()
            .map(|(id, label)| (id.to_string(), label.to_string()))
            .collect::<HashMap<_, _>>();
        let visible_window_ids = windows
            .iter()
            .map(|(id, _)| id.to_string())
            .collect::<Vec<_>>();
        ProviderManifest {
            schema_version: 2,
            id: "kimi-coding".to_string(),
            display_name: "Kimi Coding Usage".to_string(),
            version: Some(version.to_string()),
            description: None,
            min_app_version: Some("1.1.0".to_string()),
            runtime: "builtin-js".to_string(),
            entry: "provider.js".to_string(),
            required_env_vars: Vec::new(),
            output: "provider-snapshot-v1".to_string(),
            permissions: Vec::new(),
            default_config: crate::remote_provider::ManifestDefaultConfig {
                window_label_overrides: labels,
                visible_window_ids,
                ..Default::default()
            },
            parameters: Vec::new(),
            auth: None,
            checksums: Default::default(),
        }
    }

    #[test]
    fn provider_update_adds_new_manifest_windows_without_resetting_account_choices() {
        let previous =
            manifest_with_windows("1.2.1", &[("300-minute", "5小时限"), ("usage", "周限")]);
        let next = manifest_with_windows(
            "1.3.0",
            &[
                ("300-minute", "5小时限"),
                ("monthly", "月额度"),
                ("usage", "周限"),
            ],
        );
        let mut provider =
            remote_provider("kimi-coding", "Kimi", "https://example.com/provider.json");
        let ProviderConfig::Remote {
            visible_window_ids,
            window_label_overrides,
            ..
        } = &mut provider;
        visible_window_ids.extend(["300-minute".to_string(), "usage".to_string()]);
        window_label_overrides.insert("usage".to_string(), "我的周限".to_string());

        apply_manifest_window_defaults(&mut provider, Some(&previous), &next);

        let ProviderConfig::Remote {
            visible_window_ids,
            window_label_overrides,
            ..
        } = provider;
        assert_eq!(visible_window_ids, vec!["300-minute", "usage", "monthly"]);
        assert_eq!(
            window_label_overrides.get("usage"),
            Some(&"我的周限".to_string())
        );
        assert_eq!(
            window_label_overrides.get("monthly"),
            Some(&"月额度".to_string())
        );
    }

    #[test]
    fn provider_update_does_not_restore_a_previously_hidden_window() {
        let previous =
            manifest_with_windows("1.2.1", &[("300-minute", "5小时限"), ("usage", "周限")]);
        let next = manifest_with_windows(
            "1.3.0",
            &[
                ("300-minute", "5小时限"),
                ("monthly", "月额度"),
                ("usage", "周限"),
            ],
        );
        let mut provider =
            remote_provider("kimi-coding", "Kimi", "https://example.com/provider.json");
        let ProviderConfig::Remote {
            visible_window_ids, ..
        } = &mut provider;
        visible_window_ids.push("300-minute".to_string());

        apply_manifest_window_defaults(&mut provider, Some(&previous), &next);

        let ProviderConfig::Remote {
            visible_window_ids, ..
        } = provider;
        assert_eq!(visible_window_ids, vec!["300-minute", "monthly"]);
    }

    #[test]
    fn provider_update_preserves_show_all_accounts() {
        let previous =
            manifest_with_windows("1.2.1", &[("300-minute", "5小时限"), ("usage", "周限")]);
        let next = manifest_with_windows(
            "1.3.0",
            &[
                ("300-minute", "5小时限"),
                ("monthly", "月额度"),
                ("usage", "周限"),
            ],
        );
        let mut provider =
            remote_provider("kimi-coding", "Kimi", "https://example.com/provider.json");

        apply_manifest_window_defaults(&mut provider, Some(&previous), &next);

        let ProviderConfig::Remote {
            visible_window_ids, ..
        } = provider;
        assert!(visible_window_ids.is_empty());
    }

    #[test]
    fn provider_instances_get_unique_ids_and_names() {
        let mut config = crate::config::default_config();
        config.providers = vec![
            remote_provider(
                "kimi-coding",
                "Kimi Coding",
                "https://example.com/kimi/provider.json",
            ),
            remote_provider(
                "kimi-coding-2",
                "Kimi Coding 2",
                "https://example.com/kimi/provider.json",
            ),
        ];

        assert_eq!(
            unique_provider_id(&config, "kimi-coding"),
            ("kimi-coding-3".to_string(), 3)
        );
        assert_eq!(
            unique_provider_name(&config, "Kimi Coding", 3),
            "Kimi Coding 3"
        );
        assert_eq!(
            installed_provider_instance_count(
                &config,
                "kimi-coding",
                "https://example.com/kimi/provider.json",
            ),
            2
        );
    }

    #[test]
    fn installed_provider_matching_requires_the_same_manifest_url() {
        let mut config = crate::config::default_config();
        config.providers = vec![
            remote_provider(
                "kimi-coding",
                "Kimi Coding",
                "https://mirror.example.com/kimi/provider.json",
            ),
            remote_provider(
                "team-kimi",
                "Team Kimi",
                "https://example.com/kimi/provider.json",
            ),
        ];

        assert_eq!(
            installed_provider_instance_count(
                &config,
                "kimi-coding",
                "https://example.com/kimi/provider.json",
            ),
            1
        );
        // The first account shares the manifest id but not the manifest address;
        // it is a separate instance and must not be counted or skipped.
        assert_eq!(
            installed_provider_instance_count(
                &config,
                "kimi-coding",
                "https://mirror.example.com/kimi/provider.json",
            ),
            1
        );
    }

    #[test]
    fn provider_install_applies_the_manifest_notification_default() {
        let temp = tempfile::tempdir().expect("temp dir");
        let upstream = temp.path().join("upstream");
        fs::create_dir_all(&upstream).expect("create upstream dir");
        let source = "function main() { return { status: 'ok', windows: [] }; }";
        fs::write(upstream.join("provider.js"), source).expect("write source");
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "id": "time-flies",
            "displayName": "光阴似箭",
            "version": "1.2.1",
            "minAppVersion": "1.0.0",
            "runtime": "builtin-js",
            "entry": "provider.js",
            "requiredEnvVars": [],
            "output": "provider-snapshot-v1",
            "permissions": [],
            "defaultConfig": {
                "name": "光阴似箭",
                "notificationsEnabled": false,
                "showInScreenshot": false
            },
            "checksums": { "source": compute_checksum(source) }
        });
        let manifest: ProviderManifest = serde_json::from_value(manifest).expect("parse manifest");

        let config_path = temp.path().join("config.json");
        let loaded = load_or_create_config(&config_path).expect("load config");
        let log = LogSink::from_config_path(&config_path, &loaded.config);
        let installed = install_remote_provider_from_manifest(
            &config_path,
            &upstream.join("provider.json").to_string_lossy(),
            None,
            false,
            manifest,
            &log,
        )
        .expect("install");

        // The manifest default seeds the flags; a manifest without them installs
        // the participating defaults (checked by the unwraps in the install path).
        let ProviderConfig::Remote {
            notifications_enabled,
            show_in_screenshot,
            ..
        } = &installed;
        assert!(!notifications_enabled);
        assert!(!show_in_screenshot);
    }

    #[test]
    fn cached_provider_dir_resolves_beside_the_active_config() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");
        let mut provider = remote_provider("kimi", "Kimi", "https://example.com/provider.json");
        let alien_dir = temp
            .path()
            .join("alien-install")
            .join("providers")
            .join("remote")
            .join("kimi");
        let ProviderConfig::Remote { provider_dir, .. } = &mut provider;
        *provider_dir = Some(alien_dir.clone());

        let resolved = cached_provider_dir(&config_path, &provider).expect("resolve cache dir");

        assert_eq!(
            resolved,
            remote_provider_dir(&config_path, "kimi").expect("canonical cache dir")
        );
        assert_ne!(resolved, alien_dir);
    }

    fn write_upstream_manifest(dir: &Path, id: &str, version: &str, source: &str) -> String {
        fs::create_dir_all(dir).expect("create upstream dir");
        fs::write(dir.join("provider.cjs"), source).expect("write source");
        let manifest = serde_json::json!({
            "schemaVersion": 1,
            "id": id,
            "displayName": id,
            "version": version,
            "runtime": "node",
            "entry": "provider.cjs",
            "requiredEnvVars": [],
            "output": "provider-snapshot-v1",
            "checksums": { "source": compute_checksum(source) }
        });
        let manifest_path = dir.join("provider.json");
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).expect("manifest json"),
        )
        .expect("write manifest");
        manifest_path.to_string_lossy().to_string()
    }

    struct TestCatalogUpstream {
        registry_url: String,
        provider_url: String,
        manifest_checksum: String,
    }

    fn write_builtin_catalog(dir: &Path, version: &str, source: &str) -> TestCatalogUpstream {
        fs::create_dir_all(dir).expect("create catalog dir");
        fs::write(dir.join("provider.js"), source).expect("write catalog source");
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "id": "cached",
            "displayName": "Cached Provider",
            "version": version,
            "minAppVersion": "1.0.0",
            "runtime": "builtin-js",
            "entry": "provider.js",
            "requiredEnvVars": [],
            "output": "provider-snapshot-v1",
            "permissions": [],
            "checksums": { "source": compute_checksum(source) }
        });
        let manifest_text = serde_json::to_string_pretty(&manifest).expect("manifest json");
        let provider_path = dir.join("provider.json");
        fs::write(&provider_path, &manifest_text).expect("write catalog manifest");
        let manifest_checksum = compute_checksum(&manifest_text);
        let registry = serde_json::json!({
            "schemaVersion": 1,
            "providers": [{
                "id": "cached",
                "providerUrl": "provider.json",
                "checksum": manifest_checksum
            }]
        });
        let registry_path = dir.join("registry.json");
        fs::write(
            &registry_path,
            serde_json::to_string_pretty(&registry).expect("registry json"),
        )
        .expect("write registry");
        TestCatalogUpstream {
            registry_url: registry_path.to_string_lossy().to_string(),
            provider_url: provider_path.to_string_lossy().to_string(),
            manifest_checksum,
        }
    }

    #[test]
    fn migration_only_commits_confirmed_accounts_and_manifest_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let config_path = temp.path().join("config.json");
        let old = write_builtin_catalog(&temp.path().join("old"), "1.0.0", "// original");
        let new = write_builtin_catalog(&temp.path().join("new"), "2.0.0", "// replacement");
        for _ in 0..2 {
            install_remote_provider_manifest_inner(
                &config_path,
                &old.provider_url,
                Some(&old.manifest_checksum),
                None,
                false,
                None,
                None,
            )
            .unwrap();
        }
        let target = || RegistryMigrationTarget {
            id: "cached-2".into(),
            from_manifest_url: old.provider_url.clone(),
            manifest_url: new.provider_url.clone(),
            checksum: new.manifest_checksum.clone(),
        };
        let migrate = |targets| {
            migrate_selected_providers(config_path.clone(), new.registry_url.clone(), None, targets)
        };
        assert!(migrate(vec![target()]).is_err(), "unconfigured registry");
        crate::config::update_config_at_path(&config_path, |config| {
            config.remote_provider_registry.sources =
                vec![crate::config::RemoteProviderRegistrySource {
                    id: "other".into(),
                    name: "Other".into(),
                    url: new.registry_url.clone(),
                    provider_proxy_url: None,
                    auto_update: false,
                    enabled: true,
                }];
            Ok(())
        })
        .unwrap();
        assert!(migrate(Vec::new()).is_err());
        assert!(migrate(vec![target(), target()]).is_err());
        let mut stale = target();
        stale.checksum = old.manifest_checksum.clone();
        assert_eq!(migrate(vec![stale]).unwrap().failed.len(), 1);
        let mut wrong_address = target();
        wrong_address.manifest_url = old.provider_url.clone();
        assert_eq!(migrate(vec![wrong_address]).unwrap().skipped, ["cached-2"]);
        let read_config = || load_or_create_config(&config_path).unwrap().config;
        let before = read_config();
        assert_eq!(
            provider_manifest_url(&before.providers[1]),
            old.provider_url
        );
        let result = migrate(vec![target()]).unwrap();
        assert_eq!(result.migrated, ["cached-2"]);
        let after = read_config();
        assert_eq!(after.providers[0], before.providers[0]);
        let ProviderConfig::Remote {
            install_source,
            manifest_url,
            version,
            ..
        } = &after.providers[1];
        assert_eq!(manifest_url, &new.provider_url);
        assert_eq!(version.as_deref(), Some("2.0.0"));
        let origin = install_source.as_ref().unwrap();
        assert_eq!(origin.registry_id.as_deref(), Some("other"));
        assert_eq!(origin.manifest_id, "cached");
        assert_eq!(migrate(vec![target()]).unwrap().skipped, ["cached-2"]);
    }

    #[test]
    fn catalog_cache_supports_offline_preview_and_repeated_install() {
        let temp = tempfile::tempdir().expect("temp dir");
        let upstream_dir = temp.path().join("upstream");
        let source = "function main() { return { status: 'ok', windows: [] }; } // v1";
        let upstream = write_builtin_catalog(&upstream_dir, "1.0.0", source);
        let config_path = temp.path().join("config.json");

        let initial = preview_remote_provider_registry_inner(
            &config_path,
            &upstream.registry_url,
            None,
            false,
        )
        .expect("initial catalog preview");
        assert!(!initial.from_cache);
        assert_eq!(initial.entries[0].version.as_deref(), Some("1.0.0"));
        assert!(
            remote_provider_catalog_cache_path(&config_path, &upstream.registry_url)
                .expect("catalog cache path")
                .is_file()
        );

        fs::remove_dir_all(&upstream_dir).expect("remove upstream");
        let cached = preview_remote_provider_registry_inner(
            &config_path,
            &upstream.registry_url,
            None,
            false,
        )
        .expect("offline cached preview");
        assert!(cached.from_cache);
        assert!(cached.refresh_error.is_none());
        assert_eq!(cached.entries[0].installed_count, 0);

        let stale_snapshot_error = install_remote_provider_manifest_inner(
            &config_path,
            &upstream.provider_url,
            Some(&upstream.manifest_checksum),
            None,
            true,
            Some(&upstream.registry_url),
            Some("stale-snapshot"),
        )
        .expect_err("reject a different catalog snapshot");
        assert!(stale_snapshot_error.contains("Network error"));

        for expected_id in ["cached", "cached-2"] {
            let installed = install_remote_provider_manifest_inner(
                &config_path,
                &upstream.provider_url,
                Some(&upstream.manifest_checksum),
                None,
                true,
                Some(&upstream.registry_url),
                cached.cached_at.as_deref(),
            )
            .expect("offline cached install");
            assert_eq!(provider_id(&installed), expected_id);
            let provider_dir =
                remote_provider_dir(&config_path, expected_id).expect("provider dir");
            let cache_root = crate::provider_cache_generation::resolve_cache_root(&provider_dir)
                .expect("resolve cache root");
            assert_eq!(
                fs::read_to_string(cache_root.join("provider.js")).expect("cached source"),
                source
            );
        }

        let after_install = preview_remote_provider_registry_inner(
            &config_path,
            &upstream.registry_url,
            None,
            false,
        )
        .expect("cached preview after install");
        assert!(after_install.entries[0].installed);
        assert_eq!(after_install.entries[0].installed_count, 2);
    }

    #[test]
    fn catalog_manual_refresh_replaces_cache_and_failure_preserves_it() {
        let temp = tempfile::tempdir().expect("temp dir");
        let upstream_dir = temp.path().join("upstream");
        let upstream = write_builtin_catalog(&upstream_dir, "1.0.0", "// v1");
        let config_path = temp.path().join("config.json");
        preview_remote_provider_registry_inner(&config_path, &upstream.registry_url, None, false)
            .expect("initial catalog preview");

        let upstream = write_builtin_catalog(&upstream_dir, "2.0.0", "// v2");
        let automatic = preview_remote_provider_registry_inner(
            &config_path,
            &upstream.registry_url,
            None,
            false,
        )
        .expect("cache-first preview");
        assert_eq!(automatic.entries[0].version.as_deref(), Some("1.0.0"));

        let refreshed = preview_remote_provider_registry_inner(
            &config_path,
            &upstream.registry_url,
            None,
            true,
        )
        .expect("forced catalog refresh");
        assert!(!refreshed.from_cache);
        assert_eq!(refreshed.entries[0].version.as_deref(), Some("2.0.0"));

        fs::remove_dir_all(&upstream_dir).expect("remove upstream");
        let fallback = preview_remote_provider_registry_inner(
            &config_path,
            &upstream.registry_url,
            None,
            true,
        )
        .expect("cached refresh fallback");
        assert!(fallback.from_cache);
        assert!(fallback.refresh_error.is_some());
        assert_eq!(fallback.entries[0].version.as_deref(), Some("2.0.0"));
    }

    #[test]
    fn corrupted_catalog_cache_is_not_used_for_offline_install() {
        let temp = tempfile::tempdir().expect("temp dir");
        let upstream_dir = temp.path().join("upstream");
        let upstream = write_builtin_catalog(&upstream_dir, "1.0.0", "// trusted");
        let config_path = temp.path().join("config.json");
        let initial = preview_remote_provider_registry_inner(
            &config_path,
            &upstream.registry_url,
            None,
            false,
        )
        .expect("initial catalog preview");

        let cache_path = remote_provider_catalog_cache_path(&config_path, &upstream.registry_url)
            .expect("catalog cache path");
        let mut cache: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&cache_path).expect("read catalog cache"))
                .expect("parse catalog cache");
        cache["entries"][0]["source"] = serde_json::json!("// tampered");
        fs::write(
            &cache_path,
            serde_json::to_string_pretty(&cache).expect("cache json"),
        )
        .expect("tamper catalog cache");
        let validation_error =
            load_remote_provider_catalog_cache(&config_path, &upstream.registry_url)
                .expect_err("reject tampered cache");
        assert!(validation_error.contains("Checksum mismatch"));

        fs::remove_dir_all(&upstream_dir).expect("remove upstream");
        let install_error = install_remote_provider_manifest_inner(
            &config_path,
            &upstream.provider_url,
            Some(&upstream.manifest_checksum),
            None,
            true,
            Some(&upstream.registry_url),
            initial.cached_at.as_deref(),
        )
        .expect_err("do not install tampered cache");
        assert!(install_error.contains("Network error"));
        let loaded = load_or_create_config(&config_path).expect("reload config");
        assert!(loaded.config.providers.is_empty());
    }

    fn provider_with_trusted_checksum(
        manifest_url: &str,
        version: &str,
        trusted_checksum: &str,
    ) -> ProviderConfig {
        let mut provider = remote_provider("kimi", "Kimi", manifest_url);
        let ProviderConfig::Remote {
            version: provider_version,
            trusted_checksum: checksum,
            ..
        } = &mut provider;
        *provider_version = Some(version.to_string());
        *checksum = Some(trusted_checksum.to_string());
        provider
    }

    #[test]
    fn ensure_remote_provider_cache_redownloads_missing_cache() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = "// provider source";
        let manifest_url =
            write_upstream_manifest(&temp.path().join("upstream"), "kimi", "1.2.0", source);

        let config_path = temp.path().join("config.json");
        let mut config = crate::config::default_config();
        config.providers = vec![provider_with_trusted_checksum(
            &manifest_url,
            "1.1.0",
            &compute_checksum(source),
        )];
        save_config_to_path(&config_path, &config).expect("save config");

        let healed = ensure_remote_provider_cache(&config_path, &config.providers[0], None, None)
            .expect("heal cache");
        assert!(healed);

        let provider_dir = remote_provider_dir(&config_path, "kimi").expect("cache dir");
        let cache_root = crate::provider_cache_generation::resolve_cache_root(&provider_dir)
            .expect("cache root");
        assert!(cache_root.join("provider.json").is_file());
        assert_eq!(
            fs::read_to_string(cache_root.join("provider.cjs")).expect("read source"),
            source
        );
        assert!(cache_root.join(".meta.json").is_file());

        let reloaded = load_or_create_config(&config_path).expect("reload config");
        let ProviderConfig::Remote {
            version,
            trusted_checksum,
            provider_dir: stored_dir,
            ..
        } = &reloaded.config.providers[0];
        assert_eq!(version.as_deref(), Some("1.2.0"));
        assert_eq!(
            trusted_checksum.as_deref(),
            Some(compute_checksum(source).as_str())
        );
        assert_eq!(stored_dir.as_ref(), Some(&provider_dir));

        // A healthy cache is left alone on later refreshes.
        assert!(!ensure_remote_provider_cache(
            &config_path,
            &reloaded.config.providers[0],
            None,
            None
        )
        .expect("second check"));
    }

    #[test]
    fn commit_cache_files_restores_the_provider_entry_when_activation_fails() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");
        let old_checksum = compute_checksum("// v1");
        let mut config = crate::config::default_config();
        config.providers = vec![provider_with_trusted_checksum(
            "https://example.com/provider.json",
            "1.0.0",
            &old_checksum,
        )];
        save_config_to_path(&config_path, &config).expect("save config");

        let provider_dir = remote_provider_dir(&config_path, "kimi").expect("provider dir");
        let manifest = crate::remote_provider::parse_manifest(&format!(
            r#"{{"schemaVersion":1,"id":"kimi","displayName":"Kimi","version":"2.0.0","runtime":"node","entry":"provider.cjs","requiredEnvVars":[],"output":"provider-snapshot-v1","checksums":{{"source":"{}"}}}}"#,
            compute_checksum("// v2")
        ))
        .expect("manifest");
        let files = crate::remote_provider::build_cache_files(
            &provider_dir,
            "https://example.com/provider.json",
            &manifest,
            "// v2",
            None,
        )
        .expect("cache files");

        crate::provider_cache_generation::set_pointer_write_failure(true);
        let error = commit_cache_files(&config_path, &provider_dir, "kimi", &files, |config| {
            let ProviderConfig::Remote {
                version,
                trusted_checksum,
                ..
            } = find_provider_config_mut(config, "kimi")
                .ok_or_else(|| "provider not found".to_string())?;
            *version = Some("2.0.0".to_string());
            *trusted_checksum = Some(compute_checksum("// v2"));
            Ok("test-fingerprint".to_string())
        })
        .expect_err("activation must fail");
        crate::provider_cache_generation::set_pointer_write_failure(false);

        assert!(error.contains("cache activation failed"), "{error}");

        let reloaded = load_or_create_config(&config_path).expect("reload config");
        let ProviderConfig::Remote {
            version,
            trusted_checksum,
            ..
        } = &reloaded.config.providers[0];
        assert_eq!(version.as_deref(), Some("1.0.0"));
        assert_eq!(trusted_checksum.as_deref(), Some(old_checksum.as_str()));
        assert!(
            crate::provider_cache_generation::list_generations(&provider_dir)
                .expect("generations")
                .is_empty(),
            "failed activation must discard the prepared generation"
        );
    }

    #[test]
    fn cache_repair_rejects_changed_script_with_or_without_a_cached_manifest() {
        let temp = tempfile::tempdir().expect("temp dir");
        let manifest_url = write_upstream_manifest(
            &temp.path().join("upstream"),
            "kimi",
            "1.2.0",
            "// changed upstream source",
        );

        let config_path = temp.path().join("config.json");
        let mut config = crate::config::default_config();
        config.providers = vec![provider_with_trusted_checksum(
            &manifest_url,
            "1.1.0",
            &compute_checksum("// trusted source"),
        )];
        save_config_to_path(&config_path, &config).expect("save config");

        let error = ensure_remote_provider_cache(&config_path, &config.providers[0], None, None)
            .expect_err("refuse heal");
        assert!(error.contains("upstream Provider source changed"));
        let dir = remote_provider_dir(&config_path, "kimi").unwrap();
        assert!(!dir.exists());
        fs::create_dir_all(&dir).unwrap();
        fs::copy(&manifest_url, dir.join("provider.json")).unwrap();
        let error = ensure_remote_provider_cache(&config_path, &config.providers[0], None, None)
            .expect_err("a known manifest id cannot authorize a different script");
        assert!(error.contains("upstream Provider source changed"));
        assert!(!dir.join("provider.cjs").exists());
    }

    #[test]
    fn stale_cache_repair_cannot_undo_a_source_change() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        let original =
            write_upstream_manifest(&temp.path().join("old"), "kimi", "1.0.0", "// original");
        let previous =
            provider_with_trusted_checksum(&original, "1.0.0", &compute_checksum("// original"));
        let ProviderConfig::Remote { id, .. } = &previous;
        let mut config = crate::config::default_config();
        config.providers.push(previous.clone());
        let ProviderConfig::Remote { manifest_url, .. } = &mut config.providers[0];
        *manifest_url = "https://new.example/provider.json".into();
        save_config_to_path(&path, &config).unwrap();
        let error = ensure_remote_provider_cache(&path, &previous, None, None).unwrap_err();
        assert!(error.contains("changed during cache repair"), "{error}");
        assert_eq!(
            load_or_create_config(&path).unwrap().config.providers,
            config.providers
        );
        assert!(!remote_provider_cache_is_healthy(
            &remote_provider_dir(&path, id).unwrap()
        ));
    }

    #[test]
    fn ensure_remote_provider_cache_rejects_manifest_id_changes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");
        let source = "// provider source";
        let manifest = parse_manifest(
            &serde_json::json!({
                "schemaVersion": 1,
                "id": "kimi",
                "displayName": "Kimi",
                "version": "1.1.0",
                "runtime": "node",
                "entry": "provider.cjs",
                "requiredEnvVars": [],
                "output": "provider-snapshot-v1",
                "checksums": { "source": compute_checksum(source) }
            })
            .to_string(),
        )
        .expect("parse manifest");
        let provider_dir = remote_provider_dir(&config_path, "kimi").expect("cache dir");
        crate::remote_provider::cache_remote_provider(
            provider_dir.parent().expect("cache parent"),
            "kimi",
            "https://example.com/provider.json",
            &manifest,
            source,
            None,
        )
        .expect("cache provider");
        // Corrupt the cache (source file missing) so a heal is attempted
        // while the cached manifest still identifies the Provider.
        fs::remove_file(provider_dir.join("provider.cjs")).expect("remove cached source");

        let manifest_url =
            write_upstream_manifest(&temp.path().join("upstream"), "other", "1.2.0", source);
        let mut config = crate::config::default_config();
        config.providers = vec![provider_with_trusted_checksum(
            &manifest_url,
            "1.1.0",
            &compute_checksum(source),
        )];
        save_config_to_path(&config_path, &config).expect("save config");

        let error = ensure_remote_provider_cache(&config_path, &config.providers[0], None, None)
            .expect_err("refuse heal");
        assert!(error.contains("no longer matches the cached Provider id"));
        // The existing cache is untouched by the failed heal.
        assert!(provider_dir.join("provider.json").is_file());
    }
}

#[cfg(test)]
#[path = "provider_origin_install_tests.rs"]
mod provider_origin_install_tests;
