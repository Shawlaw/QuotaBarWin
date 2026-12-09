//! Generic, manifest-declared Provider authentication.
//!
//! The host is mechanism only. A `builtin-js` Provider manifest declares an
//! `auth` block ([`AuthSpec`]) with its device-code sign-in steps, its token
//! refresh, the headers of authenticated requests, and the credential
//! methods its setup page offers as one choice. This module runs whatever the
//! block declares and validates it first ([`validate_auth_spec`]):
//!
//! - the device-code sign-in ([`launch_sign_in`], [`poll_sign_in`],
//!   [`cancel_sign_in`]) with a per-instance registry of pending attempts;
//! - the per-instance session store ([`session_state`], [`signed_in`],
//!   [`disconnect_sign_in`]): a DPAPI-encrypted file written atomically and
//!   guarded by a cross-process lock per Provider instance;
//! - token refresh and authenticated requests for builtin-js scripts
//!   ([`authenticated_request`]);
//! - detection of a vendor tool's local credentials file
//!   ([`detect_file_credentials`]).
//!
//! Endpoints, client ids, response field names, and texts belong to the
//! manifest. Errors are generic: they never contain tokens or response bodies.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use fs2::FileExt;
use rand::RngExt;
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header::{self, HeaderMap, HeaderName, HeaderValue},
    StatusCode, Url,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    config::{with_config_read_lock, AppConfig, ProviderConfig},
    managed_secret_store::{managed_provider_secret_dir, write_payload_atomic},
    remote_provider::{is_builtin_js_runtime, ProviderManifest},
    secret_encryption::{decrypt_managed_secret, encrypt_managed_secret},
};

/// Builtin-js permission that exposes the Provider's sign-in session to its
/// script.
pub(crate) const SESSION_PERMISSION: &str = "auth:session";
/// Session file inside the Provider instance's managed secret directory.
pub(crate) const SESSION_FILE_NAME: &str = ".auth-session";

const LOCK_DIRECTORY: &str = ".provider-auth-locks";
const LOCK_RETRY: Duration = Duration::from_millis(25);
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);
const MIN_LIFETIME_SECONDS: u64 = 60;
const MAX_LIFETIME_SECONDS: u64 = 3600;
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
/// An access token that expires within this margin is renewed before use.
const REFRESH_MARGIN: u64 = 60;
const MAX_JSON_BYTES: u64 = 256 * 1024;
const MAX_BODY_BYTES: u64 = 1024 * 1024;
const MAX_ACCOUNT_BYTES: usize = 256;

const REAUTH: &str = "This Provider's sign-in expired or was refused. Sign in again.";
const NO_SESSION: &str = "This Provider has no signed-in session. Sign in from its setup page.";
const INACTIVE_ATTEMPT: &str = "Sign-in is no longer active. Start it again.";
const EXPIRED_ATTEMPT: &str = "Sign-in timed out before it was completed. Start it again.";
const TIMED_OUT: &str = "The Provider authentication request timed out.";
const REQUEST_FAILED: &str = "The Provider authentication request failed.";
const REQUEST_NOT_ALLOWED: &str =
    "The request URL is not allowed for this Provider's authenticated requests.";
const INVALID_RESPONSE: &str = "The Provider returned an invalid response.";
const RESPONSE_TOO_LARGE: &str = "The Provider response exceeded the supported size.";
const TEMPLATE_ERROR: &str = "The Provider authentication request could not be prepared.";

// Template variables each kind of template may reference.
const START_VARIABLES: [&str; 2] = ["clientId", "redirectUri"];
const POLL_VARIABLES: [&str; 4] = ["clientId", "redirectUri", "deviceCode", "userCode"];
const EXCHANGE_VARIABLES: [&str; 6] = [
    "clientId",
    "redirectUri",
    "deviceCode",
    "userCode",
    "authorizationCode",
    "codeVerifier",
];
const REFRESH_VARIABLES: [&str; 3] = ["clientId", "redirectUri", "refreshToken"];
const HEADER_VARIABLES: [&str; 4] = ["accessToken", "account", "clientId", "redirectUri"];

/// The `auth` block of a Provider manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AuthSpec {
    pub device_code: DeviceCodeSpec,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    pub refresh: StepSpec,
    #[serde(default)]
    pub tokens: TokenFields,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_claim: Option<String>,
    pub request: RequestSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<MethodsSpec>,
}

/// One HTTP step. `body` values are string templates; `form` selects
/// application/x-www-form-urlencoded (default JSON).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StepSpec {
    pub url: String,
    #[serde(default)]
    pub form: bool,
    pub body: Map<String, Value>,
}

/// Device-code sign-in: start -> poll (until not pending) -> [exchange].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCodeSpec {
    pub verification_url: String,
    #[serde(default = "default_lifetime_seconds")]
    pub lifetime_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub localized: BTreeMap<String, LocalizedText>,
    pub start: StartStep,
    pub poll: PollStep,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange: Option<StepSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StartStep {
    pub url: String,
    #[serde(default)]
    pub form: bool,
    pub body: Map<String, Value>,
    pub device_code_field: String,
    pub user_code_field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_field: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PollStep {
    pub url: String,
    #[serde(default)]
    pub form: bool,
    pub body: Map<String, Value>,
    #[serde(default)]
    pub pending_status: Vec<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<GrantFields>,
}

/// A 200 from the poll without `grant` IS the token response (standard device
/// grant). With `grant`, the 200 carries an authorization code that `exchange`
/// turns into tokens.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GrantFields {
    pub authorization_code_field: String,
    pub code_verifier_field: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TokenFields {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: String,
    pub expires_in: String,
}

/// The field names of a standard token response.
impl Default for TokenFields {
    fn default() -> Self {
        Self {
            access_token: "access_token".into(),
            refresh_token: "refresh_token".into(),
            id_token: "id_token".into(),
            expires_in: "expires_in".into(),
        }
    }
}

fn default_lifetime_seconds() -> u64 {
    900
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RequestSpec {
    pub origins: Vec<String>,
    pub headers: Vec<HeaderTemplate>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HeaderTemplate {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalizedText {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expired_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MethodsSpec {
    pub field: String,
    pub list: Vec<MethodSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MethodSpec {
    pub id: String,
    pub kind: MethodKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expired_hint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub localized: BTreeMap<String, LocalizedText>,
    /// `file`: the credentials file; a leading `~` is the home directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `file`: dotted path to the access token inside the JSON file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token_pointer: Option<String>,
    /// Names of manifest parameters this method reads (`fields`: rendered inside it).
    #[serde(default)]
    pub fields: Vec<String>,
    /// `fields`: any one of these makes the method usable.
    #[serde(default)]
    pub required_fields: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MethodKind {
    Session,
    File,
    Fields,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSignIn {
    pub attempt_id: String,
    pub user_code: String,
    pub verification_url: String,
    pub interval_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Disconnected,
    Connected,
    NeedsReauth,
}

/// Presence and expiry of a `file` method's credentials file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FileCredentials {
    pub detected: bool,
    /// The access token in the file is a JWT whose `exp` has passed. Opaque
    /// tokens are never reported as expired.
    pub expired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthResponse {
    pub status: u16,
    pub body: String,
}

/// Validates the manifest's `auth` block. Errors are user-readable English.
pub(crate) fn validate_auth_spec(manifest: &ProviderManifest) -> Result<(), String> {
    let declared = has_permission(manifest, SESSION_PERMISSION);
    let Some(spec) = &manifest.auth else {
        return if declared {
            Err(format!(
                "The {SESSION_PERMISSION} permission needs an auth block in the manifest."
            ))
        } else {
            Ok(())
        };
    };
    if !is_builtin_js_runtime(&manifest.runtime) {
        return Err("auth needs the builtin-js runtime.".into());
    }
    if !declared {
        return Err(format!("auth needs the {SESSION_PERMISSION} permission."));
    }

    let device = &spec.device_code;
    let redirect = spec.redirect_uri.is_some();
    validate_step(
        &device.start.url,
        &device.start.body,
        "deviceCode.start",
        START_VARIABLES.as_slice(),
        redirect,
    )?;
    validate_step(
        &device.poll.url,
        &device.poll.body,
        "deviceCode.poll",
        POLL_VARIABLES.as_slice(),
        redirect,
    )?;
    if let Some(exchange) = &device.exchange {
        validate_step(
            &exchange.url,
            &exchange.body,
            "deviceCode.exchange",
            EXCHANGE_VARIABLES.as_slice(),
            redirect,
        )?;
    }
    validate_step(
        &spec.refresh.url,
        &spec.refresh.body,
        "refresh",
        REFRESH_VARIABLES.as_slice(),
        redirect,
    )?;
    for (index, header) in spec.request.headers.iter().enumerate() {
        HeaderName::from_bytes(header.name.as_bytes()).map_err(|_| {
            format!("auth.request.headers[{index}].name is not a valid HTTP header name.")
        })?;
        check_template(
            &header.value,
            &HEADER_VARIABLES,
            redirect,
            &format!("auth.request.headers[{index}].value"),
        )?;
    }

    let mut endpoints = vec![
        ("deviceCode.verificationUrl", &device.verification_url),
        ("deviceCode.start.url", &device.start.url),
        ("deviceCode.poll.url", &device.poll.url),
        ("refresh.url", &spec.refresh.url),
    ];
    if let Some(exchange) = &device.exchange {
        endpoints.push(("deviceCode.exchange.url", &exchange.url));
    }
    for (label, url) in endpoints {
        require_permission(manifest, &check_url(url, &format!("auth.{label}"))?, label)?;
    }
    if spec.request.origins.is_empty() {
        return Err("auth.request.origins needs at least one origin.".into());
    }
    for origin in &spec.request.origins {
        let url = check_url(origin, "auth.request.origins entries")?;
        if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
            return Err(
                "auth.request.origins entries must be bare origins without a path, query, \
                 or fragment."
                    .into(),
            );
        }
        require_permission(manifest, &url, "request.origins entries")?;
    }
    if spec.request.headers.is_empty() {
        return Err(format!(
            "The {SESSION_PERMISSION} permission needs at least one entry in \
             auth.request.headers."
        ));
    }

    for field in [
        &device.start.device_code_field,
        &device.start.user_code_field,
        &spec.tokens.access_token,
    ] {
        if field.trim().is_empty() {
            return Err(
                "auth.deviceCode.start.deviceCodeField, auth.deviceCode.start.userCodeField, \
                 and auth.tokens.accessToken must name a response field."
                    .into(),
            );
        }
    }
    if !(MIN_LIFETIME_SECONDS..=MAX_LIFETIME_SECONDS).contains(&device.lifetime_seconds) {
        return Err(format!(
            "auth.deviceCode.lifetimeSeconds must be between {MIN_LIFETIME_SECONDS} and \
             {MAX_LIFETIME_SECONDS} seconds."
        ));
    }
    if device.poll.pending_status.is_empty() {
        return Err("auth.deviceCode.poll.pendingStatus needs at least one HTTP status.".into());
    }
    if device.poll.grant.is_some() != device.exchange.is_some() {
        return Err(
            "auth.deviceCode.grant needs auth.deviceCode.exchange, and the other way round.".into(),
        );
    }
    if let Some(methods) = &spec.methods {
        validate_methods(manifest, methods)?;
    }
    Ok(())
}

fn validate_methods(manifest: &ProviderManifest, methods: &MethodsSpec) -> Result<(), String> {
    if methods.list.is_empty() {
        return Err("auth.methods.list needs at least one method.".into());
    }
    let declared = manifest
        .parameters
        .iter()
        .map(|parameter| parameter.name.as_str());
    let declared: HashSet<&str> = declared.into_iter().collect();
    let Some(parameter) = manifest
        .parameters
        .iter()
        .find(|parameter| parameter.name == methods.field)
    else {
        return Err("auth.methods.field must name a parameter the manifest declares.".into());
    };
    if parameter.kind.as_deref() != Some("select") {
        return Err("auth.methods.field must name a select parameter.".into());
    }
    let mut ids = HashSet::new();
    let mut sessions = 0;
    for method in &methods.list {
        if method.id.trim().is_empty() {
            return Err("auth.methods.list entries need an id.".into());
        }
        if !ids.insert(method.id.as_str()) {
            return Err("auth method ids must be unique.".into());
        }
        if !parameter.options.contains(&method.id) {
            return Err(format!(
                "The select parameter {} must offer every auth method id, including '{}'.",
                methods.field, method.id
            ));
        }
        let missing = |what| format!("The '{}' auth method needs {what}.", method.id);
        match method.kind {
            MethodKind::Session => sessions += 1,
            MethodKind::File => {
                if method.path.as_deref().unwrap_or_default().trim().is_empty() {
                    return Err(missing("a path"));
                }
                if method
                    .access_token_pointer
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
                {
                    return Err(missing("an access token pointer"));
                }
            }
            MethodKind::Fields => {
                if method.fields.is_empty() || method.required_fields.is_empty() {
                    return Err(missing("at least one field and one required field"));
                }
                if let Some(field) = method
                    .required_fields
                    .iter()
                    .find(|field| !method.fields.contains(field))
                {
                    return Err(format!(
                        "The '{}' auth method lists '{field}' in requiredFields but not in \
                         fields; requiredFields must be a subset of fields.",
                        method.id
                    ));
                }
                if let Some(field) = method
                    .fields
                    .iter()
                    .find(|field| !declared.contains(field.as_str()))
                {
                    return Err(format!(
                        "The '{}' auth method reads '{field}', which the manifest does not \
                         declare as a parameter.",
                        method.id
                    ));
                }
            }
        }
    }
    if sessions > 1 {
        return Err("At most one auth method may have the kind \"session\".".into());
    }
    Ok(())
}

fn has_permission(manifest: &ProviderManifest, permission: &str) -> bool {
    manifest
        .permissions
        .iter()
        .any(|value| value.trim() == permission)
}

/// Requires a `net:<origin>` or scheme-wide `net:http`/`net:https` permission
/// for `url`. Origins compare in normalized form, so a default port and letter
/// case do not matter.
fn require_permission(manifest: &ProviderManifest, url: &Url, label: &str) -> Result<(), String> {
    let origin = url.origin().ascii_serialization();
    let allowed = manifest
        .permissions
        .iter()
        .filter_map(|value| value.trim().strip_prefix("net:"))
        .any(|value| {
            value == url.scheme()
                || Url::parse(value)
                    .is_ok_and(|declared| declared.origin().ascii_serialization() == origin)
        });
    if allowed {
        return Ok(());
    }
    Err(format!(
        "auth.{label} uses the origin {origin}, which the manifest does not declare as a net \
         permission."
    ))
}

/// A manifest URL: absolute http(s), https unless the host is a loopback
/// address, and without embedded login credentials.
fn check_url(raw: &str, label: &str) -> Result<Url, String> {
    let malformed = || format!("{label} must be an absolute http(s) URL.");
    let url = Url::parse(raw.trim()).map_err(|_| malformed())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(malformed());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{label} must not embed login credentials."));
    }
    if url.scheme() == "http" && !is_loopback_literal(&url) {
        return Err(format!(
            "{label} must use https; http is allowed for loopback addresses only."
        ));
    }
    Ok(url)
}

fn is_loopback_literal(url: &Url) -> bool {
    url.host_str()
        .and_then(|host| {
            host.trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .ok()
        })
        .is_some_and(|address| address.is_loopback())
}

fn validate_step(
    url: &str,
    body: &Map<String, Value>,
    label: &str,
    available: &[&str],
    redirect: bool,
) -> Result<(), String> {
    for (key, value) in body {
        let Some(template) = value.as_str() else {
            return Err(format!("auth.{label}.body.{key} must be a string."));
        };
        check_template(
            template,
            available,
            redirect,
            &format!("auth.{label}.body.{key}"),
        )?;
    }
    check_url(url, &format!("auth.{label}.url")).map(|_| ())
}

/// Rejects every placeholder the template can never resolve, so a typo in the
/// manifest is reported when it is installed rather than at sign-in time.
fn check_template(
    template: &str,
    available: &[&str],
    redirect: bool,
    label: &str,
) -> Result<(), String> {
    for name in placeholders(template).map_err(|_| format!("{label} has an unclosed '{{'."))? {
        if name == "redirectUri" && !redirect {
            return Err(format!(
                "{label} uses {{redirectUri}}, but auth.redirectUri is not set."
            ));
        }
        if !available.contains(&name) {
            return Err(format!(
                "{label} uses the template variable {{{name}}}, which is not available in \
                 this step."
            ));
        }
    }
    Ok(())
}

/// Names between the braces of a template. `Err` marks a brace that never closes.
fn placeholders(template: &str) -> Result<Vec<&str>, ()> {
    let mut names = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let end = after.find('}').ok_or(())?;
        names.push(&after[..end]);
        rest = &after[end + 1..];
    }
    Ok(names)
}

/// The values a template may reference. A step fills only what it has; a
/// placeholder without a value fails the rendering instead of being sent.
#[derive(Clone, Copy)]
struct Variables<'a> {
    spec: &'a AuthSpec,
    /// Device code and user code.
    device: Option<(&'a str, &'a str)>,
    /// Authorization code and code verifier.
    grant: Option<(&'a str, &'a str)>,
    refresh_token: Option<&'a str>,
    session: Option<&'a Session>,
}

impl<'a> Variables<'a> {
    fn new(spec: &'a AuthSpec) -> Self {
        Self {
            spec,
            device: None,
            grant: None,
            refresh_token: None,
            session: None,
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        Some(match name {
            "clientId" => self.spec.client_id.as_str(),
            "redirectUri" => self.spec.redirect_uri.as_deref()?,
            "deviceCode" => self.device?.0,
            "userCode" => self.device?.1,
            "authorizationCode" => self.grant?.0,
            "codeVerifier" => self.grant?.1,
            "refreshToken" => self.refresh_token?,
            "accessToken" => self.session?.access_token.as_str(),
            "account" => self.session?.account.as_str(),
            _ => return None,
        })
    }
}

/// Renders `{name}` placeholders. A placeholder this step cannot resolve is
/// never sent: rendering fails instead.
fn render(template: &str, variables: &Variables<'_>) -> Result<String, String> {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let end = after.find('}').ok_or(TEMPLATE_ERROR)?;
        rendered.push_str(&rest[..start]);
        rendered.push_str(variables.get(&after[..end]).ok_or(TEMPLATE_ERROR)?);
        rest = &after[end + 1..];
    }
    rendered.push_str(rest);
    Ok(rendered)
}

fn render_body(
    body: &Map<String, Value>,
    variables: &Variables<'_>,
) -> Result<Map<String, Value>, String> {
    body.iter()
        .map(|(key, value)| {
            let template = value.as_str().ok_or(REQUEST_FAILED)?;
            Ok((key.clone(), Value::String(render(template, variables)?)))
        })
        .collect()
}

/// Reads a dotted path such as `tokens.access_token`. Each segment is matched
/// against the keys that exist at that level, longest key first, so a key that
/// itself contains dots or slashes (typical for claim names) is found whole.
fn value_at_pointer<'a>(mut value: &'a Value, pointer: &str) -> Option<&'a Value> {
    let mut rest = pointer;
    loop {
        if rest.is_empty() {
            return Some(value);
        }
        let object = value.as_object()?;
        let (key, tail) = object
            .keys()
            .filter_map(|key| Some((key, rest.strip_prefix(key)?)))
            .filter(|(_, tail)| tail.is_empty() || tail.starts_with(['.', '/']))
            .max_by_key(|(key, _)| key.len())?;
        rest = tail.trim_start_matches(['.', '/']);
        value = object.get(key)?;
    }
}

/// Detects a `file` method's credentials file. `path` supports a leading `~`
/// (the home directory). The file is read as UTF-8 JSON and
/// `access_token_pointer` leads to the access token. Only presence and expiry
/// are reported; the access token itself never leaves this function.
pub(crate) fn detect_file_credentials(
    path: &str,
    access_token_pointer: &str,
    home_dir: Option<&Path>,
) -> Result<FileCredentials, String> {
    let absent = FileCredentials {
        detected: false,
        expired: false,
    };
    let contents = match fs::read_to_string(expand_home(path, home_dir)?) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(absent),
        Err(_) => return Err("Unable to read the local credentials file.".into()),
    };
    let Ok(value) = serde_json::from_str::<Value>(&contents) else {
        return Ok(absent);
    };
    let Some(token) = value_at_pointer(&value, access_token_pointer)
        .and_then(Value::as_str)
        .filter(|token| !token.trim().is_empty())
    else {
        return Ok(absent);
    };
    let expired = jwt_claims(token)
        .and_then(|claims| claims.get("exp").and_then(Value::as_u64))
        .is_some_and(|expires_at| expires_at <= unix_now());
    Ok(FileCredentials {
        detected: true,
        expired,
    })
}

fn expand_home(path: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    let trimmed = path.trim();
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        let home = home
            .ok_or("The home directory is not available to locate the local credentials file.")?;
        return Ok(home.join(trimmed[1..].trim_start_matches(['/', '\\'])));
    }
    Ok(PathBuf::from(trimmed))
}

/// The stored sign-in session of one Provider instance.
pub(crate) fn session_state(config_dir: &Path, provider_id: &str) -> Result<SessionState, String> {
    session_path(config_dir, provider_id)?;
    Ok(match load_session(config_dir, provider_id) {
        Ok(None) => SessionState::Disconnected,
        Ok(Some(StoredSession::Connected(_))) => SessionState::Connected,
        Ok(Some(StoredSession::Reauthenticate)) | Err(_) => SessionState::NeedsReauth,
    })
}

/// Whether the Provider instance has a connected sign-in session. Cheap: no
/// lock, config read, or HTTP client is touched when no session file exists.
pub(crate) fn signed_in(config_path: &Path, provider_id: &str) -> Result<bool, String> {
    let config_dir = config_dir(config_path)?;
    let path = session_path(config_dir, provider_id)?;
    if !path
        .try_exists()
        .map_err(|_| "Unable to access the saved Provider sign-in.".to_string())?
    {
        return Ok(false);
    }
    Ok(matches!(
        load_session(config_dir, provider_id)?,
        Some(StoredSession::Connected(_))
    ))
}

/// Starts the manifest's device-code sign-in.
pub(crate) fn launch_sign_in(
    config_path: &Path,
    provider_id: &str,
    spec: &AuthSpec,
    proxy: Option<&str>,
    timeout: Duration,
) -> Result<DeviceSignIn, String> {
    let deadline = deadline_after(timeout)?;
    ClientRequest::new(proxy)?.launch(config_path, provider_id, spec, deadline)
}

/// `Ok(false)` while the sign-in still waits for the user (the server's
/// interval is enforced, so callers may poll freely), `Ok(true)` once the
/// session is stored, `Err` when it failed, expired, or was cancelled.
pub(crate) fn poll_sign_in(
    config_path: &Path,
    provider_id: &str,
    spec: &AuthSpec,
    attempt_id: &str,
    proxy: Option<&str>,
    timeout: Duration,
) -> Result<bool, String> {
    let deadline = deadline_after(timeout)?;
    ClientRequest::new(proxy)?.poll(config_path, provider_id, spec, attempt_id, deadline)
}

/// Forgets a pending sign-in. One that already completed stays connected.
pub(crate) fn cancel_sign_in(
    config_path: &Path,
    provider_id: &str,
    attempt_id: &str,
) -> Result<(), String> {
    let scope = Scope::new(config_path, provider_id)?;
    let mut attempts = pending()?;
    if attempts
        .get(&scope)
        .is_some_and(|attempt| attempt.id == attempt_id)
    {
        attempts.remove(&scope);
    }
    Ok(())
}

/// Removes the stored sign-in session and any pending sign-in.
pub(crate) fn disconnect_sign_in(config_path: &Path, provider_id: &str) -> Result<(), String> {
    let scope = Scope::new(config_path, provider_id)?;
    let _lock = scope.lock(deadline_after(LOCK_TIMEOUT)?)?;
    pending()?.remove(&scope);
    with_config_read_lock(config_path, |config| {
        instance_identity(config, provider_id)?;
        match fs::remove_file(session_path(&scope.config_dir, provider_id)?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("Unable to remove the Provider sign-in session.".into()),
        }
    })?
}

/// Authenticated request for `qb.auth.request(url, {method, headers, body})`.
/// The URL's origin must be one of `spec.request.origins` and redirects are
/// never followed. A session near its expiry or refused with 401 is renewed
/// once and the request is retried with the renewed session.
pub(crate) fn authenticated_request(
    config_path: &Path,
    provider_id: &str,
    spec: &AuthSpec,
    method: &str,
    url: &str,
    extra_headers: &[(String, String)],
    body: &str,
    proxy: Option<&str>,
    deadline: Instant,
) -> Result<AuthResponse, String> {
    ClientRequest::new(proxy)?.request(
        config_path,
        provider_id,
        spec,
        method,
        url,
        extra_headers,
        body,
        deadline,
    )
}

/// One Provider instance's storage: the canonical config directory plus the
/// instance id.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Scope {
    config_dir: PathBuf,
    provider_id: String,
}

impl Scope {
    fn new(config_path: &Path, provider_id: &str) -> Result<Self, String> {
        let config_dir = config_dir(config_path)?;
        session_path(config_dir, provider_id)?;
        let config_dir = fs::canonicalize(config_dir)
            .map_err(|_| "Unable to resolve the Provider sign-in storage directory.".to_string())?;
        Ok(Self {
            config_dir,
            provider_id: provider_id.to_string(),
        })
    }

    fn lock(&self, deadline: Instant) -> Result<File, String> {
        remaining(deadline)?;
        // The lock file lives outside the directory a Provider uninstall
        // deletes, and it is never unlinked while another process can hold it.
        let dir = self.config_dir.join(LOCK_DIRECTORY);
        fs::create_dir_all(&dir)
            .map_err(|_| "Unable to create the Provider sign-in lock directory.".to_string())?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(format!("{}.lock", self.provider_id.to_ascii_lowercase())))
            .map_err(|_| "Unable to open the Provider sign-in lock.".to_string())?;
        loop {
            let wait = remaining(deadline)?;
            match FileExt::try_lock_exclusive(&file) {
                Ok(()) => return Ok(file),
                Err(error)
                    if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() =>
                {
                    thread::sleep(wait.min(LOCK_RETRY));
                }
                Err(_) => return Err("Unable to lock the Provider sign-in session.".into()),
            }
        }
    }
}

/// What makes a Provider instance "the same" one: a reinstall is not.
#[derive(Clone, PartialEq, Eq)]
struct InstanceIdentity {
    manifest_url: String,
    installed_at: Option<String>,
}

fn instance_identity(config: &AppConfig, provider_id: &str) -> Result<InstanceIdentity, String> {
    config
        .providers
        .iter()
        .find_map(|provider| match provider {
            ProviderConfig::Remote {
                id,
                manifest_url,
                installed_at,
                ..
            } if id == provider_id => Some(InstanceIdentity {
                manifest_url: manifest_url.clone(),
                installed_at: installed_at.clone(),
            }),
            _ => None,
        })
        .ok_or_else(|| "This Provider instance is no longer installed.".to_string())
}

fn config_dir(config_path: &Path) -> Result<&Path, String> {
    match config_path.parent() {
        Some(path) if path.as_os_str().is_empty() => Ok(Path::new(".")),
        Some(path) => Ok(path),
        None => Err("Unable to resolve the configuration directory.".into()),
    }
}

fn session_path(config_dir: &Path, provider_id: &str) -> Result<PathBuf, String> {
    Ok(managed_provider_secret_dir(config_dir, provider_id)?.join(SESSION_FILE_NAME))
}

fn entropy(provider_id: &str) -> String {
    format!("provider-auth/{provider_id}")
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
enum StoredSession {
    Connected(Session),
    Reauthenticate,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Session {
    access_token: String,
    refresh_token: String,
    account: String,
    expires_at: Option<u64>,
}

impl Session {
    fn is_fresh(&self) -> bool {
        self.expires_at
            .is_none_or(|expires_at| expires_at > unix_now().saturating_add(REFRESH_MARGIN))
    }
}

fn load_session(config_dir: &Path, provider_id: &str) -> Result<Option<StoredSession>, String> {
    let bytes = match fs::read(session_path(config_dir, provider_id)?) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Unable to read the saved Provider sign-in.".into()),
    };
    let payload = decrypt_managed_secret(&bytes, &entropy(provider_id))
        .map_err(|_| "Unable to decrypt the saved Provider sign-in. Sign in again.".to_string())?;
    serde_json::from_str(&payload)
        .map(Some)
        .map_err(|_| "Unable to read the saved Provider sign-in. Sign in again.".to_string())
}

fn save_session(scope: &Scope, session: &StoredSession) -> Result<(), String> {
    let payload = serde_json::to_string(session)
        .map_err(|_| "Unable to encode the Provider sign-in.".to_string())?;
    let encrypted = encrypt_managed_secret(&payload, &entropy(&scope.provider_id))
        .map_err(|_| "Unable to encrypt the Provider sign-in.".to_string())?;
    write_payload_atomic(
        &session_path(&scope.config_dir, &scope.provider_id)?,
        &encrypted,
    )
    .map_err(|_| "Unable to save the Provider sign-in.".to_string())
}

/// Saves `next` while `stored` is still the session on disk and the instance
/// is unchanged, so a session another holder saved in the meantime is never
/// overwritten. The caller holds the instance lock.
fn replace_stored(
    config_path: &Path,
    scope: &Scope,
    instance: &InstanceIdentity,
    stored: &Session,
    next: &StoredSession,
) -> Result<(), String> {
    with_config_read_lock(config_path, |config| {
        let unchanged = instance_identity(config, &scope.provider_id)
            .is_ok_and(|current| current == *instance)
            && load_session(&scope.config_dir, &scope.provider_id)
                .ok()
                .flatten()
                == Some(StoredSession::Connected(stored.clone()));
        if !unchanged {
            return Err("The Provider sign-in changed while it was renewed. Start again.".into());
        }
        save_session(scope, next)
    })?
}

fn deadline_after(timeout: Duration) -> Result<Instant, String> {
    Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| TIMED_OUT.into())
}

fn remaining(deadline: Instant) -> Result<Duration, String> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(TIMED_OUT.into());
    }
    Ok(left)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn attempt_id() -> String {
    let mut bytes = [0_u8; 16];
    rand::rng().fill(&mut bytes);
    hex::encode(bytes)
}

#[derive(Clone)]
struct DeviceCode {
    device_code: String,
    user_code: String,
    interval: Duration,
}

struct PendingAttempt {
    id: String,
    instance: InstanceIdentity,
    expires_at: Instant,
    next_poll_at: Instant,
    code: Option<DeviceCode>,
    polling: bool,
}

/// Sign-in attempts waiting for their user, per Provider instance.
fn pending() -> Result<MutexGuard<'static, HashMap<Scope, PendingAttempt>>, String> {
    static PENDING: OnceLock<Mutex<HashMap<Scope, PendingAttempt>>> = OnceLock::new();
    PENDING
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|_| "Unable to access the Provider sign-in state.".to_string())
}

fn active_attempt<'a>(
    attempts: &'a HashMap<Scope, PendingAttempt>,
    scope: &Scope,
    id: &str,
) -> Result<&'a PendingAttempt, String> {
    attempts
        .get(scope)
        .filter(|attempt| attempt.id == id && attempt.expires_at > Instant::now())
        .ok_or_else(|| INACTIVE_ATTEMPT.to_string())
}

/// Runs the manifest's steps against their endpoints. Tests point every
/// endpoint at a loopback fake server instead.
struct ClientRequest {
    client: Client,
    #[cfg(test)]
    test_origin: Option<String>,
}

impl ClientRequest {
    fn new(proxy: Option<&str>) -> Result<Self, String> {
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .user_agent(concat!(
                env!("CARGO_PKG_NAME"),
                "/",
                env!("CARGO_PKG_VERSION")
            ));
        if let Some(proxy) = proxy.map(str::trim).filter(|proxy| !proxy.is_empty()) {
            builder = builder.proxy(
                reqwest::Proxy::all(proxy)
                    .map_err(|_| "Invalid proxy configuration for the Provider sign-in.")?,
            );
        }
        Ok(Self {
            client: builder.build().map_err(|_| REQUEST_FAILED)?,
            #[cfg(test)]
            test_origin: None,
        })
    }

    /// A manifest URL, keeping its path and query. Under test it is pointed
    /// at the loopback fake server.
    fn endpoint(&self, url: &str) -> Result<Url, String> {
        let url = check_url(url, "url").map_err(|_| REQUEST_FAILED)?;
        #[cfg(test)]
        if let Some(origin) = &self.test_origin {
            let resource = format!(
                "{}{}",
                url.path(),
                url.query()
                    .map(|query| format!("?{query}"))
                    .unwrap_or_default()
            );
            return Url::parse(origin)
                .and_then(|origin| origin.join(&resource))
                .map_err(|_| REQUEST_FAILED.to_string());
        }
        Ok(url)
    }

    fn launch(
        &self,
        config_path: &Path,
        provider_id: &str,
        spec: &AuthSpec,
        deadline: Instant,
    ) -> Result<DeviceSignIn, String> {
        let scope = Scope::new(config_path, provider_id)?;
        let instance =
            with_config_read_lock(config_path, |config| instance_identity(config, provider_id))??;
        let id = attempt_id();
        let lifetime = Duration::from_secs(spec.device_code.lifetime_seconds);
        let now = Instant::now();
        {
            let mut attempts = pending()?;
            attempts.retain(|_, attempt| attempt.expires_at > now);
            attempts.insert(
                scope.clone(),
                PendingAttempt {
                    id: id.clone(),
                    instance,
                    expires_at: now + lifetime,
                    next_poll_at: now,
                    code: None,
                    polling: false,
                },
            );
        }
        let start = &spec.device_code.start;
        let result = (|| {
            let body = render_body(&start.body, &Variables::new(spec))?;
            let response = send(self.step(&start.url, start.form, body)?, deadline)?;
            let reply: Value = read_json(require_success(response, "sign-in start")?, deadline)?;
            let interval = start
                .interval_field
                .as_deref()
                .and_then(|field| reply.get(field))
                .and_then(interval_seconds)
                .map_or(DEFAULT_INTERVAL, Duration::from_secs)
                .clamp(Duration::from_secs(1), lifetime);
            Ok(DeviceCode {
                device_code: reply_field(&reply, &start.device_code_field)?,
                user_code: reply_field(&reply, &start.user_code_field)?,
                interval,
            })
        })();

        let mut attempts = pending()?;
        let attempt = attempts
            .get_mut(&scope)
            .filter(|attempt| attempt.id == id)
            .ok_or_else(|| INACTIVE_ATTEMPT.to_string())?;
        let code = match result {
            Ok(code) => code,
            Err(error) => {
                attempts.remove(&scope);
                return Err(error);
            }
        };
        attempt.next_poll_at = Instant::now() + code.interval;
        attempt.code = Some(code.clone());
        Ok(DeviceSignIn {
            attempt_id: id,
            user_code: code.user_code,
            verification_url: spec.device_code.verification_url.clone(),
            interval_ms: code.interval.as_millis() as u64,
        })
    }

    fn poll(
        &self,
        config_path: &Path,
        provider_id: &str,
        spec: &AuthSpec,
        attempt_id: &str,
        deadline: Instant,
    ) -> Result<bool, String> {
        let scope = Scope::new(config_path, provider_id)?;
        let code = {
            let mut attempts = pending()?;
            let attempt = attempts
                .get_mut(&scope)
                .filter(|attempt| attempt.id == attempt_id)
                .ok_or_else(|| INACTIVE_ATTEMPT.to_string())?;
            let now = Instant::now();
            if attempt.expires_at <= now {
                attempts.remove(&scope);
                return Err(EXPIRED_ATTEMPT.into());
            }
            // Callers may poll freely: the server's interval is enforced here.
            if attempt.polling || now < attempt.next_poll_at {
                return Ok(false);
            }
            let Some(code) = attempt.code.clone() else {
                return Ok(false);
            };
            attempt.polling = true;
            attempt.next_poll_at = now + code.interval;
            code
        };

        let result = self.finish_poll(config_path, &scope, attempt_id, spec, &code, deadline);
        let mut attempts = pending()?;
        if let Some(attempt) = attempts
            .get_mut(&scope)
            .filter(|attempt| attempt.id == attempt_id)
        {
            attempt.polling = false;
        }
        result
    }

    fn finish_poll(
        &self,
        config_path: &Path,
        scope: &Scope,
        attempt_id: &str,
        spec: &AuthSpec,
        code: &DeviceCode,
        deadline: Instant,
    ) -> Result<bool, String> {
        let poll = &spec.device_code.poll;
        let variables = Variables {
            device: Some((code.device_code.as_str(), code.user_code.as_str())),
            ..Variables::new(spec)
        };
        let response = send(
            self.step(&poll.url, poll.form, render_body(&poll.body, &variables)?)?,
            deadline,
        )?;
        if poll.pending_status.contains(&response.status().as_u16()) {
            return Ok(false);
        }
        let mut reply: Value = read_json(require_success(response, "sign-in poll")?, deadline)?;
        // The lock linearizes completion with cancel locally and with renewal
        // and disconnect across processes.
        let mut lock = None;
        if let Some(grant) = &poll.grant {
            let exchange = spec.device_code.exchange.as_ref().ok_or(REQUEST_FAILED)?;
            let authorization_code = reply_field(&reply, &grant.authorization_code_field)?;
            let code_verifier = reply_field(&reply, &grant.code_verifier_field)?;
            let variables = Variables {
                grant: Some((&authorization_code, &code_verifier)),
                ..variables
            };
            lock = Some(scope.lock(deadline)?);
            let response = send(
                self.step(
                    &exchange.url,
                    exchange.form,
                    render_body(&exchange.body, &variables)?,
                )?,
                deadline,
            )?;
            reply = read_json(require_success(response, "sign-in exchange")?, deadline)?;
        }
        let session = session_from_reply(spec, &reply, None)?;
        // The network calls are complete. Holding the lock, re-check that this
        // exact attempt is still current for the same Provider instance.
        let _lock = match lock {
            Some(lock) => lock,
            None => scope.lock(deadline)?,
        };
        let mut attempts = pending()?;
        let instance = active_attempt(&attempts, scope, attempt_id)?
            .instance
            .clone();
        with_config_read_lock(config_path, |config| {
            if instance_identity(config, &scope.provider_id)? != instance {
                return Err(INACTIVE_ATTEMPT.into());
            }
            save_session(scope, &StoredSession::Connected(session))
        })??;
        attempts.remove(scope);
        Ok(true)
    }

    fn request(
        &self,
        config_path: &Path,
        provider_id: &str,
        spec: &AuthSpec,
        method: &str,
        url: &str,
        extra_headers: &[(String, String)],
        body: &str,
        deadline: Instant,
    ) -> Result<AuthResponse, String> {
        let target = self.target(spec, url)?;
        let access = "Unable to access the saved Provider sign-in.";
        if !session_path(config_dir(config_path)?, provider_id)?
            .try_exists()
            .map_err(|_| access.to_string())?
        {
            return Err(NO_SESSION.into());
        }
        let scope = Scope::new(config_path, provider_id)?;
        let (instance, stored) = with_config_read_lock(config_path, |config| {
            Ok::<_, String>((
                instance_identity(config, provider_id)?,
                load_session(&scope.config_dir, provider_id)?,
            ))
        })??;
        let session = match stored {
            Some(StoredSession::Connected(session)) => session,
            Some(StoredSession::Reauthenticate) => return Err(REAUTH.into()),
            None => return Err(NO_SESSION.into()),
        };
        let send = |session: &Session| {
            self.send_request(
                &target,
                spec,
                session,
                method,
                extra_headers,
                body,
                deadline,
            )
        };
        // Near expiry the session is renewed up front; otherwise only a 401
        // triggers one renewal and one retry.
        let (mut session, renewed) = if session.is_fresh() {
            (session, false)
        } else {
            (
                self.renew(config_path, &scope, &instance, &session, spec, deadline)?,
                true,
            )
        };
        let mut response = send(&session)?;
        if response.status() == StatusCode::UNAUTHORIZED && !renewed {
            session = self.renew(config_path, &scope, &instance, &session, spec, deadline)?;
            response = send(&session)?;
        }
        if response.status() == StatusCode::UNAUTHORIZED {
            // The renewed session was refused as well: the account has to
            // sign in again, and the stored session says so.
            mark_needs_reauth(config_path, &scope, &instance, &session, deadline)?;
            return Err(REAUTH.into());
        }
        let status = response.status().as_u16();
        let bytes = read_body(response, MAX_BODY_BYTES, deadline)?;
        Ok(AuthResponse {
            status,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }

    /// The script's URL, checked against the declared request origins before
    /// anything is sent.
    fn target(&self, spec: &AuthSpec, url: &str) -> Result<Url, String> {
        let target = check_url(url, "url").map_err(|_| REQUEST_FAILED)?;
        let origin = target.origin().ascii_serialization();
        let allowed = spec.request.origins.iter().any(|declared| {
            check_url(declared, "origin")
                .is_ok_and(|declared| declared.origin().ascii_serialization() == origin)
        });
        if !allowed {
            return Err(REQUEST_NOT_ALLOWED.into());
        }
        self.endpoint(url)
    }

    fn send_request(
        &self,
        target: &Url,
        spec: &AuthSpec,
        session: &Session,
        method: &str,
        extra_headers: &[(String, String)],
        body: &str,
        deadline: Instant,
    ) -> Result<Response, String> {
        let mut headers = HeaderMap::new();
        for (name, value) in extra_headers {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| REQUEST_FAILED)?;
            let value = HeaderValue::from_str(value).map_err(|_| REQUEST_FAILED)?;
            headers.append(name, value);
        }
        // The declared headers win over script headers with the same name, and
        // their values are flagged sensitive so no debug output shows them.
        let variables = Variables {
            session: Some(session),
            ..Variables::new(spec)
        };
        for header in &spec.request.headers {
            let name =
                HeaderName::from_bytes(header.name.as_bytes()).map_err(|_| REQUEST_FAILED)?;
            let mut value = HeaderValue::from_str(&render(&header.value, &variables)?)
                .map_err(|_| REQUEST_FAILED)?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        let method = reqwest::Method::from_bytes(method.trim().to_ascii_uppercase().as_bytes())
            .map_err(|_| REQUEST_FAILED)?;
        let mut request = self
            .client
            .request(method, target.clone())
            .headers(headers)
            .timeout(remaining(deadline)?);
        if !body.is_empty() {
            request = request.body(body.to_owned());
        }
        request
            .send()
            .map_err(|error| timed_out(deadline, error.is_timeout()))
    }

    /// Renews a session through the manifest's refresh step. A refresh token
    /// the endpoint refuses for good is stored as "needs re-auth" so it is
    /// never replayed; transient failures keep the session.
    fn renew(
        &self,
        config_path: &Path,
        scope: &Scope,
        instance: &InstanceIdentity,
        stale: &Session,
        spec: &AuthSpec,
        deadline: Instant,
    ) -> Result<Session, String> {
        let _lock = scope.lock(deadline)?;
        let current = with_config_read_lock(config_path, |config| {
            if instance_identity(config, &scope.provider_id)? != *instance {
                return Err("The Provider instance changed. Sign in again.".to_string());
            }
            match load_session(&scope.config_dir, &scope.provider_id)? {
                Some(StoredSession::Connected(session)) => Ok(session),
                _ => Err(REAUTH.into()),
            }
        })??;
        // Another holder already rotated the token or signed in again.
        if &current != stale {
            return Ok(current);
        }
        let variables = Variables {
            refresh_token: Some(&current.refresh_token),
            ..Variables::new(spec)
        };
        let response = send(
            self.step(
                &spec.refresh.url,
                spec.refresh.form,
                render_body(&spec.refresh.body, &variables)?,
            )?,
            deadline,
        )?;
        let status = response.status();
        let replacement = if status.is_success() {
            let reply: Value = read_json(response, deadline)?;
            match session_from_reply(spec, &reply, Some(&current)) {
                Ok(session) => StoredSession::Connected(session),
                // A renewal that switched accounts has to be signed in again.
                Err(error) if error == REAUTH => StoredSession::Reauthenticate,
                Err(error) => return Err(error),
            }
        } else if status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS {
            // 401, 403, and every other 4xx except 429: the refresh token is
            // no longer usable.
            StoredSession::Reauthenticate
        } else {
            // Network errors, 5xx, and 429 are transient: the session is kept.
            return Err(status_error("token refresh", status));
        };
        // A rotated refresh token must reach disk even when the caller's
        // deadline runs out before the follow-up request.
        replace_stored(config_path, scope, instance, &current, &replacement)?;
        match replacement {
            StoredSession::Connected(session) => Ok(session),
            StoredSession::Reauthenticate => Err(REAUTH.into()),
        }
    }

    /// One manifest step, sent as a form body encoded by the URL library or as
    /// JSON.
    fn step(
        &self,
        url: &str,
        form: bool,
        body: Map<String, Value>,
    ) -> Result<RequestBuilder, String> {
        let url = self.endpoint(url)?;
        Ok(if form {
            // Only the body carries the encoded pairs; the request URL itself
            // never contains grant parameters.
            let mut form = Url::parse("http://localhost/").expect("form encoder base");
            form.query_pairs_mut().extend_pairs(
                body.iter()
                    .map(|(key, value)| (key.as_str(), value.as_str().unwrap_or_default())),
            );
            self.client
                .post(url)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(form.query().unwrap_or_default().to_string())
        } else {
            self.client.post(url).json(&Value::Object(body))
        })
    }
}

/// Stores "needs re-auth" for the session that was just refused, unless a
/// newer session replaced it in the meantime.
fn mark_needs_reauth(
    config_path: &Path,
    scope: &Scope,
    instance: &InstanceIdentity,
    session: &Session,
    deadline: Instant,
) -> Result<(), String> {
    let _lock = scope.lock(deadline)?;
    let _ = replace_stored(
        config_path,
        scope,
        instance,
        session,
        &StoredSession::Reauthenticate,
    );
    Ok(())
}

fn interval_seconds(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_str()
            .and_then(|seconds| seconds.trim().parse().ok())
    })
}

/// A non-empty string field of a token or code response.
fn reply_field(reply: &Value, field: &str) -> Result<String, String> {
    reply
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| INVALID_RESPONSE.to_string())
}

/// Maps a token response through `spec.tokens` onto a session. Tokens the
/// response omits fall back to `previous`; the account is the claim named by
/// `spec.account_claim` in the id token, then the access token; the expiry is
/// the access token's own `exp`, else `expires_in`, else unknown.
fn session_from_reply(
    spec: &AuthSpec,
    reply: &Value,
    previous: Option<&Session>,
) -> Result<Session, String> {
    let new_access = reply_field(reply, &spec.tokens.access_token).ok();
    let access_token = new_access
        .clone()
        .or_else(|| previous.map(|session| session.access_token.clone()))
        .ok_or_else(|| INVALID_RESPONSE.to_string())?;
    let refresh_token = reply_field(reply, &spec.tokens.refresh_token)
        .ok()
        .or_else(|| previous.map(|session| session.refresh_token.clone()))
        .unwrap_or_default();
    let account = spec.account_claim.as_deref().and_then(|claim| {
        reply_field(reply, &spec.tokens.id_token)
            .ok()
            .and_then(|id_token| claim_account(&id_token, claim))
            .or_else(|| claim_account(&access_token, claim))
    });
    // A renewal that switches accounts never silently replaces the account
    // the user signed in with.
    if previous.is_some_and(|session| account.as_deref().is_some_and(|id| id != session.account)) {
        return Err(REAUTH.into());
    }
    let account = account
        .or_else(|| previous.map(|session| session.account.clone()))
        .unwrap_or_default();
    let expires_at = if new_access.is_some() {
        jwt_claims(&access_token)
            .and_then(|claims| claims.get("exp").and_then(Value::as_u64))
            .or_else(|| {
                reply
                    .get(&spec.tokens.expires_in)
                    .and_then(interval_seconds)
                    .map(|seconds| unix_now().saturating_add(seconds))
            })
    } else {
        previous.and_then(|session| session.expires_at)
    };
    Ok(Session {
        access_token,
        refresh_token,
        account,
        expires_at,
    })
}

/// The claim `claim` of a JWT, when it is usable as an account identifier.
fn claim_account(token: &str, claim: &str) -> Option<String> {
    let claims = jwt_claims(token)?;
    let value = value_at_pointer(&claims, claim)?;
    let account = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    (!account.is_empty()
        && account.len() <= MAX_ACCOUNT_BYTES
        && !account.chars().any(char::is_control))
    .then_some(account)
}

fn jwt_claims(token: &str) -> Option<Value> {
    let mut segments = token.split('.');
    let (Some(_), Some(payload), Some(_), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return None;
    };
    // The claims come from the manifest's token endpoint. They are hints for
    // the account and the next renewal only, never trusted for authorization.
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}

fn send(request: RequestBuilder, deadline: Instant) -> Result<Response, String> {
    request
        .timeout(remaining(deadline)?)
        .send()
        .map_err(|error| timed_out(deadline, error.is_timeout()))
}

/// Timeouts are told apart from other failures. Nothing else is reported: the
/// underlying error text could contain the URL.
fn timed_out(deadline: Instant, timed_out: bool) -> String {
    if timed_out || Instant::now() >= deadline {
        TIMED_OUT.into()
    } else {
        REQUEST_FAILED.into()
    }
}

fn status_error(operation: &str, status: StatusCode) -> String {
    format!(
        "The Provider {operation} request failed (HTTP {}).",
        status.as_u16()
    )
}

fn require_success(response: Response, operation: &str) -> Result<Response, String> {
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(status_error(operation, response.status()))
    }
}

fn read_body(response: Response, limit: u64, deadline: Instant) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    response
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| timed_out(deadline, error.kind() == io::ErrorKind::TimedOut))?;
    if bytes.len() as u64 > limit {
        return Err(RESPONSE_TOO_LARGE.into());
    }
    Ok(bytes)
}

fn read_json(response: Response, deadline: Instant) -> Result<Value, String> {
    serde_json::from_slice(&read_body(response, MAX_JSON_BYTES, deadline)?)
        .map_err(|_| INVALID_RESPONSE.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{default_config, save_config_to_path, update_config_at_path};
    use crate::secret_encryption::is_encrypted_payload;
    use serde_json::json;
    use std::sync::Arc;
    use tiny_http::{Header, Method, Request, Response as TestResponse, Server};

    const PROVIDER: &str = "auth-instance";
    const CLIENT: &str = "fake-client";
    const ACCOUNT: &str = "fake-account";
    const ACCESS: &str = "fake-access-for-tests";
    const REFRESH: &str = "fake-refresh-for-tests";
    const ROTATED_ACCESS: &str = "fake-rotated-access-for-tests";
    const ROTATED_REFRESH: &str = "fake-rotated-refresh-for-tests";
    const SENSITIVE: &str = "mock-sensitive-error-body";
    const USAGE: &str = "https://api.example.test/usage";
    const WAIT: Duration = Duration::from_secs(5);

    /// A vendor-neutral `auth` block: every step lives on a fake host and is
    /// pointed at the loopback fake server by `mock()`.
    fn auth_json() -> Value {
        json!({
            "deviceCode": {
                "verificationUrl": "https://auth.example.test/device",
                "start": {"url": "https://auth.example.test/device/code", "body": {"client_id": "{clientId}"},
                    "deviceCodeField": "device_code", "userCodeField": "user_code", "intervalField": "interval"},
                "poll": {"url": "https://auth.example.test/device/poll",
                    "body": {"device_code": "{deviceCode}", "user_code": "{userCode}"}, "pendingStatus": [403, 404],
                    "grant": {"authorizationCodeField": "authorization_code", "codeVerifierField": "code_verifier"}},
                "exchange": {"url": "https://auth.example.test/token", "form": true, "body": {
                    "grant_type": "authorization_code", "client_id": "{clientId}", "code": "{authorizationCode}",
                    "redirect_uri": "{redirectUri}", "code_verifier": "{codeVerifier}"}}
            },
            "clientId": CLIENT,
            "redirectUri": "https://auth.example.test/callback",
            "refresh": {"url": "https://auth.example.test/token", "body": {"grant_type": "refresh_token",
                "client_id": "{clientId}", "refresh_token": "{refreshToken}"}},
            "accountClaim": "https://example.test/account",
            "request": {"origins": ["https://api.example.test"], "headers": [
                {"name": "Authorization", "value": "Bearer {accessToken}"}, {"name": "X-Account", "value": "{account}"}]},
            "methods": {"field": "CREDENTIAL_SOURCE", "list": [
                {"id": "sign-in", "kind": "session", "label": "Sign in"},
                {"id": "local", "kind": "file", "label": "Local", "path": "~/.fake/auth.json",
                    "accessTokenPointer": "tokens.access_token"},
                {"id": "manual", "kind": "fields", "label": "Manual", "fields": ["ACCESS_TOKEN", "AUTH_FILE"],
                    "requiredFields": ["ACCESS_TOKEN"]}]}
        })
    }

    fn manifest_json() -> Value {
        json!({
            "schemaVersion": 2, "id": "fake", "displayName": "Fake", "runtime": "builtin-js",
            "entry": "provider.js", "output": "provider-snapshot-v1",
            "permissions": ["auth:session", "net:https://auth.example.test", "net:https://api.example.test"],
            "parameters": [{"name": "CREDENTIAL_SOURCE", "kind": "select", "options": ["sign-in", "local", "manual"]},
                {"name": "ACCESS_TOKEN"}, {"name": "AUTH_FILE"}],
            "auth": auth_json()
        })
    }

    fn spec() -> AuthSpec {
        serde_json::from_value(auth_json()).unwrap()
    }

    /// A config with one installed Provider instance, as every entry point requires.
    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut config = default_config();
        config.providers = vec![serde_json::from_value(json!({
            "kind": "remote",
            "id": PROVIDER,
            "name": "Test",
            "enabled": true,
            "manifestUrl": "https://example.invalid/provider.json",
            "sourceUrl": "https://example.invalid/provider.js",
            "runtime": "builtin-js",
            "installedAt": "fixture-installation"
        }))
        .unwrap()];
        save_config_to_path(&path, &config).unwrap();
        (dir, path)
    }

    fn mock() -> (Arc<Server>, ClientRequest) {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let mut client = ClientRequest::new(None).unwrap();
        client.test_origin = Some(format!("http://{}", server.server_addr()));
        (server, client)
    }

    /// Runs a fake endpoint on the server until it returns.
    fn script(
        server: &Arc<Server>,
        run: impl FnOnce(&Server) + Send + 'static,
    ) -> thread::JoinHandle<()> {
        let server = Arc::clone(server);
        thread::spawn(move || run(&server))
    }

    fn next_request(server: &Server, method: Method, path: &str) -> Request {
        let request = server.recv_timeout(WAIT).unwrap().expect("mock request");
        assert_eq!(request.method(), &method);
        assert_eq!(request.url(), path);
        request
    }

    /// Nothing reached the fake server (it would still be queued).
    fn assert_no_request(server: &Server) {
        assert!(server.try_recv().unwrap().is_none(), "unexpected request");
    }

    fn request_header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
        request
            .headers()
            .iter()
            .find(|header| header.field.equiv(name))
            .map(|header| header.value.as_str())
    }

    fn request_json(request: &mut Request) -> Value {
        serde_json::from_reader(request.as_reader()).unwrap()
    }

    fn request_form(request: &mut Request) -> HashMap<String, String> {
        let mut body = String::new();
        request.as_reader().read_to_string(&mut body).unwrap();
        Url::parse(&format!("http://localhost/?{body}"))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    fn respond(request: Request, status: u16, payload: Value) {
        request
            .respond(TestResponse::from_string(payload.to_string()).with_status_code(status))
            .unwrap();
    }

    fn jwt(payload: Value) -> String {
        format!("fake.{}.fake", URL_SAFE_NO_PAD.encode(payload.to_string()))
    }

    fn deadline() -> Instant {
        deadline_after(WAIT).unwrap()
    }

    fn code_reply() -> Value {
        json!({"device_code": "mock device", "user_code": "MOCK-CODE", "interval": "2"})
    }

    fn rotated() -> Value {
        json!({"access_token": ROTATED_ACCESS, "refresh_token": ROTATED_REFRESH})
    }

    fn issue_code(server: &Server, reply: Value) {
        let mut request = next_request(server, Method::Post, "/device/code");
        assert_eq!(request_json(&mut request), json!({"client_id": CLIENT}));
        respond(request, 200, reply);
    }

    /// A usage request that carries the expected session.
    fn usage_request(server: &Server, expected: &str) -> Request {
        let request = next_request(server, Method::Get, "/usage");
        assert_eq!(
            request_header(&request, "Authorization"),
            Some(format!("Bearer {expected}").as_str())
        );
        assert_eq!(request_header(&request, "X-Account"), Some(ACCOUNT));
        request
    }

    /// A refresh request that offers `token`.
    fn refresh_request(server: &Server, token: &str) -> Request {
        let mut request = next_request(server, Method::Post, "/token");
        assert_eq!(
            request_json(&mut request),
            json!({"grant_type": "refresh_token", "client_id": CLIENT, "refresh_token": token})
        );
        request
    }

    fn save_test_session(path: &Path, expires_at: Option<u64>) {
        let scope = Scope::new(path, PROVIDER).unwrap();
        save_session(
            &scope,
            &StoredSession::Connected(Session {
                access_token: ACCESS.into(),
                refresh_token: REFRESH.into(),
                account: ACCOUNT.into(),
                expires_at,
            }),
        )
        .unwrap();
    }

    fn stored(dir: &Path) -> Option<StoredSession> {
        load_session(dir, PROVIDER).unwrap()
    }

    /// Makes the next poll due now instead of waiting for the server interval.
    fn ready_to_poll(path: &Path) {
        let scope = Scope::new(path, PROVIDER).unwrap();
        pending().unwrap().get_mut(&scope).unwrap().next_poll_at = Instant::now();
    }

    fn expire(path: &Path) {
        let scope = Scope::new(path, PROVIDER).unwrap();
        pending().unwrap().get_mut(&scope).unwrap().expires_at = Instant::now();
    }

    fn poll(client: &ClientRequest, path: &Path, attempt_id: &str) -> Result<bool, String> {
        client.poll(path, PROVIDER, &spec(), attempt_id, deadline())
    }

    fn request(client: &ClientRequest, path: &Path) -> Result<AuthResponse, String> {
        client.request(path, PROVIDER, &spec(), "GET", USAGE, &[], "", deadline())
    }

    #[test]
    fn device_sign_in_exchanges_the_grant_and_saves_an_encrypted_session() {
        let (dir, path) = fixture();
        let (server, client) = mock();
        let script = script(&server, |server| {
            issue_code(server, code_reply());
            // Both pending statuses keep the sign-in waiting.
            for status in [404, 403] {
                let mut request = next_request(server, Method::Post, "/device/poll");
                assert_eq!(
                    request_json(&mut request),
                    json!({"device_code": "mock device", "user_code": "MOCK-CODE"})
                );
                respond(request, status, json!({"error": SENSITIVE}));
            }
            let request = next_request(server, Method::Post, "/device/poll");
            respond(
                request,
                200,
                json!({"authorization_code": "mock code&+", "code_verifier": "mock=verifier"}),
            );
            let mut request = next_request(server, Method::Post, "/token");
            assert_eq!(
                request_header(&request, "Content-Type"),
                Some("application/x-www-form-urlencoded")
            );
            assert_eq!(
                request_form(&mut request),
                HashMap::from([
                    ("grant_type".into(), "authorization_code".into()),
                    ("client_id".into(), CLIENT.into()),
                    ("code".into(), "mock code&+".into()),
                    (
                        "redirect_uri".into(),
                        "https://auth.example.test/callback".into()
                    ),
                    ("code_verifier".into(), "mock=verifier".into()),
                ])
            );
            respond(
                request,
                200,
                json!({
                    "access_token": ACCESS,
                    "refresh_token": REFRESH,
                    "id_token": jwt(json!({"https://example.test/account": ACCOUNT}))
                }),
            );
        });
        let launched = client.launch(&path, PROVIDER, &spec(), deadline()).unwrap();
        assert_eq!(
            serde_json::to_value(&launched).unwrap(),
            json!({
                "attemptId": launched.attempt_id,
                "userCode": "MOCK-CODE",
                "verificationUrl": "https://auth.example.test/device",
                "intervalMs": 2000,
            })
        );
        assert!(!poll(&client, &path, &launched.attempt_id).unwrap());
        ready_to_poll(&path);
        assert!(!poll(&client, &path, &launched.attempt_id).unwrap());
        ready_to_poll(&path);
        assert!(!poll(&client, &path, &launched.attempt_id).unwrap());
        ready_to_poll(&path);
        assert!(poll(&client, &path, &launched.attempt_id).unwrap());
        script.join().unwrap();
        // A finished attempt is gone and the session is an encrypted file that
        // never holds a token in the clear.
        assert_eq!(
            poll(&client, &path, &launched.attempt_id).unwrap_err(),
            INACTIVE_ATTEMPT
        );
        assert_eq!(
            session_state(dir.path(), PROVIDER).unwrap(),
            SessionState::Connected
        );
        assert!(signed_in(&path, PROVIDER).unwrap());
        let bytes = fs::read(session_path(dir.path(), PROVIDER).unwrap()).unwrap();
        assert!(is_encrypted_payload(&bytes));
        assert!(!bytes
            .windows(REFRESH.len())
            .any(|window| window == REFRESH.as_bytes()));
        assert!(matches!(
            stored(dir.path()),
            Some(StoredSession::Connected(session))
                if session.account == ACCOUNT && session.refresh_token == REFRESH
        ));
    }

    #[test]
    fn polling_waits_for_the_server_interval_and_ends_with_the_lifetime() {
        let (_dir, path) = fixture();
        let (server, client) = mock();
        let script = script(&server, |server| {
            // The interval is clamped to the sign-in lifetime; a missing one
            // defaults.
            issue_code(
                server,
                json!({"device_code": "mock device", "user_code": "MOCK-CODE", "interval": 3600}),
            );
            issue_code(
                server,
                json!({"device_code": "mock device", "user_code": "MOCK-CODE"}),
            );
        });
        let first = client.launch(&path, PROVIDER, &spec(), deadline()).unwrap();
        assert_eq!(first.interval_ms, 900_000);
        // Polling freely never reaches the server before the interval elapsed.
        for _ in 0..2 {
            assert!(!poll(&client, &path, &first.attempt_id).unwrap());
        }
        assert_no_request(&server);
        expire(&path);
        assert_eq!(
            poll(&client, &path, &first.attempt_id).unwrap_err(),
            EXPIRED_ATTEMPT
        );
        assert_eq!(
            poll(&client, &path, &first.attempt_id).unwrap_err(),
            INACTIVE_ATTEMPT
        );
        // A new launch replaces the expired attempt.
        let second = client.launch(&path, PROVIDER, &spec(), deadline()).unwrap();
        assert_eq!(second.interval_ms, 5000);
        script.join().unwrap();
        assert_no_request(&server);
    }

    #[test]
    fn cancel_ends_a_pending_sign_in() {
        let (dir, path) = fixture();
        let (server, client) = mock();
        let script = script(&server, |server| {
            issue_code(server, code_reply());
            respond(
                next_request(server, Method::Post, "/device/poll"),
                404,
                json!({"error": SENSITIVE}),
            );
        });
        let launched = client.launch(&path, PROVIDER, &spec(), deadline()).unwrap();
        // Cancelling another attempt leaves this one pending.
        cancel_sign_in(&path, PROVIDER, "another-attempt").unwrap();
        ready_to_poll(&path);
        assert!(!poll(&client, &path, &launched.attempt_id).unwrap());
        script.join().unwrap();
        cancel_sign_in(&path, PROVIDER, &launched.attempt_id).unwrap();
        assert_eq!(
            poll(&client, &path, &launched.attempt_id).unwrap_err(),
            INACTIVE_ATTEMPT
        );
        // Cancelling twice is harmless.
        cancel_sign_in(&path, PROVIDER, &launched.attempt_id).unwrap();
        assert_no_request(&server);
        assert_eq!(
            session_state(dir.path(), PROVIDER).unwrap(),
            SessionState::Disconnected
        );
    }

    #[test]
    fn a_completed_sign_in_is_not_saved_for_a_replaced_provider_instance() {
        let (dir, path) = fixture();
        let (server, client) = mock();
        let script = script(&server, |server| {
            issue_code(server, code_reply());
            respond(
                next_request(server, Method::Post, "/device/poll"),
                200,
                json!({"authorization_code": "mock code", "code_verifier": "mock verifier"}),
            );
            respond(
                next_request(server, Method::Post, "/token"),
                200,
                json!({"access_token": ACCESS, "refresh_token": REFRESH}),
            );
        });
        let launched = client.launch(&path, PROVIDER, &spec(), deadline()).unwrap();
        // The instance is reinstalled while the user is signing in.
        update_config_at_path(&path, |config| {
            if let Some(ProviderConfig::Remote { installed_at, .. }) = config.providers.first_mut()
            {
                *installed_at = Some("reinstalled".into());
            }
            Ok(())
        })
        .unwrap();
        ready_to_poll(&path);
        assert_eq!(
            poll(&client, &path, &launched.attempt_id).unwrap_err(),
            INACTIVE_ATTEMPT
        );
        script.join().unwrap();
        assert_eq!(
            session_state(dir.path(), PROVIDER).unwrap(),
            SessionState::Disconnected
        );
    }

    #[test]
    fn a_poll_response_can_be_the_token_response_without_an_exchange_step() {
        let (dir, path) = fixture();
        let mut spec = spec();
        spec.device_code.poll.grant = None;
        spec.device_code.exchange = None;
        let (server, client) = mock();
        let script = script(&server, |server| {
            issue_code(server, code_reply());
            let mut request = next_request(server, Method::Post, "/device/poll");
            assert_eq!(
                request_header(&request, "Content-Type"),
                Some("application/json")
            );
            assert_eq!(
                request_json(&mut request),
                json!({"device_code": "mock device", "user_code": "MOCK-CODE"})
            );
            respond(
                request,
                200,
                json!({"access_token": ACCESS, "refresh_token": REFRESH, "expires_in": 3600}),
            );
        });
        let launched = client.launch(&path, PROVIDER, &spec, deadline()).unwrap();
        ready_to_poll(&path);
        assert!(client
            .poll(&path, PROVIDER, &spec, &launched.attempt_id, deadline())
            .unwrap());
        script.join().unwrap();
        let Some(StoredSession::Connected(session)) = stored(dir.path()) else {
            panic!("the poll response was not stored as a session");
        };
        assert_eq!(session.access_token, ACCESS);
        assert_eq!(session.refresh_token, REFRESH);
        assert_eq!(session.account, "");
        let expires_at = session.expires_at.unwrap();
        assert!((unix_now() + 3599..=unix_now() + 3600).contains(&expires_at));
    }

    #[test]
    fn a_renewal_is_saved_before_the_retried_request() {
        let (dir, path) = fixture();
        save_test_session(&path, None);
        let (server, client) = mock();
        let storage = dir.path().to_path_buf();
        let script = script(&server, move |server| {
            for refresh_status in [503, 200] {
                respond(
                    usage_request(server, ACCESS),
                    401,
                    json!({"error": SENSITIVE}),
                );
                respond(
                    refresh_request(server, REFRESH),
                    refresh_status,
                    if refresh_status == 200 {
                        rotated()
                    } else {
                        json!({"error": SENSITIVE})
                    },
                );
            }
            // The rotated refresh token is on disk before the retried request leaves.
            let request = usage_request(server, ROTATED_ACCESS);
            assert!(matches!(
                stored(&storage),
                Some(StoredSession::Connected(session)) if session.refresh_token == ROTATED_REFRESH
            ));
            respond(request, 502, json!({"error": SENSITIVE}));
            respond(
                usage_request(server, ROTATED_ACCESS),
                200,
                json!({"plan": "mock-plan"}),
            );
        });
        // A failed renewal is a generic error that keeps the session.
        assert_eq!(
            request(&client, &path).unwrap_err(),
            "The Provider token refresh request failed (HTTP 503)."
        );
        assert_eq!(
            session_state(dir.path(), PROVIDER).unwrap(),
            SessionState::Connected
        );
        // After a successful renewal the retried response is returned as is,
        // whatever its status.
        assert_eq!(
            request(&client, &path).unwrap(),
            AuthResponse {
                status: 502,
                body: json!({"error": SENSITIVE}).to_string(),
            }
        );
        assert_eq!(
            session_state(dir.path(), PROVIDER).unwrap(),
            SessionState::Connected
        );
        assert_eq!(
            request(&client, &path).unwrap(),
            AuthResponse {
                status: 200,
                body: r#"{"plan":"mock-plan"}"#.into(),
            }
        );
        script.join().unwrap();
        assert!(signed_in(&path, PROVIDER).unwrap());
    }

    #[test]
    fn refused_renewals_require_sign_in_and_never_replay_the_token() {
        let (dir, path) = fixture();
        let (server, client) = mock();
        let script = script(&server, |server| {
            // 400, 401, and 403 all mean the refresh token is dead.
            for status in [400, 401, 403] {
                respond(
                    refresh_request(server, REFRESH),
                    status,
                    json!({"error": "invalid_grant", "message": SENSITIVE}),
                );
            }
        });
        for _ in 0..3 {
            save_test_session(&path, Some(1));
            assert_eq!(request(&client, &path).unwrap_err(), REAUTH);
            assert_eq!(
                session_state(dir.path(), PROVIDER).unwrap(),
                SessionState::NeedsReauth
            );
            assert!(!signed_in(&path, PROVIDER).unwrap());
            // The dead token is not offered again.
            assert_eq!(request(&client, &path).unwrap_err(), REAUTH);
        }
        script.join().unwrap();
        assert_no_request(&server);
        // A damaged session asks for a sign-in as well, until it is removed.
        let file = session_path(dir.path(), PROVIDER).unwrap();
        write_payload_atomic(&file, b"damaged fixture").unwrap();
        assert_eq!(
            session_state(dir.path(), PROVIDER).unwrap(),
            SessionState::NeedsReauth
        );
        assert!(request(&client, &path)
            .unwrap_err()
            .contains("Sign in again"));
        disconnect_sign_in(&path, PROVIDER).unwrap();
        assert_eq!(
            session_state(dir.path(), PROVIDER).unwrap(),
            SessionState::Disconnected
        );
        assert_eq!(request(&client, &path).unwrap_err(), NO_SESSION);
    }

    #[test]
    fn transient_renewal_failures_keep_the_session() {
        let (dir, path) = fixture();
        save_test_session(&path, Some(1));
        let (server, client) = mock();
        let script = script(&server, |server| {
            // 429 and 5xx are transient.
            for status in [429, 500, 503] {
                respond(
                    refresh_request(server, REFRESH),
                    status,
                    json!({"error": SENSITIVE}),
                );
            }
        });
        for status in [429, 500, 503] {
            let error = request(&client, &path).unwrap_err();
            assert_eq!(
                error,
                format!("The Provider token refresh request failed (HTTP {status}).")
            );
            assert_eq!(
                session_state(dir.path(), PROVIDER).unwrap(),
                SessionState::Connected
            );
        }
        script.join().unwrap();
        // So is an endpoint that cannot be reached at all.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut offline = ClientRequest::new(None).unwrap();
        offline.test_origin = Some(format!("http://127.0.0.1:{port}"));
        let error = offline
            .request(
                &path,
                PROVIDER,
                &spec(),
                "GET",
                USAGE,
                &[],
                "",
                deadline_after(Duration::from_secs(3)).unwrap(),
            )
            .unwrap_err();
        assert!(error == REQUEST_FAILED || error == TIMED_OUT, "{error}");
        assert_eq!(
            session_state(dir.path(), PROVIDER).unwrap(),
            SessionState::Connected
        );
        assert!(matches!(
            stored(dir.path()),
            Some(StoredSession::Connected(session)) if session.refresh_token == REFRESH
        ));
    }

    #[test]
    fn a_renewed_session_that_is_still_rejected_requires_sign_in() {
        let (dir, path) = fixture();
        let (server, client) = mock();
        let script = script(&server, |server| {
            // A fresh session is renewed after its 401, an expiring one up front.
            for fresh in [true, false] {
                if fresh {
                    respond(
                        usage_request(server, ACCESS),
                        401,
                        json!({"error": SENSITIVE}),
                    );
                }
                respond(refresh_request(server, REFRESH), 200, rotated());
                respond(
                    usage_request(server, ROTATED_ACCESS),
                    401,
                    json!({"error": SENSITIVE}),
                );
            }
        });
        for expires_at in [None, Some(1)] {
            save_test_session(&path, expires_at);
            assert_eq!(request(&client, &path).unwrap_err(), REAUTH);
            assert_eq!(stored(dir.path()), Some(StoredSession::Reauthenticate));
            assert_eq!(
                session_state(dir.path(), PROVIDER).unwrap(),
                SessionState::NeedsReauth
            );
        }
        script.join().unwrap();
    }

    #[test]
    fn authenticated_requests_stay_on_declared_origins_and_never_follow_redirects() {
        let (dir, path) = fixture();
        save_test_session(&path, None);
        let (server, client) = mock();
        let script = script(&server, |server| {
            // Script headers travel along but never override the declared ones.
            let mut request = next_request(server, Method::Post, "/usage?window=5h");
            assert_eq!(request_header(&request, "X-Trace"), Some("from-script"));
            assert_eq!(
                request_header(&request, "Authorization"),
                Some(format!("Bearer {ACCESS}").as_str())
            );
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            assert_eq!(body, r#"{"window":"5h"}"#);
            respond(request, 200, json!({"plan": "mock-plan"}));
            let request = next_request(server, Method::Get, "/usage");
            let location = Header::from_bytes("Location", "/unexpected-destination").unwrap();
            request
                .respond(TestResponse::empty(302).with_header(location))
                .unwrap();
        });
        let send = |method: &str, url: &str, headers: &[(String, String)], body: &str| {
            client.request(
                &path,
                PROVIDER,
                &spec(),
                method,
                url,
                headers,
                body,
                deadline(),
            )
        };
        // Other origins, downgrades, and embedded credentials are refused.
        for (url, error) in [
            ("https://other.example.test/usage", REQUEST_NOT_ALLOWED),
            ("http://api.example.test/usage", REQUEST_FAILED),
            ("https://name:pw@api.example.test/usage", REQUEST_FAILED),
        ] {
            assert_eq!(send("GET", url, &[], "").unwrap_err(), error, "{url}");
        }
        assert_no_request(&server);
        let trace = [
            ("X-Trace".to_string(), "from-script".to_string()),
            (
                "Authorization".to_string(),
                "Bearer from-script".to_string(),
            ),
        ];
        let response = send(
            "post",
            "https://api.example.test/usage?window=5h",
            &trace,
            r#"{"window":"5h"}"#,
        )
        .unwrap();
        assert_eq!(
            response,
            AuthResponse {
                status: 200,
                body: r#"{"plan":"mock-plan"}"#.into(),
            }
        );
        // A redirect is returned as is; nothing follows its Location.
        assert_eq!(
            send("GET", "https://api.example.test/usage", &[], "").unwrap(),
            AuthResponse {
                status: 302,
                body: String::new(),
            }
        );
        script.join().unwrap();
        assert_no_request(&server);
        assert_eq!(
            session_state(dir.path(), PROVIDER).unwrap(),
            SessionState::Connected
        );
    }

    #[test]
    fn an_unrenderable_step_fails_before_any_request() {
        let (dir, path) = fixture();
        save_test_session(&path, Some(1));
        let (server, client) = mock();
        let mut spec = spec();
        // `{redirectUri}` has no value once the manifest drops `redirectUri`.
        spec.redirect_uri = None;
        spec.refresh
            .body
            .insert("redirect_uri".into(), Value::String("{redirectUri}".into()));
        let error = client
            .request(&path, PROVIDER, &spec, "GET", USAGE, &[], "", deadline())
            .unwrap_err();
        assert_eq!(error, TEMPLATE_ERROR);
        assert!(!error.contains(REFRESH));
        assert_no_request(&server);
        assert_eq!(
            session_state(dir.path(), PROVIDER).unwrap(),
            SessionState::Connected
        );
    }

    #[test]
    fn local_credentials_are_detected_without_exposing_the_access_token() {
        let absent = FileCredentials {
            detected: false,
            expired: false,
        };
        let present = FileCredentials {
            detected: true,
            expired: false,
        };
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join(".fake").join("auth.json");
        let pointer = "tokens.access_token";
        let detect =
            |path: &str| detect_file_credentials(path, pointer, Some(home.path())).unwrap();

        // Missing.
        assert_eq!(detect("~/.fake/auth.json"), absent);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        // Unreadable JSON and a pointer that leads nowhere.
        for contents in [
            "not json",
            r#"{"tokens": null}"#,
            r#"{"tokens": {"access_token": "  "}}"#,
            "{}",
        ] {
            fs::write(&file, contents).unwrap();
            assert_eq!(detect("~/.fake/auth.json"), absent);
        }
        let write = |token: &str| {
            fs::write(
                &file,
                json!({"tokens": {"access_token": token}}).to_string(),
            )
            .unwrap();
        };
        // A valid, unexpired JWT.
        write(&jwt(json!({"exp": unix_now() + 3600})));
        assert_eq!(detect("~/.fake/auth.json"), present);
        // An expired JWT.
        write(&jwt(json!({"exp": unix_now() - 60})));
        assert_eq!(
            detect("~/.fake/auth.json"),
            FileCredentials {
                detected: true,
                expired: true,
            }
        );
        // An opaque token is never "expired".
        write("opaque-token");
        assert_eq!(detect("~/.fake/auth.json"), present);
        // `~` needs a home directory; a plain path is taken as given.
        assert!(detect_file_credentials("~/.fake/auth.json", pointer, None).is_err());
        assert_eq!(
            detect_file_credentials(file.to_str().unwrap(), pointer, None).unwrap(),
            present
        );
        // A key that itself contains dots is matched whole.
        fs::write(
            &file,
            json!({"https://example.test/tokens": {"access_token": "opaque-token"}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            detect_file_credentials(
                file.to_str().unwrap(),
                "https://example.test/tokens/access_token",
                None
            )
            .unwrap(),
            present
        );
    }

    #[test]
    fn session_checks_are_inert_without_a_session_file() {
        let missing = Path::new("missing-directory/config.json");
        assert_eq!(signed_in(missing, PROVIDER), Ok(false));
        assert_eq!(
            signed_in(missing, "../escape").unwrap_err(),
            "Invalid Provider instance id"
        );
        assert_eq!(
            config_dir(Path::new("relative-config.json")).unwrap(),
            Path::new(".")
        );
        // No session: no network and no deadline check either.
        assert_eq!(
            authenticated_request(
                missing,
                PROVIDER,
                &spec(),
                "GET",
                USAGE,
                &[],
                "",
                None,
                Instant::now()
            )
            .unwrap_err(),
            NO_SESSION
        );
        // A bad proxy is refused before any session lookup.
        assert_eq!(
            authenticated_request(
                missing,
                PROVIDER,
                &spec(),
                "GET",
                USAGE,
                &[],
                "",
                Some("://not-a-proxy"),
                Instant::now()
            )
            .unwrap_err(),
            "Invalid proxy configuration for the Provider sign-in."
        );
        let unresolved = "Unable to resolve the Provider sign-in storage directory.";
        assert_eq!(
            launch_sign_in(missing, PROVIDER, &spec(), None, WAIT).unwrap_err(),
            unresolved
        );
        assert_eq!(
            poll_sign_in(missing, PROVIDER, &spec(), "attempt", None, WAIT).unwrap_err(),
            unresolved
        );
        assert_eq!(
            cancel_sign_in(missing, PROVIDER, "attempt").unwrap_err(),
            unresolved
        );
    }

    #[test]
    fn auth_spec_json_uses_camel_case_and_manifest_defaults() {
        let minimal = r#"{
            "deviceCode": {
                "verificationUrl": "https://auth.example.test/device",
                "start": {
                    "url": "https://auth.example.test/code",
                    "body": {"client_id": "{clientId}"},
                    "deviceCodeField": "device_code",
                    "userCodeField": "user_code"
                },
                "poll": {
                    "url": "https://auth.example.test/poll",
                    "body": {"device_code": "{deviceCode}"},
                    "pendingStatus": [404]
                }
            },
            "clientId": "fake-client",
            "refresh": {
                "url": "https://auth.example.test/token",
                "body": {"refresh_token": "{refreshToken}"}
            },
            "request": {
                "origins": ["https://api.example.test"],
                "headers": [{"name": "Authorization", "value": "Bearer {accessToken}"}]
            }
        }"#;
        let parsed: AuthSpec = serde_json::from_str(minimal).unwrap();
        assert_eq!(parsed.device_code.lifetime_seconds, 900);
        assert_eq!(parsed.tokens, TokenFields::default());
        assert_eq!(parsed.tokens.access_token, "access_token");
        assert_eq!(parsed.tokens.expires_in, "expires_in");
        assert!(parsed.redirect_uri.is_none() && parsed.account_claim.is_none());
        assert!(parsed.methods.is_none() && parsed.device_code.exchange.is_none());
        assert!(!parsed.refresh.form && parsed.device_code.localized.is_empty());
        // The block survives a serialization round trip, as cached manifests need.
        let serialized = serde_json::to_value(&parsed).unwrap();
        assert_eq!(serialized["deviceCode"]["lifetimeSeconds"], 900);
        assert_eq!(serialized["tokens"]["refreshToken"], "refresh_token");
        assert_eq!(
            serde_json::from_value::<AuthSpec>(serialized).unwrap(),
            parsed
        );
        for (kind, name) in [
            (MethodKind::Session, "session"),
            (MethodKind::File, "file"),
            (MethodKind::Fields, "fields"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), name);
            assert_eq!(
                serde_json::from_value::<MethodKind>(json!(name)).unwrap(),
                kind
            );
        }
    }

    #[test]
    fn auth_manifest_rules_are_enforced() {
        fn validated(edit: impl FnOnce(&mut Value)) -> Result<(), String> {
            let mut value = manifest_json();
            edit(&mut value);
            validate_auth_spec(&serde_json::from_value(value).unwrap())
        }
        /// Replaces (or adds) the value at a JSON pointer of the good manifest.
        fn rewritten<'a>(pointer: &'a str, replacement: Value) -> impl FnOnce(&mut Value) + 'a {
            move |value: &mut Value| {
                let (parent, key) = pointer.rsplit_once('/').expect("manifest pointer");
                value
                    .pointer_mut(parent)
                    .expect("manifest pointer")
                    .as_object_mut()
                    .expect("manifest object")
                    .insert(key.into(), replacement);
            }
        }
        fn rejected(pointer: &str, replacement: Value, expected: &str) {
            let error = validated(rewritten(pointer, replacement)).unwrap_err();
            assert!(
                error.contains(expected),
                "expected {expected:?} in {error:?}"
            );
        }
        fn accepted(pointer: &str, replacement: Value) {
            validated(rewritten(pointer, replacement)).unwrap();
        }

        assert_eq!(validated(|_| {}), Ok(()));
        // Optional parts and equivalent permissions are accepted.
        accepted("/auth/methods", Value::Null);
        accepted("/permissions", json!(["auth:session", "net:https"]));
        accepted(
            "/permissions",
            json!([
                "auth:session",
                "net:https://AUTH.example.test:443",
                "net:https://api.example.test"
            ]),
        );
        // The standard device grant has neither a grant nor an exchange step.
        validated(|value| {
            *value.pointer_mut("/auth/deviceCode/poll/grant").unwrap() = Value::Null;
            *value.pointer_mut("/auth/deviceCode/exchange").unwrap() = Value::Null;
        })
        .unwrap();
        // Plain http is fine for loopback endpoints, and an unused permission
        // is harmless once the auth block is gone.
        validated(|value| {
            let auth = &mut value["auth"];
            auth["deviceCode"]["verificationUrl"] = json!("http://127.0.0.1:4000/device");
            auth["deviceCode"]["start"]["url"] = json!("http://127.0.0.1:4000/code");
            auth["deviceCode"]["poll"]["url"] = json!("http://127.0.0.1:4000/poll");
            auth["deviceCode"]["exchange"]["url"] = json!("http://127.0.0.1:4000/token");
            auth["refresh"]["url"] = json!("http://[::1]:4000/token");
            value["permissions"] =
                json!(["auth:session", "net:http", "net:https://api.example.test"]);
        })
        .unwrap();
        validated(|value| {
            value["auth"] = Value::Null;
            value["permissions"] = json!(["net:https"]);
        })
        .unwrap();

        rejected(
            "/runtime",
            json!("node"),
            "auth needs the builtin-js runtime",
        );
        rejected("/auth", Value::Null, "needs an auth block");
        rejected(
            "/permissions",
            json!(["net:https"]),
            "needs the auth:session permission",
        );
        for url in [
            "ftp://auth.example.test/code",
            "auth.example.test/code",
            "/code",
        ] {
            rejected(
                "/auth/deviceCode/start/url",
                json!(url),
                "absolute http(s) URL",
            );
        }
        rejected(
            "/auth/refresh/url",
            json!("http://auth.example.test/token"),
            "loopback",
        );
        rejected(
            "/auth/deviceCode/verificationUrl",
            json!("https://name:pw@auth.example.test/device"),
            "must not embed login credentials",
        );
        rejected(
            "/auth/deviceCode/exchange/url",
            json!("https://other.example.test/token"),
            "does not declare",
        );
        rejected(
            "/permissions",
            json!(["auth:session", "net:https://auth.example.test"]),
            "auth.request.origins entries",
        );
        rejected(
            "/auth/request/origins",
            json!([]),
            "needs at least one origin",
        );
        rejected(
            "/auth/request/origins",
            json!(["https://api.example.test/v1"]),
            "bare origins",
        );
        rejected(
            "/auth/request/headers",
            json!([]),
            "needs at least one entry in auth.request.headers",
        );
        rejected(
            "/auth/request/headers/0/name",
            json!("bad header"),
            "header name",
        );
        for seconds in [30, 3601] {
            rejected(
                "/auth/deviceCode/lifetimeSeconds",
                json!(seconds),
                "between 60 and 3600",
            );
        }
        rejected(
            "/auth/deviceCode/poll/pendingStatus",
            json!([]),
            "at least one HTTP status",
        );
        rejected(
            "/auth/deviceCode/exchange",
            Value::Null,
            "auth.deviceCode.grant needs auth.deviceCode.exchange",
        );
        rejected(
            "/auth/deviceCode/poll/grant",
            Value::Null,
            "the other way round",
        );
        rejected(
            "/auth/deviceCode/start/body/client_id",
            json!(1),
            "must be a string",
        );
        rejected(
            "/auth/tokens",
            json!({"accessToken": ""}),
            "must name a response field",
        );
        // A template may only use what its own step provides.
        rejected(
            "/auth/deviceCode/start/body/client_id",
            json!("{deviceCode}"),
            "not available in this step",
        );
        rejected(
            "/auth/deviceCode/poll/body/user_code",
            json!("{refreshToken}"),
            "not available in this step",
        );
        rejected(
            "/auth/deviceCode/exchange/body/code",
            json!("{accessToken}"),
            "not available in this step",
        );
        rejected(
            "/auth/refresh/body/client_id",
            json!("{deviceCode}"),
            "not available in this step",
        );
        rejected(
            "/auth/request/headers/0/value",
            json!("Bearer {refreshToken}"),
            "not available in this step",
        );
        rejected(
            "/auth/deviceCode/start/body/client_id",
            json!("{clientId"),
            "unclosed",
        );
        rejected(
            "/auth/redirectUri",
            Value::Null,
            "auth.redirectUri is not set",
        );
        // Credential methods.
        rejected(
            "/auth/methods/field",
            json!("ACCESS_TOKEN"),
            "select parameter",
        );
        rejected(
            "/auth/methods/field",
            json!("MISSING"),
            "must name a parameter",
        );
        rejected("/auth/methods/list", json!([]), "at least one method");
        rejected(
            "/auth/methods/list/0/id",
            json!("unknown"),
            "must offer every auth method id",
        );
        rejected("/auth/methods/list/0/id", json!("local"), "must be unique");
        rejected(
            "/auth/methods/list/2/kind",
            json!("session"),
            "At most one auth method",
        );
        rejected("/auth/methods/list/1/path", Value::Null, "needs a path");
        rejected(
            "/auth/methods/list/1/accessTokenPointer",
            Value::Null,
            "needs an access token pointer",
        );
        rejected(
            "/auth/methods/list/2/fields",
            json!(["MISSING", "ACCESS_TOKEN"]),
            "does not declare as a parameter",
        );
        rejected(
            "/auth/methods/list/2/requiredFields",
            json!(["CREDENTIAL_SOURCE"]),
            "subset of fields",
        );
        rejected(
            "/auth/methods/list/2/fields",
            json!([]),
            "at least one field and one required field",
        );
        rejected(
            "/auth/methods/list/2/requiredFields",
            json!([]),
            "at least one field and one required field",
        );
    }
}
