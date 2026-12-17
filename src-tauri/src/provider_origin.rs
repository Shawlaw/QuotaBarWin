//! Installation origin for remote Provider instances.
//!
//! The origin is persisted next to an installed instance (and never takes part
//! in cache/fingerprint decisions) so the add page and settings page can group
//! accounts by the registry, manifest URL, or local manifest they came from.
//! Configurations written before this field existed stay valid: their origin is
//! recovered only from unambiguous local evidence (other accounts installed
//! from the same manifest address, or a validated catalog cache whose registry
//! entry has exactly that manifest address).

use std::{collections::BTreeMap, fs, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    config::{AppConfig, ProviderConfig},
    remote_provider::{
        load_remote_provider_catalog_cache, remote_provider_catalog_cache_path,
        CachedRemoteProviderCatalog,
    },
};

pub const INSTALL_SOURCE_KIND_REGISTRY: &str = "registry";
pub const INSTALL_SOURCE_KIND_URL: &str = "url";
pub const INSTALL_SOURCE_KIND_LOCAL: &str = "local";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInstallSource {
    /// `registry`, `url`, or `local`. Stored as `type` in JSON so it matches
    /// the renderer's `ProviderInstallSource` contract.
    #[serde(rename = "type")]
    pub kind: String,
    pub manifest_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_url: Option<String>,
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Origin for an install that came through a registry (catalog install,
/// registry install-all, or an added account whose original registry URL is
/// known even though its catalog snapshot may no longer exist).
pub(crate) fn install_source_for_registry(
    config: &AppConfig,
    registry_url: &str,
    manifest_id: &str,
    manifest_url: &str,
) -> ProviderInstallSource {
    let registry_url = registry_url.trim();
    let (registry_id, registry_name) = resolve_registry_labels(config, registry_url, manifest_url);
    ProviderInstallSource {
        kind: INSTALL_SOURCE_KIND_REGISTRY.to_string(),
        manifest_id: manifest_id.trim().to_string(),
        registry_id,
        registry_name,
        registry_url: (!registry_url.is_empty()).then(|| registry_url.to_string()),
    }
}

/// Origin for a manifest install. A non-empty registry URL means the caller
/// knows the account came from that registry (even when no catalog snapshot is
/// available); otherwise HTTP(S) manifest URLs are direct installs and
/// `file://` URLs or local paths are local installs.
pub(crate) fn install_source_for_manifest(
    config: &AppConfig,
    manifest_url: &str,
    manifest_id: &str,
    registry_url: Option<&str>,
) -> ProviderInstallSource {
    if let Some(registry_url) = registry_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return install_source_for_registry(config, registry_url, manifest_id, manifest_url);
    }
    let manifest_url = manifest_url.trim();
    let lower = manifest_url.to_ascii_lowercase();
    let kind = if lower.starts_with("http://") || lower.starts_with("https://") {
        INSTALL_SOURCE_KIND_URL
    } else {
        INSTALL_SOURCE_KIND_LOCAL
    };
    ProviderInstallSource {
        kind: kind.to_string(),
        manifest_id: manifest_id.trim().to_string(),
        registry_id: None,
        registry_name: None,
        registry_url: None,
    }
}

/// Labels of the configured source that serves `registry_url`. Sources stay
/// matchable by URL regardless of whether they are currently enabled, so a
/// disabled source still labels its accounts. Configurations from before
/// multiple sources keep only the legacy single registry URL; it identifies a
/// registry origin but has no stored id/name.
fn configured_registry_labels(
    config: &AppConfig,
    registry_url: &str,
) -> Option<(Option<String>, Option<String>)> {
    let target = registry_url.trim();
    if target.is_empty() {
        return None;
    }
    let settings = &config.remote_provider_registry;
    if let Some(source) = settings
        .sources
        .iter()
        .find(|source| source.url.trim() == target)
    {
        return Some((non_empty(&source.id), non_empty(&source.name)));
    }
    if settings.registry_url.as_deref().map(str::trim) == Some(target) {
        return Some((None, None));
    }
    None
}

/// Labels inherited from another installed account that records the same
/// registry URL and the same manifest address. This keeps a deleted source's
/// last known id/name when the user adds another account for it. Matching needs
/// both the registry URL and the manifest address, never the manifest id alone.
fn inherited_registry_labels(
    config: &AppConfig,
    registry_url: &str,
    manifest_url: &str,
) -> Option<(Option<String>, Option<String>)> {
    let target_registry = registry_url.trim();
    let target_manifest = manifest_url.trim();
    if target_registry.is_empty() || target_manifest.is_empty() {
        return None;
    }
    for provider in &config.providers {
        let ProviderConfig::Remote {
            manifest_url: provider_manifest_url,
            install_source: Some(source),
            ..
        } = provider
        else {
            continue;
        };
        if source.kind != INSTALL_SOURCE_KIND_REGISTRY {
            continue;
        }
        if source.registry_url.as_deref().map(str::trim) != Some(target_registry) {
            continue;
        }
        if provider_manifest_url.trim() != target_manifest {
            continue;
        }
        let registry_id = source.registry_id.as_deref().and_then(non_empty);
        let registry_name = source.registry_name.as_deref().and_then(non_empty);
        if registry_id.is_some() || registry_name.is_some() {
            return Some((registry_id, registry_name));
        }
    }
    None
}

fn resolve_registry_labels(
    config: &AppConfig,
    registry_url: &str,
    manifest_url: &str,
) -> (Option<String>, Option<String>) {
    let (configured_id, configured_name) =
        configured_registry_labels(config, registry_url).unwrap_or((None, None));
    let (inherited_id, inherited_name) =
        inherited_registry_labels(config, registry_url, manifest_url).unwrap_or((None, None));
    (
        configured_id.or(inherited_id),
        configured_name.or(inherited_name),
    )
}

/// Manifest URL -> (registry URL -> manifest id). Built once per resolution
/// pass instead of re-reading the catalog directory for every unknown account.
type OriginIndex = BTreeMap<String, BTreeMap<String, String>>;

fn add_origin(index: &mut OriginIndex, manifest_url: &str, registry_url: &str, manifest_id: &str) {
    let manifest_url = manifest_url.trim();
    let registry_url = registry_url.trim();
    if manifest_url.is_empty() || registry_url.is_empty() {
        return;
    }
    index
        .entry(manifest_url.to_string())
        .or_default()
        .entry(registry_url.to_string())
        .or_insert_with(|| manifest_id.trim().to_string());
}

fn history_origins(config: &AppConfig) -> OriginIndex {
    let mut index = OriginIndex::new();
    for provider in &config.providers {
        let ProviderConfig::Remote {
            manifest_url,
            install_source: Some(source),
            ..
        } = provider
        else {
            continue;
        };
        if source.kind != INSTALL_SOURCE_KIND_REGISTRY {
            continue;
        }
        if let Some(registry_url) = source.registry_url.as_deref() {
            add_origin(&mut index, manifest_url, registry_url, &source.manifest_id);
        }
    }
    index
}

/// Validated local catalog caches, indexed by the manifest address they list.
fn catalog_origins(config_path: &Path) -> OriginIndex {
    let mut index = OriginIndex::new();
    let Ok(probe) = remote_provider_catalog_cache_path(config_path, "catalog-cache-root") else {
        return index;
    };
    let Some(catalog_dir) = probe.parent() else {
        return index;
    };
    let Ok(dir_entries) = fs::read_dir(catalog_dir) else {
        return index;
    };
    for entry in dir_entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json")
            || !path.is_file()
        {
            continue;
        }
        let Ok(contents) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(raw) = serde_json::from_str::<CachedRemoteProviderCatalog>(&contents) else {
            continue;
        };
        let Ok(expected_path) = remote_provider_catalog_cache_path(config_path, &raw.registry_url)
        else {
            continue;
        };
        if expected_path.file_name() != path.file_name() {
            continue;
        }
        // Re-read through the validating loader: schema version, registry URL
        // and every cached entry's checksums/source URL must be valid.
        let Ok(Some(cache)) = load_remote_provider_catalog_cache(config_path, &raw.registry_url)
        else {
            continue;
        };
        let registry_url = cache.registry_url.trim();
        for cache_entry in &cache.entries {
            add_origin(
                &mut index,
                &cache_entry.provider_url,
                registry_url,
                &cache_entry.id,
            );
        }
    }
    index
}

/// Fills `install_source` for accounts that lack one, in place, and returns how
/// many were recovered. Existing accounts and validated catalog caches are
/// collected once; a manifest address recovers only when both together name a
/// single distinct registry URL. Ambiguous or unmatched accounts stay `None`.
pub(crate) fn resolve_missing_install_sources(config_path: &Path, config: &mut AppConfig) -> usize {
    let missing: Vec<(usize, String)> = config
        .providers
        .iter()
        .enumerate()
        .filter_map(|(index, provider)| {
            let ProviderConfig::Remote {
                manifest_url,
                install_source,
                ..
            } = provider;
            install_source
                .is_none()
                .then(|| (index, manifest_url.clone()))
        })
        .collect();
    if missing.is_empty() {
        return 0;
    }
    let mut index = history_origins(config);
    for (manifest_url, origins) in catalog_origins(config_path) {
        let slot = index.entry(manifest_url).or_default();
        for (registry_url, manifest_id) in origins {
            slot.entry(registry_url).or_insert(manifest_id);
        }
    }
    let mut resolved = 0;
    for (provider_index, manifest_url) in missing {
        let Some(origins) = index.get(manifest_url.trim()) else {
            continue;
        };
        if origins.len() != 1 {
            continue;
        }
        let Some((registry_url, manifest_id)) = origins.iter().next() else {
            continue;
        };
        let (registry_id, registry_name) =
            resolve_registry_labels(config, registry_url, &manifest_url);
        let source = ProviderInstallSource {
            kind: INSTALL_SOURCE_KIND_REGISTRY.to_string(),
            manifest_id: manifest_id.clone(),
            registry_id,
            registry_name,
            registry_url: Some(registry_url.clone()),
        };
        if let Some(ProviderConfig::Remote { install_source, .. }) =
            config.providers.get_mut(provider_index)
        {
            *install_source = Some(source);
            resolved += 1;
        }
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        default_config, ProviderConfig, ProviderSetupState, RemoteProviderRegistrySettings,
        RemoteProviderRegistrySource,
    };
    use crate::config_merge::{merge_config, MergeOutcome};
    use crate::remote_provider::{
        compute_checksum, load_remote_provider_catalog_cache, remote_provider_catalog_cache_path,
        resolve_source_url, save_remote_provider_catalog_cache, CachedRemoteProviderCatalog,
        CachedRemoteProviderCatalogEntry,
    };

    const REGISTRY_A: &str = "https://registry-a.example/registry.json";
    const REGISTRY_B: &str = "https://registry-b.example/registry.json";
    const MANIFEST_A: &str = "https://registry-a.example/catalog/kimi/provider.json";
    const MANIFEST_B: &str = "https://registry-b.example/catalog/kimi/provider.json";

    fn registry_source(
        id: &str,
        name: &str,
        url: &str,
        enabled: bool,
    ) -> RemoteProviderRegistrySource {
        RemoteProviderRegistrySource {
            id: id.to_string(),
            name: name.to_string(),
            url: url.to_string(),
            provider_proxy_url: None,
            auto_update: true,
            enabled,
        }
    }

    fn provider(
        id: &str,
        manifest_url: &str,
        install_source: Option<ProviderInstallSource>,
    ) -> ProviderConfig {
        ProviderConfig::Remote {
            id: id.to_string(),
            name: id.to_string(),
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
            timeout_seconds: 30,
            trusted_checksum: None,
            installed_at: None,
            updated_at: None,
            last_checked_at: None,
            window_label_overrides: Default::default(),
            visible_window_ids: Vec::new(),
            show_in_tray: true,
            notifications_enabled: true,
            show_in_screenshot: true,
            env_vars: Default::default(),
            setup_state: ProviderSetupState::Ready,
            setup_last_tested_at: None,
            install_source,
        }
    }

    fn registry_origin(
        manifest_id: &str,
        registry_url: &str,
        registry_id: Option<&str>,
        registry_name: Option<&str>,
    ) -> ProviderInstallSource {
        ProviderInstallSource {
            kind: INSTALL_SOURCE_KIND_REGISTRY.to_string(),
            manifest_id: manifest_id.to_string(),
            registry_id: registry_id.map(str::to_string),
            registry_name: registry_name.map(str::to_string),
            registry_url: Some(registry_url.to_string()),
        }
    }

    fn cached_entry(
        id: &str,
        provider_url: &str,
        source: &str,
    ) -> CachedRemoteProviderCatalogEntry {
        let manifest = serde_json::json!({
            "schemaVersion": 1,
            "id": id,
            "displayName": id,
            "version": "1.0.0",
            "runtime": "node",
            "entry": "provider.cjs",
            "requiredEnvVars": [],
            "output": "provider-snapshot-v1",
            "checksums": { "source": compute_checksum(source) }
        });
        let manifest_text = serde_json::to_string(&manifest).expect("manifest json");
        CachedRemoteProviderCatalogEntry {
            id: id.to_string(),
            provider_url: provider_url.to_string(),
            checksum: None,
            manifest_text,
            source_url: resolve_source_url(provider_url, "provider.cjs"),
            source: source.to_string(),
            source_checksum: compute_checksum(source),
            fetched_at: "2026-12-01T00:00:00Z".to_string(),
        }
    }

    fn save_catalog_cache(
        config_path: &Path,
        registry_url: &str,
        entries: Vec<CachedRemoteProviderCatalogEntry>,
    ) {
        let mut cache =
            CachedRemoteProviderCatalog::new(registry_url, "2026-12-01T00:00:00Z".to_string());
        cache.entries = entries;
        save_remote_provider_catalog_cache(config_path, &cache).expect("save catalog cache");
    }

    #[test]
    fn install_source_matches_the_renderer_contract_and_legacy_configs_stay_valid() {
        let source = ProviderInstallSource {
            kind: INSTALL_SOURCE_KIND_REGISTRY.to_string(),
            manifest_id: "kimi".to_string(),
            registry_id: Some("team".to_string()),
            registry_name: Some("Team registry".to_string()),
            registry_url: Some(REGISTRY_A.to_string()),
        };
        let value = serde_json::to_value(&source).expect("serialize source");
        assert_eq!(
            value,
            serde_json::json!({
                "type": "registry",
                "manifestId": "kimi",
                "registryId": "team",
                "registryName": "Team registry",
                "registryUrl": REGISTRY_A
            })
        );
        assert_eq!(
            serde_json::from_value::<ProviderInstallSource>(value).expect("round trip"),
            source
        );

        let direct = ProviderInstallSource {
            kind: INSTALL_SOURCE_KIND_URL.to_string(),
            manifest_id: "kimi".to_string(),
            registry_id: None,
            registry_name: None,
            registry_url: None,
        };
        let direct_value = serde_json::to_value(&direct).expect("serialize direct source");
        assert_eq!(
            direct_value,
            serde_json::json!({ "type": "url", "manifestId": "kimi" })
        );

        // A provider written before `installSource` existed still deserializes
        // and serializes without the optional field.
        let legacy_provider = serde_json::json!({
            "kind": "remote",
            "id": "legacy",
            "name": "Legacy",
            "enabled": true,
            "manifestUrl": MANIFEST_A,
            "sourceUrl": "https://registry-a.example/catalog/kimi/provider.cjs",
            "runtime": "node"
        });
        let parsed: ProviderConfig =
            serde_json::from_value(legacy_provider).expect("deserialize legacy provider");
        let ProviderConfig::Remote { install_source, .. } = &parsed;
        assert!(install_source.is_none());
        let serialized = serde_json::to_value(&parsed).expect("serialize legacy provider");
        assert!(serialized.get("installSource").is_none());

        let mut with_source = serde_json::json!({
            "kind": "remote",
            "id": "current",
            "name": "Current",
            "enabled": true,
            "manifestUrl": MANIFEST_A,
            "sourceUrl": "https://registry-a.example/catalog/kimi/provider.cjs",
            "runtime": "node",
            "installSource": {
                "type": "registry",
                "manifestId": "kimi",
                "registryId": null,
                "registryName": null,
                "registryUrl": REGISTRY_A
            }
        });
        let current: ProviderConfig =
            serde_json::from_value(with_source.take()).expect("deserialize current provider");
        let ProviderConfig::Remote { install_source, .. } = &current;
        assert_eq!(
            install_source,
            &Some(registry_origin("kimi", REGISTRY_A, None, None))
        );
    }

    #[test]
    fn install_source_factory_classifies_registry_url_and_local_installs() {
        let mut config = default_config();
        config.remote_provider_registry = RemoteProviderRegistrySettings {
            registry_url: Some("https://legacy.example/registry.json".to_string()),
            provider_proxy_url: None,
            auto_update: true,
            sources: vec![
                registry_source("team", "Team registry", REGISTRY_A, false),
                registry_source("mirror", "Mirror", REGISTRY_B, true),
            ],
        };

        // Registry hint: URL is trimmed, labels come from the configured source
        // even when that source is disabled.
        let from_catalog = install_source_for_manifest(
            &config,
            MANIFEST_A,
            "kimi",
            Some("  https://registry-a.example/registry.json  "),
        );
        assert_eq!(
            from_catalog,
            registry_origin("kimi", REGISTRY_A, Some("team"), Some("Team registry"))
        );

        let direct = install_source_for_manifest(&config, MANIFEST_A, "kimi", None);
        assert_eq!(
            direct,
            ProviderInstallSource {
                kind: INSTALL_SOURCE_KIND_URL.to_string(),
                manifest_id: "kimi".to_string(),
                registry_id: None,
                registry_name: None,
                registry_url: None,
            }
        );
        let direct_with_empty_hint =
            install_source_for_manifest(&config, MANIFEST_A, "kimi", Some("   "));
        assert_eq!(direct_with_empty_hint, direct);

        for local_url in [
            "C:\\providers\\kimi\\provider.json",
            "file:///C:/providers/kimi/provider.json",
            "/home/user/providers/kimi/provider.json",
        ] {
            let local = install_source_for_manifest(&config, local_url, "kimi", None);
            assert_eq!(
                local,
                ProviderInstallSource {
                    kind: INSTALL_SOURCE_KIND_LOCAL.to_string(),
                    manifest_id: "kimi".to_string(),
                    registry_id: None,
                    registry_name: None,
                    registry_url: None,
                },
                "{local_url}"
            );
        }

        // Configurations with only the legacy single registry still recognise
        // that URL as a registry origin; there are no stored labels to invent.
        let legacy = install_source_for_registry(
            &config,
            "https://legacy.example/registry.json",
            "kimi",
            "https://legacy.example/catalog/kimi/provider.json",
        );
        assert_eq!(
            legacy,
            registry_origin("kimi", "https://legacy.example/registry.json", None, None)
        );
    }

    #[test]
    fn deleted_registry_labels_are_inherited_only_for_the_same_registry_and_manifest_url() {
        let mut config = default_config();
        config.remote_provider_registry.sources.clear();
        config.remote_provider_registry.registry_url = Some(REGISTRY_B.to_string());
        config.providers = vec![provider(
            "kimi",
            MANIFEST_A,
            Some(registry_origin(
                "kimi",
                REGISTRY_A,
                Some("team"),
                Some("Team registry"),
            )),
        )];

        let inherited = install_source_for_registry(&config, REGISTRY_A, "kimi", MANIFEST_A);
        assert_eq!(
            inherited,
            registry_origin("kimi", REGISTRY_A, Some("team"), Some("Team registry"))
        );

        // Same manifest id but a different manifest address: no label reuse.
        let other_address = install_source_for_registry(
            &config,
            REGISTRY_A,
            "kimi",
            "https://registry-a.example/other/kimi/provider.json",
        );
        assert_eq!(
            other_address,
            registry_origin("kimi", REGISTRY_A, None, None)
        );

        // Same manifest address but a different registry URL: no label reuse.
        let other_registry = install_source_for_registry(&config, REGISTRY_B, "kimi", MANIFEST_A);
        assert_eq!(
            other_registry,
            registry_origin("kimi", REGISTRY_B, None, None)
        );
    }

    #[test]
    fn missing_origin_recovers_only_from_an_unambiguous_existing_account() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");
        let mut config = default_config();
        config.providers = vec![
            provider(
                "kimi",
                MANIFEST_A,
                Some(registry_origin(
                    "kimi",
                    REGISTRY_A,
                    Some("team"),
                    Some("Team registry"),
                )),
            ),
            provider("kimi-2", MANIFEST_A, None),
        ];
        save_catalog_cache(
            &config_path,
            REGISTRY_A,
            vec![cached_entry("kimi", MANIFEST_A, "// source")],
        );

        assert_eq!(
            resolve_missing_install_sources(&config_path, &mut config),
            1
        );
        let ProviderConfig::Remote { install_source, .. } = &config.providers[1];
        assert_eq!(
            install_source,
            &Some(registry_origin(
                "kimi",
                REGISTRY_A,
                Some("team"),
                Some("Team registry"),
            ))
        );
        // The account that already carried an origin is untouched.
        let ProviderConfig::Remote {
            install_source: existing,
            ..
        } = &config.providers[0];
        assert_eq!(
            existing,
            &Some(registry_origin(
                "kimi",
                REGISTRY_A,
                Some("team"),
                Some("Team registry"),
            ))
        );
    }

    #[test]
    fn missing_origin_does_not_guess_when_sources_are_ambiguous_or_id_only() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");
        let mut config = default_config();
        config.providers = vec![
            provider(
                "kimi-a",
                MANIFEST_A,
                Some(registry_origin("kimi", REGISTRY_A, Some("a"), Some("A"))),
            ),
            provider(
                "kimi-b",
                MANIFEST_A,
                Some(registry_origin("kimi", REGISTRY_B, Some("b"), Some("B"))),
            ),
            provider("kimi-old", MANIFEST_A, None),
            provider("same-id-other-address", MANIFEST_B, None),
        ];
        assert_eq!(
            resolve_missing_install_sources(&config_path, &mut config),
            0
        );
        let ProviderConfig::Remote { install_source, .. } = &config.providers[2];
        assert!(
            install_source.is_none(),
            "two candidate registries stay unknown"
        );
        let ProviderConfig::Remote { install_source, .. } = &config.providers[3];
        assert!(install_source.is_none(), "same manifest id is not evidence");
    }

    #[test]
    fn missing_origin_recovers_from_a_unique_validated_catalog_cache_by_manifest_url() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");
        let mut config = default_config();
        config.remote_provider_registry.sources =
            vec![registry_source("team", "Team registry", REGISTRY_A, true)];
        config.providers = vec![provider("kimi", MANIFEST_A, None)];
        save_catalog_cache(
            &config_path,
            REGISTRY_A,
            vec![cached_entry("kimi", MANIFEST_A, "// source")],
        );

        assert_eq!(
            resolve_missing_install_sources(&config_path, &mut config),
            1
        );
        let ProviderConfig::Remote { install_source, .. } = &config.providers[0];
        assert_eq!(
            install_source,
            &Some(registry_origin(
                "kimi",
                REGISTRY_A,
                Some("team"),
                Some("Team registry"),
            ))
        );
    }

    #[test]
    fn catalog_cache_recovery_rejects_ambiguous_tampered_and_id_only_matches() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");

        // Same manifest address listed in two registries: unknown, not a guess.
        save_catalog_cache(
            &config_path,
            REGISTRY_A,
            vec![cached_entry("kimi", MANIFEST_A, "// source")],
        );
        save_catalog_cache(
            &config_path,
            REGISTRY_B,
            vec![cached_entry("kimi", MANIFEST_B, "// source")],
        );
        // Make REGISTRY_B also list MANIFEST_A, so both caches match it.
        save_catalog_cache(
            &config_path,
            REGISTRY_B,
            vec![
                cached_entry("kimi", MANIFEST_B, "// source"),
                cached_entry("kimi", MANIFEST_A, "// source"),
            ],
        );
        let mut config = default_config();
        config.providers = vec![
            provider("ambiguous", MANIFEST_A, None),
            // Same manifest id as the cached entry, but a different address.
            provider(
                "id-only",
                "https://registry-a.example/catalog/other/provider.json",
                None,
            ),
        ];
        assert_eq!(
            resolve_missing_install_sources(&config_path, &mut config),
            0
        );

        // Only a cache for REGISTRY_A remains: the id-only account still has no
        // matching manifest address and stays unknown.
        fs::remove_file(
            remote_provider_catalog_cache_path(&config_path, REGISTRY_B)
                .expect("registry-b cache path"),
        )
        .expect("remove registry-b cache");
        let mut config = default_config();
        config.providers = vec![
            provider("ambiguous", MANIFEST_A, None),
            provider(
                "id-only",
                "https://registry-a.example/catalog/other/provider.json",
                None,
            ),
        ];
        assert_eq!(
            resolve_missing_install_sources(&config_path, &mut config),
            1
        );
        let ProviderConfig::Remote { install_source, .. } = &config.providers[0];
        assert_eq!(
            install_source
                .as_ref()
                .and_then(|source| source.registry_url.as_deref()),
            Some(REGISTRY_A)
        );
        let ProviderConfig::Remote {
            install_source: id_only,
            ..
        } = &config.providers[1];
        assert!(id_only.is_none());

        // A tampered cache no longer counts as reliable evidence.
        let cache_path =
            remote_provider_catalog_cache_path(&config_path, REGISTRY_A).expect("cache path");
        let mut raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&cache_path).expect("read cache"))
                .expect("parse cache");
        raw["entries"][0]["source"] = serde_json::json!("// tampered");
        fs::write(
            &cache_path,
            serde_json::to_string_pretty(&raw).expect("cache json"),
        )
        .expect("tamper cache");
        assert!(load_remote_provider_catalog_cache(&config_path, REGISTRY_A).is_err());
        let mut config = default_config();
        config.providers = vec![provider("ambiguous", MANIFEST_A, None)];
        assert_eq!(
            resolve_missing_install_sources(&config_path, &mut config),
            0
        );
    }

    #[test]
    fn merge_keeps_backfilled_origin_when_the_same_save_removes_its_source() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");
        let mut base = default_config();
        base.remote_provider_registry.registry_url = Some(REGISTRY_A.to_string());
        base.remote_provider_registry.sources =
            vec![registry_source("team", "Team registry", REGISTRY_A, true)];
        base.providers = vec![provider("kimi", MANIFEST_A, None)];
        save_catalog_cache(
            &config_path,
            REGISTRY_A,
            vec![cached_entry("kimi", MANIFEST_A, "// source")],
        );

        // The renderer removed the source and has no installSource in its draft.
        let mut next = base.clone();
        next.remote_provider_registry.sources.clear();
        next.remote_provider_registry.registry_url = None;

        // The merge path resolves missing origins on the still-persisted config
        // before merging, so `keep_current` can carry the recovered source even
        // though this same save removes the registry from the settings.
        let mut current = base.clone();
        assert_eq!(
            resolve_missing_install_sources(&config_path, &mut current),
            1
        );
        let MergeOutcome::Merged {
            config: merged,
            warnings,
        } = merge_config(Some(&base), &next, Some(&current)).expect("merge")
        else {
            panic!("unexpected merge conflict");
        };
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(merged.remote_provider_registry.sources.is_empty());
        let ProviderConfig::Remote { install_source, .. } = &merged.providers[0];
        assert_eq!(
            install_source,
            &Some(registry_origin(
                "kimi",
                REGISTRY_A,
                Some("team"),
                Some("Team registry"),
            ))
        );
    }

    #[test]
    fn merge_keeps_command_owned_origin_over_a_stale_draft_without_warnings() {
        let origin = registry_origin("kimi", REGISTRY_A, Some("team"), Some("Team registry"));
        let mut base = default_config();
        base.providers = vec![provider("kimi", MANIFEST_A, None)];
        let mut next = base.clone();
        let ProviderConfig::Remote { name, .. } = &mut next.providers[0];
        *name = "Renamed".to_string();
        let mut current = base.clone();
        let ProviderConfig::Remote { install_source, .. } = &mut current.providers[0];
        *install_source = Some(origin.clone());

        let MergeOutcome::Merged {
            config: merged,
            warnings,
        } = merge_config(Some(&base), &next, Some(&current)).expect("merge")
        else {
            panic!("unexpected merge conflict");
        };
        assert!(warnings.is_empty(), "{warnings:?}");
        let ProviderConfig::Remote {
            name,
            install_source,
            ..
        } = &merged.providers[0];
        assert_eq!(name, "Renamed");
        assert_eq!(install_source, &Some(origin));
    }
}
