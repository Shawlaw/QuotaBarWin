use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::proxy::{build_http_client, ProxyConfig};
use crate::redact::redact_sensitive;

/// Fingerprint of the provider config fields that decide which cache
/// generation may be executed.
///
/// Deliberately excludes `envVars`, `timeoutSeconds` and `providerDir`: those
/// are per-run execution inputs, not cache identity. Changing a credential
/// binding (adopt / Replace) or the timeout must not invalidate the installed
/// cache — the execution fingerprint used by the setup test covers those
/// inputs where it matters. Only fields that must agree with the cached
/// manifest/source take part: the runtime pair, the trusted checksum and the
/// version. Display-only fields (name, labels) are excluded as well, so a
/// rename never invalidates the cache pairing.
pub fn provider_cache_fingerprint_parts(
    provider_id: &str,
    runtime: &str,
    resolved_runtime: Option<&str>,
    trusted_checksum: Option<&str>,
    version: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(provider_id.as_bytes());
    hasher.update([0u8]);
    hasher.update(runtime.as_bytes());
    hasher.update([0u8]);
    hasher.update(resolved_runtime.unwrap_or("").as_bytes());
    hasher.update([0u8]);
    hasher.update(trusted_checksum.unwrap_or("").as_bytes());
    hasher.update([0u8]);
    hasher.update(version.unwrap_or("").as_bytes());
    hex::encode(hasher.finalize())
}

pub fn provider_cache_fingerprint(provider: &crate::config::ProviderConfig) -> String {
    let crate::config::ProviderConfig::Remote {
        id,
        runtime,
        resolved_runtime,
        trusted_checksum,
        version,
        ..
    } = provider;
    provider_cache_fingerprint_parts(
        id,
        runtime,
        resolved_runtime.as_deref(),
        trusted_checksum.as_deref(),
        version.as_deref(),
    )
}

pub const BUILTIN_JS_RUNTIME: &str = "builtin-js";
pub const LEGACY_PROVIDER_MANIFEST_SCHEMA_VERSION: u8 = 1;
pub const BUILTIN_JS_PROVIDER_MANIFEST_SCHEMA_VERSION: u8 = 2;

const CURRENT_APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn is_builtin_js_runtime(runtime: &str) -> bool {
    runtime.trim() == BUILTIN_JS_RUNTIME
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderManifest {
    pub schema_version: u8,
    pub id: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(
        default,
        rename = "minAppVersion",
        skip_serializing_if = "Option::is_none"
    )]
    pub min_app_version: Option<String>,
    pub runtime: String,
    pub entry: String,
    #[serde(default, rename = "requiredEnvVars")]
    pub required_env_vars: Vec<String>,
    pub output: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "ManifestDefaultConfig::is_empty")]
    #[serde(rename = "defaultConfig")]
    pub default_config: ManifestDefaultConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<ProviderParameter>,
    /// Sign-in session and credential-source declaration. Only a
    /// `builtin-js` Provider may declare it; see `provider_auth.rs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<crate::provider_auth::AuthSpec>,
    #[serde(default)]
    pub checksums: Checksums,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ManifestDefaultConfig {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(
        default,
        rename = "timeoutSeconds",
        alias = "timeout_seconds",
        alias = "timeout-seconds"
    )]
    pub timeout_seconds: Option<u64>,
    #[serde(
        default,
        rename = "notificationsEnabled",
        alias = "notifications_enabled",
        alias = "notifications-enabled"
    )]
    pub notifications_enabled: Option<bool>,
    #[serde(
        default,
        rename = "showInScreenshot",
        alias = "show_in_screenshot",
        alias = "show-in-screenshot"
    )]
    pub show_in_screenshot: Option<bool>,
    #[serde(
        default,
        rename = "windowLabelOverrides",
        alias = "window_label_overrides",
        alias = "window-label-overrides"
    )]
    pub window_label_overrides: HashMap<String, String>,
    #[serde(
        default,
        rename = "visibleWindowIds",
        alias = "visible_window_ids",
        alias = "visible-window-ids"
    )]
    pub visible_window_ids: Vec<String>,
    #[serde(default, rename = "envVars", alias = "env_vars", alias = "env-vars")]
    pub env_vars: HashMap<String, String>,
}

impl ManifestDefaultConfig {
    fn is_empty(&self) -> bool {
        self.name.as_deref().unwrap_or_default().trim().is_empty()
            && self.timeout_seconds.is_none()
            && self.notifications_enabled.is_none()
            && self.show_in_screenshot.is_none()
            && self.window_label_overrides.is_empty()
            && self.visible_window_ids.is_empty()
            && self.env_vars.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderParameter {
    pub name: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default, rename = "defaultValue")]
    pub default_value: Option<String>,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default, rename = "helpUrl")]
    pub help_url: Option<String>,
    #[serde(default)]
    pub advanced: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Checksums {
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteProviderMeta {
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_check_at: Option<String>,
    #[serde(default)]
    pub checksum: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub installed_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    pub source_url: String,
    #[serde(default)]
    pub resolved_runtime: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub id: String,
    pub available: bool,
    pub new_checksum: Option<String>,
    /// The manifest selected by an enabled registry source for this specific
    /// update check. It is intentionally absent for legacy direct-manifest
    /// checks, where the installed manifest URL remains the update target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_manifest_url: Option<String>,
    #[serde(default)]
    pub current_version: Option<String>,
    #[serde(default)]
    pub new_version: Option<String>,
    #[serde(default)]
    pub checked_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRegistry {
    pub schema_version: u8,
    pub providers: Vec<ProviderRegistryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRegistryEntry {
    pub id: String,
    pub provider_url: String,
    #[serde(default)]
    pub checksum: Option<String>,
}

const REMOTE_PROVIDER_CATALOG_CACHE_SCHEMA_VERSION: u8 = 1;
const REMOTE_PROVIDER_CATALOG_CACHE_DIR: &str = "providers/catalog";
static CATALOG_TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CachedRemoteProviderCatalog {
    pub schema_version: u8,
    pub registry_url: String,
    pub refreshed_at: String,
    pub entries: Vec<CachedRemoteProviderCatalogEntry>,
}

impl CachedRemoteProviderCatalog {
    pub(crate) fn new(registry_url: &str, refreshed_at: String) -> Self {
        Self {
            schema_version: REMOTE_PROVIDER_CATALOG_CACHE_SCHEMA_VERSION,
            registry_url: registry_url.trim().to_string(),
            refreshed_at,
            entries: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CachedRemoteProviderCatalogEntry {
    pub id: String,
    pub provider_url: String,
    #[serde(default)]
    pub checksum: Option<String>,
    pub manifest_text: String,
    pub source_url: String,
    pub source: String,
    pub source_checksum: String,
    pub fetched_at: String,
}

pub(crate) struct ValidatedCachedCatalogEntry {
    pub manifest: ProviderManifest,
    pub source_url: String,
    pub source: String,
}

pub(crate) fn validate_cached_catalog_entry(
    entry: &CachedRemoteProviderCatalogEntry,
) -> Result<ValidatedCachedCatalogEntry, String> {
    if let Some(expected) = entry
        .checksum
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        verify_checksum(&entry.manifest_text, expected).map_err(|error| error.to_string())?;
    }

    let manifest = parse_manifest(&entry.manifest_text).map_err(|error| error.to_string())?;
    if manifest.id != entry.id {
        return Err(format!(
            "registry id '{}' does not match cached manifest id '{}'",
            entry.id, manifest.id
        ));
    }

    let source_url = resolve_source_url(&entry.provider_url, &manifest.entry);
    if source_url != entry.source_url {
        return Err(format!(
            "cached source URL does not match the manifest for '{}'",
            entry.id
        ));
    }
    if let Some(expected) = manifest.checksums.source.as_deref() {
        verify_checksum(&entry.source, expected).map_err(|error| error.to_string())?;
    }
    verify_checksum(&entry.source, &entry.source_checksum).map_err(|error| error.to_string())?;

    Ok(ValidatedCachedCatalogEntry {
        manifest,
        source_url,
        source: entry.source.clone(),
    })
}

pub(crate) fn remote_provider_catalog_cache_path(
    config_path: &Path,
    registry_url: &str,
) -> Result<PathBuf, String> {
    let config_dir = config_path.parent().ok_or_else(|| {
        "Unable to resolve config directory for provider catalog cache".to_string()
    })?;
    let checksum = compute_checksum(registry_url.trim());
    let key = checksum.trim_start_matches("sha256:");
    Ok(config_dir
        .join(REMOTE_PROVIDER_CATALOG_CACHE_DIR)
        .join(format!("{key}.json")))
}

pub(crate) fn load_remote_provider_catalog_cache(
    config_path: &Path,
    registry_url: &str,
) -> Result<Option<CachedRemoteProviderCatalog>, String> {
    let path = remote_provider_catalog_cache_path(config_path, registry_url)?;
    if !path.is_file() {
        return Ok(None);
    }

    let contents = fs::read_to_string(&path)
        .map_err(|error| format!("Unable to read provider catalog cache: {error}"))?;
    let cache: CachedRemoteProviderCatalog = serde_json::from_str(&contents)
        .map_err(|error| format!("Unable to parse provider catalog cache: {error}"))?;
    if cache.schema_version != REMOTE_PROVIDER_CATALOG_CACHE_SCHEMA_VERSION {
        return Err(format!(
            "Unsupported provider catalog cache schema: {}",
            cache.schema_version
        ));
    }
    if cache.registry_url != registry_url.trim() {
        return Err("Provider catalog cache registry URL does not match".to_string());
    }
    for entry in &cache.entries {
        validate_cached_catalog_entry(entry)?;
    }
    Ok(Some(cache))
}

pub(crate) fn save_remote_provider_catalog_cache(
    config_path: &Path,
    cache: &CachedRemoteProviderCatalog,
) -> Result<(), String> {
    if cache.schema_version != REMOTE_PROVIDER_CATALOG_CACHE_SCHEMA_VERSION {
        return Err("Refusing to save an unsupported provider catalog cache".to_string());
    }
    for entry in &cache.entries {
        validate_cached_catalog_entry(entry)?;
    }

    let path = remote_provider_catalog_cache_path(config_path, &cache.registry_url)?;
    let parent = path
        .parent()
        .ok_or_else(|| "Unable to resolve provider catalog cache directory".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Unable to create provider catalog cache directory: {error}"))?;

    let counter = CATALOG_TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "catalog.json".into());
    let temporary_path =
        path.with_file_name(format!(".{file_name}.{}.{counter}.tmp", std::process::id()));
    let contents = serde_json::to_string_pretty(cache)
        .map_err(|error| format!("Unable to serialize provider catalog cache: {error}"))?;

    let write_result = (|| {
        fs::write(&temporary_path, contents)
            .map_err(|error| format!("Unable to write provider catalog cache: {error}"))?;
        fs::rename(&temporary_path, &path)
            .map_err(|error| format!("Unable to replace provider catalog cache: {error}"))
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }
    write_result
}

#[derive(Debug, Clone, PartialEq)]
pub enum RemoteProviderError {
    Network(String),
    Http(u16),
    InvalidManifest(String),
    ChecksumMismatch { expected: String, actual: String },
    UnsupportedSchemaVersion(u8),
    RequiresAppVersion { required: String, current: String },
    RuntimeNotFound(String),
    Io(String),
}

impl std::fmt::Display for RemoteProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoteProviderError::Network(msg) => write!(f, "Network error: {msg}"),
            RemoteProviderError::Http(status) => write!(f, "HTTP error: {status}"),
            RemoteProviderError::InvalidManifest(msg) => write!(f, "Invalid manifest: {msg}"),
            RemoteProviderError::ChecksumMismatch { expected, actual } => {
                write!(f, "Checksum mismatch: expected {expected}, got {actual}")
            }
            RemoteProviderError::UnsupportedSchemaVersion(version) => {
                write!(f, "Unsupported schema version: {version}")
            }
            RemoteProviderError::RequiresAppVersion { required, current } => write!(
                f,
                "Provider requires QuotaBarWin {required} or newer; current version is {current}. Update QuotaBarWin before updating this provider."
            ),
            RemoteProviderError::RuntimeNotFound(runtime) => {
                write!(f, "Runtime not found: {runtime}")
            }
            RemoteProviderError::Io(msg) => write!(f, "IO error: {msg}"),
        }
    }
}

impl From<std::io::Error> for RemoteProviderError {
    fn from(error: std::io::Error) -> Self {
        RemoteProviderError::Io(error.to_string())
    }
}

fn validate_manifest(manifest: &ProviderManifest) -> Result<(), RemoteProviderError> {
    if !matches!(
        manifest.schema_version,
        LEGACY_PROVIDER_MANIFEST_SCHEMA_VERSION | BUILTIN_JS_PROVIDER_MANIFEST_SCHEMA_VERSION
    ) {
        return Err(RemoteProviderError::UnsupportedSchemaVersion(
            manifest.schema_version,
        ));
    }
    validate_minimum_app_version(manifest)?;
    if manifest.id.trim().is_empty() {
        return Err(RemoteProviderError::InvalidManifest(
            "missing id".to_string(),
        ));
    }
    if manifest.runtime.trim().is_empty() {
        return Err(RemoteProviderError::InvalidManifest(
            "missing runtime".to_string(),
        ));
    }
    if manifest.entry.trim().is_empty() {
        return Err(RemoteProviderError::InvalidManifest(
            "missing entry".to_string(),
        ));
    }
    if manifest.output.trim().is_empty() {
        return Err(RemoteProviderError::InvalidManifest(
            "missing output".to_string(),
        ));
    }
    validate_parameters(&manifest.parameters)?;
    if is_builtin_js_runtime(&manifest.runtime) {
        crate::builtin_js::validate_builtin_js_manifest(manifest)
            .map_err(RemoteProviderError::InvalidManifest)?;
    }
    // The engine's rules cover the auth block itself, including that only a
    // builtin-js manifest may declare one.
    if manifest.auth.is_some() {
        crate::provider_auth::validate_auth_spec(manifest)
            .map_err(RemoteProviderError::InvalidManifest)?;
    }
    Ok(())
}

fn validate_parameters(parameters: &[ProviderParameter]) -> Result<(), RemoteProviderError> {
    let invalid = |message| RemoteProviderError::InvalidManifest(message);
    let mut names = HashSet::new();
    for parameter in parameters {
        if parameter.name.is_empty()
            || !parameter
                .name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(invalid(
                "parameter names must use ASCII letters, numbers, underscores, or hyphens"
                    .to_string(),
            ));
        }
        // Environment variables and managed-secret paths are case-insensitive
        // on Windows, so case-only variants cannot represent separate fields.
        if !names.insert(parameter.name.to_ascii_lowercase()) {
            return Err(invalid(format!(
                "duplicate parameter name '{}' (names are case-insensitive)",
                parameter.name
            )));
        }
        let kind = parameter.kind.as_deref().unwrap_or("string");
        if !matches!(kind, "secret" | "string" | "number" | "select") {
            return Err(invalid(format!(
                "unsupported kind '{kind}' for parameter '{}'",
                parameter.name
            )));
        }
        let upper_name = parameter.name.to_ascii_uppercase();
        if kind == "secret"
            && (matches!(upper_name.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || ((upper_name.starts_with("COM") || upper_name.starts_with("LPT"))
                    && upper_name.len() == 4
                    && matches!(upper_name.as_bytes()[3], b'1'..=b'9')))
        {
            return Err(invalid(format!(
                "secret parameter '{}' cannot use a reserved Windows device name",
                parameter.name
            )));
        }
        if kind == "select" {
            let mut options = HashSet::new();
            if parameter.options.is_empty()
                || parameter
                    .options
                    .iter()
                    .any(|option| option.trim().is_empty() || !options.insert(option))
            {
                return Err(invalid(format!(
                    "select parameter '{}' needs non-empty, unique options",
                    parameter.name
                )));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_remote_manifest(manifest: &ProviderManifest) -> Result<(), RemoteProviderError> {
    validate_manifest(manifest)?;
    if is_builtin_js_runtime(&manifest.runtime)
        && manifest.schema_version != BUILTIN_JS_PROVIDER_MANIFEST_SCHEMA_VERSION
    {
        return Err(RemoteProviderError::InvalidManifest(
            "remote builtin-js manifests require schemaVersion 2 with minAppVersion so older apps reject the update before replacing their cached provider".to_string(),
        ));
    }
    Ok(())
}

fn validate_minimum_app_version(manifest: &ProviderManifest) -> Result<(), RemoteProviderError> {
    let minimum = manifest
        .min_app_version
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    if manifest.schema_version == LEGACY_PROVIDER_MANIFEST_SCHEMA_VERSION {
        if minimum.is_some() {
            return Err(RemoteProviderError::InvalidManifest(
                "minAppVersion requires schemaVersion 2".to_string(),
            ));
        }
        return Ok(());
    }

    let required = minimum.ok_or_else(|| {
        RemoteProviderError::InvalidManifest(
            "schemaVersion 2 requires a non-empty minAppVersion".to_string(),
        )
    })?;
    let required_version = Version::parse(required).map_err(|error| {
        RemoteProviderError::InvalidManifest(format!(
            "minAppVersion must be a SemVer version without a leading 'v': {error}"
        ))
    })?;
    let current_version = Version::parse(CURRENT_APP_VERSION).map_err(|error| {
        RemoteProviderError::InvalidManifest(format!(
            "current app version is not valid SemVer: {error}"
        ))
    })?;

    if current_version < required_version {
        return Err(RemoteProviderError::RequiresAppVersion {
            required: required.to_string(),
            current: CURRENT_APP_VERSION.to_string(),
        });
    }
    Ok(())
}

fn fetch_text(
    url: &str,
    per_provider_proxy: Option<&str>,
    global_proxy: Option<&ProxyConfig>,
    timeout: Duration,
) -> Result<String, RemoteProviderError> {
    let url = url.trim();

    if url.starts_with("http://") || url.starts_with("https://") {
        let client = build_http_client(per_provider_proxy, global_proxy, timeout)
            .map_err(RemoteProviderError::Network)?;
        let response = client
            .get(url)
            .send()
            .map_err(|error| RemoteProviderError::Network(redact_sensitive(&error.to_string())))?;
        let status = response.status();
        if !status.is_success() {
            return Err(RemoteProviderError::Http(status.as_u16()));
        }
        return response
            .text()
            .map_err(|error| RemoteProviderError::Network(error.to_string()));
    }

    if url.starts_with("file://") {
        let path = Path::new(&url[7..]);
        return fs::read_to_string(path)
            .map_err(|error| RemoteProviderError::Io(error.to_string()));
    }

    let path = Path::new(url);
    if path.is_file() {
        return fs::read_to_string(path)
            .map_err(|error| RemoteProviderError::Io(error.to_string()));
    }

    Err(RemoteProviderError::Network(format!(
        "unsupported URL or file path: {url}"
    )))
}

fn is_http_url(url: &str) -> bool {
    let url = url.trim();
    url.starts_with("http://") || url.starts_with("https://")
}

pub fn fetch_manifest_text(
    url: &str,
    per_provider_proxy: Option<&str>,
    global_proxy: Option<&ProxyConfig>,
    timeout: Duration,
) -> Result<String, RemoteProviderError> {
    fetch_text(url, per_provider_proxy, global_proxy, timeout)
}

pub fn parse_manifest(text: &str) -> Result<ProviderManifest, RemoteProviderError> {
    let manifest: ProviderManifest = serde_json::from_str(text)
        .map_err(|error| RemoteProviderError::InvalidManifest(error.to_string()))?;
    validate_remote_manifest(&manifest)?;
    Ok(manifest)
}

pub fn fetch_manifest(
    url: &str,
    per_provider_proxy: Option<&str>,
    global_proxy: Option<&ProxyConfig>,
    timeout: Duration,
) -> Result<ProviderManifest, RemoteProviderError> {
    let text = fetch_manifest_text(url, per_provider_proxy, global_proxy, timeout)?;
    parse_manifest(&text)
}

pub fn fetch_provider_registry(
    url: &str,
    per_provider_proxy: Option<&str>,
    global_proxy: Option<&ProxyConfig>,
    timeout: Duration,
) -> Result<ProviderRegistry, RemoteProviderError> {
    let text = fetch_text(url, per_provider_proxy, global_proxy, timeout)?;
    let registry: ProviderRegistry = serde_json::from_str(&text)
        .map_err(|error| RemoteProviderError::InvalidManifest(error.to_string()))?;
    if registry.schema_version != 1 {
        return Err(RemoteProviderError::UnsupportedSchemaVersion(
            registry.schema_version,
        ));
    }
    Ok(registry)
}

pub fn fetch_source(
    url: &str,
    per_provider_proxy: Option<&str>,
    global_proxy: Option<&ProxyConfig>,
    timeout: Duration,
) -> Result<String, RemoteProviderError> {
    fetch_text(url, per_provider_proxy, global_proxy, timeout)
}

fn resolve_relative_url(base_url: &str, relative: &str) -> String {
    let relative = relative.trim();
    if relative.starts_with("http://")
        || relative.starts_with("https://")
        || relative.starts_with("file://")
    {
        return relative.to_string();
    }

    if base_url.starts_with("http://") || base_url.starts_with("https://") {
        let base = base_url
            .rfind('/')
            .map(|index| &base_url[..index + 1])
            .unwrap_or(base_url);
        return format!("{base}{relative}");
    }

    let base_path = if base_url.starts_with("file://") {
        Path::new(&base_url[7..])
    } else {
        Path::new(base_url)
    };

    local_path_to_string(
        base_path
            .parent()
            .map(|parent| parent.join(relative))
            .unwrap_or_else(|| PathBuf::from(relative)),
    )
}

pub fn resolve_provider_url(registry_url: &str, provider_url: &str) -> String {
    resolve_relative_url(registry_url, provider_url)
}

pub fn resolve_source_url(manifest_url: &str, entry: &str) -> String {
    let entry = entry.trim();
    if entry.starts_with("http://") || entry.starts_with("https://") || entry.starts_with("file://")
    {
        return entry.to_string();
    }

    if manifest_url.starts_with("http://") || manifest_url.starts_with("https://") {
        let base = manifest_url
            .rfind('/')
            .map(|index| &manifest_url[..index + 1])
            .unwrap_or(manifest_url);
        return format!("{base}{entry}");
    }

    let manifest_path = if manifest_url.starts_with("file://") {
        Path::new(&manifest_url[7..])
    } else {
        Path::new(manifest_url)
    };

    local_path_to_string(
        manifest_path
            .parent()
            .map(|parent| parent.join(entry))
            .unwrap_or_else(|| PathBuf::from(entry)),
    )
}

fn local_path_to_string(path: PathBuf) -> String {
    let path = path.to_string_lossy().to_string();
    if cfg!(windows) {
        path.replace('/', "\\")
    } else {
        path
    }
}

pub(crate) fn source_file_name(entry: &str) -> String {
    entry
        .rsplit('/')
        .next()
        .unwrap_or(entry)
        .rsplit('\\')
        .next()
        .unwrap_or(entry)
        .to_string()
}

pub fn compute_checksum(source: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

/// Decides whether a fetched manifest offers an update for an installed
/// Provider. The source checksum stays authoritative, but a manifest that
/// only bumps its version (unchanged source) is also an update so the
/// installed metadata can catch up with the registry.
pub fn update_is_available(
    new_checksum: Option<&str>,
    trusted_checksum: Option<&str>,
    current_version: Option<&str>,
    new_version: Option<&str>,
) -> bool {
    let checksum_changed = match (new_checksum, trusted_checksum) {
        (Some(new), Some(trusted)) => new != trusted,
        (Some(_), None) => true,
        (None, _) => false,
    };
    if checksum_changed {
        return true;
    }
    version_is_newer(new_version, current_version)
}

fn parse_version_components(version: &str) -> Option<Vec<u64>> {
    let core = version.trim().split(['-', '+']).next()?.trim();
    if core.is_empty() {
        return None;
    }
    let mut components = Vec::new();
    for part in core.split('.') {
        if part.is_empty() {
            return None;
        }
        components.push(part.parse::<u64>().ok()?);
    }
    Some(components)
}

fn version_is_newer(new_version: Option<&str>, current_version: Option<&str>) -> bool {
    let (Some(new_version), Some(current_version)) = (new_version, current_version) else {
        return false;
    };
    // Versions that do not parse as dotted numerals fall back to the
    // checksum-only decision instead of forcing or masking an update.
    let (Some(new_parts), Some(current_parts)) = (
        parse_version_components(new_version),
        parse_version_components(current_version),
    ) else {
        return false;
    };
    for index in 0..new_parts.len().max(current_parts.len()) {
        let new_part = new_parts.get(index).copied().unwrap_or(0);
        let current_part = current_parts.get(index).copied().unwrap_or(0);
        if new_part != current_part {
            return new_part > current_part;
        }
    }
    false
}

pub fn verify_checksum(source: &str, expected: &str) -> Result<(), RemoteProviderError> {
    let actual = compute_checksum(source);
    if actual != expected {
        return Err(RemoteProviderError::ChecksumMismatch {
            expected: expected.to_string(),
            actual,
        });
    }
    Ok(())
}

/// Serialized files that make up one provider cache generation.
pub(crate) struct CacheFiles {
    pub manifest_json: String,
    pub source_name: String,
    pub source: String,
    pub meta_json: String,
}

/// Builds the cache files for `manifest`/`source` without writing anything.
///
/// Existing `.meta.json` (etag/installed_at) is preserved; it is resolved
/// through the current generation pointer when present.
pub(crate) fn build_cache_files(
    provider_dir: &Path,
    manifest_url: &str,
    manifest: &ProviderManifest,
    source: &str,
    resolved_runtime: Option<&Path>,
) -> Result<CacheFiles, RemoteProviderError> {
    let now = chrono::Utc::now().to_rfc3339();
    let existing_meta = load_cached_meta(provider_dir).ok().flatten();
    let source_name = source_file_name(&manifest.entry);
    let manifest_json = serde_json::to_string_pretty(manifest)
        .map_err(|error| RemoteProviderError::Io(error.to_string()))?;
    let meta = RemoteProviderMeta {
        etag: existing_meta.as_ref().and_then(|meta| meta.etag.clone()),
        last_check_at: Some(now.clone()),
        checksum: Some(compute_checksum(source)),
        version: manifest.version.clone(),
        installed_at: existing_meta
            .as_ref()
            .and_then(|meta| meta.installed_at.clone())
            .or_else(|| Some(now.clone())),
        updated_at: Some(now),
        source_url: resolve_source_url(manifest_url, &manifest.entry),
        resolved_runtime: resolved_runtime.map(|path| path.display().to_string()),
    };
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|error| RemoteProviderError::Io(error.to_string()))?;

    Ok(CacheFiles {
        manifest_json,
        source_name,
        source: source.to_string(),
        meta_json,
    })
}

#[allow(dead_code)] // retained for legacy-layout tests; production writes via build_cache_files
pub fn cache_remote_provider(
    cache_dir: &Path,
    id: &str,
    manifest_url: &str,
    manifest: &ProviderManifest,
    source: &str,
    resolved_runtime: Option<&Path>,
) -> Result<PathBuf, RemoteProviderError> {
    let provider_dir = cache_dir.join(id);
    fs::create_dir_all(&provider_dir)?;
    let files = build_cache_files(
        &provider_dir,
        manifest_url,
        manifest,
        source,
        resolved_runtime,
    )?;

    // A cache that already uses the generation layout must keep using it;
    // otherwise the pointer would keep readers on a stale generation. New
    // caches stay in the legacy layout until the next startup migration.
    let uses_generations = match crate::provider_cache_generation::resolve_current(&provider_dir) {
        Ok(current) => current.is_some(),
        Err(error) => return Err(RemoteProviderError::Io(error)),
    };
    if uses_generations {
        crate::provider_cache_generation::publish_generation(
            &provider_dir,
            &[
                ("provider.json", files.manifest_json.as_bytes()),
                (files.source_name.as_str(), files.source.as_bytes()),
                (".meta.json", files.meta_json.as_bytes()),
            ],
        )
        .map_err(RemoteProviderError::Io)?;
        return Ok(provider_dir);
    }

    let manifest_path = provider_dir.join("provider.json");
    let source_path = provider_dir.join(&files.source_name);

    if source_path.exists() {
        let backup_path = provider_dir.join(format!("{}.bak", files.source_name));
        fs::copy(&source_path, &backup_path)?;
    }

    fs::write(&manifest_path, files.manifest_json)?;
    fs::write(&source_path, files.source)?;
    fs::write(provider_dir.join(".meta.json"), files.meta_json)?;

    Ok(provider_dir)
}

pub fn load_cached_manifest(provider_dir: &Path) -> Result<ProviderManifest, RemoteProviderError> {
    // New-layout caches resolve through `current.json`; legacy caches fall back
    // to the provider directory itself.
    let cache_root = crate::provider_cache_generation::resolve_cache_root(provider_dir)
        .map_err(RemoteProviderError::Io)?;
    let manifest_path = cache_root.join("provider.json");
    let contents = fs::read_to_string(&manifest_path)?;
    let manifest = serde_json::from_str(&contents)
        .map_err(|error| RemoteProviderError::InvalidManifest(error.to_string()))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

pub fn load_cached_meta(
    provider_dir: &Path,
) -> Result<Option<RemoteProviderMeta>, RemoteProviderError> {
    let cache_root = crate::provider_cache_generation::resolve_cache_root(provider_dir)
        .map_err(RemoteProviderError::Io)?;
    let meta_path = cache_root.join(".meta.json");
    if !meta_path.exists() {
        return Ok(None);
    }
    let contents = fs::read_to_string(&meta_path)?;
    let meta = serde_json::from_str(&contents)
        .map_err(|error| RemoteProviderError::InvalidManifest(error.to_string()))?;
    Ok(Some(meta))
}

pub fn resolve_runtime(runtime: &str) -> Result<PathBuf, RemoteProviderError> {
    let candidate = if looks_like_absolute_path(runtime) {
        PathBuf::from(runtime)
    } else {
        find_executable_in_path(runtime)
            .ok_or_else(|| RemoteProviderError::RuntimeNotFound(runtime.to_string()))?
    };

    if !candidate.exists() {
        return Err(RemoteProviderError::RuntimeNotFound(runtime.to_string()));
    }

    Ok(candidate)
}

fn looks_like_absolute_path(runtime: &str) -> bool {
    runtime.contains('/') || runtime.contains('\\') || runtime.ends_with(".exe")
}

fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for extension in ["", ".exe", ".cmd", ".bat"] {
            let candidate = dir.join(format!("{name}{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn validate_runtime_executable(path: &Path) -> Result<(), RemoteProviderError> {
    for flag in ["--version", "--help"] {
        match run_runtime_check(path, flag) {
            Ok(true) => return Ok(()),
            Ok(false) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(RemoteProviderError::RuntimeNotFound(
        path.display().to_string(),
    ))
}

fn run_runtime_check(path: &Path, flag: &str) -> Result<bool, RemoteProviderError> {
    let mut command = Command::new(path);
    command
        .arg(flag)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command
        .spawn()
        .map_err(|error| RemoteProviderError::RuntimeNotFound(error.to_string()))?;

    let timeout = Duration::from_secs(5);
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    return Ok(false);
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(RemoteProviderError::RuntimeNotFound(error.to_string())),
        }
    }
}

#[allow(dead_code)]
pub fn ensure_runtime_resolved(
    runtime: &str,
    resolved_runtime: Option<&str>,
) -> Result<PathBuf, RemoteProviderError> {
    if let Some(path) = resolved_runtime {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
    }
    resolve_runtime(runtime)
}

pub fn check_update(
    provider_dir: &Path,
    manifest_url: &str,
    per_provider_proxy: Option<&str>,
    global_proxy: Option<&ProxyConfig>,
    trusted_checksum: Option<&str>,
    timeout: Duration,
) -> Result<UpdateInfo, RemoteProviderError> {
    let meta_path = provider_dir.join(".meta.json");
    let existing_meta: Option<RemoteProviderMeta> = if meta_path.exists() {
        let contents = fs::read_to_string(&meta_path)?;
        serde_json::from_str(&contents)
            .map_err(|error| RemoteProviderError::InvalidManifest(error.to_string()))?
    } else {
        None
    };

    let (text, new_etag) = if is_http_url(manifest_url) {
        let client = build_http_client(per_provider_proxy, global_proxy, timeout)
            .map_err(RemoteProviderError::Network)?;
        let mut request = client.get(manifest_url);
        if let Some(etag) = existing_meta.as_ref().and_then(|meta| meta.etag.as_ref()) {
            request = request.header("If-None-Match", etag.clone());
        }

        let response = request
            .send()
            .map_err(|error| RemoteProviderError::Network(redact_sensitive(&error.to_string())))?;
        let status = response.status();

        if status.as_u16() == 304 {
            let checked_at = chrono::Utc::now().to_rfc3339();
            return Ok(UpdateInfo {
                id: provider_dir
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string(),
                available: false,
                new_checksum: None,
                update_manifest_url: None,
                current_version: existing_meta.as_ref().and_then(|meta| meta.version.clone()),
                new_version: existing_meta.as_ref().and_then(|meta| meta.version.clone()),
                checked_at: Some(checked_at),
            });
        }

        if !status.is_success() {
            return Err(RemoteProviderError::Http(status.as_u16()));
        }

        let new_etag = response
            .headers()
            .get("etag")
            .and_then(|value| value.to_str().ok().map(|s| s.to_string()));
        let text = response
            .text()
            .map_err(|error| RemoteProviderError::Network(error.to_string()))?;
        (text, new_etag)
    } else {
        (
            fetch_manifest_text(manifest_url, per_provider_proxy, global_proxy, timeout)?,
            None,
        )
    };
    let manifest: ProviderManifest = serde_json::from_str(&text)
        .map_err(|error| RemoteProviderError::InvalidManifest(error.to_string()))?;
    validate_remote_manifest(&manifest)?;

    let new_checksum = manifest.checksums.source.clone();
    let checked_at = chrono::Utc::now().to_rfc3339();
    let source_url = resolve_source_url(manifest_url, &manifest.entry);
    let mut meta = existing_meta.unwrap_or_else(|| RemoteProviderMeta {
        etag: None,
        last_check_at: None,
        checksum: trusted_checksum.map(|value| value.to_string()),
        version: None,
        installed_at: None,
        updated_at: None,
        source_url: source_url.clone(),
        resolved_runtime: None,
    });
    let current_version = meta.version.clone();
    let available = update_is_available(
        new_checksum.as_deref(),
        trusted_checksum,
        current_version.as_deref(),
        manifest.version.as_deref(),
    );
    meta.etag = new_etag;
    meta.last_check_at = Some(checked_at.clone());
    meta.source_url = source_url;
    if !available && new_checksum.as_deref() == trusted_checksum {
        meta.version = manifest.version.clone();
        let manifest_path = provider_dir.join("provider.json");
        let manifest_json = serde_json::to_string_pretty(&manifest)
            .map_err(|error| RemoteProviderError::Io(error.to_string()))?;
        fs::write(manifest_path, manifest_json)?;
    }

    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|error| RemoteProviderError::Io(error.to_string()))?;
    fs::write(&meta_path, meta_json)?;

    Ok(UpdateInfo {
        id: manifest.id,
        available,
        new_checksum,
        update_manifest_url: None,
        current_version,
        new_version: manifest.version,
        checked_at: Some(checked_at),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    fn path_env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn resolve_source_url_with_relative_entry() {
        let manifest = "https://example.com/providers/kimi-coding/provider.json";
        assert_eq!(
            resolve_source_url(manifest, "provider.cjs"),
            "https://example.com/providers/kimi-coding/provider.cjs"
        );
    }

    #[test]
    fn resolve_source_url_with_absolute_entry() {
        let manifest = "https://example.com/providers/kimi-coding/provider.json";
        assert_eq!(
            resolve_source_url(manifest, "https://other.example.com/script.js"),
            "https://other.example.com/script.js"
        );
    }

    #[test]
    fn source_file_name_extracts_last_segment() {
        assert_eq!(source_file_name("provider.cjs"), "provider.cjs");
        assert_eq!(
            source_file_name("https://example.com/dir/provider.cjs"),
            "provider.cjs"
        );
    }

    #[test]
    fn compute_checksum_is_stable() {
        let source = "console.log('hello');";
        let checksum = compute_checksum(source);
        assert!(checksum.starts_with("sha256:"));
        assert_eq!(checksum.len(), 7 + 64);
    }

    #[test]
    fn verify_checksum_matches() {
        let source = "console.log('hello');";
        let checksum = compute_checksum(source);
        assert!(verify_checksum(source, &checksum).is_ok());
    }

    #[test]
    fn verify_checksum_mismatch() {
        let result = verify_checksum("console.log('hello');", "sha256:deadbeef");
        assert!(matches!(
            result,
            Err(RemoteProviderError::ChecksumMismatch { .. })
        ));
    }

    #[test]
    fn validate_manifest_rejects_bad_schema_version() {
        let manifest = ProviderManifest {
            schema_version: 3,
            id: "x".to_string(),
            display_name: "X".to_string(),
            version: None,
            description: None,
            min_app_version: None,
            runtime: "node".to_string(),
            entry: "x.cjs".to_string(),
            required_env_vars: vec![],
            output: "provider-snapshot-v1".to_string(),
            permissions: vec![],
            default_config: ManifestDefaultConfig::default(),
            parameters: vec![],
            auth: None,
            checksums: Checksums::default(),
        };
        assert!(matches!(
            validate_manifest(&manifest),
            Err(RemoteProviderError::UnsupportedSchemaVersion(3))
        ));
    }

    #[test]
    fn schema_two_requires_a_compatible_minimum_app_version() {
        let valid = parse_manifest(&format!(
            r#"{{"schemaVersion":2,"id":"current","displayName":"Current","minAppVersion":"{CURRENT_APP_VERSION}","runtime":"node","entry":"provider.cjs","output":"provider-snapshot-v1"}}"#
        ));
        assert!(valid.is_ok());

        let missing_minimum = parse_manifest(
            r#"{"schemaVersion":2,"id":"missing","displayName":"Missing","runtime":"node","entry":"provider.cjs","output":"provider-snapshot-v1"}"#,
        );
        assert!(matches!(
            missing_minimum,
            Err(RemoteProviderError::InvalidManifest(message)) if message.contains("minAppVersion")
        ));

        let too_new = parse_manifest(
            r#"{"schemaVersion":2,"id":"future","displayName":"Future","minAppVersion":"999.0.0","runtime":"node","entry":"provider.cjs","output":"provider-snapshot-v1"}"#,
        );
        assert!(matches!(
            too_new,
            Err(RemoteProviderError::RequiresAppVersion { required, current })
                if required == "999.0.0" && current == CURRENT_APP_VERSION
        ));

        let legacy_with_minimum = parse_manifest(
            r#"{"schemaVersion":1,"id":"legacy","displayName":"Legacy","minAppVersion":"1.1.0","runtime":"node","entry":"provider.cjs","output":"provider-snapshot-v1"}"#,
        );
        assert!(matches!(
            legacy_with_minimum,
            Err(RemoteProviderError::InvalidManifest(message)) if message.contains("schemaVersion 2")
        ));
    }

    #[test]
    fn validate_manifest_rejects_empty_id() {
        let manifest = ProviderManifest {
            schema_version: 1,
            id: "   ".to_string(),
            display_name: "X".to_string(),
            version: None,
            description: None,
            min_app_version: None,
            runtime: "node".to_string(),
            entry: "x.cjs".to_string(),
            required_env_vars: vec![],
            output: "provider-snapshot-v1".to_string(),
            permissions: vec![],
            default_config: ManifestDefaultConfig::default(),
            parameters: vec![],
            auth: None,
            checksums: Checksums::default(),
        };
        assert!(matches!(
            validate_manifest(&manifest),
            Err(RemoteProviderError::InvalidManifest(_))
        ));
    }

    fn manifest_with_parameters(
        parameters: serde_json::Value,
    ) -> Result<ProviderManifest, RemoteProviderError> {
        parse_manifest(
            &serde_json::json!({
                "schemaVersion": 1,
                "id": "parameter-test",
                "displayName": "Parameter test",
                "runtime": "node",
                "entry": "provider.cjs",
                "output": "provider-snapshot-v1",
                "parameters": parameters
            })
            .to_string(),
        )
    }

    #[test]
    fn validate_manifest_accepts_zero_or_multiple_parameters() {
        assert!(manifest_with_parameters(serde_json::json!([])).is_ok());
        assert!(manifest_with_parameters(serde_json::json!([
            { "name": "API_KEY", "kind": "secret", "required": true },
            { "name": "OPTIONAL_KEY", "kind": "secret" },
            { "name": "region-name" },
            { "name": "0_RETRIES", "kind": "number", "defaultValue": "3" },
            { "name": "MODE", "kind": "select", "options": ["fast", "safe"] }
        ]))
        .is_ok());
    }

    #[test]
    fn validate_manifest_rejects_invalid_parameter_names() {
        for name in ["", " ", "API KEY", "API/KEY", "API\\KEY", "API.KEY", "密钥"] {
            let result = manifest_with_parameters(serde_json::json!([
                { "name": name, "kind": "secret" }
            ]));
            assert!(
                matches!(result, Err(RemoteProviderError::InvalidManifest(message)) if message.contains("parameter names")),
                "invalid parameter name {name:?} must be rejected"
            );
        }
    }

    #[test]
    fn validate_manifest_rejects_duplicate_parameter_names_including_case_variants() {
        for duplicate in ["API_KEY", "api_key"] {
            let result = manifest_with_parameters(serde_json::json!([
                { "name": "API_KEY", "kind": "secret" },
                { "name": duplicate, "kind": "secret" }
            ]));
            assert!(
                matches!(result, Err(RemoteProviderError::InvalidManifest(message)) if message.contains("duplicate parameter name"))
            );
        }
    }

    #[test]
    fn validate_manifest_rejects_unknown_parameter_kinds() {
        for kind in ["", "password", "boolean"] {
            let result = manifest_with_parameters(serde_json::json!([
                { "name": "KEY", "kind": kind }
            ]));
            assert!(
                matches!(result, Err(RemoteProviderError::InvalidManifest(message)) if message.contains("unsupported kind"))
            );
        }
    }

    #[test]
    fn validate_manifest_rejects_windows_device_names_for_secret_files() {
        for name in ["CON", "prn", "Aux", "NUL", "COM1", "LPT9"] {
            let result = manifest_with_parameters(serde_json::json!([
                { "name": name, "kind": "secret" }
            ]));
            assert!(
                matches!(result, Err(RemoteProviderError::InvalidManifest(message)) if message.contains("reserved Windows device name"))
            );
        }
        assert!(manifest_with_parameters(serde_json::json!([
            { "name": "NUL", "kind": "string" },
            { "name": "COM10", "kind": "secret" }
        ]))
        .is_ok());
    }

    #[test]
    fn validate_manifest_rejects_unusable_select_options() {
        for options in [
            serde_json::json!([]),
            serde_json::json!([""]),
            serde_json::json!([" "]),
            serde_json::json!(["fast", "fast"]),
        ] {
            let result = manifest_with_parameters(serde_json::json!([
                { "name": "MODE", "kind": "select", "options": options }
            ]));
            assert!(
                matches!(result, Err(RemoteProviderError::InvalidManifest(message)) if message.contains("unique options"))
            );
        }
    }

    #[test]
    fn builtin_js_manifest_requires_declared_capabilities() {
        let legacy_builtin = parse_manifest(
            r#"{"schemaVersion":1,"id":"legacy-builtin","displayName":"Legacy builtin","runtime":"builtin-js","entry":"provider.js","output":"provider-snapshot-v1","permissions":["net:https"]}"#,
        );
        assert!(matches!(
            legacy_builtin,
            Err(RemoteProviderError::InvalidManifest(message)) if message.contains("schemaVersion 2")
        ));

        let invalid = parse_manifest(
            r#"{"schemaVersion":2,"id":"builtin","displayName":"Builtin","minAppVersion":"1.1.0","runtime":"builtin-js","entry":"provider.js","requiredEnvVars":["API_TOKEN"],"output":"provider-snapshot-v1"}"#,
        );
        assert!(matches!(
            invalid,
            Err(RemoteProviderError::InvalidManifest(message)) if message.contains("env:API_TOKEN")
        ));

        let valid = parse_manifest(
            r#"{"schemaVersion":2,"id":"builtin","displayName":"Builtin","minAppVersion":"1.1.0","runtime":"builtin-js","entry":"provider.js","requiredEnvVars":["API_TOKEN"],"output":"provider-snapshot-v1","permissions":["env:API_TOKEN","net:https://api.example.test"]}"#,
        )
        .expect("valid builtin manifest");
        assert!(is_builtin_js_runtime(&valid.runtime));
    }

    #[test]
    fn cached_legacy_builtin_manifest_remains_loadable_during_upgrade() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider_dir = temp.path().join("legacy-builtin");
        fs::create_dir_all(&provider_dir).expect("create provider dir");
        fs::write(
            provider_dir.join("provider.json"),
            r#"{"schemaVersion":1,"id":"legacy-builtin","displayName":"Legacy builtin","runtime":"builtin-js","entry":"provider.js","output":"provider-snapshot-v1","permissions":["net:https"]}"#,
        )
        .expect("write legacy manifest");

        let manifest = load_cached_manifest(&provider_dir).expect("load legacy cache");
        assert!(is_builtin_js_runtime(&manifest.runtime));
        assert!(matches!(
            parse_manifest(
                r#"{"schemaVersion":1,"id":"legacy-builtin","displayName":"Legacy builtin","runtime":"builtin-js","entry":"provider.js","output":"provider-snapshot-v1","permissions":["net:https"]}"#
            ),
            Err(RemoteProviderError::InvalidManifest(message)) if message.contains("schemaVersion 2")
        ));
    }

    #[test]
    fn cache_round_trip() {
        let temp = tempfile::tempdir().expect("temp dir");
        let manifest = ProviderManifest {
            schema_version: 1,
            id: "kimi-coding".to_string(),
            display_name: "Kimi Coding".to_string(),
            version: Some("1.0.0".to_string()),
            description: None,
            min_app_version: None,
            runtime: "node".to_string(),
            entry: "provider.cjs".to_string(),
            required_env_vars: vec!["KIMI_API_KEY".to_string()],
            output: "provider-snapshot-v1".to_string(),
            permissions: vec![],
            default_config: ManifestDefaultConfig::default(),
            parameters: vec![],
            auth: None,
            checksums: Checksums {
                source: Some(compute_checksum("// source")),
            },
        };
        let dir = cache_remote_provider(
            temp.path(),
            "kimi-coding",
            "https://example.com/provider.json",
            &manifest,
            "// source",
            None,
        )
        .expect("cache provider");

        let loaded = load_cached_manifest(&dir).expect("load manifest");
        assert_eq!(loaded.id, "kimi-coding");

        let meta = load_cached_meta(&dir)
            .expect("load meta")
            .expect("meta exists");
        assert_eq!(meta.source_url, "https://example.com/provider.cjs");
        assert!(meta.checksum.is_some());
    }

    #[test]
    fn cache_remote_provider_keeps_a_migrated_cache_on_the_generation_layout() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut manifest = ProviderManifest {
            schema_version: 1,
            id: "kimi-coding".to_string(),
            display_name: "Kimi Coding".to_string(),
            version: Some("1.0.0".to_string()),
            description: None,
            min_app_version: None,
            runtime: "node".to_string(),
            entry: "provider.cjs".to_string(),
            required_env_vars: vec![],
            output: "provider-snapshot-v1".to_string(),
            permissions: vec![],
            default_config: ManifestDefaultConfig::default(),
            parameters: vec![],
            auth: None,
            checksums: Checksums {
                source: Some(compute_checksum("// source v1")),
            },
        };

        let dir = cache_remote_provider(
            temp.path(),
            "kimi-coding",
            "https://example.com/provider.json",
            &manifest,
            "// source v1",
            None,
        )
        .expect("legacy cache");

        let migration = crate::provider_cache_generation::migrate_legacy_cache(&dir)
            .expect("migrate legacy cache");
        let first_generation = match migration {
            crate::provider_cache_generation::LegacyMigration::Migrated { generation } => {
                generation
            }
            other => panic!("expected migration, got {other:?}"),
        };

        manifest.version = Some("2.0.0".to_string());
        manifest.checksums.source = Some(compute_checksum("// source v2"));
        cache_remote_provider(
            temp.path(),
            "kimi-coding",
            "https://example.com/provider.json",
            &manifest,
            "// source v2",
            None,
        )
        .expect("update migrated cache");

        let current = crate::provider_cache_generation::resolve_current(&dir)
            .expect("resolve")
            .expect("pointer");
        assert_ne!(current.generation, first_generation);
        assert_eq!(
            fs::read_to_string(current.dir.join("provider.cjs")).expect("new source"),
            "// source v2"
        );
        assert_eq!(
            load_cached_manifest(&dir)
                .expect("load manifest")
                .version
                .as_deref(),
            Some("2.0.0")
        );
        // The legacy files stay untouched for rollback.
        assert_eq!(
            fs::read_to_string(dir.join("provider.cjs")).expect("legacy source"),
            "// source v1"
        );
    }

    #[test]
    fn check_update_flags_version_only_bumps() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = "// source";
        let source_checksum = compute_checksum(source);
        let manifest_path = temp.path().join("provider.json");

        let old_manifest = ProviderManifest {
            schema_version: 1,
            id: "local".to_string(),
            display_name: "Local".to_string(),
            version: Some("1.0.0".to_string()),
            description: None,
            min_app_version: None,
            runtime: "node".to_string(),
            entry: "provider.cjs".to_string(),
            required_env_vars: vec![],
            output: "provider-snapshot-v1".to_string(),
            permissions: vec![],
            default_config: ManifestDefaultConfig::default(),
            parameters: vec![],
            auth: None,
            checksums: Checksums {
                source: Some(source_checksum.clone()),
            },
        };
        let provider_dir = cache_remote_provider(
            temp.path(),
            "local",
            &manifest_path.to_string_lossy(),
            &old_manifest,
            source,
            None,
        )
        .expect("cache old provider");

        let mut new_manifest = old_manifest.clone();
        new_manifest.version = Some("1.0.1".to_string());
        new_manifest.parameters = vec![ProviderParameter {
            name: "QBWIN_PROXY_URL".to_string(),
            label: Some("Provider proxy URL".to_string()),
            kind: Some("string".to_string()),
            required: false,
            default_value: None,
            placeholder: Some("http://127.0.0.1:7890".to_string()),
            description: Some("Optional proxy".to_string()),
            options: vec![],
            help_url: None,
            advanced: false,
        }];
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&new_manifest).expect("manifest json"),
        )
        .expect("write new manifest");

        let update = check_update(
            &provider_dir,
            &manifest_path.to_string_lossy(),
            None,
            None,
            Some(&source_checksum),
            Duration::from_secs(1),
        )
        .expect("check local update");

        assert!(update.available);
        assert_eq!(update.current_version.as_deref(), Some("1.0.0"));
        assert_eq!(update.new_version.as_deref(), Some("1.0.1"));

        let cached = load_cached_manifest(&provider_dir).expect("load cached manifest");
        assert_eq!(cached.version.as_deref(), Some("1.0.0"));
        assert!(cached.parameters.is_empty());
    }

    #[test]
    fn check_update_refreshes_metadata_when_source_and_version_unchanged() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = "// source";
        let source_checksum = compute_checksum(source);
        let manifest_path = temp.path().join("provider.json");

        let old_manifest = ProviderManifest {
            schema_version: 1,
            id: "local".to_string(),
            display_name: "Local".to_string(),
            version: Some("1.0.0".to_string()),
            description: None,
            min_app_version: None,
            runtime: "node".to_string(),
            entry: "provider.cjs".to_string(),
            required_env_vars: vec![],
            output: "provider-snapshot-v1".to_string(),
            permissions: vec![],
            default_config: ManifestDefaultConfig::default(),
            parameters: vec![],
            auth: None,
            checksums: Checksums {
                source: Some(source_checksum.clone()),
            },
        };
        let provider_dir = cache_remote_provider(
            temp.path(),
            "local",
            &manifest_path.to_string_lossy(),
            &old_manifest,
            source,
            None,
        )
        .expect("cache old provider");

        let mut new_manifest = old_manifest.clone();
        new_manifest.parameters = vec![ProviderParameter {
            name: "QBWIN_PROXY_URL".to_string(),
            label: Some("Provider proxy URL".to_string()),
            kind: Some("string".to_string()),
            required: false,
            default_value: None,
            placeholder: Some("http://127.0.0.1:7890".to_string()),
            description: Some("Optional proxy".to_string()),
            options: vec![],
            help_url: None,
            advanced: false,
        }];
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&new_manifest).expect("manifest json"),
        )
        .expect("write new manifest");

        let update = check_update(
            &provider_dir,
            &manifest_path.to_string_lossy(),
            None,
            None,
            Some(&source_checksum),
            Duration::from_secs(1),
        )
        .expect("check local update");

        assert!(!update.available);
        assert_eq!(update.new_version.as_deref(), Some("1.0.0"));

        let cached = load_cached_manifest(&provider_dir).expect("load refreshed manifest");
        assert_eq!(cached.parameters.len(), 1);
        assert_eq!(cached.parameters[0].name, "QBWIN_PROXY_URL");
    }

    #[test]
    fn update_is_available_accepts_version_only_bumps() {
        let checksum = Some("sha256:identical");
        let trusted = Some("sha256:identical");

        assert!(update_is_available(
            checksum,
            trusted,
            Some("1.1.0"),
            Some("1.2.0")
        ));
        assert!(update_is_available(
            checksum,
            trusted,
            Some("1.9"),
            Some("2.0.0")
        ));
        assert!(!update_is_available(
            checksum,
            trusted,
            Some("1.2.0"),
            Some("1.2.0")
        ));
        assert!(!update_is_available(
            checksum,
            trusted,
            Some("1.2.0"),
            Some("1.1.0")
        ));
        assert!(!update_is_available(
            checksum,
            trusted,
            Some("1.2.0"),
            Some("1.2.0-rc.1")
        ));
        // Missing or unparseable versions fall back to the checksum decision.
        assert!(!update_is_available(checksum, trusted, None, Some("9.9.9")));
        assert!(!update_is_available(
            checksum,
            trusted,
            Some("abc"),
            Some("9.9.9")
        ));
        assert!(update_is_available(
            Some("sha256:new"),
            trusted,
            Some("2.0.0"),
            Some("1.0.0")
        ));
    }

    #[test]
    fn incompatible_schema_two_update_leaves_cached_provider_untouched() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = "// source";
        let source_checksum = compute_checksum(source);
        let manifest_path = temp.path().join("provider.json");
        let installed_manifest = ProviderManifest {
            schema_version: LEGACY_PROVIDER_MANIFEST_SCHEMA_VERSION,
            id: "local".to_string(),
            display_name: "Local".to_string(),
            version: Some("1.0.0".to_string()),
            description: None,
            min_app_version: None,
            runtime: "node".to_string(),
            entry: "provider.cjs".to_string(),
            required_env_vars: vec![],
            output: "provider-snapshot-v1".to_string(),
            permissions: vec![],
            default_config: ManifestDefaultConfig::default(),
            parameters: vec![],
            auth: None,
            checksums: Checksums {
                source: Some(source_checksum.clone()),
            },
        };
        let provider_dir = cache_remote_provider(
            temp.path(),
            "local",
            &manifest_path.to_string_lossy(),
            &installed_manifest,
            source,
            None,
        )
        .expect("cache installed provider");

        let mut incompatible_manifest = installed_manifest.clone();
        incompatible_manifest.schema_version = BUILTIN_JS_PROVIDER_MANIFEST_SCHEMA_VERSION;
        incompatible_manifest.min_app_version = Some("999.0.0".to_string());
        incompatible_manifest.version = Some("2.0.0".to_string());
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&incompatible_manifest).expect("manifest json"),
        )
        .expect("write incompatible manifest");

        let result = check_update(
            &provider_dir,
            &manifest_path.to_string_lossy(),
            None,
            None,
            Some(&source_checksum),
            Duration::from_secs(1),
        );
        assert!(matches!(
            result,
            Err(RemoteProviderError::RequiresAppVersion { required, .. }) if required == "999.0.0"
        ));

        let cached = load_cached_manifest(&provider_dir).expect("load cached manifest");
        assert_eq!(
            cached.schema_version,
            LEGACY_PROVIDER_MANIFEST_SCHEMA_VERSION
        );
        assert_eq!(cached.version.as_deref(), Some("1.0.0"));
    }

    #[test]
    fn resolve_runtime_finds_executable_in_path() {
        let _guard = path_env_lock().lock().expect("path env lock");
        let temp = tempfile::tempdir().expect("temp dir");
        let runtime_name = "quotabarwin_test_runtime";
        let script_path = temp.path().join(format!("{runtime_name}.cmd"));
        fs::write(&script_path, "@echo off\necho 1.0.0\n").expect("write test runtime");

        let original_path = std::env::var_os("PATH");
        let mut paths: Vec<PathBuf> =
            std::env::split_paths(&original_path.clone().unwrap_or_default()).collect();
        paths.push(temp.path().to_path_buf());
        let new_path = std::env::join_paths(paths).expect("join paths");
        std::env::set_var("PATH", &new_path);

        let resolved = resolve_runtime(runtime_name).expect("resolve runtime");
        assert_eq!(resolved, script_path);

        if let Some(path) = original_path {
            std::env::set_var("PATH", path);
        } else {
            std::env::remove_var("PATH");
        }
    }

    #[test]
    fn ensure_runtime_resolved_uses_existing_path() {
        let temp = tempfile::tempdir().expect("temp dir");
        let fake = temp.path().join("node.exe");
        fs::write(&fake, "").expect("write fake");
        let path_str = fake.display().to_string();
        let resolved = ensure_runtime_resolved("node", Some(&path_str)).expect("resolved");
        assert_eq!(resolved, fake);
    }

    #[test]
    fn ensure_runtime_resolved_falls_back_when_missing() {
        let _guard = path_env_lock().lock().expect("path env lock");
        let temp = tempfile::tempdir().expect("temp dir");
        let runtime_name = "quotabarwin_fallback_runtime";
        let script_path = temp.path().join(format!("{runtime_name}.cmd"));
        fs::write(&script_path, "@echo off\n").expect("write test runtime");

        let original_path = std::env::var_os("PATH");
        let mut paths: Vec<PathBuf> =
            std::env::split_paths(&original_path.clone().unwrap_or_default()).collect();
        paths.push(temp.path().to_path_buf());
        let new_path = std::env::join_paths(paths).expect("join paths");
        std::env::set_var("PATH", &new_path);

        let missing = temp.path().join("missing.exe");
        let resolved = ensure_runtime_resolved(runtime_name, Some(&missing.display().to_string()))
            .expect("fallback");
        assert_eq!(resolved, script_path);

        if let Some(path) = original_path {
            std::env::set_var("PATH", path);
        } else {
            std::env::remove_var("PATH");
        }
    }
}

#[test]
fn example_remote_provider_manifests_are_valid() {
    let cargo_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = cargo_dir.parent().expect("repo root");
    let examples_dir = repo_root.join("examples").join("remote-providers");
    let registry_json = fs::read_to_string(examples_dir.join("registry.json"))
        .expect("read example provider registry");
    let registry: ProviderRegistry =
        serde_json::from_str(&registry_json).expect("parse example provider registry");

    for provider_id in [
        "kimi-coding",
        "bigmodel-coding-plan",
        "codex-usage",
        "opencode-go",
        "deepseek-balance",
        "commandcode",
        "time-flies",
    ] {
        let dir = examples_dir.join(provider_id);
        let manifest_path = dir.join("provider.json");

        let manifest_json = fs::read_to_string(&manifest_path)
            .unwrap_or_else(|error| panic!("failed to read {} manifest: {error}", provider_id));
        let manifest: ProviderManifest = serde_json::from_str(&manifest_json)
            .unwrap_or_else(|error| panic!("failed to parse {} manifest: {error}", provider_id));
        validate_remote_manifest(&manifest)
            .unwrap_or_else(|error| panic!("{} manifest invalid: {error}", provider_id));
        assert_eq!(
            manifest.schema_version, BUILTIN_JS_PROVIDER_MANIFEST_SCHEMA_VERSION,
            "{provider_id} must use the builtin-js compatibility manifest schema"
        );
        let required_version = manifest
            .min_app_version
            .as_deref()
            .unwrap_or_else(|| panic!("{provider_id} must declare minAppVersion"));
        let required_version = Version::parse(required_version)
            .unwrap_or_else(|error| panic!("{provider_id} has invalid minAppVersion: {error}"));
        let current_version =
            Version::parse(CURRENT_APP_VERSION).expect("current app version must be valid SemVer");
        assert!(
            required_version <= current_version,
            "{provider_id} must not require a newer builtin-js host than this release"
        );
        let source_path = dir.join(source_file_name(&manifest.entry));

        let source = fs::read_to_string(&source_path)
            .unwrap_or_else(|error| panic!("failed to read {} source: {error}", provider_id));
        let expected_checksum = manifest
            .checksums
            .source
            .as_deref()
            .unwrap_or_else(|| panic!("{} manifest is missing checksums.source", provider_id));
        verify_checksum(&source, expected_checksum)
            .unwrap_or_else(|error| panic!("{} checksum mismatch: {error}", provider_id));

        let registry_entry = registry
            .providers
            .iter()
            .find(|entry| entry.id == provider_id)
            .unwrap_or_else(|| panic!("registry is missing {provider_id}"));
        let expected_manifest_checksum = registry_entry
            .checksum
            .as_deref()
            .unwrap_or_else(|| panic!("registry entry for {provider_id} is missing checksum"));
        verify_checksum(&manifest_json, expected_manifest_checksum).unwrap_or_else(|error| {
            panic!(
                "{} manifest registry checksum mismatch: {error}",
                provider_id
            )
        });
    }
}

#[test]
fn fetch_manifest_reads_local_file_url() {
    let temp = tempfile::tempdir().expect("temp dir");
    let manifest_path = temp.path().join("provider.json");
    fs::write(
        &manifest_path,
        r#"{"schemaVersion":1,"id":"local","displayName":"Local","runtime":"node","entry":"provider.cjs","output":"provider-snapshot-v1"}"#,
    )
    .expect("write manifest");

    let file_url = format!(
        "file://{}",
        manifest_path.to_string_lossy().replace('\\', "/")
    );
    let manifest = fetch_manifest(&file_url, None, None, Duration::from_secs(1))
        .expect("fetch manifest from file URL");
    assert_eq!(manifest.id, "local");
}

#[test]
fn fetch_source_reads_local_file_path() {
    let temp = tempfile::tempdir().expect("temp dir");
    let source_path = temp.path().join("provider.cjs");
    fs::write(&source_path, "// local source").expect("write source");

    let source = fetch_source(
        &source_path.to_string_lossy(),
        None,
        None,
        Duration::from_secs(1),
    )
    .expect("fetch source from local path");
    assert_eq!(source, "// local source");
}

#[test]
fn resolve_source_url_with_local_file_manifest_and_relative_entry() {
    let temp = tempfile::tempdir().expect("temp dir");
    let manifest_path = temp.path().join("provider.json");
    let file_url = format!(
        "file://{}",
        manifest_path.to_string_lossy().replace('\\', "/")
    );

    let resolved = resolve_source_url(&file_url, "provider.cjs");
    assert!(
        resolved.ends_with("provider.cjs"),
        "resolved should end with provider.cjs: {resolved}"
    );
    assert!(
        resolved
            .replace('\\', "/")
            .contains(&temp.path().to_string_lossy().replace('\\', "/")),
        "resolved should be under temp dir: {resolved}"
    );
}

#[cfg(windows)]
#[test]
fn resolve_source_url_with_local_manifest_uses_windows_separators() {
    let resolved = resolve_source_url(
        r"D:\LocalAgentWorkspace\QuotaBarWin\examples\remote-providers\bigmodel-coding-plan\provider.json",
        "provider.cjs",
    );

    assert_eq!(
        resolved,
        r"D:\LocalAgentWorkspace\QuotaBarWin\examples\remote-providers\bigmodel-coding-plan\provider.cjs"
    );
}

#[test]
fn resolve_provider_url_with_relative_path() {
    assert_eq!(
        resolve_provider_url("https://example.com/registry.json", "kimi/provider.json"),
        "https://example.com/kimi/provider.json"
    );
}

#[test]
fn resolve_provider_url_with_local_registry_and_relative_path() {
    let temp = tempfile::tempdir().expect("temp dir");
    let registry_path = temp.path().join("registry.json");
    let resolved = resolve_provider_url(&registry_path.to_string_lossy(), "kimi/provider.json");
    let resolved_path = Path::new(&resolved);
    assert!(resolved_path.ends_with("kimi/provider.json"));
    assert_eq!(
        resolved_path.parent().unwrap().parent().unwrap(),
        temp.path()
    );
}

#[cfg(windows)]
#[test]
fn resolve_provider_url_with_local_registry_uses_windows_separators() {
    let resolved = resolve_provider_url(
        r"D:\LocalAgentWorkspace\QuotaBarWin\examples\remote-providers\registry.json",
        "bigmodel-coding-plan/provider.json",
    );

    assert_eq!(
        resolved,
        r"D:\LocalAgentWorkspace\QuotaBarWin\examples\remote-providers\bigmodel-coding-plan\provider.json"
    );
}

#[test]
fn fetch_provider_registry_reads_local_registry_file() {
    let temp = tempfile::tempdir().expect("temp dir");
    let registry_path = temp.path().join("registry.json");
    fs::write(
        &registry_path,
        r#"{"schemaVersion":1,"providers":[{"id":"local","providerUrl":"provider.json"}]}"#,
    )
    .expect("write registry");

    let registry = fetch_provider_registry(
        &registry_path.to_string_lossy(),
        None,
        None,
        Duration::from_secs(1),
    )
    .expect("fetch registry");
    assert_eq!(registry.providers.len(), 1);
    assert_eq!(registry.providers[0].id, "local");
}
