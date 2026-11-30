use std::{
    ffi::CStr,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use serde::Serialize;
use tauri::AppHandle;
#[cfg(not(test))]
use tauri::Emitter;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};
use windows_sys::Win32::{
    Foundation::ERROR_BUFFER_OVERFLOW,
    NetworkManagement::{
        IpHelper::{GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH},
        Ndis::NET_IF_OPER_STATUS_UP,
    },
    Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6},
};

use crate::{
    app_info,
    config::{
        config_path_for_app, load_or_create_config, local_api_requires_access_token,
        LocalApiBindTarget, LocalApiSettings,
    },
    local_api_token,
    logger::{LogLevel, LogSink},
    quota::{get_cached_snapshot_from_config_path, AppSnapshot},
    redact::redact_sensitive,
};
#[cfg(not(test))]
use crate::{
    refresh_coordinator::{RefreshReason, RequestScope},
    refresh_scheduler::SNAPSHOT_REFRESHED_EVENT,
};

const API_VERSION: u8 = 1;
const SERVER_RECV_TIMEOUT: Duration = Duration::from_millis(250);

static SERVER_MANAGER: OnceLock<Mutex<LocalApiServerManager>> = OnceLock::new();

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalApiNetworkInterface {
    pub id: String,
    pub name: String,
    pub addresses: Vec<LocalApiNetworkAddress>,
    pub is_private: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalApiNetworkAddress {
    pub address: String,
    pub scope_id: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalApiStatus {
    pub enabled: bool,
    pub running: bool,
    pub endpoints: Vec<String>,
    pub requires_auth: bool,
    pub token_configured: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalApiAccessToken {
    pub token: String,
}

#[derive(Default)]
struct LocalApiServerManager {
    active: Option<ActiveServer>,
    last_error: Option<String>,
}

struct ActiveServer {
    effective_config: EffectiveServerConfig,
    endpoints: Vec<String>,
    listeners: Vec<ActiveListener>,
}

struct ActiveListener {
    server: Arc<Server>,
    shutdown: Arc<AtomicBool>,
    worker: JoinHandle<()>,
}

#[derive(Clone, PartialEq, Eq)]
struct EffectiveServerConfig {
    config_path: std::path::PathBuf,
    listeners: Vec<EffectiveListenerConfig>,
}

#[derive(Clone, PartialEq, Eq)]
struct EffectiveListenerConfig {
    address: SocketAddr,
    token: Option<String>,
}

#[derive(Clone)]
struct RequestState {
    config_path: std::path::PathBuf,
    #[cfg(not(test))]
    app: AppHandle,
    token: Option<String>,
    refresh_in_flight: Arc<AtomicBool>,
    log: LogSink,
    #[cfg(test)]
    test_snapshot: Option<AppSnapshot>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HealthResponse {
    api_version: u8,
    app_version: String,
    snapshot_available: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RefreshResponse {
    accepted: bool,
    status: &'static str,
}

#[derive(Serialize)]
struct ErrorResponse<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: &'a str,
}

fn server_manager() -> &'static Mutex<LocalApiServerManager> {
    SERVER_MANAGER.get_or_init(|| Mutex::new(LocalApiServerManager::default()))
}

pub fn start(app: AppHandle) {
    reconfigure(&app);
}

pub fn reconfigure(app: &AppHandle) {
    let path = match config_path_for_app(app) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Unable to resolve local integration API config path: {error}");
            return;
        }
    };
    let loaded = match load_or_create_config(&path) {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("Unable to load local integration API settings: {error}");
            return;
        }
    };
    let log = LogSink::from_config_path(&path, &loaded.config);

    if let Err(error) =
        reconfigure_from_settings(app.clone(), path, loaded.config.local_api, log.clone())
    {
        if let Ok(mut manager) = server_manager().lock() {
            stop_active_server(&mut manager);
            manager.last_error = Some(error.clone());
        }
        let _ = log.write_unfiltered(
            LogLevel::Warn,
            "local_api",
            &format!("local integration API unavailable: {error}"),
        );
    }
}

pub fn status_for_app(app: &AppHandle) -> Result<LocalApiStatus, String> {
    let path = config_path_for_app(app)?;
    let config = load_or_create_config(&path)?.config;
    let requires_auth = local_api_requires_access_token(&config.local_api);
    let token_configured = local_api_token::read_token(&path)?.is_some();
    let manager = server_manager()
        .lock()
        .map_err(|_| "Local integration API state is unavailable".to_string())?;
    let active = manager
        .active
        .as_ref()
        .filter(|active| active.effective_config.config_path == path);

    Ok(LocalApiStatus {
        enabled: config.local_api.enabled,
        running: active.is_some(),
        endpoints: active
            .map(|active| active.endpoints.clone())
            .unwrap_or_default(),
        requires_auth,
        token_configured,
        error: manager.last_error.clone(),
    })
}

#[tauri::command]
pub async fn get_local_api_status(app: AppHandle) -> Result<LocalApiStatus, String> {
    tauri::async_runtime::spawn_blocking(move || status_for_app(&app))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn list_local_api_network_interfaces() -> Result<Vec<LocalApiNetworkInterface>, String> {
    tauri::async_runtime::spawn_blocking(list_network_interfaces)
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn get_local_api_access_token(app: AppHandle) -> Result<LocalApiAccessToken, String> {
    let token = {
        let path = config_path_for_app(&app)?;
        tauri::async_runtime::spawn_blocking(move || {
            local_api_token::read_token(&path)?.ok_or_else(|| {
                "Save or generate a local integration API access token before showing it"
                    .to_string()
            })
        })
        .await
        .map_err(|error| error.to_string())??
    };
    Ok(LocalApiAccessToken { token })
}

#[tauri::command]
pub async fn set_local_api_access_token(
    app: AppHandle,
    token: Option<String>,
) -> Result<LocalApiAccessToken, String> {
    let path = config_path_for_app(&app)?;
    let token = tauri::async_runtime::spawn_blocking(move || {
        let token = token.unwrap_or_else(local_api_token::generate_token);
        local_api_token::write_token(&path, &token)?;
        Ok::<String, String>(token)
    })
    .await
    .map_err(|error| error.to_string())??;
    reconfigure(&app);
    Ok(LocalApiAccessToken { token })
}

fn reconfigure_from_settings(
    app: AppHandle,
    config_path: std::path::PathBuf,
    settings: LocalApiSettings,
    log: LogSink,
) -> Result<(), String> {
    #[cfg(test)]
    let _ = &app;

    let mut manager = server_manager()
        .lock()
        .map_err(|_| "Local integration API state is unavailable".to_string())?;

    if !settings.enabled {
        stop_active_server(&mut manager);
        manager.last_error = None;
        let _ = log.write_unfiltered(
            LogLevel::Info,
            "local_api",
            "local integration API disabled",
        );
        return Ok(());
    }

    let network_token = if local_api_requires_access_token(&settings) {
        Some(local_api_token::read_token(&config_path)?.ok_or_else(|| {
            "Set and save a local integration API access token before enabling network listeners"
                .to_string()
        })?)
    } else {
        None
    };
    let listener_configs = listener_configs_for_settings(&settings, network_token.as_deref())?;
    let effective_config = EffectiveServerConfig {
        config_path: config_path.clone(),
        listeners: listener_configs.clone(),
    };

    if manager
        .active
        .as_ref()
        .is_some_and(|active| active.effective_config == effective_config)
    {
        manager.last_error = None;
        return Ok(());
    }

    stop_active_server(&mut manager);

    let servers = listener_configs
        .iter()
        .map(|listener| {
            Server::http(listener.address)
                .map(Arc::new)
                .map_err(|error| format!("Unable to listen on {}: {error}", listener.address))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let refresh_in_flight = Arc::new(AtomicBool::new(false));
    let endpoints = listener_configs
        .iter()
        .map(|listener| endpoint_for_socket_address(listener.address))
        .collect::<Vec<_>>();
    let listeners = servers
        .into_iter()
        .zip(listener_configs)
        .map(|(server, listener_config)| {
            let shutdown = Arc::new(AtomicBool::new(false));
            let state = RequestState {
                config_path: config_path.clone(),
                #[cfg(not(test))]
                app: app.clone(),
                token: listener_config.token,
                refresh_in_flight: refresh_in_flight.clone(),
                log: log.clone(),
                #[cfg(test)]
                test_snapshot: None,
            };
            let worker = spawn_server_worker(server.clone(), shutdown.clone(), state);
            ActiveListener {
                server,
                shutdown,
                worker,
            }
        })
        .collect();

    let requires_auth = network_token.is_some();
    manager.active = Some(ActiveServer {
        effective_config,
        endpoints: endpoints.clone(),
        listeners,
    });
    manager.last_error = None;
    let _ = log.write_unfiltered(
        LogLevel::Info,
        "local_api",
        &format!(
            "local integration API listening endpoints={} authenticationRequired={requires_auth}",
            endpoints.join(",")
        ),
    );
    Ok(())
}

fn stop_active_server(manager: &mut LocalApiServerManager) {
    if let Some(active) = manager.active.take() {
        for listener in &active.listeners {
            listener.shutdown.store(true, Ordering::Release);
            listener.server.unblock();
        }
        for listener in active.listeners {
            let _ = listener.worker.join();
        }
    }
}

fn spawn_server_worker(
    server: Arc<Server>,
    shutdown: Arc<AtomicBool>,
    state: RequestState,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("quotabarwin-local-api".to_string())
        .spawn(move || {
            while !shutdown.load(Ordering::Acquire) {
                match server.recv_timeout(SERVER_RECV_TIMEOUT) {
                    Ok(Some(request)) => handle_request(request, &state),
                    Ok(None) => {}
                    Err(_) if shutdown.load(Ordering::Acquire) => break,
                    Err(error) => {
                        let _ = state.log.write(
                            LogLevel::Warn,
                            "local_api",
                            &format!("local integration API request receive failed: {error}"),
                        );
                    }
                }
            }
        })
        .expect("failed to start local integration API thread")
}

fn handle_request(request: Request, state: &RequestState) {
    if !is_authorized(&request, state.token.as_deref()) {
        let _ = request.respond(json_response(
            401,
            &ErrorResponse {
                error: ErrorBody {
                    code: "unauthorized",
                    message: "A valid Authorization bearer token is required.",
                },
            },
        ));
        return;
    }

    let path = request.url().split('?').next().unwrap_or(request.url());
    let response = match (request.method(), path) {
        (&Method::Get, "/v1/health") => health_response(state),
        (&Method::Get, "/v1/snapshot") => snapshot_response(state),
        (&Method::Post, "/v1/refresh") => refresh_response(state),
        _ => json_response(
            404,
            &ErrorResponse {
                error: ErrorBody {
                    code: "not_found",
                    message: "The requested local integration API endpoint does not exist.",
                },
            },
        ),
    };
    let _ = request.respond(response);
}

fn health_response(state: &RequestState) -> Response<std::io::Cursor<Vec<u8>>> {
    let snapshot_available = get_cached_snapshot_from_config_path(&state.config_path)
        .ok()
        .flatten()
        .is_some();
    json_response(
        200,
        &HealthResponse {
            api_version: API_VERSION,
            app_version: app_info::app_display_version(),
            snapshot_available,
        },
    )
}

fn snapshot_response(state: &RequestState) -> Response<std::io::Cursor<Vec<u8>>> {
    #[cfg(test)]
    if let Some(snapshot) = state.test_snapshot.clone() {
        return json_response(200, &public_snapshot(snapshot));
    }

    match get_cached_snapshot_from_config_path(&state.config_path) {
        Ok(Some(snapshot)) => json_response(200, &public_snapshot(snapshot)),
        Ok(None) => json_response(
            404,
            &ErrorResponse {
                error: ErrorBody {
                    code: "snapshot_unavailable",
                    message: "No quota snapshot is available yet.",
                },
            },
        ),
        Err(_) => json_response(
            503,
            &ErrorResponse {
                error: ErrorBody {
                    code: "snapshot_unavailable",
                    message: "The quota snapshot is temporarily unavailable.",
                },
            },
        ),
    }
}

#[cfg(test)]
fn refresh_response(state: &RequestState) -> Response<std::io::Cursor<Vec<u8>>> {
    if state
        .refresh_in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return json_response(
            202,
            &RefreshResponse {
                accepted: false,
                status: "refresh-in-progress",
            },
        );
    }
    state.refresh_in_flight.store(false, Ordering::Release);
    json_response(
        202,
        &RefreshResponse {
            accepted: true,
            status: "scheduled",
        },
    )
}

#[cfg(not(test))]
fn refresh_response(state: &RequestState) -> Response<std::io::Cursor<Vec<u8>>> {
    if state
        .refresh_in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return json_response(
            202,
            &RefreshResponse {
                accepted: false,
                status: "refresh-in-progress",
            },
        );
    }

    let state = state.clone();
    thread::Builder::new()
        .name("quotabarwin-local-api-refresh".to_string())
        .spawn(move || {
            // Same coordinator as every other entry (an API refresh joins the
            // active round); the legacy event is emitted once per completion.
            let result = crate::refresh_runtime::refresh_and_wait(
                &state.config_path,
                RequestScope::All,
                RefreshReason::Api,
            );
            match result {
                Ok(snapshot) => {
                    let _ = state.app.emit(SNAPSHOT_REFRESHED_EVENT, snapshot);
                    let _ = state
                        .log
                        .write(LogLevel::Info, "local_api", "API refresh completed");
                }
                Err(error) => {
                    let _ = state.log.write(
                        LogLevel::Warn,
                        "local_api",
                        &format!("API refresh failed: {error}"),
                    );
                }
            }
            state.refresh_in_flight.store(false, Ordering::Release);
        })
        .expect("failed to start local integration API refresh");

    json_response(
        202,
        &RefreshResponse {
            accepted: true,
            status: "scheduled",
        },
    )
}

fn public_snapshot(mut snapshot: AppSnapshot) -> AppSnapshot {
    for provider in &mut snapshot.providers {
        provider.metadata = None;
        provider.diagnostics = None;
        provider.error = provider.error.take().map(|error| redact_sensitive(&error));
    }
    snapshot
}

fn json_response<T: Serialize>(status: u16, body: &T) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::to_vec(body).unwrap_or_else(|_| {
        br#"{"error":{"code":"serialization_failed","message":"Unable to serialize API response."}}"#
            .to_vec()
    });
    Response::from_data(body)
        .with_status_code(StatusCode(status))
        .with_header(
            Header::from_bytes(
                &b"Content-Type"[..],
                &b"application/json; charset=utf-8"[..],
            )
            .expect("valid content type header"),
        )
        .with_header(
            Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..])
                .expect("valid cache control header"),
        )
}

fn is_authorized(request: &Request, expected_token: Option<&str>) -> bool {
    let Some(expected_token) = expected_token else {
        return true;
    };
    let Some(header) = request.headers().iter().find(|header| {
        header
            .field
            .to_string()
            .eq_ignore_ascii_case("authorization")
    }) else {
        return false;
    };
    let Some(token) = header.value.as_str().strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_equals(token, expected_token)
}

fn constant_time_equals(left: &str, right: &str) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.as_bytes()
        .iter()
        .zip(right.as_bytes())
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

fn listener_configs_for_settings(
    settings: &LocalApiSettings,
    network_token: Option<&str>,
) -> Result<Vec<EffectiveListenerConfig>, String> {
    let interfaces = if bind_target_needs_interface_enumeration(&settings.bind_target) {
        list_network_interfaces()?
    } else {
        Vec::new()
    };
    listener_configs_for_bind_target(
        &settings.bind_target,
        settings.port,
        &interfaces,
        network_token,
    )
}

fn bind_target_needs_interface_enumeration(bind_target: &LocalApiBindTarget) -> bool {
    match bind_target {
        LocalApiBindTarget::Loopback => false,
        LocalApiBindTarget::NetworkInterfaces { adapter_ids, .. } => !adapter_ids.is_empty(),
        LocalApiBindTarget::NetworkInterface { .. }
        | LocalApiBindTarget::AllNetworkInterfaces { .. } => true,
    }
}

fn listener_configs_for_bind_target(
    bind_target: &LocalApiBindTarget,
    port: u16,
    interfaces: &[LocalApiNetworkInterface],
    network_token: Option<&str>,
) -> Result<Vec<EffectiveListenerConfig>, String> {
    let mut listeners = match bind_target {
        LocalApiBindTarget::Loopback => vec![EffectiveListenerConfig {
            address: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            token: None,
        }],
        _ => {
            let addresses = addresses_for_bind_target(bind_target, interfaces)?;
            if addresses.is_empty() {
                Vec::new()
            } else {
                let token = network_token.ok_or_else(|| {
                    "Local integration API network token is unavailable".to_string()
                })?;
                addresses
                    .into_iter()
                    .map(|address| {
                        Ok(EffectiveListenerConfig {
                            address: socket_address_for_network_address(&address, port)?,
                            token: Some(token.to_string()),
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?
            }
        }
    };

    if bind_target_includes_loopback(bind_target) {
        listeners.push(EffectiveListenerConfig {
            address: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            token: None,
        });
    }
    listeners.sort_by(|left, right| left.address.cmp(&right.address));
    listeners.dedup_by(|left, right| left.address == right.address);
    Ok(listeners)
}

fn bind_target_includes_loopback(bind_target: &LocalApiBindTarget) -> bool {
    match bind_target {
        LocalApiBindTarget::Loopback => false,
        LocalApiBindTarget::NetworkInterface {
            include_loopback, ..
        }
        | LocalApiBindTarget::NetworkInterfaces {
            include_loopback, ..
        }
        | LocalApiBindTarget::AllNetworkInterfaces { include_loopback } => *include_loopback,
    }
}

fn addresses_for_bind_target(
    bind_target: &LocalApiBindTarget,
    interfaces: &[LocalApiNetworkInterface],
) -> Result<Vec<LocalApiNetworkAddress>, String> {
    let selected_ids: Option<Vec<&str>> = match bind_target {
        LocalApiBindTarget::Loopback => {
            return Ok(vec![LocalApiNetworkAddress {
                address: Ipv4Addr::LOCALHOST.to_string(),
                scope_id: None,
            }]);
        }
        LocalApiBindTarget::NetworkInterface { adapter_id, .. } => Some(vec![adapter_id]),
        LocalApiBindTarget::NetworkInterfaces {
            adapter_ids,
            include_loopback,
        } => {
            if adapter_ids.is_empty() {
                if *include_loopback {
                    return Ok(Vec::new());
                }
                return Err(
                    "Select at least one local integration API network interface".to_string(),
                );
            }
            Some(adapter_ids.iter().map(String::as_str).collect())
        }
        LocalApiBindTarget::AllNetworkInterfaces { .. } => None,
    };
    let selected_interfaces = match selected_ids {
        Some(ids) => ids
            .into_iter()
            .map(|id| {
                interfaces
                    .iter()
                    .find(|interface| interface.id == id)
                    .ok_or_else(|| {
                        "The selected local integration API network interface is unavailable"
                            .to_string()
                    })
            })
            .collect::<Result<Vec<_>, _>>()?,
        None => interfaces.iter().collect(),
    };

    let mut addresses = selected_interfaces
        .into_iter()
        .flat_map(|interface| interface.addresses.iter())
        .cloned()
        .collect::<Vec<_>>();
    addresses.sort_by(|left, right| {
        left.address
            .cmp(&right.address)
            .then_with(|| left.scope_id.cmp(&right.scope_id))
    });
    addresses.dedup();
    if addresses.is_empty() {
        return Err("No active local integration API network interfaces are available".to_string());
    }
    Ok(addresses)
}

fn socket_address_for_network_address(
    network_address: &LocalApiNetworkAddress,
    port: u16,
) -> Result<SocketAddr, String> {
    match network_address
        .address
        .parse::<IpAddr>()
        .map_err(|_| "The selected local integration API address is invalid".to_string())?
    {
        IpAddr::V4(ip) => Ok(SocketAddr::new(IpAddr::V4(ip), port)),
        IpAddr::V6(ip) => Ok(SocketAddr::V6(SocketAddrV6::new(
            ip,
            port,
            0,
            network_address.scope_id.unwrap_or(0),
        ))),
    }
}

fn endpoint_for_socket_address(address: SocketAddr) -> String {
    match address {
        SocketAddr::V4(address) => format!("http://{address}"),
        SocketAddr::V6(address) if address.scope_id() == 0 => {
            format!("http://[{}]:{}", address.ip(), address.port())
        }
        SocketAddr::V6(address) => {
            format!(
                "http://[{}%25{}]:{}",
                address.ip(),
                address.scope_id(),
                address.port()
            )
        }
    }
}

fn list_network_interfaces() -> Result<Vec<LocalApiNetworkInterface>, String> {
    let mut buffer_length = 15_000_u32;
    let mut buffer = Vec::<u8>::new();
    loop {
        buffer.resize(buffer_length as usize, 0);
        let result = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC as u32,
                0,
                std::ptr::null(),
                buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut buffer_length,
            )
        };
        if result == ERROR_BUFFER_OVERFLOW {
            buffer.clear();
            continue;
        }
        if result != 0 {
            return Err(format!(
                "Unable to enumerate local network interfaces (Windows error {result})"
            ));
        }
        break;
    }

    let mut interfaces: Vec<LocalApiNetworkInterface> = Vec::new();
    let mut adapter = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !adapter.is_null() {
        let current = unsafe { &*adapter };
        if current.OperStatus == NET_IF_OPER_STATUS_UP {
            let id = unsafe { CStr::from_ptr(current.AdapterName.cast()) }
                .to_string_lossy()
                .into_owned();
            let name = unsafe { wide_string(current.FriendlyName) };
            let name = if name.is_empty() { id.clone() } else { name };
            let mut unicast = current.FirstUnicastAddress;
            while !unicast.is_null() {
                let current_unicast = unsafe { &*unicast };
                if let Some((address, is_private)) = unsafe {
                    usable_network_address_with_interface_index(
                        current_unicast.Address.lpSockaddr,
                        current.Ipv6IfIndex,
                    )
                } {
                    if let Some(interface) =
                        interfaces.iter_mut().find(|interface| interface.id == id)
                    {
                        interface.addresses.push(address);
                        interface.is_private |= is_private;
                    } else {
                        interfaces.push(LocalApiNetworkInterface {
                            id: id.clone(),
                            name: name.clone(),
                            addresses: vec![address],
                            is_private,
                        });
                    }
                }
                unicast = current_unicast.Next;
            }
        }
        adapter = current.Next;
    }

    for interface in &mut interfaces {
        interface.addresses.sort_by(|left, right| {
            left.address
                .cmp(&right.address)
                .then_with(|| left.scope_id.cmp(&right.scope_id))
        });
        interface.addresses.dedup();
    }
    interfaces.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(interfaces)
}

unsafe fn wide_string(pointer: *mut u16) -> String {
    if pointer.is_null() {
        return String::new();
    }
    let mut length = 0;
    while unsafe { *pointer.add(length) } != 0 {
        length += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(pointer, length) })
}

unsafe fn usable_network_address_with_interface_index(
    pointer: *mut windows_sys::Win32::Networking::WinSock::SOCKADDR,
    ipv6_interface_index: u32,
) -> Option<(LocalApiNetworkAddress, bool)> {
    if pointer.is_null() {
        return None;
    }
    match unsafe { (*pointer).sa_family } {
        AF_INET => {
            let address = unsafe { &*(pointer.cast::<SOCKADDR_IN>()) };
            let bytes = unsafe { address.sin_addr.S_un.S_un_b };
            let ip = Ipv4Addr::new(bytes.s_b1, bytes.s_b2, bytes.s_b3, bytes.s_b4);
            if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
                return None;
            }
            Some((
                LocalApiNetworkAddress {
                    address: ip.to_string(),
                    scope_id: None,
                },
                ip.is_private() || ip.is_link_local(),
            ))
        }
        AF_INET6 => {
            let address = unsafe { &*(pointer.cast::<SOCKADDR_IN6>()) };
            let bytes = unsafe { address.sin6_addr.u.Byte };
            let ip = Ipv6Addr::from(bytes);
            if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
                return None;
            }
            let scope_id = if ip.is_unicast_link_local() {
                let scope_id = unsafe { address.Anonymous.sin6_scope_id };
                let scope_id = if scope_id == 0 {
                    ipv6_interface_index
                } else {
                    scope_id
                };
                (scope_id != 0).then_some(scope_id)
            } else {
                None
            };
            if ip.is_unicast_link_local() && scope_id.is_none() {
                return None;
            }
            Some((
                LocalApiNetworkAddress {
                    address: ip.to_string(),
                    scope_id,
                },
                ip.is_unique_local() || ip.is_unicast_link_local(),
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpStream,
    };

    fn start_test_server(
        snapshot: AppSnapshot,
        token: Option<String>,
    ) -> (
        tempfile::TempDir,
        SocketAddr,
        Arc<Server>,
        Arc<AtomicBool>,
        JoinHandle<()>,
    ) {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.quotaBarWin.json");
        let config = crate::config::default_config();
        crate::config::save_config_to_path(&config_path, &config).expect("save config");
        let log = LogSink::from_config_path(&config_path, &config);
        let server = Arc::new(
            Server::http(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .expect("start test server"),
        );
        let address = server.server_addr().to_ip().expect("IP listener");
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker = spawn_server_worker(
            server.clone(),
            shutdown.clone(),
            RequestState {
                config_path,
                token,
                refresh_in_flight: Arc::new(AtomicBool::new(false)),
                log,
                test_snapshot: Some(snapshot),
            },
        );

        (temp, address, server, shutdown, worker)
    }

    fn request(address: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(address).expect("connect to local API");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        stream.write_all(request.as_bytes()).expect("write request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");
        response
    }

    fn stop_test_server(server: Arc<Server>, shutdown: Arc<AtomicBool>, worker: JoinHandle<()>) {
        shutdown.store(true, Ordering::Release);
        server.unblock();
        worker.join().expect("join server worker");
    }

    fn successful_snapshot() -> AppSnapshot {
        AppSnapshot {
            schema_version: 1,
            refreshed_at: "2026-08-19T00:00:00Z".to_string(),
            providers: vec![crate::quota::ProviderSnapshot {
                id: "fixture-provider".to_string(),
                name: "Fixture Provider".to_string(),
                status: "ok".to_string(),
                source: "remote".to_string(),
                updated_at: None,
                windows: Vec::new(),
                error: None,
                diagnostics: Some(crate::quota::ProviderDiagnostics {
                    checked_at: "2026-08-19T00:00:00Z".to_string(),
                    messages: vec!["internal".to_string()],
                    command_path: None,
                    exit_code: None,
                    duration_ms: None,
                    timed_out: None,
                    stderr: None,
                }),
                metadata: Some(serde_json::json!({ "private": true })),
            }],
        }
    }

    #[test]
    fn http_api_serves_health_snapshot_and_refresh_over_loopback() {
        let (_temp, address, server, shutdown, worker) =
            start_test_server(successful_snapshot(), None);

        let health = request(
            address,
            "GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(health.starts_with("HTTP/1.1 200"), "{health}");
        assert!(health.contains("\"apiVersion\":1"), "{health}");

        let snapshot = request(
            address,
            "GET /v1/snapshot HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(snapshot.starts_with("HTTP/1.1 200"), "{snapshot}");
        assert!(snapshot.contains("fixture-provider"), "{snapshot}");
        assert!(snapshot.contains("\"metadata\":null"), "{snapshot}");
        assert!(snapshot.contains("\"diagnostics\":null"), "{snapshot}");
        assert!(!snapshot.contains("\"private\":true"), "{snapshot}");

        let refresh = request(
            address,
            "POST /v1/refresh HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(refresh.starts_with("HTTP/1.1 202"), "{refresh}");
        assert!(refresh.contains("\"accepted\":true"), "{refresh}");

        stop_test_server(server, shutdown, worker);
    }

    #[test]
    fn http_api_rejects_missing_network_access_token() {
        let token = "x".repeat(32);
        let (_temp, address, server, shutdown, worker) =
            start_test_server(successful_snapshot(), Some(token.clone()));

        let missing_token = request(
            address,
            "GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(missing_token.starts_with("HTTP/1.1 401"), "{missing_token}");

        let authorized = request(
            address,
            &format!(
                "GET /v1/health HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(authorized.starts_with("HTTP/1.1 200"), "{authorized}");

        stop_test_server(server, shutdown, worker);
    }

    #[test]
    fn token_comparison_requires_exact_matching_values() {
        assert!(constant_time_equals("abcd", "abcd"));
        assert!(!constant_time_equals("abcd", "abce"));
        assert!(!constant_time_equals("abcd", "abc"));
    }

    #[test]
    fn public_snapshot_excludes_private_provider_details() {
        let token = "x".repeat(40);
        let snapshot = AppSnapshot {
            schema_version: 1,
            refreshed_at: "2026-08-19T00:00:00Z".to_string(),
            providers: vec![crate::quota::ProviderSnapshot {
                id: "provider".to_string(),
                name: "Provider".to_string(),
                status: "error".to_string(),
                source: "remote".to_string(),
                updated_at: None,
                windows: Vec::new(),
                error: Some(format!("Authorization: Bearer {token}")),
                diagnostics: Some(crate::quota::ProviderDiagnostics {
                    checked_at: "2026-08-19T00:00:00Z".to_string(),
                    messages: vec!["internal".to_string()],
                    command_path: Some("C:\\secret.exe".to_string()),
                    exit_code: Some(1),
                    duration_ms: Some(1),
                    timed_out: Some(false),
                    stderr: Some("internal".to_string()),
                }),
                metadata: Some(serde_json::json!({ "private": true })),
            }],
        };

        let sanitized = public_snapshot(snapshot);
        let provider = &sanitized.providers[0];
        assert!(provider.metadata.is_none());
        assert!(provider.diagnostics.is_none());
        assert!(!provider
            .error
            .as_deref()
            .unwrap_or_default()
            .contains(&token));
    }

    fn enabled_settings(bind_target: LocalApiBindTarget) -> LocalApiSettings {
        LocalApiSettings {
            enabled: true,
            bind_target,
            port: 41833,
        }
    }

    #[test]
    fn loopback_does_not_require_authentication() {
        assert!(!local_api_requires_access_token(&enabled_settings(
            LocalApiBindTarget::Loopback
        )));
        assert!(local_api_requires_access_token(&enabled_settings(
            LocalApiBindTarget::NetworkInterface {
                adapter_id: "adapter".to_string(),
                include_loopback: true,
            }
        )));
        assert!(local_api_requires_access_token(&enabled_settings(
            LocalApiBindTarget::NetworkInterfaces {
                adapter_ids: vec!["adapter".to_string()],
                include_loopback: true,
            }
        )));
        assert!(local_api_requires_access_token(&enabled_settings(
            LocalApiBindTarget::AllNetworkInterfaces {
                include_loopback: true,
            }
        )));
        assert!(!local_api_requires_access_token(&enabled_settings(
            LocalApiBindTarget::NetworkInterfaces {
                adapter_ids: Vec::new(),
                include_loopback: true,
            }
        )));
    }

    #[test]
    fn selected_or_all_network_interfaces_resolve_to_every_active_address() {
        let interfaces = vec![
            LocalApiNetworkInterface {
                id: "ethernet".to_string(),
                name: "Ethernet".to_string(),
                addresses: vec![
                    LocalApiNetworkAddress {
                        address: "192.168.1.10".to_string(),
                        scope_id: None,
                    },
                    LocalApiNetworkAddress {
                        address: "10.0.0.10".to_string(),
                        scope_id: None,
                    },
                ],
                is_private: true,
            },
            LocalApiNetworkInterface {
                id: "wifi".to_string(),
                name: "Wi-Fi".to_string(),
                addresses: vec![LocalApiNetworkAddress {
                    address: "192.168.50.10".to_string(),
                    scope_id: None,
                }],
                is_private: true,
            },
        ];

        let selected = addresses_for_bind_target(
            &LocalApiBindTarget::NetworkInterfaces {
                adapter_ids: vec!["wifi".to_string(), "ethernet".to_string()],
                include_loopback: true,
            },
            &interfaces,
        )
        .expect("selected interfaces resolve");
        assert_eq!(
            selected,
            vec![
                LocalApiNetworkAddress {
                    address: "10.0.0.10".to_string(),
                    scope_id: None,
                },
                LocalApiNetworkAddress {
                    address: "192.168.1.10".to_string(),
                    scope_id: None,
                },
                LocalApiNetworkAddress {
                    address: "192.168.50.10".to_string(),
                    scope_id: None,
                },
            ]
        );

        let all = addresses_for_bind_target(
            &LocalApiBindTarget::AllNetworkInterfaces {
                include_loopback: true,
            },
            &interfaces,
        )
        .expect("all interfaces resolve");
        assert_eq!(all, selected);
    }

    #[test]
    fn loopback_and_network_listeners_use_independent_authentication() {
        let interfaces = vec![LocalApiNetworkInterface {
            id: "ethernet".to_string(),
            name: "Ethernet".to_string(),
            addresses: vec![LocalApiNetworkAddress {
                address: "192.168.1.10".to_string(),
                scope_id: None,
            }],
            is_private: true,
        }];
        let listeners = listener_configs_for_bind_target(
            &LocalApiBindTarget::NetworkInterfaces {
                adapter_ids: vec!["ethernet".to_string()],
                include_loopback: true,
            },
            41833,
            &interfaces,
            Some("x"),
        )
        .expect("listeners resolve");

        assert_eq!(listeners.len(), 2);
        assert!(listeners.iter().any(|listener| {
            listener.address == "127.0.0.1:41833".parse().unwrap() && listener.token.is_none()
        }));
        assert!(listeners.iter().any(|listener| {
            listener.address == "192.168.1.10:41833".parse().unwrap()
                && listener.token.as_deref() == Some("x")
        }));
    }

    #[test]
    fn an_empty_network_selection_can_listen_on_loopback_only() {
        assert!(!bind_target_needs_interface_enumeration(
            &LocalApiBindTarget::NetworkInterfaces {
                adapter_ids: Vec::new(),
                include_loopback: true,
            }
        ));
        let listeners = listener_configs_for_bind_target(
            &LocalApiBindTarget::NetworkInterfaces {
                adapter_ids: Vec::new(),
                include_loopback: true,
            },
            41833,
            &[],
            None,
        )
        .expect("loopback-only selection resolves");

        assert_eq!(listeners.len(), 1);
        assert_eq!(listeners[0].address, "127.0.0.1:41833".parse().unwrap());
        assert!(listeners[0].token.is_none());
    }

    #[test]
    fn ipv6_network_listener_preserves_scope_and_uses_a_valid_url() {
        let interfaces = vec![LocalApiNetworkInterface {
            id: "ethernet".to_string(),
            name: "Ethernet".to_string(),
            addresses: vec![LocalApiNetworkAddress {
                address: "fe80::1234".to_string(),
                scope_id: Some(12),
            }],
            is_private: true,
        }];
        let listeners = listener_configs_for_bind_target(
            &LocalApiBindTarget::NetworkInterfaces {
                adapter_ids: vec!["ethernet".to_string()],
                include_loopback: false,
            },
            41833,
            &interfaces,
            Some("x"),
        )
        .expect("IPv6 listener resolves");

        assert_eq!(listeners.len(), 1);
        assert_eq!(
            endpoint_for_socket_address(listeners[0].address),
            "http://[fe80::1234%2512]:41833"
        );
        assert_eq!(listeners[0].token.as_deref(), Some("x"));
    }
}

// ---------------------------------------------------------------------------
// T10a: Local Integration API contract against the v1.9.1 baseline goldens
// (`fixtures/expected/legacy/api-*.json` + `api-*.meta.json`).
//
// In-process port of `api-harness.rs.txt`: the real `handle_request` is driven
// over a loopback listener with an ephemeral port (`RequestState` carries no
// `AppHandle` under cfg(test); `refresh_response` only flips the in-flight
// flag). The healthy state is produced by the production refresh pipeline in
// this process ("the generator's config dir right after a full refresh"). The
// no-snapshot cases use a config path the process-wide store has never seen,
// exactly like a fresh app start: `GET /v1/snapshot` serves the in-memory
// store first. Status and the deterministic headers are compared with the
// `.meta.json`; bodies are compared byte for byte with the goldens (no
// trailing newline) after the README normalization. The normalizer mirrors
// `tests/legacy_cli_golden.rs` (the rules API bodies and the disk cache can
// contain: R1, R2, R4, R6, R7).
// ---------------------------------------------------------------------------
#[cfg(test)]
mod golden_tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpStream,
        path::{Path, PathBuf},
    };

    const GOLDEN_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../fixtures/expected/legacy");
    const CONFIG_FILE_NAME: &str = "config.quotaBarWin.json";
    const SNAPSHOT_FILE_NAME: &str = "last_snapshot.quotaBarWin.json";
    /// Fake token for the network-listener case; never appears in any body.
    const TOKEN: &str = "golden-fake-token-00000000000000000000000000000000";
    const READ_TIMEOUT: Duration = Duration::from_secs(5);

    fn golden_bytes(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(GOLDEN_DIR).join(name))
            .unwrap_or_else(|error| panic!("read golden {name}: {error}"))
    }

    fn golden_text(name: &str) -> String {
        String::from_utf8(golden_bytes(name)).expect("golden is UTF-8")
    }

    /// `api-*.meta.json`: the request and the deterministic response headers.
    #[derive(serde::Deserialize)]
    struct ApiMeta {
        status: u16,
        method: String,
        path: String,
        server: String,
        #[serde(rename = "contentType")]
        content_type: String,
        #[serde(rename = "cacheControl")]
        cache_control: String,
    }

    fn api_meta(name: &str) -> ApiMeta {
        serde_json::from_str(&golden_text(&format!("{name}.meta.json")))
            .unwrap_or_else(|error| panic!("parse {name}.meta.json: {error}"))
    }

    // --- Fake Provider state: generate.ps1 phase 1 -----------------------------

    /// The two healthy `node` Providers' cached sources.
    const SOURCE_A: &str = r#"console.log(JSON.stringify({id:"golden-ok-a",name:"Golden A",status:"ok",updatedAt:null,windows:[{id:"weekly",label:"Weekly",usedPercent:28,confidence:"exact"}]}));"#;
    const SOURCE_B: &str = r#"console.log(JSON.stringify({id:"golden-ok-b",name:"Golden B",status:"ok",updatedAt:null,windows:[{id:"weekly",label:"Weekly",usedPercent:64,confidence:"exact"}]}));"#;

    /// The flat legacy layout the `quota.rs` test helpers create.
    fn write_provider_cache(cfg_dir: &Path, id: &str, name: &str, source: &str) {
        let dir = cfg_dir.join("providers").join("remote").join(id);
        std::fs::create_dir_all(&dir).expect("create provider dir");
        std::fs::write(
            dir.join("provider.json"),
            format!(
                r#"{{"schemaVersion":1,"id":"{id}","displayName":"{name}","version":"1.0.0","runtime":"node","entry":"provider.cjs","requiredEnvVars":[],"output":"provider-snapshot-v1"}}"#
            ),
        )
        .expect("write provider manifest");
        std::fs::write(dir.join("provider.cjs"), source).expect("write provider source");
    }

    /// `<temp>\cfg` holding the canonical fake config (the committed
    /// `config-schema29-fake.json`, byte-identical to what generate.ps1
    /// spliced) and the two healthy provider caches; returns the config path.
    /// `golden-broken` has no cache on purpose.
    fn install_fake_providers(temp: &tempfile::TempDir) -> PathBuf {
        let cfg_dir = temp.path().join("cfg");
        std::fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        let config_path = cfg_dir.join(CONFIG_FILE_NAME);
        let config = golden_text("config-schema29-fake.json").replace(
            "<CONFIG_DIR>",
            &cfg_dir.display().to_string().replace('\\', "\\\\"),
        );
        std::fs::write(&config_path, config).expect("write config");
        write_provider_cache(&cfg_dir, "golden-ok-a", "Golden A", SOURCE_A);
        write_provider_cache(&cfg_dir, "golden-ok-b", "Golden B", SOURCE_B);
        config_path
    }

    /// "The generator's config dir right after a full refresh": the production
    /// pipeline refreshes the fake Providers in this process.
    fn healthy_config_path(temp: &tempfile::TempDir) -> PathBuf {
        let config_path = install_fake_providers(temp);
        crate::quota::build_app_snapshot_from_config_path(&config_path).expect("full refresh");
        config_path
    }

    fn snapshot_cache_path(config_path: &Path) -> PathBuf {
        config_path
            .parent()
            .expect("config parent")
            .join(SNAPSHOT_FILE_NAME)
    }

    /// `cache-after-refresh.json` as the v1.9.1 binary left it on disk (the
    /// normalized-away values get realistic stand-ins).
    fn v1_9_1_cache_text(node_exe: &str) -> String {
        golden_text("cache-after-refresh.json")
            .replace("<TS>", "2026-01-01T00:00:00.000Z")
            .replace("\"<DURATION_MS>\"", "42")
            .replace("<NODE_EXE>", &node_exe.replace('\\', "\\\\"))
            .replace(
                "<OS_ERROR_MESSAGE>",
                "The system cannot find the path specified.",
            )
    }

    /// Fresh app start: a default config exists but no snapshot file.
    fn fresh_default_config(temp: &tempfile::TempDir) -> PathBuf {
        let config_path = temp.path().join(CONFIG_FILE_NAME);
        crate::config::save_config_to_path(&config_path, &crate::config::default_config())
            .expect("save default config");
        config_path
    }

    // --- Normalization (README rules R1, R2, R4, R6, R7) ------------------------

    /// .NET `\s` (`[\f\n\r\t\v\x85\p{Z}]`) is the Unicode White_Space set.
    fn is_regex_whitespace(ch: char) -> bool {
        ch.is_whitespace()
    }

    fn digits_end(bytes: &[u8], mut index: usize, count: usize) -> Option<usize> {
        for _ in 0..count {
            if !bytes.get(index)?.is_ascii_digit() {
                return None;
            }
            index += 1;
        }
        Some(index)
    }

    fn literal_end(bytes: &[u8], index: usize, literal: u8) -> Option<usize> {
        (bytes.get(index) == Some(&literal)).then_some(index + 1)
    }

    /// `\.\d+` (greedy) or nothing.
    fn fraction_end(bytes: &[u8], index: usize) -> Option<usize> {
        if bytes.get(index) != Some(&b'.') {
            return None;
        }
        let digits_start = index + 1;
        if !bytes.get(digits_start)?.is_ascii_digit() {
            return None;
        }
        let mut end = digits_start + 1;
        while bytes.get(end).is_some_and(|byte| byte.is_ascii_digit()) {
            end += 1;
        }
        Some(end)
    }

    /// `Z|[+-]\d{2}:\d{2}`.
    fn zone_end(bytes: &[u8], index: usize) -> Option<usize> {
        match bytes.get(index)? {
            b'Z' => Some(index + 1),
            b'+' | b'-' => {
                let hours = digits_end(bytes, index + 1, 2)?;
                let colon = literal_end(bytes, hours, b':')?;
                digits_end(bytes, colon, 2)
            }
            _ => None,
        }
    }

    /// End of `\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})`
    /// starting at `start` (the optional fraction is greedy, so it is tried
    /// before the plain form).
    fn timestamp_end(bytes: &[u8], start: usize) -> Option<usize> {
        let year = digits_end(bytes, start, 4)?;
        let month = digits_end(bytes, literal_end(bytes, year, b'-')?, 2)?;
        let day = digits_end(bytes, literal_end(bytes, month, b'-')?, 2)?;
        let hour = digits_end(bytes, literal_end(bytes, day, b'T')?, 2)?;
        let minute = digits_end(bytes, literal_end(bytes, hour, b':')?, 2)?;
        let second = digits_end(bytes, literal_end(bytes, minute, b':')?, 2)?;
        if let Some(fraction) = fraction_end(bytes, second) {
            if let Some(end) = zone_end(bytes, fraction) {
                return Some(end);
            }
        }
        zone_end(bytes, second)
    }

    /// R1: RFC 3339 timestamps → `<TS>`.
    fn replace_timestamps(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index].is_ascii_digit() {
                if let Some(end) = timestamp_end(bytes, index) {
                    out.push_str("<TS>");
                    index = end;
                    continue;
                }
            }
            let ch = text[index..].chars().next().expect("char boundary");
            out.push(ch);
            index += ch.len_utf8();
        }
        out
    }

    /// `\s*` starting at `index` (a char boundary).
    fn whitespace_end(text: &str, mut index: usize) -> usize {
        while let Some(ch) = text[index..].chars().next() {
            if !is_regex_whitespace(ch) {
                break;
            }
            index += ch.len_utf8();
        }
        index
    }

    /// End of `\d+` starting at `index` (a digit).
    fn digit_run_end(bytes: &[u8], mut index: usize) -> usize {
        while bytes.get(index).is_some_and(|byte| byte.is_ascii_digit()) {
            index += 1;
        }
        index
    }

    /// R2: `("durationMs"\s*:\s*)\d+` → `${1}"<DURATION_MS>"`.
    fn replace_duration_ms(text: &str) -> String {
        const NEEDLE: &str = "\"durationMs\"";
        let bytes = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let mut copied_up_to = 0;
        let mut search_from = 0;
        while let Some(offset) = text[search_from..].find(NEEDLE) {
            let start = search_from + offset;
            let after_needle = start + NEEDLE.len();
            let digits_start = Some(whitespace_end(text, after_needle))
                .filter(|index| bytes.get(*index) == Some(&b':'))
                .map(|index| whitespace_end(text, index + 1))
                .filter(|index| bytes.get(*index).is_some_and(|byte| byte.is_ascii_digit()));
            if let Some(digits_start) = digits_start {
                let digits_end = digit_run_end(bytes, digits_start);
                out.push_str(&text[copied_up_to..digits_start]);
                out.push_str("\"<DURATION_MS>\"");
                copied_up_to = digits_end;
                search_from = digits_end;
                continue;
            }
            search_from = start + 1;
        }
        out.push_str(&text[copied_up_to..]);
        out
    }

    /// Literal, case-insensitive replacement of an escaped literal, in the
    /// three path forms (R4): JSON-escaped, raw, forward slashes.
    fn replace_path_forms(text: &str, path: &str, token: &str) -> String {
        let forms = [
            path.replace('\\', "\\\\"),
            path.to_string(),
            path.replace('\\', "/"),
        ];
        let mut text = text.to_string();
        for form in &forms {
            assert!(!form.is_empty(), "an empty needle would match everywhere");
            let bytes = text.as_bytes();
            let needle = form.as_bytes();
            let mut out = String::with_capacity(text.len());
            let mut index = 0;
            while index < bytes.len() {
                let candidate = bytes.get(index..index + needle.len());
                if candidate.is_some_and(|candidate| candidate.eq_ignore_ascii_case(needle)) {
                    out.push_str(token);
                    index += needle.len();
                    continue;
                }
                let ch = text[index..].chars().next().expect("char boundary");
                out.push(ch);
                index += ch.len_utf8();
            }
            text = out;
        }
        text
    }

    /// `(os error \d+)` at `index`; returns the end of the match.
    fn os_error_code_end(text: &str, index: usize) -> Option<usize> {
        const CODE: &str = "(os error ";
        let bytes = text.as_bytes();
        if bytes.get(index..index + CODE.len()) != Some(CODE.as_bytes()) {
            return None;
        }
        let digits_start = index + CODE.len();
        let digits_end = digit_run_end(bytes, digits_start);
        if digits_end == digits_start || bytes.get(digits_end) != Some(&b')') {
            return None;
        }
        Some(digits_end + 1)
    }

    /// End of `.*?\s(os error \d+)` starting at `body_start` (a char boundary):
    /// `(start of the code group, end of the whole match)`. The `.*?` expands
    /// lazily and never crosses a line feed.
    fn lazy_os_error_end(text: &str, body_start: usize) -> Option<(usize, usize)> {
        let mut index = body_start;
        while index < text.len() {
            let ch = text[index..].chars().next().expect("char boundary");
            if is_regex_whitespace(ch) {
                let after_whitespace = index + ch.len_utf8();
                if let Some(end) = os_error_code_end(text, after_whitespace) {
                    return Some((after_whitespace, end));
                }
            }
            if ch == '\n' {
                return None;
            }
            index += ch.len_utf8();
        }
        None
    }

    /// R6: `(IO error: ).*?\s(\(os error \d+\))` → `${1}<OS_ERROR_MESSAGE> ${2}`.
    fn replace_os_error_messages(text: &str) -> String {
        const NEEDLE: &str = "IO error: ";
        let mut out = String::with_capacity(text.len());
        let mut copied_up_to = 0;
        let mut search_from = 0;
        while let Some(offset) = text[search_from..].find(NEEDLE) {
            let start = search_from + offset;
            let body_start = start + NEEDLE.len();
            if let Some((code_start, end)) = lazy_os_error_end(text, body_start) {
                out.push_str(&text[copied_up_to..body_start]);
                out.push_str("<OS_ERROR_MESSAGE>");
                out.push(' ');
                out.push_str(&text[code_start..end]);
                copied_up_to = end;
                search_from = end;
                continue;
            }
            search_from = start + 1;
        }
        out.push_str(&text[copied_up_to..]);
        out
    }

    /// R7: `("appVersion":")[^"]*(")` → `${1}<APP_VERSION>${2}`.
    fn replace_app_version(text: &str) -> String {
        const NEEDLE: &str = "\"appVersion\":\"";
        let mut out = String::with_capacity(text.len());
        let mut copied_up_to = 0;
        let mut search_from = 0;
        while let Some(offset) = text[search_from..].find(NEEDLE) {
            let start = search_from + offset;
            let value_start = start + NEEDLE.len();
            if let Some(value_len) = text[value_start..].find('"') {
                let closing_quote = value_start + value_len;
                out.push_str(&text[copied_up_to..value_start]);
                out.push_str("<APP_VERSION>");
                // `${2}` is the closing quote: it is copied with the next slice.
                copied_up_to = closing_quote;
                search_from = closing_quote + 1;
                continue;
            }
            search_from = start + 1;
        }
        out.push_str(&text[copied_up_to..]);
        out
    }

    /// R1 → R2 → R4 (the resolved node executable) → R6 → R7.
    fn normalize(text: &str) -> String {
        let node_exe = crate::remote_provider::resolve_runtime("node")
            .expect("node on PATH")
            .display()
            .to_string();
        let text = replace_timestamps(text);
        let text = replace_duration_ms(&text);
        let text = replace_path_forms(&text, &node_exe, "<NODE_EXE>");
        let text = replace_os_error_messages(&text);
        replace_app_version(&text)
    }

    // --- Harness ----------------------------------------------------------------

    struct RawResponse {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl RawResponse {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(field, _)| field.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }
    }

    fn parse_response(raw: &[u8]) -> RawResponse {
        let split = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("header terminator");
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or_default();
        let status = status_line
            .strip_prefix("HTTP/1.1 ")
            .and_then(|rest| rest.get(..3))
            .and_then(|code| code.parse().ok())
            .unwrap_or_else(|| panic!("status line {status_line:?}"));
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(field, value)| (field.trim().to_string(), value.trim().to_string()))
            .collect();
        RawResponse {
            status,
            headers,
            body: raw[split + 4..].to_vec(),
        }
    }

    struct Harness {
        _temp: tempfile::TempDir,
        server: Arc<Server>,
        shutdown: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
        address: SocketAddr,
    }

    impl Harness {
        fn spawn(
            temp: tempfile::TempDir,
            config_path: PathBuf,
            log_config_path: PathBuf,
            token: Option<&str>,
            refresh_in_flight: bool,
        ) -> Self {
            let log = LogSink::from_config_path(&log_config_path, &crate::config::default_config());
            let server = Arc::new(
                Server::http(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                    .expect("start harness server"),
            );
            let address = server.server_addr().to_ip().expect("IP listener");
            let shutdown = Arc::new(AtomicBool::new(false));
            let worker = spawn_server_worker(
                server.clone(),
                shutdown.clone(),
                RequestState {
                    config_path,
                    token: token.map(str::to_string),
                    refresh_in_flight: Arc::new(AtomicBool::new(refresh_in_flight)),
                    log,
                    test_snapshot: None,
                },
            );
            Self {
                _temp: temp,
                server,
                shutdown,
                worker: Some(worker),
                address,
            }
        }

        fn request(&self, request: &str) -> RawResponse {
            let mut stream = TcpStream::connect(self.address).expect("connect to the local API");
            stream
                .set_read_timeout(Some(READ_TIMEOUT))
                .expect("set read timeout");
            stream.write_all(request.as_bytes()).expect("write request");
            let mut response = Vec::new();
            stream.read_to_end(&mut response).expect("read response");
            parse_response(&response)
        }

        fn get(&self, path: &str) -> RawResponse {
            self.request(&format!(
                "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            ))
        }

        fn get_with_authorization(&self, path: &str, token: &str) -> RawResponse {
            self.request(&format!(
                "GET {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
            ))
        }

        fn post(&self, path: &str) -> RawResponse {
            self.request(&format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
            ))
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::Release);
            self.server.unblock();
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    /// Sends the golden's request (`method` + `path` from the `.meta.json`)
    /// and asserts the status, the deterministic headers and the body.
    fn assert_api_golden(harness: &Harness, golden: &str) -> RawResponse {
        let meta = api_meta(golden);
        let response = match meta.method.as_str() {
            "GET" => harness.get(&meta.path),
            "POST" => harness.post(&meta.path),
            method => panic!("{golden}: unsupported method {method}"),
        };
        assert_eq!(response.status, meta.status, "{golden}: status");
        assert_eq!(
            response.header("Content-Type"),
            Some(meta.content_type.as_str()),
            "{golden}: Content-Type"
        );
        assert_eq!(
            response.header("Cache-Control"),
            Some(meta.cache_control.as_str()),
            "{golden}: Cache-Control"
        );
        assert_eq!(
            response.header("Server"),
            Some(meta.server.as_str()),
            "{golden}: Server"
        );
        let expected = golden_bytes(&format!("{golden}.json"));
        assert!(
            !expected.ends_with(b"\n"),
            "{golden}: API bodies have no trailing newline"
        );
        let actual = normalize(&String::from_utf8_lossy(&response.body));
        assert_eq!(
            actual.as_bytes(),
            expected,
            "{golden}: body\n  actual:   {actual}\n  expected: {}",
            String::from_utf8_lossy(&expected)
        );
        response
    }

    fn fresh_default_harness(token: Option<&str>, refresh_in_flight: bool) -> Harness {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = fresh_default_config(&temp);
        Harness::spawn(
            temp,
            config_path.clone(),
            config_path,
            token,
            refresh_in_flight,
        )
    }

    fn healthy_harness() -> Harness {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = healthy_config_path(&temp);
        Harness::spawn(temp, config_path.clone(), config_path, None, false)
    }

    // --- api-*.json goldens ------------------------------------------------------

    #[test]
    fn api_health() {
        let harness = healthy_harness();
        assert_api_golden(&harness, "api-health");
    }

    #[test]
    fn api_snapshot_200() {
        let harness = healthy_harness();
        assert_api_golden(&harness, "api-snapshot-200");
    }

    #[test]
    fn api_refresh_202() {
        // Under cfg(test) `refresh_response` only flips the in-flight flag,
        // so the body does not depend on the snapshot state.
        let harness = fresh_default_harness(None, false);
        assert_api_golden(&harness, "api-refresh-202");
    }

    #[test]
    fn api_404_route() {
        let harness = fresh_default_harness(None, false);
        let not_found = assert_api_golden(&harness, "api-404-route");
        // A known path with another method answers the same 404 body.
        let wrong_method = harness.post("/v1/health");
        assert_eq!(wrong_method.status, 404);
        assert_eq!(wrong_method.body, not_found.body);
        // The query string is stripped before routing.
        let query = harness.get("/v1/health?x=1");
        assert_eq!(query.status, 200, "query string is stripped before routing");
    }

    #[test]
    fn api_health_no_snapshot() {
        let harness = fresh_default_harness(None, false);
        assert_api_golden(&harness, "api-health-no-snapshot");
    }

    #[test]
    fn api_snapshot_404() {
        let harness = fresh_default_harness(None, false);
        assert_api_golden(&harness, "api-snapshot-404");
    }

    #[test]
    fn api_snapshot_503() {
        // The config cannot be loaded or created because its parent path
        // component is a regular file, so reading the snapshot fails.
        let temp = tempfile::tempdir().expect("temp dir");
        let log_config = fresh_default_config(&temp);
        let blocker = temp.path().join("not-a-directory");
        std::fs::write(&blocker, b"").expect("write blocker");
        let unloadable_config = blocker.join(CONFIG_FILE_NAME);
        assert!(crate::config::load_or_create_config(&unloadable_config).is_err());
        let harness = Harness::spawn(temp, unloadable_config, log_config, None, false);
        assert_api_golden(&harness, "api-snapshot-503");
    }

    #[test]
    fn api_refresh_in_progress() {
        // Another API refresh is already running.
        let harness = fresh_default_harness(None, true);
        assert_api_golden(&harness, "api-refresh-in-progress");
    }

    #[test]
    fn api_401() {
        // Network listener with a token: auth is checked before routing.
        let harness = fresh_default_harness(Some(TOKEN), false);
        let unauthorized = assert_api_golden(&harness, "api-401");
        let invalid = harness.get_with_authorization("/v1/snapshot", "wrong-token");
        assert_eq!(invalid.status, 401);
        assert_eq!(
            invalid.body, unauthorized.body,
            "invalid token must match missing token"
        );
        let missing_prefix = harness.request(&format!(
            "GET /v1/snapshot HTTP/1.1\r\nHost: localhost\r\nAuthorization: {TOKEN}\r\nConnection: close\r\n\r\n"
        ));
        assert_eq!(missing_prefix.status, 401);
        assert_eq!(missing_prefix.body, unauthorized.body);
        let unknown_route = harness.get("/v1/nope");
        assert_eq!(unknown_route.status, 401);
        assert_eq!(
            unknown_route.body, unauthorized.body,
            "auth precedes routing"
        );
        let authorized = harness.get_with_authorization("/v1/health", TOKEN);
        assert_eq!(authorized.status, 200);
    }

    // --- Snapshot cache contract through the coordinator ----------------------------

    #[test]
    fn refresh_through_the_coordinator_writes_the_baseline_snapshot_cache() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = healthy_config_path(&temp);
        let cache =
            std::fs::read_to_string(snapshot_cache_path(&config_path)).expect("snapshot cache");
        assert_eq!(
            normalize(&cache),
            golden_text("cache-after-refresh.json"),
            "last_snapshot.quotaBarWin.json after the first refresh"
        );
    }

    #[test]
    fn api_snapshot_serves_the_v1_9_1_disk_cache() {
        // M24: a v1.9.1 installation whose snapshot cache the new store adopts
        // from disk unchanged; no refresh runs.
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = install_fake_providers(&temp);
        let node_exe = crate::remote_provider::resolve_runtime("node")
            .expect("node on PATH")
            .display()
            .to_string();
        std::fs::write(
            snapshot_cache_path(&config_path),
            v1_9_1_cache_text(&node_exe),
        )
        .expect("write the v1.9.1 cache");
        let harness = Harness::spawn(temp, config_path.clone(), config_path, None, false);
        assert_api_golden(&harness, "api-health");
        assert_api_golden(&harness, "api-snapshot-200");
    }
}
