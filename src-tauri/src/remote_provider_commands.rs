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
        RemoteProviderRegistrySettings, DEFAULT_REMOTE_PROVIDER_TIMEOUT_SECONDS,
    },
    logger::{LogLevel, LogSink},
    proxy::ProxyConfig,
    remote_provider::{
        check_update, compute_checksum, fetch_manifest, fetch_manifest_text,
        fetch_provider_registry, fetch_source, is_builtin_js_runtime, load_cached_manifest,
        load_remote_provider_catalog_cache, parse_manifest, remote_provider_catalog_cache_path,
        resolve_provider_url, resolve_runtime, resolve_source_url,
        save_remote_provider_catalog_cache, source_file_name, validate_cached_catalog_entry,
        validate_runtime_executable, verify_checksum, CachedRemoteProviderCatalog,
        CachedRemoteProviderCatalogEntry, ProviderManifest, UpdateInfo,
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
        let (fingerprint, previous) = match crate::config::update_config_at_path(config_path, |config| {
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
                let _ =
                    crate::provider_cache_generation::discard_generation(provider_dir, &prepared);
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
            .map(|manifest| manifest.id);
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
            (_, Some(_)) => {
                // The cached manifest identified the Provider, so accepting
                // newer upstream source is an in-place update of the same
                // Provider from the configured source.
            }
            (Some(_), None) => {
                return Err(
                    "the upstream Provider source changed since install; use check for updates and apply the update manually"
                        .to_string(),
                );
            }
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
                source_url: config_source_url,
                version,
                runtime,
                resolved_runtime: config_resolved_runtime,
                updated_at,
                ..
            } = find_provider_config_mut(config, &id)
                .ok_or_else(|| "provider not found".to_string())?;
            *config_manifest_url = manifest_url.clone();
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

fn provider_matches_manifest(
    provider: &ProviderConfig,
    manifest_id: &str,
    manifest_url: &str,
) -> bool {
    provider_id(provider) == manifest_id || provider_manifest_url(provider) == manifest_url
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

#[derive(Debug, Clone)]
struct RegistryUpdateCandidate {
    manifest_url: String,
    proxy_url: Option<String>,
    manifest_checksum: Option<String>,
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

fn load_registry_update_candidates(
    settings: &RemoteProviderRegistrySettings,
    global_proxy: Option<&ProxyConfig>,
    log: &LogSink,
) -> Result<HashMap<String, RegistryUpdateCandidate>, String> {
    let mut candidates = HashMap::new();
    for source in configured_registry_update_sources(settings) {
        log_remote(
            log,
            LogLevel::Info,
            &format!(
                "provider update source fetch started registryUrl={}",
                source.url
            ),
        );
        let registry = fetch_provider_registry(
            &source.url,
            source.proxy_url.as_deref(),
            global_proxy,
            FETCH_TIMEOUT,
        )
        .map_err(|error| {
            format!(
                "failed to load Provider update source '{}': {error}",
                source.url
            )
        })?;
        log_remote(
            log,
            LogLevel::Info,
            &format!(
                "provider update source fetched registryUrl={} providers={}",
                source.url,
                registry.providers.len()
            ),
        );
        for entry in registry.providers {
            candidates
                .entry(entry.id)
                .or_insert_with(|| RegistryUpdateCandidate {
                    manifest_url: resolve_provider_url(&source.url, &entry.provider_url),
                    proxy_url: source.proxy_url.clone(),
                    manifest_checksum: entry.checksum,
                });
        }
    }
    Ok(candidates)
}

fn registry_candidates_for_update_check(
    config: &AppConfig,
    log: &LogSink,
    installed_manifest_only: bool,
) -> Result<HashMap<String, RegistryUpdateCandidate>, String> {
    if installed_manifest_only {
        return Ok(HashMap::new());
    }
    load_registry_update_candidates(
        &config.remote_provider_registry,
        config.network_proxy.as_ref(),
        log,
    )
}

fn update_is_available(
    new_checksum: Option<&str>,
    trusted_checksum: Option<&str>,
    current_version: Option<&str>,
    new_version: Option<&str>,
) -> bool {
    crate::remote_provider::update_is_available(
        new_checksum,
        trusted_checksum,
        current_version,
        new_version,
    )
}

fn check_registry_update(
    candidate: &RegistryUpdateCandidate,
    expected_manifest_id: &str,
    current_version: Option<String>,
    trusted_checksum: Option<&str>,
    global_proxy: Option<&ProxyConfig>,
) -> Result<UpdateInfo, String> {
    let manifest_text = fetch_manifest_text(
        &candidate.manifest_url,
        candidate.proxy_url.as_deref(),
        global_proxy,
        FETCH_TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    if let Some(expected_checksum) = candidate.manifest_checksum.as_deref() {
        crate::remote_provider::verify_checksum(&manifest_text, expected_checksum)
            .map_err(|error| error.to_string())?;
    }
    let manifest = parse_manifest(&manifest_text).map_err(|error| error.to_string())?;
    if manifest.id != expected_manifest_id {
        return Err(format!(
            "update source manifest id '{}' does not match installed Provider id '{}'",
            manifest.id, expected_manifest_id
        ));
    }

    let new_checksum = manifest.checksums.source.clone();
    Ok(UpdateInfo {
        id: expected_manifest_id.to_string(),
        available: update_is_available(
            new_checksum.as_deref(),
            trusted_checksum,
            current_version.as_deref(),
            manifest.version.as_deref(),
        ),
        new_checksum,
        update_manifest_url: Some(candidate.manifest_url.clone()),
        current_version,
        new_version: manifest.version,
        checked_at: Some(Utc::now().to_rfc3339()),
    })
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

fn install_remote_provider_from_manifest(
    path: &Path,
    url: &str,
    proxy_url: Option<&str>,
    auto_update: bool,
    manifest: ProviderManifest,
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

    install_remote_provider_from_source(path, url, auto_update, manifest, source, log)
}

pub(crate) fn install_remote_provider_from_source(
    path: &Path,
    url: &str,
    auto_update: bool,
    manifest: ProviderManifest,
    source: String,
    log: &LogSink,
) -> Result<ProviderConfig, String> {
    let loaded = load_or_create_config(path)?;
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
        entries.push(RemoteProviderCatalogEntry {
            id: cached_entry.id.clone(),
            display_name: validated.manifest.display_name,
            version: validated.manifest.version,
            description: validated.manifest.description,
            provider_url: cached_entry.provider_url.clone(),
            checksum: cached_entry.checksum.clone(),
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

    if let (Some(registry_url), Some(expected_cached_at)) = (registry_url, catalog_cached_at) {
        match load_remote_provider_catalog_cache(path, registry_url) {
            Ok(Some(cache)) if cache.refreshed_at == expected_cached_at => {
                let expected_checksum = checksum.map(str::trim).filter(|value| !value.is_empty());
                let cached_entry = cache.entries.iter().find(|entry| {
                    entry.provider_url == url.trim()
                        && expected_checksum.is_none_or(|expected| {
                            entry.checksum.as_deref().map(str::trim) == Some(expected)
                        })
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
    install_remote_provider_from_manifest(path, url, proxy_url, auto_update, manifest, &log)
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
        let loaded = load_or_create_config(&path)?;
        let log = LogSink::from_config_path(&path, &loaded.config);
        let global_proxy = loaded.config.network_proxy.clone();
        log_remote(
            &log,
            LogLevel::Info,
            &format!(
                "registry install started url={} autoUpdate={} proxyConfigured={}",
                url,
                auto_update,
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

        let mut persisted = load_or_create_config(&path)?;
        let existing_sources = persisted.config.remote_provider_registry.sources.clone();
        persisted.config.remote_provider_registry = RemoteProviderRegistrySettings {
            registry_url: Some(url.clone()),
            provider_proxy_url: proxy_url_ref
                .clone()
                .filter(|value| !value.trim().is_empty()),
            auto_update,
            sources: existing_sources,
        };
        save_config_to_path(&path, &persisted.config)?;
        log_remote(&log, LogLevel::Info, "registry settings persisted");

        let mut result = RegistryInstallResult {
            installed: Vec::new(),
            skipped: Vec::new(),
            failed: Vec::new(),
        };

        for entry in registry.providers {
            let provider_url = resolve_provider_url(&url, &entry.provider_url);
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
                proxy_url_ref.as_deref(),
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
                if let Err(error) =
                    crate::remote_provider::verify_checksum(&manifest_text, expected)
                {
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

            match install_remote_provider_from_manifest(
                &path,
                &provider_url,
                proxy_url_ref.as_deref(),
                auto_update,
                manifest,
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
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn migrate_remote_providers_to_registry(
    app: AppHandle,
    url: String,
    proxy_url: Option<String>,
) -> Result<RegistryMigrationResult, String> {
    let path = config_path_for_app(&app)?;
    let proxy_url_ref = proxy_url.clone();

    tauri::async_runtime::spawn_blocking(move || {
        let loaded = load_or_create_config(&path)?;
        let log = LogSink::from_config_path(&path, &loaded.config);
        let global_proxy = loaded.config.network_proxy.clone();
        log_remote(
            &log,
            LogLevel::Info,
            &format!(
                "provider source migration started registryUrl={} proxyConfigured={}",
                url,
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
        .map_err(|error| error.to_string())?;
        let mut result = RegistryMigrationResult {
            migrated: Vec::new(),
            skipped: Vec::new(),
            failed: Vec::new(),
        };

        let provider_ids: Vec<String> = loaded
            .config
            .providers
            .iter()
            .map(|provider| provider_id(provider).to_string())
            .collect();
        for instance_id in provider_ids {
            let provider = match find_provider_config(&loaded.config, &instance_id) {
                Some(provider) => provider,
                None => continue,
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
            let Some(entry) = registry
                .providers
                .iter()
                .find(|entry| entry.id == installed_manifest.id)
            else {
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
                    let ProviderConfig::Remote {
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
                            "provider source migration failed providerId={} error={}",
                            instance_id, error
                        ),
                    );
                    result.failed.push(RegistryInstallFailure {
                        id: instance_id,
                        error,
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
    })
    .await
    .map_err(|error| error.to_string())?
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
        let loaded = load_or_create_config(&path)?;
        let log = LogSink::from_config_path(&path, &loaded.config);
        let global_proxy = loaded.config.network_proxy.clone();
        let registry_update_candidates =
            registry_candidates_for_update_check(&loaded.config, &log, installed_manifest_only)?;
        // Network requests below are long; committing a whole stale snapshot
        // afterwards would revert concurrent adopt/setup/renderer saves. Only
        // each provider's `lastCheckedAt` is committed, field-level.
        let provider_summaries: Vec<(String, String, Option<String>, Option<String>, Option<String>)> =
            loaded
                .config
                .providers
                .iter()
                .map(|provider| {
                    let ProviderConfig::Remote {
                        id,
                        manifest_url,
                        trusted_checksum,
                        version,
                        last_checked_at,
                        ..
                    } = provider;
                    (
                        id.clone(),
                        manifest_url.clone(),
                        trusted_checksum.clone(),
                        version.clone(),
                        last_checked_at.clone(),
                    )
                })
                .collect();
        log_remote(
            &log,
            LogLevel::Info,
            &format!(
                "remote update check started onlyId={} providers={}",
                only_id.as_deref().unwrap_or("all"),
                provider_summaries.len()
            ),
        );

        let mut updates = Vec::new();
        for (id, manifest_url, trusted_checksum, version, last_checked_at) in provider_summaries {
            if let Some(ref only) = only_id {
                if id != *only {
                    continue;
                }
            }

            log_remote(
                &log,
                LogLevel::Info,
                &format!("remote update check provider started id={} manifestUrl={}", id, manifest_url),
            );
            let provider_dir = remote_provider_dir(&path, &id)?;
            let installed_manifest_id = load_cached_manifest(&provider_dir)
                .map(|manifest| manifest.id)
                .unwrap_or_else(|_| id.clone());
            let mut update = if let Some(candidate) = registry_update_candidates.get(&installed_manifest_id) {
                log_remote(
                    &log,
                    LogLevel::Info,
                    &format!(
                        "remote update check provider using registry source id={} manifestId={} manifestUrl={}",
                        id, installed_manifest_id, candidate.manifest_url
                    ),
                );
                check_registry_update(
                    candidate,
                    &installed_manifest_id,
                    version.clone(),
                    trusted_checksum.as_deref(),
                    global_proxy.as_ref(),
                )
            } else {
                check_update(
                    &provider_dir,
                    &manifest_url,
                    None,
                    global_proxy.as_ref(),
                    trusted_checksum.as_deref(),
                    FETCH_TIMEOUT,
                )
                .map(|mut update| {
                    update.current_version = version.clone().or(update.current_version);
                    update
                })
                .map_err(|error| error.to_string())
            }
            .map_err(|e| {
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!("remote update check provider failed id={} error={}", id, e),
                );
                e.to_string()
            })?;
            update.id = id.clone();
            log_remote(
                &log,
                LogLevel::Info,
                &format!(
                    "remote update check provider finished id={} available={} currentVersion={} newVersion={} checkedAt={}",
                    id,
                    update.available,
                    update.current_version.as_deref().unwrap_or("none"),
                    update.new_version.as_deref().unwrap_or("none"),
                    update.checked_at.as_deref().unwrap_or("none")
                ),
            );

            if update.checked_at != last_checked_at {
                let checked_at = update.checked_at.clone();
                crate::config::update_config_at_path(&path, |config| {
                    if let Some(ProviderConfig::Remote {
                        last_checked_at, ..
                    }) = config
                        .providers
                        .iter_mut()
                        .find(|provider| provider_id(provider) == id)
                    {
                        *last_checked_at = checked_at;
                    }
                    Ok(())
                })?;
                log_remote(
                    &log,
                    LogLevel::Info,
                    &format!("remote update check persisted lastCheckedAt id={id}"),
                );
            }

            updates.push(update);
        }
        log_remote(
            &log,
            LogLevel::Info,
            &format!("remote update check finished updates={}", updates.len()),
        );
        Ok(updates)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn apply_remote_update(
    app: AppHandle,
    id: String,
    update_manifest_url: Option<String>,
) -> Result<(), String> {
    let path = config_path_for_app(&app)?;

    tauri::async_runtime::spawn_blocking(move || {
        let mut loaded = load_or_create_config(&path)?;
        let log = LogSink::from_config_path(&path, &loaded.config);
        let global_proxy = loaded.config.network_proxy.clone();
        let has_selected_registry_update = update_manifest_url
            .as_deref()
            .map(str::trim)
            .map(|url| !url.is_empty())
            .unwrap_or(false);
        let registry_update_candidates = has_selected_registry_update
            .then(|| {
                load_registry_update_candidates(
                    &loaded.config.remote_provider_registry,
                    global_proxy.as_ref(),
                    &log,
                )
            })
            .transpose()?;
        log_remote(
            &log,
            LogLevel::Info,
            &format!("remote update apply started id={id}"),
        );

        let provider = find_provider_config_mut(&mut loaded.config, &id)
            .ok_or("provider not found")?;
        let provider_dir = cached_provider_dir(&path, provider)
            .map_err(|e| format!("failed to resolve cache directory: {e}"))?;
        let installed_manifest_url = match provider {
            ProviderConfig::Remote { manifest_url, .. } => manifest_url.clone(),
        };
        let installed_manifest_id = load_cached_manifest(&provider_dir)
            .map(|manifest| manifest.id)
            .unwrap_or_else(|_| id.clone());
        let requested_update_manifest_url = update_manifest_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty());
        let (selected_manifest_url, update_proxy_url, manifest_checksum) =
            if let Some(requested_url) = requested_update_manifest_url {
                let candidate = registry_update_candidates
                    .as_ref()
                    .expect("a selected registry update loads registry candidates")
                    .get(&installed_manifest_id)
                    .filter(|candidate| candidate.manifest_url == requested_url)
                    .ok_or_else(|| {
                        "the selected Provider update is no longer offered by an enabled source; check for updates again"
                            .to_string()
                    })?;
                (
                    candidate.manifest_url.clone(),
                    candidate.proxy_url.clone(),
                    candidate.manifest_checksum.clone(),
                )
            } else {
                (installed_manifest_url, None, None)
            };

        log_remote(
            &log,
            LogLevel::Info,
            &format!(
                "remote update apply manifest fetch started id={} manifestUrl={}",
                id, selected_manifest_url
            ),
        );
        let manifest = if let Some(expected_manifest_checksum) = manifest_checksum.as_deref() {
            let manifest_text = fetch_manifest_text(
                &selected_manifest_url,
                update_proxy_url.as_deref(),
                global_proxy.as_ref(),
                FETCH_TIMEOUT,
            )
            .map_err(|error| error.to_string())?;
            crate::remote_provider::verify_checksum(&manifest_text, expected_manifest_checksum)
                .map_err(|error| error.to_string())?;
            let manifest = parse_manifest(&manifest_text).map_err(|error| error.to_string())?;
            if manifest.id != installed_manifest_id {
                return Err(format!(
                    "update source manifest id '{}' does not match installed Provider id '{}'",
                    manifest.id, installed_manifest_id
                ));
            }
            manifest
        } else {
            fetch_manifest(
                &selected_manifest_url,
                None,
                global_proxy.as_ref(),
                FETCH_TIMEOUT,
            )
            .map_err(|error| error.to_string())?
        };
        let new_source_url = resolve_source_url(&selected_manifest_url, &manifest.entry);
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
            update_proxy_url.as_deref(),
            global_proxy.as_ref(),
            FETCH_TIMEOUT,
        )
            .map_err(|e| {
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!(
                        "remote update apply source fetch failed id={} error={}",
                        id, e
                    ),
                );
                e.to_string()
            })?;

        if let Some(expected) = manifest.checksums.source.as_ref() {
            crate::remote_provider::verify_checksum(&source, expected).map_err(|e| {
                log_remote(
                    &log,
                    LogLevel::Warn,
                    &format!("remote update apply checksum failed id={} error={}", id, e),
                );
                e.to_string()
            })?;
            log_remote(
                &log,
                LogLevel::Info,
                &format!("remote update apply checksum verified id={id}"),
            );
        } else {
            log_remote(
                &log,
                LogLevel::Warn,
                &format!("remote update apply failed id={id} reason=missing-source-checksum"),
            );
            return Err("manifest does not contain a source checksum".to_string());
        }

        let new_resolved_runtime = resolve_manifest_runtime(&manifest)?;
        let files = crate::remote_provider::build_cache_files(
            &provider_dir,
            &selected_manifest_url,
            &manifest,
            &source,
            new_resolved_runtime.as_deref(),
        )
        .map_err(|error| error.to_string())?;

        commit_cache_files(&path, &provider_dir, &id, &files, |config| {
            let ProviderConfig::Remote {
                manifest_url: config_manifest_url,
                trusted_checksum,
                source_url: config_source_url,
                version,
                runtime,
                resolved_runtime,
                updated_at,
                last_checked_at,
                ..
            } = find_provider_config_mut(config, &id)
                .ok_or_else(|| "provider not found".to_string())?;
            *config_manifest_url = selected_manifest_url.clone();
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
            let updated = find_provider_config(config, &id)
                .ok_or_else(|| "provider not found".to_string())?;
            Ok(crate::remote_provider::provider_cache_fingerprint(updated))
        })
        .map_err(|error| {
            log_remote(
                &log,
                LogLevel::Warn,
                &format!("remote update apply commit failed id={} error={}", id, error),
            );
            error
        })?;
        log_remote(
            &log,
            LogLevel::Info,
            &format!("remote update apply finished id={id}"),
        );
        Ok(())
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

    #[test]
    fn installed_manifest_checks_ignore_conflicting_registry_candidates() {
        let dir = tempfile::tempdir().expect("temp dir");
        let registry = dir.path().join("registry.json");
        fs::write(
            &registry,
            r#"{"schemaVersion":1,"providers":[{"id":"local-provider","providerUrl":"catalog/provider.json"}]}"#,
        )
        .expect("registry file");
        let mut config = crate::config::default_config();
        config.remote_provider_registry.registry_url = Some(registry.to_string_lossy().into_owned());
        config.remote_provider_registry.sources.clear();
        let log = LogSink::from_config_path(&dir.path().join("config.json"), &config);

        let registry_candidates = registry_candidates_for_update_check(&config, &log, false)
            .expect("enabled registry candidates");
        assert_eq!(
            Path::new(&registry_candidates["local-provider"].manifest_url),
            dir.path().join("catalog").join("provider.json")
        );
        assert!(registry_candidates_for_update_check(&config, &log, true)
            .expect("installed manifests do not need registries")
            .is_empty());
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
        }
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
    fn installed_provider_matching_accepts_legacy_id_or_manifest_url() {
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
            2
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
    fn ensure_remote_provider_cache_rejects_changed_source_without_cached_identity() {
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
        assert!(!remote_provider_dir(&config_path, "kimi")
            .expect("cache dir")
            .exists());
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
