use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Child, ChildStderr, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use chrono::Utc;
use serde::Deserialize;

use crate::{
    builtin_js::{run_builtin_js_provider_with_config, BuiltinJsRun},
    config::resolve_secret_value,
    logger::{LogLevel, LogSink},
    proxy::{select_proxy_url, ProxyConfig},
    quota::{
        clamp_snapshot_percentages, AppSnapshot, ProviderDiagnostics, ProviderSnapshot, QuotaWindow,
    },
    redact::{redact_exact_sensitive_values, redact_sensitive, redact_sensitive_values},
    remote_provider::{
        ensure_runtime_resolved, is_builtin_js_runtime, load_cached_manifest, ProviderManifest,
        BUILTIN_JS_RUNTIME,
    },
};

const MAX_CAPTURED_STDERR_BYTES: usize = 16 * 1024;
/// Upper bound of stdout read from one Provider process (§10: the worker must
/// always return). Past the limit the pipe is released and the run fails
/// without parsing, classified non-retryable like a parse failure.
const MAX_CAPTURED_STDOUT_BYTES: usize = 16 * 1024 * 1024;
/// Upper bound of stderr read (and forwarded to the log) from one process.
const MAX_READ_STDERR_BYTES: usize = 1024 * 1024;
/// How long the pipe readers may take to reach EOF once the process tree has
/// been torn down. On expiry the run returns anyway; nothing waits forever.
const READER_JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const STDOUT_EXCEEDED_MESSAGE: &str =
    "Remote provider stdout exceeded the 16777216 byte capture limit";

#[derive(Debug, Clone)]
struct RemoteCommandSpec {
    executable: String,
    args: Vec<String>,
    cwd: Option<String>,
    timeout_ms: u64,
    env: HashMap<String, String>,
    sensitive_values: Vec<String>,
}

/// `(text, truncated)`: reading stopped at the cap before EOF when `truncated`.
type CapturedPipe = (String, bool);

#[derive(Debug, Clone)]
struct RawCommandResult {
    stdout: String,
    stderr: String,
    exit_code: Option<i32>,
    duration_ms: u64,
    timed_out: bool,
    stdout_truncated: bool,
    stderr_truncated: bool,
}

/// One pipe reader's result, delivered when it reaches EOF (or the cap).
enum ReaderOutput {
    Stdout(Result<CapturedPipe, String>),
    Stderr(Result<CapturedPipe, String>),
}

#[derive(Debug, Clone)]
enum RemoteOutputSpec {
    ProviderSnapshotV1,
    AppSnapshotV1,
}

impl RemoteOutputSpec {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "provider-snapshot-v1" => Ok(Self::ProviderSnapshotV1),
            "app-snapshot-v1" => Ok(Self::AppSnapshotV1),
            other => Err(format!("Unsupported remote provider output type '{other}'")),
        }
    }
}

pub fn provider_error_snapshot(id: &str, name: &str, error: &str) -> ProviderSnapshot {
    error_provider(id, name, error, None, None)
}

fn remote_source_file_name(entry: &str) -> String {
    entry
        .rsplit('/')
        .next()
        .unwrap_or(entry)
        .rsplit('\\')
        .next()
        .unwrap_or(entry)
        .to_string()
}

pub fn run_remote_provider(
    id: &str,
    name: &str,
    provider_dir: Option<&Path>,
    runtime: &str,
    resolved_runtime: Option<&str>,
    trusted_checksum: Option<&str>,
    version: Option<&str>,
    global_proxy: Option<&ProxyConfig>,
    timeout_seconds: u64,
    config_path: &Path,
    env_vars: &HashMap<String, String>,
    window_label_overrides: &HashMap<String, String>,
    visible_window_ids: &[String],
    log: Option<&LogSink>,
) -> Vec<ProviderSnapshot> {
    let config_dir = config_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    log_provider(
        log,
        LogLevel::Info,
        id,
        &format!(
            "remote provider run started name={} runtime={} providerDirPresent={}",
            name,
            runtime,
            provider_dir.map(|dir| dir.exists()).unwrap_or(false)
        ),
    );
    let Some(provider_dir) = provider_dir else {
        log_provider(
            log,
            LogLevel::Error,
            id,
            "remote provider cache directory is missing",
        );
        return vec![provider_error_snapshot(
            id,
            name,
            "Remote provider cache directory is missing",
        )];
    };

    let expected_fingerprint = crate::remote_provider::provider_cache_fingerprint_parts(
        id,
        runtime,
        resolved_runtime,
        trusted_checksum,
        version,
    );
    let cache_root = match crate::provider_cache_generation::resolve_cache_root_checked(
        provider_dir,
        &expected_fingerprint,
    ) {
        Ok(root) => root,
        Err(error) => {
            log_provider(
                log,
                LogLevel::Error,
                id,
                &format!("provider cache/config pairing failed: {error}"),
            );
            return vec![provider_error_snapshot(
                id,
                name,
                &format!("Provider cache is out of date: {error}"),
            )];
        }
    };

    let manifest = match load_cached_manifest(&cache_root) {
        Ok(manifest) => {
            log_provider(
                log,
                LogLevel::Info,
                id,
                &format!(
                    "cached manifest loaded manifestId={} version={}",
                    manifest.id,
                    manifest.version.as_deref().unwrap_or("none")
                ),
            );
            manifest
        }
        Err(error) => {
            log_provider(
                log,
                LogLevel::Error,
                id,
                &format!("failed to load cached manifest: {error}"),
            );
            return vec![provider_error_snapshot(
                id,
                name,
                &format!("Failed to load remote provider manifest: {error}"),
            )];
        }
    };

    let executable = if is_builtin_js_runtime(runtime) {
        log_provider(log, LogLevel::Info, id, "using embedded builtin-js runtime");
        None
    } else {
        match ensure_runtime_resolved(runtime, resolved_runtime) {
            Ok(path) => {
                log_provider(
                    log,
                    LogLevel::Info,
                    id,
                    &format!("runtime resolved path={}", path.display()),
                );
                Some(path)
            }
            Err(error) => {
                log_provider(
                    log,
                    LogLevel::Error,
                    id,
                    &format!("failed to resolve runtime: {error}"),
                );
                return vec![provider_error_snapshot(
                    id,
                    name,
                    &format!("Failed to resolve runtime: {error}"),
                )];
            }
        }
    };

    let source_name = remote_source_file_name(&manifest.entry);
    let source_path = cache_root.join(&source_name);
    if !source_path.exists() {
        log_provider(
            log,
            LogLevel::Error,
            id,
            &format!("cached source file missing path={}", source_path.display()),
        );
        return vec![provider_error_snapshot(
            id,
            name,
            &format!(
                "Cached source file does not exist: {}",
                source_path.display()
            ),
        )];
    }

    let output = match RemoteOutputSpec::parse(&manifest.output) {
        Ok(output) => output,
        Err(error) => {
            log_provider(log, LogLevel::Error, id, &error);
            return vec![provider_error_snapshot(id, name, &error)];
        }
    };

    let mut env = match resolve_provider_env(&manifest, env_vars, config_dir) {
        Ok(env) => {
            log_provider(
                log,
                LogLevel::Debug,
                id,
                &format!(
                    "remote provider environment resolved required={} configured={} injected={}",
                    manifest.required_env_vars.len(),
                    env_vars.len(),
                    env.len()
                ),
            );
            env
        }
        Err(error) => {
            log_provider(log, LogLevel::Error, id, &error);
            return vec![provider_error_snapshot(id, name, &error)];
        }
    };
    // A Provider's explicitly configured environment value owns its runtime
    // proxy. The project proxy is a fallback only and never overrides it.
    let configured_proxy = env
        .get("QBWIN_PROXY_URL")
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .or_else(|| select_proxy_url(None, global_proxy));
    if let Some(proxy_url) = configured_proxy {
        match resolve_secret_value(&proxy_url, config_dir) {
            Ok(proxy_url) if !proxy_url.trim().is_empty() => {
                env.insert("QBWIN_PROXY_URL".to_string(), proxy_url.trim().to_string());
                log_provider(log, LogLevel::Debug, id, "provider proxy URL resolved");
            }
            Ok(_) => {}
            Err(error) => {
                log_provider(
                    log,
                    LogLevel::Error,
                    id,
                    &format!("unable to resolve provider proxy URL: {error}"),
                );
                return vec![provider_error_snapshot(
                    id,
                    name,
                    &format!("Unable to resolve remote provider proxy URL: {error}"),
                )];
            }
        }
    }
    let sensitive_values = runtime_sensitive_values(&manifest, env_vars, &env);
    inject_provider_metadata_env(&mut env, id, name, &manifest, timeout_seconds);

    if is_builtin_js_runtime(runtime) {
        return run_builtin_js_remote_provider(
            id,
            name,
            &manifest,
            &source_path,
            &env,
            &sensitive_values,
            timeout_seconds,
            config_path,
            window_label_overrides,
            visible_window_ids,
            log,
        );
    }

    let command = RemoteCommandSpec {
        executable: executable
            .expect("external runtime must have a resolved executable")
            .display()
            .to_string(),
        args: vec![source_path.display().to_string()],
        cwd: Some(cache_root.display().to_string()),
        timeout_ms: timeout_seconds.max(1).saturating_mul(1000),
        env,
        sensitive_values,
    };

    run_remote_command(
        id,
        name,
        &command,
        &output,
        window_label_overrides,
        visible_window_ids,
        log,
    )
}

fn run_builtin_js_remote_provider(
    id: &str,
    name: &str,
    manifest: &ProviderManifest,
    source_path: &Path,
    env: &HashMap<String, String>,
    sensitive_values: &[String],
    timeout_seconds: u64,
    config_path: &Path,
    window_label_overrides: &HashMap<String, String>,
    visible_window_ids: &[String],
    log: Option<&LogSink>,
) -> Vec<ProviderSnapshot> {
    let source = match std::fs::read_to_string(source_path) {
        Ok(source) => source,
        Err(error) => {
            let error = format!(
                "Failed to read builtin-js source '{}': {}",
                source_path.display(),
                error
            );
            log_provider(log, LogLevel::Error, id, &error);
            return vec![error_provider(
                id,
                name,
                &error,
                None,
                Some(BUILTIN_JS_RUNTIME),
            )];
        }
    };
    let proxy_url = env.get("QBWIN_PROXY_URL").map(String::as_str);
    let result = run_builtin_js_provider_with_config(
        BuiltinJsRun {
            provider_id: id,
            provider_name: name,
            manifest,
            source: &source,
            env,
            sensitive_values,
            timeout: Duration::from_secs(timeout_seconds.max(1)),
            proxy_url,
            log,
        },
        Some(config_path),
    );
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            let error = redact_sensitive_values(&error, sensitive_values);
            let user_error = summarize_builtin_js_error(&error);
            log_provider(
                log,
                LogLevel::Error,
                id,
                &format!("builtin-js provider execution failed: {error}"),
            );
            return vec![error_provider(
                id,
                name,
                &user_error,
                None,
                Some(BUILTIN_JS_RUNTIME),
            )];
        }
    };
    let mut provider = match parse_remote_provider_snapshot_v1(id, name, &result.json) {
        Ok(provider) => provider,
        Err(error) => {
            log_provider(
                log,
                LogLevel::Error,
                id,
                &format!("failed to parse builtin-js provider result: {error}"),
            );
            return vec![error_provider(
                id,
                name,
                &format!("Failed to parse builtin-js provider result: {error}"),
                None,
                Some(BUILTIN_JS_RUNTIME),
            )];
        }
    };
    redact_provider_snapshot(&mut provider, sensitive_values);
    let window_count = provider.windows.len();
    apply_visible_windows(&mut provider, visible_window_ids);
    apply_window_label_overrides(&mut provider, window_label_overrides);
    provider.source = "remote".to_string();
    if provider.diagnostics.is_none() {
        provider.diagnostics = Some(ProviderDiagnostics {
            checked_at: Utc::now().to_rfc3339(),
            messages: Vec::new(),
            command_path: Some(BUILTIN_JS_RUNTIME.to_string()),
            exit_code: None,
            duration_ms: Some(result.duration_ms),
            timed_out: Some(false),
            stderr: None,
        });
    }
    clamp_snapshot_percentages(&mut provider);
    log_provider(
        log,
        LogLevel::Info,
        id,
        &format!(
            "builtin-js output parsed providers=1 windows={} durationMs={} resultBytes={}",
            window_count,
            result.duration_ms,
            result.json.len()
        ),
    );
    vec![provider]
}

fn summarize_builtin_js_error(error: &str) -> String {
    let first_line = error
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let message = first_line
        .strip_prefix("Error:")
        .map(str::trim)
        .unwrap_or(first_line);
    let message = strip_builtin_js_error_wrapper(message);
    let message = strip_inline_js_stack(message).trim();
    if message.is_empty() {
        "Builtin-js provider failed. Check the diagnostics log for details.".to_string()
    } else {
        message.to_string()
    }
}

/// Removes the `Error converting from js '<from>' into type '<to>': ` wrapper
/// `rquickjs` adds when a host function fails, so the Provider's own message is
/// what reaches the user.
fn strip_builtin_js_error_wrapper(message: &str) -> &str {
    let Some(rest) = message.strip_prefix("Error converting from js '") else {
        return message;
    };
    let Some((_from, rest)) = rest.split_once("' into type '") else {
        return message;
    };
    let Some((_to, rest)) = rest.split_once('\'') else {
        return message;
    };
    let unwrapped = rest.strip_prefix(": ").unwrap_or(rest);
    if unwrapped.trim().is_empty() {
        return message;
    }
    unwrapped
}

/// Drops the JavaScript stack frames `rquickjs` appends to host-function
/// failures, such as ` at request (eval_script:9:94)`.
fn strip_inline_js_stack(message: &str) -> &str {
    let Some(frame) = message.find("(eval_script:") else {
        return message;
    };
    match message[..frame].rfind(" at ") {
        Some(cut) => message[..cut].trim_end(),
        None => message,
    }
}

fn log_provider(log: Option<&LogSink>, level: LogLevel, id: &str, message: &str) {
    if let Some(log) = log {
        let _ = log.write(
            level,
            "remote_provider_runner",
            &format!("providerId={id} {message}"),
        );
    }
}

fn inject_provider_metadata_env(
    env: &mut HashMap<String, String>,
    id: &str,
    name: &str,
    manifest: &ProviderManifest,
    timeout_seconds: u64,
) {
    env.insert("QBWIN_PROVIDER_ID".to_string(), id.to_string());
    env.insert(
        "QBWIN_PROVIDER_MANIFEST_ID".to_string(),
        manifest.id.clone(),
    );
    env.insert("QBWIN_PROVIDER_NAME".to_string(), name.to_string());
    if let Some(version) = manifest
        .version
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        env.insert("QBWIN_PROVIDER_VERSION".to_string(), version.to_string());
    }
    if let Some(checksum) = manifest
        .checksums
        .source
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        env.insert(
            "QBWIN_PROVIDER_SOURCE_CHECKSUM".to_string(),
            checksum.to_string(),
        );
    }
    env.insert(
        "QBWIN_PROVIDER_TIMEOUT_SECONDS".to_string(),
        timeout_seconds.max(1).to_string(),
    );
}

fn run_remote_command(
    id: &str,
    name: &str,
    command: &RemoteCommandSpec,
    output: &RemoteOutputSpec,
    window_label_overrides: &HashMap<String, String>,
    visible_window_ids: &[String],
    log: Option<&LogSink>,
) -> Vec<ProviderSnapshot> {
    log_provider(
        log,
        LogLevel::Info,
        id,
        &format!(
            "remote command started executable={} cwd={} timeoutMs={}",
            command.executable,
            command.cwd.as_deref().unwrap_or("none"),
            command.timeout_ms
        ),
    );
    let executed = execute_command(id, command, log);
    // Past the stderr read cap the rest of the pipe was discarded; the
    // captured tail (if any) is still in diagnostics.
    if let Ok(result) = &executed {
        if result.stderr_truncated {
            log_provider(
                log,
                LogLevel::Warn,
                id,
                &format!(
                    "remote command stderr exceeded capture limit limitBytes={MAX_READ_STDERR_BYTES}; remaining stderr discarded"
                ),
            );
        }
    }
    match executed {
        Ok(result) if result.timed_out => {
            log_provider(
                log,
                LogLevel::Warn,
                id,
                &format!(
                    "remote command timed out timeoutOrigin=host configuredTimeoutMs={} durationMs={} exitCode={:?} stderrBytes={} stderrPreview={}",
                    command.timeout_ms,
                    result.duration_ms,
                    result.exit_code,
                    result.stderr.len(),
                    stderr_preview_for_log(&result.stderr)
                ),
            );
            vec![error_provider(
                id,
                name,
                "Remote provider timed out",
                Some(result),
                Some(&command.executable),
            )]
        }
        // Past the stdout cap nothing is parsed: the result is deterministic
        // for this script, so a retry cannot help (non-retryable, like a
        // parse failure).
        Ok(result) if result.stdout_truncated => {
            log_provider(
                log,
                LogLevel::Error,
                id,
                &format!(
                    "remote command stdout exceeded capture limit limitBytes={} durationMs={} exitCode={:?} stderrBytes={}",
                    MAX_CAPTURED_STDOUT_BYTES,
                    result.duration_ms,
                    result.exit_code,
                    result.stderr.len()
                ),
            );
            vec![error_provider(
                id,
                name,
                STDOUT_EXCEEDED_MESSAGE,
                Some(result),
                Some(&command.executable),
            )]
        }
        Ok(result) if result.exit_code != Some(0) => {
            log_provider(
                log,
                LogLevel::Warn,
                id,
                &format!(
                    "remote command exited nonzero failureOrigin=provider durationMs={} exitCode={:?} stderrBytes={} stderrPreview={}",
                    result.duration_ms,
                    result.exit_code,
                    result.stderr.len(),
                    stderr_preview_for_log(&result.stderr)
                ),
            );
            vec![error_provider(
                id,
                name,
                "Remote provider exited with a non-zero status",
                Some(result),
                Some(&command.executable),
            )]
        }
        Ok(result) => parse_remote_output(
            id,
            name,
            output,
            result,
            &command.executable,
            window_label_overrides,
            visible_window_ids,
            log,
            &command.sensitive_values,
        ),
        Err(error) => {
            log_provider(
                log,
                LogLevel::Error,
                id,
                &format!("failed to execute remote command: {error}"),
            );
            vec![error_provider(
                id,
                name,
                &error,
                None,
                Some(&command.executable),
            )]
        }
    }
}

fn stderr_preview_for_log(stderr: &str) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        return "none".to_string();
    }
    let single_line = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let redacted = redact_sensitive(&single_line);
    if redacted.chars().count() > 160 {
        format!("{}...", redacted.chars().take(160).collect::<String>())
    } else {
        redacted
    }
}

fn execute_command(
    provider_id: &str,
    command: &RemoteCommandSpec,
    log: Option<&LogSink>,
) -> Result<RawCommandResult, String> {
    let started = Instant::now();
    let mut process = Command::new(&command.executable);
    process.args(&command.args);
    process.stdout(Stdio::piped());
    process.stderr(Stdio::piped());
    for (name, value) in &command.env {
        process.env(name, value);
    }
    suppress_command_window(&mut process);

    if let Some(cwd) = &command.cwd {
        process.current_dir(cwd);
    }

    let mut child = process.spawn().map_err(|error| error.to_string())?;
    // Attach the tree to a kill-on-close job right after spawn so a timeout
    // (and the normal-exit cleanup below) also reaches grandchildren; the
    // fallback for a host that refuses the assignment is `taskkill /T`.
    let process_tree = ProcessTree::attach(&child);
    let timeout = Duration::from_millis(command.timeout_ms.max(1));
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to capture remote provider stdout".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Failed to capture remote provider stderr".to_string())?;
    let (reader_tx, reader_rx) = mpsc::channel::<ReaderOutput>();
    let stdout_sender = reader_tx.clone();
    thread::spawn(move || {
        let _ = stdout_sender.send(ReaderOutput::Stdout(read_child_stdout(stdout)));
    });
    let provider_id_for_stderr = provider_id.to_string();
    let log_for_stderr = log.cloned();
    let sensitive_values_for_stderr = command.sensitive_values.clone();
    thread::spawn(move || {
        let output = read_child_stderr(
            stderr,
            &provider_id_for_stderr,
            log_for_stderr,
            sensitive_values_for_stderr,
        );
        let _ = reader_tx.send(ReaderOutput::Stderr(output));
    });

    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            break (status, false);
        }

        if started.elapsed() >= timeout {
            terminate_process_tree(process_tree.as_ref(), child.id());
            let _ = child.kill();
            let status = child.wait().map_err(|error| error.to_string())?;
            break (status, true);
        }

        thread::sleep(Duration::from_millis(10));
    };
    // Whether the process exited on its own or was torn down, nothing it
    // spawned may keep the pipes open: closing the kill-on-close job takes
    // the rest of the tree with it. (Without a job the readers are simply
    // abandoned at the deadline below.)
    drop(process_tree);
    let (stdout, stderr) = collect_reader_output(&reader_rx, Instant::now() + READER_JOIN_TIMEOUT)?;

    Ok(RawCommandResult {
        stdout: stdout.0,
        stderr: stderr.0,
        exit_code: status.code(),
        duration_ms: started.elapsed().as_millis() as u64,
        timed_out,
        stdout_truncated: stdout.1,
        stderr_truncated: stderr.1,
    })
}

/// Waits (bounded) for both pipe readers, then returns their output. A reader
/// that has not finished by `deadline` contributes an empty capture; a reader
/// error (for example non-UTF-8 stdout) is propagated as before.
fn collect_reader_output(
    receiver: &Receiver<ReaderOutput>,
    deadline: Instant,
) -> Result<(CapturedPipe, CapturedPipe), String> {
    let mut stdout: Option<Result<CapturedPipe, String>> = None;
    let mut stderr: Option<Result<CapturedPipe, String>> = None;
    while stdout.is_none() || stderr.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match receiver.recv_timeout(remaining) {
            Ok(ReaderOutput::Stdout(result)) => stdout = Some(result),
            Ok(ReaderOutput::Stderr(result)) => stderr = Some(result),
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => break,
        }
        if let Some(Err(error)) = &stdout {
            return Err(error.clone());
        }
        if let Some(Err(error)) = &stderr {
            return Err(error.clone());
        }
    }
    let stdout = stdout.unwrap_or_else(|| Ok((String::new(), true)))?;
    let stderr = stderr.unwrap_or_else(|| Ok((String::new(), true)))?;
    Ok((stdout, stderr))
}

/// Reads stdout strictly as UTF-8, at most `MAX_CAPTURED_STDOUT_BYTES`; past
/// the cap reading stops (the pipe is released) and the result is flagged
/// truncated on a character boundary.
fn read_child_stdout(stdout: impl Read) -> Result<CapturedPipe, String> {
    let mut reader = BufReader::new(stdout.take(MAX_CAPTURED_STDOUT_BYTES as u64 + 1));
    let mut output = String::new();
    reader
        .read_to_string(&mut output)
        .map_err(|error| error.to_string())?;
    if output.len() <= MAX_CAPTURED_STDOUT_BYTES {
        return Ok((output, false));
    }
    let mut bytes = output.into_bytes();
    bytes.truncate(MAX_CAPTURED_STDOUT_BYTES);
    if let Err(error) = std::str::from_utf8(&bytes) {
        bytes.truncate(error.valid_up_to());
    }
    let output =
        String::from_utf8(bytes).map_err(|_| "stream did not contain valid UTF-8".to_string())?;
    Ok((output, true))
}

fn read_child_stderr(
    stderr: ChildStderr,
    provider_id: &str,
    log: Option<LogSink>,
    sensitive_values: Vec<String>,
) -> Result<CapturedPipe, String> {
    let mut reader = BufReader::new(stderr.take(MAX_READ_STDERR_BYTES as u64));
    let mut captured = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = reader
            .read_line(&mut line)
            .map_err(|error| error.to_string())?;
        if bytes == 0 {
            break;
        }
        let raw_line = line.trim_end_matches(['\r', '\n']);
        if !raw_line.trim().is_empty() {
            log_provider_stderr_line(log.as_ref(), provider_id, raw_line, &sensitive_values);
            let redacted = captured_stderr_line(raw_line, &sensitive_values);
            append_bounded_stderr(&mut captured, &redacted);
        }
    }
    let truncated = reader.get_ref().limit() == 0;
    Ok((captured, truncated))
}

fn append_bounded_stderr(captured: &mut String, line: &str) {
    if !captured.is_empty() {
        captured.push('\n');
    }
    captured.push_str(line);
    if captured.len() <= MAX_CAPTURED_STDERR_BYTES {
        return;
    }

    let mut start = captured.len().saturating_sub(MAX_CAPTURED_STDERR_BYTES);
    while start < captured.len() && !captured.is_char_boundary(start) {
        start += 1;
    }
    let tail = captured[start..].to_string();
    captured.clear();
    captured.push_str(&tail);
}

fn log_provider_stderr_line(
    log: Option<&LogSink>,
    provider_id: &str,
    line: &str,
    sensitive_values: &[String],
) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        let line = redact_sensitive_values(line, sensitive_values);
        log_provider(
            log,
            LogLevel::Info,
            provider_id,
            &format!("providerLog structured=false line={line}"),
        );
        return;
    };
    let level = value
        .get("level")
        .and_then(serde_json::Value::as_str)
        .map(LogLevel::parse)
        .unwrap_or(LogLevel::Info);
    log_provider(
        log,
        level,
        provider_id,
        &redact_sensitive_values(
            &format!(
                "providerLog structured=true {}",
                provider_log_summary(&value)
            ),
            sensitive_values,
        ),
    );
}

fn captured_stderr_line(line: &str, sensitive_values: &[String]) -> String {
    match serde_json::from_str::<serde_json::Value>(line) {
        Ok(value) => redact_sensitive_values(
            &format!(
                "providerLog structured=true {}",
                provider_log_summary(&value)
            ),
            sensitive_values,
        ),
        Err(_) => redact_sensitive_values(line, sensitive_values),
    }
}

fn provider_log_summary(value: &serde_json::Value) -> String {
    let level = value
        .get("level")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("info");
    let stage = value
        .get("stage")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let message = value
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("none");
    let source_checksum = value
        .get("sourceChecksum")
        .and_then(serde_json::Value::as_str)
        .map(short_checksum)
        .unwrap_or_else(|| "none".to_string());
    let mut parts = vec![
        format!("level={level}"),
        format!("stage={stage}"),
        format!("message={message}"),
        format!("version={version}"),
        format!("sourceChecksum={source_checksum}"),
    ];
    if let Some(object) = value.as_object() {
        for (key, value) in object {
            if matches!(
                key.as_str(),
                "level" | "stage" | "message" | "providerId" | "version" | "sourceChecksum"
            ) {
                continue;
            }
            if let Some(field) = provider_log_extra_field(key, value) {
                parts.push(field);
            }
        }
    }
    parts.join(" ")
}

fn provider_log_extra_field(key: &str, value: &serde_json::Value) -> Option<String> {
    let redacted_keys = [
        "api_key",
        "apikey",
        "token",
        "secret",
        "cookie",
        "authorization",
    ];
    if redacted_keys
        .iter()
        .any(|pattern| key.to_ascii_lowercase().contains(pattern))
    {
        return Some(format!("{key}=[REDACTED]"));
    }
    match value {
        serde_json::Value::Bool(value) => Some(format!("{key}={value}")),
        serde_json::Value::Number(value) => Some(format!("{key}={value}")),
        serde_json::Value::String(value) => {
            let normalized = value.split_whitespace().collect::<Vec<_>>().join("_");
            let truncated = if normalized.chars().count() > 80 {
                format!("{}...", normalized.chars().take(80).collect::<String>())
            } else {
                normalized
            };
            Some(format!("{key}={}", redact_sensitive(&truncated)))
        }
        serde_json::Value::Null => Some(format!("{key}=null")),
        _ => None,
    }
}

fn short_checksum(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() <= 11 {
        return trimmed.to_string();
    }
    format!("{}...", &trimmed[..11])
}

pub(crate) fn resolve_required_env_vars(
    required_env_vars: &[String],
    configured_env_vars: &HashMap<String, String>,
    config_dir: &Path,
) -> Result<HashMap<String, String>, String> {
    let mut env = HashMap::new();
    for (name, source) in configured_env_vars {
        let name = name.trim();
        if name.is_empty() || source.trim().is_empty() {
            continue;
        }
        let value = resolve_secret_value(source, config_dir).map_err(|error| {
            format!("Unable to resolve remote provider environment variable {name}: {error}")
        })?;
        env.insert(name.to_string(), value);
    }

    for name in required_env_vars {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let configured_value = configured_env_vars
            .get(name)
            .map(String::as_str)
            .unwrap_or_else(|| "");
        let source = if configured_value.trim().is_empty() {
            format!("${{secret:{name}}}")
        } else {
            configured_value.to_string()
        };
        let value = resolve_secret_value(&source, config_dir).map_err(|error| {
            format!("Unable to resolve remote provider environment variable {name}: {error}")
        })?;
        env.insert(name.to_string(), value);
    }
    Ok(env)
}

/// Resolves the environment of one Provider run.
///
/// While the user selected one of the manifest's `auth.methods`, only the
/// parameters that method reads are resolved: the other methods' parameters
/// may be stale placeholders for secrets that no longer exist. With no
/// selection every parameter is resolved, as before the methods existed.
fn resolve_provider_env(
    manifest: &ProviderManifest,
    env_vars: &HashMap<String, String>,
    config_dir: &Path,
) -> Result<HashMap<String, String>, String> {
    let mut env_vars = env_vars.clone();
    if let Some(method) = selected_auth_method(manifest, &env_vars) {
        let reads = |name: &str| method.fields.iter().any(|field| field == name);
        let any_method_reads = |name: &str| {
            manifest
                .auth
                .iter()
                .filter_map(|auth| auth.methods.as_ref())
                .flat_map(|methods| methods.list.iter())
                .any(|candidate| candidate.fields.iter().any(|field| field == name))
        };
        env_vars.retain(|key, _| {
            let name = key.trim();
            reads(name) || !any_method_reads(name)
        });
    }
    resolve_required_env_vars(&manifest.required_env_vars, &env_vars, config_dir)
}

/// The `auth.methods` entry the configured choice names, if any.
pub(crate) fn selected_auth_method<'a>(
    manifest: &'a ProviderManifest,
    env_vars: &HashMap<String, String>,
) -> Option<&'a crate::provider_auth::MethodSpec> {
    let methods = manifest.auth.as_ref()?.methods.as_ref()?;
    let selected = env_vars.get(&methods.field)?.trim();
    methods.list.iter().find(|method| method.id == selected)
}

#[cfg(test)]
mod auth_method_env_tests {
    use super::*;
    use crate::builtin_js::BuiltinJsResult;
    use crate::remote_provider::{ProviderParameter, RemoteProviderError};

    // A binding that cannot be resolved. A run whose selected method never
    // reads it must not fail on it.
    const DANGLING: &str = "${secret:providers/instance/MISSING}";

    fn parameter(name: &str, kind: &str, options: &[&str]) -> ProviderParameter {
        ProviderParameter {
            name: name.into(),
            label: None,
            kind: Some(kind.into()),
            required: false,
            default_value: None,
            placeholder: None,
            description: None,
            options: options.iter().map(|option| option.to_string()).collect(),
            help_url: None,
            advanced: false,
        }
    }

    /// A vendor-neutral manifest whose Provider can sign in, read a local
    /// credentials file, or take a manually entered token.
    fn manifest() -> ProviderManifest {
        let mut manifest: ProviderManifest = serde_json::from_value(serde_json::json!({
            "schemaVersion": 2,
            "id": "acme-usage",
            "displayName": "Acme Usage",
            "minAppVersion": "1.1.0",
            "runtime": "builtin-js",
            "entry": "provider.js",
            "output": "provider-snapshot-v1",
            "requiredEnvVars": [],
            "checksums": {},
            "permissions": [
                "auth:session",
                "env:ACME_CREDENTIAL_SOURCE",
                "env:ACME_API_TOKEN",
                "net:https://auth.example.test",
                "net:https://api.example.test"
            ],
            "auth": {
                "deviceCode": {
                    "verificationUrl": "https://auth.example.test/device",
                    "start": {
                        "url": "https://auth.example.test/code",
                        "body": { "client_id": "{clientId}" },
                        "deviceCodeField": "device_code",
                        "userCodeField": "user_code"
                    },
                    "poll": {
                        "url": "https://auth.example.test/token",
                        "body": { "device_code": "{deviceCode}" },
                        "pendingStatus": [404]
                    }
                },
                "clientId": "test-client",
                "refresh": {
                    "url": "https://auth.example.test/token",
                    "body": { "grant_type": "refresh_token", "refresh_token": "{refreshToken}" }
                },
                "request": {
                    "origins": ["https://api.example.test"],
                    "headers": [{ "name": "Authorization", "value": "Bearer {accessToken}" }]
                },
                "methods": {
                    "field": "ACME_CREDENTIAL_SOURCE",
                    "list": [
                        { "id": "account", "kind": "session", "label": "Sign in" },
                        {
                            "id": "local",
                            "kind": "file",
                            "label": "Local credentials",
                            "path": "~/.acme/auth.json",
                            "accessTokenPointer": "tokens.access_token"
                        },
                        {
                            "id": "manual",
                            "kind": "fields",
                            "label": "Enter manually",
                            "fields": ["ACME_API_TOKEN"],
                            "requiredFields": ["ACME_API_TOKEN"]
                        }
                    ]
                }
            }
        }))
        .expect("manifest");
        manifest.parameters = vec![
            parameter(
                "ACME_CREDENTIAL_SOURCE",
                "select",
                &["account", "local", "manual"],
            ),
            parameter("ACME_API_TOKEN", "secret", &[]),
        ];
        manifest
    }

    fn env(source: Option<&str>) -> HashMap<String, String> {
        let mut env = HashMap::from([("ACME_API_TOKEN".to_string(), DANGLING.to_string())]);
        if let Some(source) = source {
            env.insert("ACME_CREDENTIAL_SOURCE".to_string(), source.to_string());
        }
        env
    }

    #[test]
    fn a_declared_auth_block_passes_manifest_validation() {
        // Covers the bundled rule check as well: the select parameter carries
        // every method id and the auth origins are declared as permissions.
        crate::remote_provider::validate_remote_manifest(&manifest()).expect("valid manifest");
        assert!(crate::provider_auth::validate_auth_spec(&manifest()).is_ok());
    }

    #[test]
    fn a_selected_method_limits_which_parameters_are_resolved() {
        let temp = tempfile::tempdir().expect("temp dir");
        let manifest = manifest();
        for source in ["account", "local"] {
            let resolved = resolve_provider_env(&manifest, &env(Some(source)), temp.path())
                .expect("the unused binding is not resolved");
            assert!(!resolved.contains_key("ACME_API_TOKEN"), "{source}");
            assert_eq!(
                resolved.get("ACME_CREDENTIAL_SOURCE").map(String::as_str),
                Some(source)
            );
        }
        let resolved = resolve_provider_env(&manifest, &env(Some("manual")), temp.path())
            .expect_err("a method that reads the binding must report it");
        assert!(resolved.contains("ACME_API_TOKEN"), "{resolved}");
    }

    #[test]
    fn without_a_selection_every_parameter_is_resolved() {
        let temp = tempfile::tempdir().expect("temp dir");
        let manifest = manifest();
        for source in [None, Some(""), Some("not-a-method")] {
            let error = resolve_provider_env(&manifest, &env(source), temp.path())
                .expect_err("nothing is selected, so the binding is resolved");
            assert!(error.contains("ACME_API_TOKEN"), "{source:?}: {error}");
        }
        assert!(selected_auth_method(&manifest, &env(Some("local"))).is_some());
        assert!(selected_auth_method(&manifest, &env(Some("other"))).is_none());
    }

    #[test]
    fn a_manifest_without_an_auth_block_is_untouched() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut manifest = manifest();
        manifest.auth = None;
        manifest
            .permissions
            .retain(|permission| permission != "auth:session");
        let plain = HashMap::from([("ACME_API_TOKEN".to_string(), "literal".to_string())]);
        let resolved = resolve_provider_env(&manifest, &plain, temp.path()).expect("resolved");
        assert_eq!(
            resolved.get("ACME_API_TOKEN").map(String::as_str),
            Some("literal")
        );
    }

    #[test]
    fn the_official_example_declares_its_methods_consistently() {
        let manifest = official_manifest("codex-usage");
        crate::remote_provider::validate_remote_manifest(&manifest)
            .map_err(|error: RemoteProviderError| error.to_string())
            .expect("the official manifest is valid");
        let methods = manifest
            .auth
            .as_ref()
            .and_then(|auth| auth.methods.as_ref());
        let methods = methods.expect("the official manifest declares methods");
        let field = manifest
            .parameters
            .iter()
            .find(|parameter| parameter.name == methods.field)
            .expect("the choice is a declared parameter");
        assert_eq!(field.kind.as_deref(), Some("select"));
        for method in &methods.list {
            assert!(field.options.contains(&method.id), "{}", method.id);
            for name in &method.fields {
                assert!(
                    manifest
                        .parameters
                        .iter()
                        .any(|parameter| parameter.name == *name),
                    "{name} must stay in the manifest"
                );
            }
        }
    }

    fn official_manifest(provider_id: &str) -> ProviderManifest {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .join("examples")
            .join("remote-providers")
            .join(provider_id);
        load_cached_manifest(&dir).expect("manifest")
    }

    // Runs an official script on the real builtin-js host. Only the default
    // local path answers, with a stub, so the test never reads the user's own
    // credentials file and any other path counts as missing. The usage
    // endpoint and the session both answer from stubs as well.
    fn run_official_script(
        env: &[(&str, &str)],
        local_file: &str,
        signed_in: bool,
    ) -> Result<BuiltinJsResult, String> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .join("examples")
            .join("remote-providers")
            .join("codex-usage");
        let manifest = load_cached_manifest(&dir).expect("manifest");
        let mut source =
            std::fs::read_to_string(dir.join(&manifest.entry)).expect("provider source");
        let body = serde_json::json!({
            "rate_limit": { "primary_window": { "used_percent": 10, "limit_window_seconds": 18000 } }
        })
        .to_string();
        source.push_str(&format!(
            r#"
            const providerMain = main;
            main = (qb) => {{
              const used = [];
              const result = providerMain({{
                ...qb,
                fs: {{ readText: (path) => {{ if (path !== "~/.codex/auth.json") throw new Error("missing file"); return {local_file:?}; }} }},
                http: {{ request: (url, options) => {{
                  used.push(options.headers.Authorization);
                  return {{ ok: true, status: 200, body: {body:?} }};
                }} }},
                auth: {{ signedIn: () => {signed_in}, request: (url) => {{
                  used.push("session " + url);
                  return {{ ok: true, status: 200, body: {body:?} }};
                }} }},
              }});
              result.metadata.usedAuthorization = used[0];
              return result;
            }};
            "#
        ));
        run_builtin_js_provider_with_config(
            BuiltinJsRun {
                provider_id: "codex-usage",
                provider_name: "Codex test",
                manifest: &manifest,
                source: &source,
                env: &env
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                sensitive_values: &[],
                timeout: Duration::from_secs(5),
                proxy_url: None,
                log: None,
            },
            None,
        )
    }

    const READABLE_AUTH_FILE: &str =
        r#"{"tokens":{"access_token":"file-token","account_id":"file-account"}}"#;

    fn used_authorization(result: &BuiltinJsResult) -> String {
        let value: serde_json::Value = serde_json::from_str(&result.json).expect("JSON result");
        value["metadata"]["usedAuthorization"]
            .as_str()
            .expect("the usage request is recorded")
            .to_string()
    }

    #[test]
    fn automatic_and_local_choices_read_the_local_credentials_file() {
        for env in [&[][..], &[("CODEX_CREDENTIAL_SOURCE", "local")][..]] {
            let result =
                run_official_script(env, READABLE_AUTH_FILE, false).expect("usage is read");
            assert_eq!(used_authorization(&result), "Bearer file-token", "{env:?}");
        }
    }

    #[test]
    fn the_manual_choice_prefers_the_entered_token_and_reports_when_nothing_was_entered() {
        let entered = [
            ("CODEX_CREDENTIAL_SOURCE", "manual"),
            ("CODEX_ACCESS_TOKEN", "manual-token"),
        ];
        let result =
            run_official_script(&entered, READABLE_AUTH_FILE, false).expect("usage is read");
        assert_eq!(used_authorization(&result), "Bearer manual-token");

        let empty = [("CODEX_CREDENTIAL_SOURCE", "manual")];
        let error = run_official_script(&empty, READABLE_AUTH_FILE, false)
            .expect_err("nothing was entered");
        assert!(error.contains("No manually entered credentials"), "{error}");

        let unreadable_file = [
            ("CODEX_CREDENTIAL_SOURCE", "manual"),
            ("CODEX_AUTH_FILE", "D:/missing/auth.json"),
        ];
        let error = run_official_script(&unreadable_file, READABLE_AUTH_FILE, false)
            .expect_err("the configured file has no access token");
        assert!(error.contains("has no access token"), "{error}");
    }

    #[test]
    fn the_local_choice_reports_missing_credentials_instead_of_falling_back() {
        let local = [("CODEX_CREDENTIAL_SOURCE", "local")];
        let error = run_official_script(&local, "not json", false).expect_err("no local file");
        assert!(
            error.contains("Local Codex credentials were not found"),
            "{error}"
        );
    }

    #[test]
    fn the_sign_in_choice_reads_through_the_host_session_or_says_sign_in_is_needed() {
        let chosen = [("CODEX_CREDENTIAL_SOURCE", "chatgpt")];
        let result = run_official_script(&chosen, READABLE_AUTH_FILE, true).expect("usage is read");
        assert_eq!(
            used_authorization(&result),
            "session https://chatgpt.com/backend-api/wham/usage"
        );

        // No session: the script says so instead of falling back to the
        // readable local file or an entered token.
        let chosen = [
            ("CODEX_CREDENTIAL_SOURCE", "chatgpt"),
            ("CODEX_ACCESS_TOKEN", "ignored-token"),
        ];
        let error = run_official_script(&chosen, READABLE_AUTH_FILE, false)
            .expect_err("the sign-in choice does not fall back");
        assert!(error.contains("ChatGPT sign-in is required"), "{error}");
    }

    #[test]
    fn the_automatic_order_prefers_a_stored_session() {
        let result = run_official_script(&[], READABLE_AUTH_FILE, true).expect("usage is read");
        assert_eq!(
            used_authorization(&result),
            "session https://chatgpt.com/backend-api/wham/usage"
        );
    }
}

/// Resolves the exact environment a provider run injects: required env
/// fallbacks, proxy resolution and trimming. Used by the execution fingerprint
/// so a test result is tied to what the runner would actually see.
pub(crate) fn resolve_execution_env(
    manifest: &ProviderManifest,
    env_vars: &HashMap<String, String>,
    config_dir: &Path,
    global_proxy: Option<&ProxyConfig>,
) -> Result<BTreeMap<String, String>, String> {
    let mut env = resolve_provider_env(manifest, env_vars, config_dir)?;
    let configured_proxy = env
        .get("QBWIN_PROXY_URL")
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .or_else(|| select_proxy_url(None, global_proxy));
    if let Some(proxy_url) = configured_proxy {
        match resolve_secret_value(&proxy_url, config_dir) {
            Ok(proxy_url) if !proxy_url.trim().is_empty() => {
                env.insert("QBWIN_PROXY_URL".to_string(), proxy_url.trim().to_string());
            }
            Ok(_) => {}
            Err(error) => {
                return Err(format!(
                    "Unable to resolve remote provider proxy URL: {error}"
                ))
            }
        }
    }
    Ok(env.into_iter().collect())
}

fn runtime_sensitive_values(
    manifest: &ProviderManifest,
    configured_env_vars: &HashMap<String, String>,
    resolved_env: &HashMap<String, String>,
) -> Vec<String> {
    let mut sensitive_names = manifest
        .required_env_vars
        .iter()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect::<HashSet<_>>();
    sensitive_names.extend(
        manifest
            .parameters
            .iter()
            .filter(|parameter| parameter.kind.as_deref() == Some("secret"))
            .map(|parameter| parameter.name.clone()),
    );
    for (name, source) in configured_env_vars {
        let upper_name = name.to_ascii_uppercase();
        let source = source.trim();
        if source.starts_with("${secret:")
            || source.starts_with("${env:")
            || source.starts_with("${file:")
            || [
                "API_KEY",
                "TOKEN",
                "SECRET",
                "PASSWORD",
                "COOKIE",
                "AUTH",
                "CREDENTIAL",
                "ACCOUNT_ID",
            ]
            .iter()
            .any(|pattern| upper_name.contains(pattern))
        {
            sensitive_names.insert(name.clone());
        }
    }
    sensitive_names.insert("QBWIN_PROXY_URL".to_string());

    let mut values = sensitive_names
        .iter()
        .filter_map(|name| resolved_env.get(name))
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>();
    values.sort();
    values.dedup();
    values
}

#[cfg(windows)]
fn suppress_command_window(command: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn suppress_command_window(_command: &mut Command) {}

/// Tears down a timed-out process together with everything it spawned: the
/// kill-on-close job when it could be assigned, otherwise `taskkill /T` on
/// the still-running direct child.
fn terminate_process_tree(process_tree: Option<&ProcessTree>, pid: u32) {
    match process_tree {
        Some(tree) => tree.terminate(),
        None => kill_process_tree_with_taskkill(pid),
    }
}

/// A Windows job object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` that the
/// spawned process (and therefore every descendant, which inherits the job
/// membership) is assigned to. Terminating it, or dropping it, ends the whole
/// tree, so a grandchild that inherited the stdout/stderr pipes can no longer
/// keep the reader threads alive.
///
/// Assigned right after `spawn` to keep the window in which a child could
/// spawn outside the job as small as possible. `attach` returns `None` when
/// the host refuses the assignment (for example a pre-Windows 8 job that
/// forbids nesting); the caller then falls back to `taskkill`.
#[cfg(windows)]
struct ProcessTree {
    job: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl ProcessTree {
    fn attach(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        // SAFETY: every call gets the arguments the Win32 API documents; the
        // job handle is owned here and closed exactly once (Drop).
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if configured == 0 {
                CloseHandle(job);
                return None;
            }
            // The `Child` handle returned by `spawn` carries full access.
            if AssignProcessToJobObject(job, child.as_raw_handle()) == 0 {
                // Nothing was assigned, so closing the job kills nothing.
                CloseHandle(job);
                return None;
            }
            Some(Self { job })
        }
    }

    fn terminate(&self) {
        // SAFETY: the handle is valid until Drop; exit code 1 matches what
        // `Child::kill` produces for the direct child.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        // SAFETY: owned handle, closed once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.job);
        }
    }
}

#[cfg(windows)]
fn kill_process_tree_with_taskkill(pid: u32) {
    let mut command = Command::new("taskkill");
    command.args([
        "/PID".to_string(),
        pid.to_string(),
        "/T".to_string(),
        "/F".to_string(),
    ]);
    command.stdin(Stdio::null());
    command.stdout(Stdio::null());
    command.stderr(Stdio::null());
    suppress_command_window(&mut command);
    let _ = command.status();
}

/// Non-Windows builds have no job objects; the direct child is still killed.
#[cfg(not(windows))]
struct ProcessTree;

#[cfg(not(windows))]
impl ProcessTree {
    fn attach(_child: &Child) -> Option<Self> {
        None
    }

    fn terminate(&self) {}
}

#[cfg(not(windows))]
fn kill_process_tree_with_taskkill(_pid: u32) {}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteProviderSnapshotV1 {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    windows: Vec<RemoteQuotaWindowV1>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    diagnostics: Option<ProviderDiagnostics>,
    #[serde(default)]
    metadata: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteQuotaWindowV1 {
    id: String,
    label: String,
    #[serde(default)]
    remaining: Option<f64>,
    #[serde(default)]
    used: Option<f64>,
    #[serde(default)]
    limit: Option<f64>,
    #[serde(default)]
    unit: Option<String>,
    #[serde(default)]
    used_percent: Option<f64>,
    #[serde(default)]
    remaining_percent: Option<f64>,
    #[serde(default)]
    warning_remaining: Option<f64>,
    #[serde(default)]
    reset_at: Option<String>,
    #[serde(default)]
    reset_text: Option<String>,
    #[serde(default)]
    confidence: Option<String>,
}

fn parse_remote_output(
    id: &str,
    name: &str,
    output: &RemoteOutputSpec,
    result: RawCommandResult,
    command_path: &str,
    window_label_overrides: &HashMap<String, String>,
    visible_window_ids: &[String],
    log: Option<&LogSink>,
    sensitive_values: &[String],
) -> Vec<ProviderSnapshot> {
    let diagnostics = diagnostics_from_result(&result, Some(command_path));
    let parsed = match output {
        RemoteOutputSpec::ProviderSnapshotV1 => {
            parse_remote_provider_snapshot_v1(id, name, &result.stdout)
                .map(|provider| vec![provider])
        }
        RemoteOutputSpec::AppSnapshotV1 => {
            serde_json::from_str::<AppSnapshot>(&result.stdout).map(|snapshot| snapshot.providers)
        }
    };

    match parsed {
        Ok(mut providers) => {
            let window_count = providers
                .iter()
                .map(|provider| provider.windows.len())
                .sum::<usize>();
            log_provider(
                log,
                LogLevel::Info,
                id,
                &format!(
                    "remote output parsed providers={} windows={} durationMs={} stdoutBytes={} stderrBytes={}",
                    providers.len(),
                    window_count,
                    result.duration_ms,
                    result.stdout.len(),
                    result.stderr.len()
                ),
            );
            for provider in &mut providers {
                redact_provider_snapshot(provider, sensitive_values);
                apply_visible_windows(provider, visible_window_ids);
                apply_window_label_overrides(provider, window_label_overrides);
                provider.source = "remote".to_string();
                if provider.diagnostics.is_none() {
                    provider.diagnostics = Some(diagnostics.clone());
                }
                clamp_snapshot_percentages(provider);
            }
            providers
        }
        Err(error) => {
            log_provider(
                log,
                LogLevel::Error,
                id,
                &format!(
                    "failed to parse remote provider stdout: {error}; stdoutBytes={} stderrBytes={}",
                    result.stdout.len(),
                    result.stderr.len()
                ),
            );
            vec![error_provider(
                id,
                name,
                &format!("Failed to parse remote provider stdout: {error}"),
                Some(result),
                Some(command_path),
            )]
        }
    }
}

fn redact_provider_snapshot(provider: &mut ProviderSnapshot, sensitive_values: &[String]) {
    provider.id = redact_exact_sensitive_values(&provider.id, sensitive_values);
    provider.name = redact_exact_sensitive_values(&provider.name, sensitive_values);
    provider.status = redact_exact_sensitive_values(&provider.status, sensitive_values);
    if let Some(updated_at) = &mut provider.updated_at {
        *updated_at = redact_exact_sensitive_values(updated_at, sensitive_values);
    }
    for window in &mut provider.windows {
        window.id = redact_exact_sensitive_values(&window.id, sensitive_values);
        window.label = redact_exact_sensitive_values(&window.label, sensitive_values);
        if let Some(unit) = &mut window.unit {
            *unit = redact_exact_sensitive_values(unit, sensitive_values);
        }
        if let Some(reset_at) = &mut window.reset_at {
            *reset_at = redact_exact_sensitive_values(reset_at, sensitive_values);
        }
        if let Some(reset_text) = &mut window.reset_text {
            *reset_text = redact_exact_sensitive_values(reset_text, sensitive_values);
        }
        window.confidence = redact_exact_sensitive_values(&window.confidence, sensitive_values);
    }
    if let Some(error) = &mut provider.error {
        *error = redact_sensitive_values(error, sensitive_values);
    }
    if let Some(diagnostics) = &mut provider.diagnostics {
        for message in &mut diagnostics.messages {
            *message = redact_sensitive_values(message, sensitive_values);
        }
        if let Some(stderr) = &mut diagnostics.stderr {
            *stderr = redact_sensitive_values(stderr, sensitive_values);
        }
        if let Some(command_path) = &mut diagnostics.command_path {
            *command_path = redact_exact_sensitive_values(command_path, sensitive_values);
        }
    }
    if let Some(metadata) = &mut provider.metadata {
        redact_json_value(metadata, sensitive_values);
    }
}

fn redact_json_value(value: &mut serde_json::Value, sensitive_values: &[String]) {
    match value {
        serde_json::Value::String(value) => {
            *value = redact_exact_sensitive_values(value, sensitive_values);
        }
        serde_json::Value::Array(values) => {
            for value in values {
                redact_json_value(value, sensitive_values);
            }
        }
        serde_json::Value::Object(values) => {
            let original = std::mem::take(values);
            for (key, mut value) in original {
                redact_json_value(&mut value, sensitive_values);
                values.insert(redact_exact_sensitive_values(&key, sensitive_values), value);
            }
        }
        _ => {}
    }
}

fn parse_remote_provider_snapshot_v1(
    id: &str,
    name: &str,
    stdout: &str,
) -> Result<ProviderSnapshot, serde_json::Error> {
    let raw = serde_json::from_str::<RemoteProviderSnapshotV1>(stdout)?;
    let _script_id = raw.id;
    let _script_name = raw.name;
    Ok(ProviderSnapshot {
        id: id.to_string(),
        name: name.to_string(),
        status: raw.status.unwrap_or_else(|| "ok".to_string()),
        source: "remote".to_string(),
        updated_at: raw.updated_at,
        windows: raw
            .windows
            .into_iter()
            .map(|window| QuotaWindow {
                id: window.id,
                label: window.label,
                remaining: window.remaining,
                used: window.used,
                limit: window.limit,
                unit: window.unit,
                used_percent: window.used_percent,
                remaining_percent: window.remaining_percent,
                warning_remaining: window.warning_remaining,
                reset_at: window.reset_at,
                reset_text: window.reset_text,
                confidence: window.confidence.unwrap_or_else(|| "unknown".to_string()),
            })
            .collect(),
        error: raw.error,
        diagnostics: raw.diagnostics,
        metadata: raw.metadata,
    })
}

pub(crate) fn apply_visible_windows(
    provider: &mut ProviderSnapshot,
    visible_window_ids: &[String],
) {
    if visible_window_ids.is_empty() {
        return;
    }

    let original_windows = provider.windows.clone();
    let mut selected_indexes = HashSet::new();
    let mut visible_windows = Vec::new();

    for visible in visible_window_ids {
        let visible = visible.trim();
        if visible.is_empty() {
            continue;
        }

        for (index, window) in original_windows.iter().enumerate() {
            if selected_indexes.contains(&index) || visible != window.id {
                continue;
            }
            visible_windows.push(window.clone());
            selected_indexes.insert(index);
        }

        for (index, window) in original_windows.iter().enumerate() {
            if selected_indexes.contains(&index) || visible != window.label {
                continue;
            }
            visible_windows.push(window.clone());
            selected_indexes.insert(index);
        }
    }

    provider.windows = visible_windows;
}

fn apply_window_label_overrides(
    provider: &mut ProviderSnapshot,
    overrides: &HashMap<String, String>,
) {
    if overrides.is_empty() {
        return;
    }

    for window in &mut provider.windows {
        if let Some(label) = overrides
            .get(&window.id)
            .or_else(|| overrides.get(&window.label))
            .filter(|label| !label.trim().is_empty())
        {
            window.label = label.trim().to_string();
        }
    }
}

fn error_provider(
    id: &str,
    name: &str,
    error: &str,
    result: Option<RawCommandResult>,
    command_path: Option<&str>,
) -> ProviderSnapshot {
    ProviderSnapshot {
        id: id.to_string(),
        name: name.to_string(),
        status: "error".to_string(),
        source: "remote".to_string(),
        updated_at: Some(Utc::now().to_rfc3339()),
        windows: Vec::new(),
        error: Some(redact_sensitive(error)),
        diagnostics: result
            .as_ref()
            .map(|raw| diagnostics_from_result(raw, command_path))
            .or_else(|| {
                Some(ProviderDiagnostics {
                    checked_at: Utc::now().to_rfc3339(),
                    messages: vec![redact_sensitive(error)],
                    command_path: command_path.map(str::to_string),
                    exit_code: None,
                    duration_ms: None,
                    timed_out: None,
                    stderr: None,
                })
            }),
        metadata: None,
    }
}

fn diagnostics_from_result(
    result: &RawCommandResult,
    command_path: Option<&str>,
) -> ProviderDiagnostics {
    ProviderDiagnostics {
        checked_at: Utc::now().to_rfc3339(),
        messages: Vec::new(),
        command_path: command_path.map(str::to_string),
        exit_code: result.exit_code,
        duration_ms: Some(result.duration_ms),
        timed_out: Some(result.timed_out),
        stderr: if result.stderr.trim().is_empty() {
            None
        } else {
            Some(redact_sensitive(&result.stderr))
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        builtin_js::run_builtin_js_provider,
        proxy::{ProxyConfig, ProxyKind},
    };

    fn run_official_provider_source(provider_id: &str, raw: serde_json::Value) -> ProviderSnapshot {
        let provider_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .join("examples")
            .join("remote-providers")
            .join(provider_id);
        let manifest = load_cached_manifest(&provider_dir).expect("provider manifest");
        let source =
            std::fs::read_to_string(provider_dir.join(&manifest.entry)).expect("provider source");
        let body = serde_json::to_string(&raw.to_string()).expect("response body");
        let source = format!(
            r#"{source}
const providerMain = main;
main = (qb) => providerMain({{
    ...qb,
    fs: {{ readText: () => '{{"tokens":{{"access_token":"test-token"}}}}' }},
    http: {{ request: () => ({{ ok: true, status: 200, body: {body} }}) }}
}});
"#
        );
        let env = manifest
            .required_env_vars
            .iter()
            .map(|name| (name.clone(), "test-token".to_string()))
            .collect::<HashMap<_, _>>();
        let result = run_builtin_js_provider(BuiltinJsRun {
            provider_id,
            provider_name: provider_id,
            manifest: &manifest,
            source: &source,
            env: &env,
            sensitive_values: &[],
            timeout: Duration::from_secs(2),
            proxy_url: None,
            log: None,
        })
        .expect("provider builtin-js result");
        parse_remote_provider_snapshot_v1(provider_id, provider_id, &result.json)
            .expect("provider snapshot")
    }

    fn run_official_kimi_source(raw: serde_json::Value) -> ProviderSnapshot {
        run_official_provider_source("kimi-coding", raw)
    }

    fn run_official_opencode_go_source(raw: serde_json::Value) -> ProviderSnapshot {
        run_official_provider_source("opencode-go", raw)
    }

    fn node_command(script: &str) -> RemoteCommandSpec {
        RemoteCommandSpec {
            executable: "node".to_string(),
            args: vec!["-e".to_string(), script.to_string()],
            cwd: None,
            timeout_ms: 2000,
            env: HashMap::new(),
            sensitive_values: Vec::new(),
        }
    }

    #[test]
    fn builtin_kimi_treats_unknown_five_hour_usage_as_full_remaining() {
        let provider = run_official_kimi_source(serde_json::json!({
            "user": { "region": "REGION_CN", "membership": { "level": "LEVEL_INTERMEDIATE" } },
            "usage": { "limit": "100", "used": "15", "remaining": "85", "resetTime": "2026-06-12T02:35:14.207781Z" },
            "limits": [{
                "window": { "duration": 300, "timeUnit": "TIME_UNIT_MINUTE" },
                "detail": { "used": "", "remaining": "", "limit": "", "resetTime": "2026-06-07T16:35:14.207781Z" }
            }]
        }));
        let five_hour = provider
            .windows
            .iter()
            .find(|window| window.id == "300-minute")
            .expect("five-hour window");
        assert_eq!(five_hour.used, None);
        assert_eq!(five_hour.remaining, None);
        assert_eq!(five_hour.limit, None);
        assert_eq!(five_hour.used_percent, Some(0.0));
        assert_eq!(five_hour.remaining_percent, Some(100.0));
        assert_eq!(five_hour.confidence, "estimated");
    }

    #[test]
    fn builtin_kimi_does_not_create_a_missing_five_hour_window() {
        let provider = run_official_kimi_source(serde_json::json!({
            "usage": { "limit": "100", "used": "15", "remaining": "85", "resetTime": "2026-06-12T02:35:14.207781Z" },
            "limits": [{
                "window": { "duration": 60, "timeUnit": "TIME_UNIT_MINUTE" },
                "detail": { "used": "", "remaining": "", "limit": "" }
            }]
        }));
        assert_eq!(provider.status, "ok");
        assert!(!provider
            .windows
            .iter()
            .any(|window| window.id == "300-minute"));
        let weekly = provider
            .windows
            .iter()
            .find(|window| window.id == "usage")
            .expect("weekly window");
        assert_eq!(weekly.used_percent, Some(15.0));
        assert_eq!(weekly.remaining_percent, Some(85.0));
        assert_eq!(weekly.confidence, "exact");
    }

    #[test]
    fn builtin_kimi_reports_a_response_without_quota_windows_as_an_error() {
        let provider = run_official_kimi_source(serde_json::json!({
            "limits": [],
            "user": { "region": "REGION_CN" }
        }));

        assert_eq!(provider.status, "error");
        assert_eq!(
            provider.error.as_deref(),
            Some("Kimi usage response contained no quota windows")
        );
        assert!(provider.windows.is_empty());
    }

    #[test]
    fn builtin_opencode_go_maps_usage_percentages() {
        let provider = run_official_opencode_go_source(serde_json::json!({
            "usage": {
                "mine": true,
                "useBalance": false,
                "rolling": { "status": "ok", "percent": 12, "resetsAt": "2026-11-04T13:20:00.000Z" },
                "weekly": { "status": "ok", "percent": 34, "resetsAt": "2026-11-09T00:00:00.000Z" },
                "monthly": { "status": "ok", "percent": 56, "resetsAt": "2026-12-03T08:30:00.000Z" }
            }
        }));

        assert_eq!(provider.status, "ok");
        let ids = provider
            .windows
            .iter()
            .map(|window| window.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["5h", "weekly", "monthly"]);

        let five_hour = &provider.windows[0];
        assert_eq!(five_hour.used_percent, Some(12.0));
        assert_eq!(five_hour.remaining_percent, Some(88.0));
        assert_eq!(five_hour.used, None);
        assert_eq!(five_hour.limit, None);
        assert_eq!(five_hour.unit.as_deref(), Some("percent"));
        assert_eq!(
            five_hour.reset_at.as_deref(),
            Some("2026-11-04T13:20:00.000Z")
        );
        assert_eq!(five_hour.confidence, "exact");

        let metadata = provider.metadata.expect("metadata");
        assert_eq!(metadata["useBalance"], serde_json::json!(false));
    }

    #[test]
    fn builtin_opencode_go_accepts_console_window_fields() {
        let provider = run_official_opencode_go_source(serde_json::json!({
            "usage": {
                "rollingUsage": { "status": "ok", "resetInSec": 3600, "usagePercent": 25 },
                "weeklyUsage": { "status": "ok", "resetInSec": 172800, "usagePercent": 50 },
                "monthlyUsage": { "status": "ok", "resetInSec": 864000, "usagePercent": 75 }
            }
        }));

        assert_eq!(provider.windows.len(), 3);
        assert_eq!(provider.windows[0].id, "5h");
        assert_eq!(provider.windows[0].used_percent, Some(25.0));
        assert_eq!(provider.windows[0].remaining_percent, Some(75.0));
        assert!(provider.windows[0].reset_at.is_some());
        assert_eq!(provider.windows[2].used_percent, Some(75.0));
    }

    #[test]
    fn builtin_http_providers_reject_responses_without_usable_quota() {
        for (id, body) in [
            ("codex-usage", serde_json::json!({ "rate_limit": {} })),
            (
                "opencode-go",
                serde_json::json!({ "usage": { "mine": true, "useBalance": false } }),
            ),
            (
                "opencode-go",
                serde_json::json!({
                    "usage": { "rolling": { "percent": false }, "weekly": { "percent": " " } }
                }),
            ),
            (
                "bigmodel-coding-plan",
                serde_json::json!({ "success": true, "data": { "limits": [] } }),
            ),
            (
                "bigmodel-coding-plan",
                serde_json::json!({
                    "data": { "limits": [{ "type": "TOKENS_LIMIT", "unit": 3, "number": 5 }] }
                }),
            ),
            (
                "deepseek-balance",
                serde_json::json!({ "is_available": false, "balance_infos": [] }),
            ),
            (
                "deepseek-balance",
                serde_json::json!({
                    "balance_infos": [{ "currency": "CNY", "total_balance": false }]
                }),
            ),
            (
                "commandcode",
                serde_json::json!({ "credits": {}, "windowLimits": {} }),
            ),
            (
                "commandcode",
                serde_json::json!({
                    "credits": { "monthlyCredits": false },
                    "windowLimits": {
                        "fiveHour": { "used": null, "cap": null },
                        "weekly": { "used": " ", "cap": "" }
                    }
                }),
            ),
        ] {
            let provider = run_official_provider_source(id, body);
            assert_eq!(provider.status, "error", "{id}");
            assert!(provider.windows.is_empty(), "{id}");
            assert!(provider.error.is_some(), "{id}");
        }
    }

    #[test]
    fn builtin_commandcode_maps_rolling_windows_and_monthly_allowance() {
        let provider = run_official_provider_source(
            "commandcode",
            serde_json::json!({
                "credits": { "monthlyCredits": 55.0, "freeCredits": 0, "purchasedCredits": 0 },
                "windowLimits": {
                    "fiveHour": { "used": 3.5, "cap": 14, "exceeded": false, "resetAt": 1790453209051u64 },
                    "weekly": { "used": 17.5, "cap": 35, "exceeded": false, "resetAt": 0 }
                }
            }),
        );

        assert_eq!(provider.status, "ok");
        assert_eq!(provider.windows.len(), 3);

        let five_hour = &provider.windows[0];
        assert_eq!(five_hour.id, "5h");
        assert_eq!(five_hour.used, Some(3.5));
        assert_eq!(five_hour.limit, Some(14.0));
        assert_eq!(five_hour.remaining, Some(10.5));
        assert_eq!(five_hour.used_percent, Some(25.0));
        assert_eq!(five_hour.unit.as_deref(), Some("credits"));
        assert!(five_hour.reset_at.is_some());

        let weekly = &provider.windows[1];
        assert_eq!(weekly.id, "weekly");
        assert_eq!(weekly.used_percent, Some(50.0));
        // A `resetAt` of 0 means no window is running, never 1970.
        assert_eq!(weekly.reset_at, None);
    }

    #[test]
    fn builtin_commandcode_monthly_window_needs_a_denominator() {
        // No plan table match and no override: remaining credits without a
        // fabricated percentage.
        let without_cap = run_official_provider_source(
            "commandcode",
            serde_json::json!({ "credits": { "monthlyCredits": 42.0 } }),
        );
        let monthly = without_cap
            .windows
            .iter()
            .find(|window| window.id == "monthly")
            .expect("monthly window");
        assert_eq!(monthly.remaining, Some(42.0));
        assert_eq!(monthly.limit, None);
        assert_eq!(monthly.used_percent, None);
        assert_eq!(monthly.remaining_percent, None);

        // A subscription plan seeds the denominator, so the percentage exists.
        // The fixture helper answers every endpoint with the same body, so the
        // plan id sits at the top level where the subscription parser reads it.
        let with_plan = run_official_provider_source(
            "commandcode",
            serde_json::json!({
                "credits": { "monthlyCredits": 55.0 },
                "data": { "planId": "individual-goat", "status": "active" }
            }),
        );
        let monthly = with_plan
            .windows
            .iter()
            .find(|window| window.id == "monthly")
            .expect("monthly window");
        assert_eq!(monthly.limit, Some(70.0));
        assert_eq!(monthly.used, Some(15.0));
        assert_eq!(monthly.used_percent, Some(21.43));
    }

    #[test]
    fn builtin_commandcode_reports_an_exhausted_rolling_window() {
        let provider = run_official_provider_source(
            "commandcode",
            serde_json::json!({
                "windowLimits": {
                    "fiveHour": { "used": 14, "cap": 14, "exceeded": true, "resetAt": 0 }
                }
            }),
        );

        assert_eq!(provider.status, "warning");
        assert_eq!(provider.windows.len(), 1);
        assert_eq!(provider.windows[0].used_percent, Some(100.0));
        let messages = &provider.diagnostics.as_ref().expect("diagnostics").messages;
        assert!(
            messages
                .iter()
                .any(|message| message.contains("5h limit is exhausted")),
            "{messages:?}"
        );
    }

    #[test]
    fn builtin_codex_keeps_a_weekly_window_reporting_zero_usage() {
        let provider = run_official_provider_source(
            "codex-usage",
            serde_json::json!({
                "rate_limit": { "primary_window": { "used_percent": 0, "limit_window_seconds": 604800 } }
            }),
        );

        assert_eq!(provider.status, "ok");
        assert_eq!(provider.windows.len(), 1);
        assert_eq!(provider.windows[0].id, "weekly");
        assert_eq!(provider.windows[0].used_percent, Some(0.0));
    }

    #[test]
    fn builtin_bigmodel_keeps_a_valid_window_alongside_invalid_entries() {
        let provider = run_official_provider_source(
            "bigmodel-coding-plan",
            serde_json::json!({
                "data": { "limits": [null, { "type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 0 }] }
            }),
        );

        assert_eq!(provider.status, "ok");
        assert_eq!(provider.windows.len(), 1);
        assert_eq!(provider.windows[0].id, "tokens-limit-3-5");
        assert_eq!(provider.windows[0].used_percent, Some(0.0));
    }

    #[test]
    fn builtin_deepseek_reports_unavailable_account_with_a_valid_zero_balance() {
        let provider = run_official_provider_source(
            "deepseek-balance",
            serde_json::json!({
                "is_available": false,
                "balance_infos": [null, { "currency": "CNY", "total_balance": "0.00" }]
            }),
        );

        assert_eq!(provider.status, "warning");
        assert_eq!(provider.windows.len(), 1);
        assert_eq!(provider.windows[0].id, "balance-cny");
        assert_eq!(provider.windows[0].remaining, Some(0.0));
    }

    #[test]
    fn remote_provider_snapshot_output_uses_remote_source() {
        let script = r#"console.log(JSON.stringify({id:'remote-fixture',name:'Remote Fixture',status:'ok',source:'script',updatedAt:null,windows:[{id:'weekly',label:'Weekly',remainingPercent:88,confidence:'exact'}]}));"#;
        let providers = run_remote_command(
            "remote-fixture",
            "Remote Fixture",
            &node_command(script),
            &RemoteOutputSpec::ProviderSnapshotV1,
            &HashMap::new(),
            &[],
            None,
        );

        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].id, "remote-fixture");
        assert_eq!(providers[0].source, "remote");
        assert_eq!(providers[0].windows[0].remaining_percent, Some(88.0));
        assert!(providers[0].diagnostics.is_some());
    }

    #[test]
    fn remote_provider_snapshot_uses_local_instance_identity() {
        let script = r#"console.log(JSON.stringify({id:'manifest-id',name:'Script Name',status:'ok',updatedAt:null,windows:[]}));"#;
        let providers = run_remote_command(
            "manifest-id-2",
            "Team Account",
            &node_command(script),
            &RemoteOutputSpec::ProviderSnapshotV1,
            &HashMap::new(),
            &[],
            None,
        );

        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].id, "manifest-id-2");
        assert_eq!(providers[0].name, "Team Account");
    }

    #[test]
    fn remote_provider_errors_use_remote_source() {
        let providers = run_remote_command(
            "bad",
            "Bad",
            &node_command("process.stderr.write('boom');process.exit(1)"),
            &RemoteOutputSpec::ProviderSnapshotV1,
            &HashMap::new(),
            &[],
            None,
        );

        assert_eq!(providers[0].status, "error");
        assert_eq!(providers[0].source, "remote");
        assert_eq!(
            providers[0].diagnostics.as_ref().unwrap().exit_code,
            Some(1)
        );
    }

    #[test]
    fn remote_provider_stderr_lines_are_forwarded_to_app_log() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");
        let config = crate::config::default_config();
        let log = LogSink::from_config_path(&config_path, &config);
        let script = r#"process.stderr.write(JSON.stringify({level:"info",stage:"fixture.start",message:"hello",version:"1.2.3",sourceChecksum:"sha256:abcdefghijklmnopqrstuvwxyz1234567890"}) + "\n");console.log(JSON.stringify({windows:[]}));"#;

        let providers = run_remote_command(
            "remote-log",
            "Remote Log",
            &node_command(script),
            &RemoteOutputSpec::ProviderSnapshotV1,
            &HashMap::new(),
            &[],
            Some(&log),
        );

        assert_eq!(providers[0].status, "ok");
        assert!(providers[0]
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.stderr.as_deref())
            .unwrap_or("")
            .contains("stage=fixture.start"));
        let log_contents = std::fs::read_to_string(config_path.with_file_name("quotabarwin.log"))
            .expect("read log");
        assert!(
            log_contents.contains("providerLog structured=true"),
            "{log_contents}"
        );
        assert!(
            log_contents.contains("stage=fixture.start"),
            "{log_contents}"
        );
        assert!(log_contents.contains("version=1.2.3"), "{log_contents}");
        assert!(
            log_contents.contains("sourceChecksum=sha256:abcd..."),
            "{log_contents}"
        );
    }

    #[test]
    fn runtime_credentials_are_redacted_from_external_output_and_logs() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.json");
        let config = crate::config::default_config();
        let log = LogSink::from_config_path(&config_path, &config);
        let secret = "tiny-secret".to_string();
        let script = r#"
            const secret = process.env.API_TOKEN;
            process.stderr.write(JSON.stringify({level:"error",stage:"fixture.secret",message:secret}) + "\n");
            console.log(JSON.stringify({
              status:"error",
              error:secret,
              metadata:{credential:secret,[secret]:"value"},
              windows:[{id:"quota",label:secret,confidence:"exact"}]
            }));
        "#;
        let mut command = node_command(script);
        command.env.insert("API_TOKEN".to_string(), secret.clone());
        command.sensitive_values = vec![secret.clone()];

        let providers = run_remote_command(
            "remote-secret",
            "Remote Secret",
            &command,
            &RemoteOutputSpec::ProviderSnapshotV1,
            &HashMap::new(),
            &[],
            Some(&log),
        );

        let snapshot = serde_json::to_string(&providers[0]).expect("snapshot");
        let log_contents = std::fs::read_to_string(config_path.with_file_name("quotabarwin.log"))
            .expect("read log");
        assert!(!snapshot.contains(&secret), "{snapshot}");
        assert!(snapshot.contains("[REDACTED]"), "{snapshot}");
        assert!(!log_contents.contains(&secret), "{log_contents}");
        assert!(log_contents.contains("[REDACTED]"), "{log_contents}");
    }

    #[test]
    fn window_label_overrides_apply_after_remote_parsing() {
        let script = r#"console.log(JSON.stringify({windows:[{id:'weekly',label:'Weekly',remainingPercent:88,confidence:'exact'}]}));"#;
        let mut overrides = HashMap::new();
        overrides.insert("weekly".to_string(), "Team weekly".to_string());

        let providers = run_remote_command(
            "remote-fixture",
            "Remote Fixture",
            &node_command(script),
            &RemoteOutputSpec::ProviderSnapshotV1,
            &overrides,
            &["Weekly".to_string()],
            None,
        );

        assert_eq!(providers[0].windows.len(), 1);
        assert_eq!(providers[0].windows[0].label, "Team weekly");
    }

    #[test]
    fn visible_windows_follow_config_order_and_original_labels() {
        let script = r#"console.log(JSON.stringify({windows:[{id:'five',label:'5h',remainingPercent:80,confidence:'exact'},{id:'weekly',label:'Weekly',remainingPercent:70,confidence:'exact'},{id:'daily',label:'Weekly',remainingPercent:60,confidence:'exact'}]}));"#;
        let providers = run_remote_command(
            "remote-fixture",
            "Remote Fixture",
            &node_command(script),
            &RemoteOutputSpec::ProviderSnapshotV1,
            &HashMap::new(),
            &[
                "Weekly".to_string(),
                "five".to_string(),
                "Weekly".to_string(),
            ],
            None,
        );

        let windows = &providers[0].windows;
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].id, "weekly");
        assert_eq!(windows[1].id, "daily");
        assert_eq!(windows[2].id, "five");
    }

    #[test]
    fn remote_provider_injects_child_env_from_config_map() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider_dir = temp.path().join("provider");
        std::fs::create_dir(&provider_dir).expect("create provider dir");
        std::fs::write(
            provider_dir.join("provider.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "id": "remote-env",
                "displayName": "Remote Env",
                "runtime": "node",
                "entry": "provider.cjs",
                "requiredEnvVars": ["QBWIN_REMOTE_CHILD_TOKEN"],
                "output": "provider-snapshot-v1"
            })
            .to_string(),
        )
        .expect("write manifest");
        std::fs::write(
            provider_dir.join("provider.cjs"),
            r#"console.log(JSON.stringify({windows:[{id:"token",label:process.env.QBWIN_REMOTE_CHILD_TOKEN || "",remainingPercent:50,confidence:"exact"}]}));"#,
        )
        .expect("write source");
        std::env::remove_var("QBWIN_REMOTE_CHILD_TOKEN");

        let env_vars = HashMap::from([(
            "QBWIN_REMOTE_CHILD_TOKEN".to_string(),
            "from-config-map".to_string(),
        )]);
        let providers = run_remote_provider(
            "remote-env",
            "Remote Env",
            Some(&provider_dir),
            "node",
            None,
            None,
            None,
            None,
            crate::config::DEFAULT_REMOTE_PROVIDER_TIMEOUT_SECONDS,
            &temp.path().join("config.quotaBarWin.json"),
            &env_vars,
            &HashMap::new(),
            &[],
            None,
        );

        assert_eq!(providers[0].status, "ok");
        assert_eq!(providers[0].windows[0].label, "[REDACTED]");
        assert!(std::env::var("QBWIN_REMOTE_CHILD_TOKEN").is_err());
    }

    #[test]
    fn builtin_js_provider_runs_without_an_external_runtime() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider_dir = temp.path().join("provider");
        std::fs::create_dir(&provider_dir).expect("create provider dir");
        std::fs::write(
            provider_dir.join("provider.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "id": "builtin-env",
                "displayName": "Builtin Env",
                "runtime": "builtin-js",
                "entry": "provider.js",
                "requiredEnvVars": ["BUILTIN_TOKEN"],
                "output": "provider-snapshot-v1",
                "permissions": ["env:BUILTIN_TOKEN"]
            })
            .to_string(),
        )
        .expect("write manifest");
        std::fs::write(
            provider_dir.join("provider.js"),
            r#"
                function main(qb) {
                  return {
                    metadata: { provider: qb.meta.providerId },
                    windows: [{ id: "token", label: qb.env.get("BUILTIN_TOKEN"), remainingPercent: 50, confidence: "exact" }]
                  };
                }
            "#,
        )
        .expect("write source");

        let env_vars = HashMap::from([(
            "BUILTIN_TOKEN".to_string(),
            "from-builtin-config".to_string(),
        )]);
        let providers = run_remote_provider(
            "builtin-env",
            "Builtin Env",
            Some(&provider_dir),
            "builtin-js",
            None,
            None,
            None,
            None,
            crate::config::DEFAULT_REMOTE_PROVIDER_TIMEOUT_SECONDS,
            &temp.path().join("config.quotaBarWin.json"),
            &env_vars,
            &HashMap::new(),
            &[],
            None,
        );

        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].status, "ok", "{:?}", providers[0]);
        assert_eq!(providers[0].windows[0].label, "[REDACTED]");
        assert_eq!(
            providers[0].metadata.as_ref().unwrap()["provider"],
            "builtin-env"
        );
        assert_eq!(
            providers[0]
                .diagnostics
                .as_ref()
                .and_then(|diagnostics| diagnostics.command_path.as_deref()),
            Some("builtin-js")
        );
    }

    #[test]
    fn builtin_js_errors_show_the_provider_message_without_a_quickjs_stack_trace() {
        let error = summarize_builtin_js_error(
            "Error: Codex sign-in is required. Sign in with Codex or configure CODEX_ACCESS_TOKEN.\n    at main (eval_script:17:15)\n    at <eval> (eval_script:1:25)",
        );
        assert_eq!(
            error,
            "Codex sign-in is required. Sign in with Codex or configure CODEX_ACCESS_TOKEN."
        );
    }

    #[test]
    fn builtin_js_host_errors_drop_the_rquickjs_wrapper_and_inline_stack() {
        let error = summarize_builtin_js_error(
            "Error: Error converting from js 'builtin-js' into type 'http': HTTP request timed out after 30.0s with no response from chatgpt.com at request (eval_script:9:94) at fetchCodexUsage (eval_script:61:36) at main (eval_script:20:59) at <eval> (eval_script:1:25)",
        );
        assert_eq!(
            error,
            "HTTP request timed out after 30.0s with no response from chatgpt.com"
        );
    }

    #[test]
    fn builtin_js_host_errors_keep_the_generic_request_failure_message() {
        let error = summarize_builtin_js_error(
            "Error: Error converting from js 'builtin-js' into type 'http': builtin-js HTTP request failed: error sending request for url (https://chatgpt.com/[REDACTED]) at request (eval_script:9:94)",
        );
        assert_eq!(
            error,
            "builtin-js HTTP request failed: error sending request for url (https://chatgpt.com/[REDACTED])"
        );
    }

    #[test]
    fn builtin_js_errors_without_a_usable_message_fall_back_to_advice() {
        assert_eq!(
            summarize_builtin_js_error(
                "Error: Error converting from js 'builtin-js' into type 'http'"
            ),
            "Error converting from js 'builtin-js' into type 'http'"
        );
        assert_eq!(
            summarize_builtin_js_error("   "),
            "Builtin-js provider failed. Check the diagnostics log for details."
        );
    }

    #[test]
    fn official_time_flies_provider_runs_on_builtin_js() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .join("examples")
            .join("remote-providers")
            .join("time-flies");
        let providers = run_remote_provider(
            "time-flies",
            "Time Flies",
            Some(&provider_dir),
            "builtin-js",
            None,
            None,
            None,
            None,
            5,
            &temp.path().join("config.quotaBarWin.json"),
            &HashMap::new(),
            &HashMap::new(),
            &[],
            None,
        );

        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].status, "ok");
        assert_eq!(providers[0].windows.len(), 5);
        assert!(providers[0]
            .windows
            .iter()
            .all(|window| window.unit.as_deref() == Some("minutes")));
    }

    #[test]
    fn official_builtin_js_providers_load_without_node_modules() {
        let providers_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .join("examples")
            .join("remote-providers");
        for provider_id in [
            "kimi-coding",
            "bigmodel-coding-plan",
            "deepseek-balance",
            "codex-usage",
            "opencode-go",
            "commandcode",
        ] {
            let provider_dir = providers_root.join(provider_id);
            let manifest = load_cached_manifest(&provider_dir).expect("manifest");
            let source =
                std::fs::read_to_string(provider_dir.join(&manifest.entry)).expect("source");
            let result = run_builtin_js_provider(BuiltinJsRun {
                provider_id,
                provider_name: provider_id,
                manifest: &manifest,
                source: &format!("{source}\nfunction main(qb) {{ return {{ windows: [] }}; }}"),
                env: &HashMap::new(),
                sensitive_values: &[],
                timeout: Duration::from_secs(5),
                proxy_url: None,
                log: None,
            });
            assert!(
                result.is_ok(),
                "{provider_id} should parse in builtin-js: {result:?}"
            );
        }
    }

    #[test]
    fn remote_provider_injects_host_metadata_env_vars() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider_dir = temp.path().join("provider");
        std::fs::create_dir(&provider_dir).expect("create provider dir");
        std::fs::write(
            provider_dir.join("provider.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "id": "remote-meta",
                "displayName": "Remote Meta",
                "version": "2.3.4",
                "runtime": "node",
                "entry": "provider.cjs",
                "requiredEnvVars": [],
                "output": "provider-snapshot-v1",
                "checksums": {
                    "source": "sha256:abc123"
                }
            })
            .to_string(),
        )
        .expect("write manifest");
        std::fs::write(
            provider_dir.join("provider.cjs"),
            r#"console.log(JSON.stringify({metadata:{id:process.env.QBWIN_PROVIDER_ID,version:process.env.QBWIN_PROVIDER_VERSION,checksum:process.env.QBWIN_PROVIDER_SOURCE_CHECKSUM,timeout:process.env.QBWIN_PROVIDER_TIMEOUT_SECONDS},windows:[]}));"#,
        )
        .expect("write source");

        let providers = run_remote_provider(
            "remote-meta",
            "Remote Meta",
            Some(&provider_dir),
            "node",
            None,
            None,
            None,
            None,
            42,
            &temp.path().join("config.quotaBarWin.json"),
            &HashMap::new(),
            &HashMap::new(),
            &[],
            None,
        );

        assert_eq!(providers[0].status, "ok");
        let metadata = providers[0].metadata.as_ref().expect("metadata");
        assert_eq!(metadata["id"], serde_json::json!("remote-meta"));
        assert_eq!(metadata["version"], serde_json::json!("2.3.4"));
        assert_eq!(metadata["checksum"], serde_json::json!("sha256:abc123"));
        assert_eq!(metadata["timeout"], serde_json::json!("42"));
    }

    #[test]
    fn remote_provider_injects_optional_config_env_vars() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider_dir = temp.path().join("provider");
        std::fs::create_dir(&provider_dir).expect("create provider dir");
        std::fs::write(
            provider_dir.join("provider.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "id": "remote-optional-env",
                "displayName": "Remote Optional Env",
                "runtime": "node",
                "entry": "provider.cjs",
                "requiredEnvVars": [],
                "output": "provider-snapshot-v1"
            })
            .to_string(),
        )
        .expect("write manifest");
        std::fs::write(
            provider_dir.join("provider.cjs"),
            r#"console.log(JSON.stringify({windows:[{id:"optional",label:process.env.QBWIN_REMOTE_OPTIONAL || "",remainingPercent:50,confidence:"exact"}]}));"#,
        )
        .expect("write source");
        std::env::remove_var("QBWIN_REMOTE_OPTIONAL");

        let env_vars = HashMap::from([(
            "QBWIN_REMOTE_OPTIONAL".to_string(),
            "from-optional-config".to_string(),
        )]);
        let providers = run_remote_provider(
            "remote-optional-env",
            "Remote Optional Env",
            Some(&provider_dir),
            "node",
            None,
            None,
            None,
            None,
            crate::config::DEFAULT_REMOTE_PROVIDER_TIMEOUT_SECONDS,
            &temp.path().join("config.quotaBarWin.json"),
            &env_vars,
            &HashMap::new(),
            &[],
            None,
        );

        assert_eq!(providers[0].status, "ok");
        assert_eq!(providers[0].windows[0].label, "from-optional-config");
        assert!(std::env::var("QBWIN_REMOTE_OPTIONAL").is_err());
    }

    #[test]
    fn remote_provider_injects_global_proxy_url_as_a_fallback() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider_dir = temp.path().join("provider");
        std::fs::create_dir(&provider_dir).expect("create provider dir");
        std::fs::write(
            provider_dir.join("provider.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "id": "remote-proxy",
                "displayName": "Remote Proxy",
                "runtime": "node",
                "entry": "provider.cjs",
                "requiredEnvVars": [],
                "output": "provider-snapshot-v1"
            })
            .to_string(),
        )
        .expect("write manifest");
        std::fs::write(
            provider_dir.join("provider.cjs"),
            r#"console.log(JSON.stringify({windows:[{id:"proxy",label:process.env.QBWIN_PROXY_URL || "",remainingPercent:50,confidence:"exact"}]}));"#,
        )
        .expect("write source");

        let providers = run_remote_provider(
            "remote-proxy",
            "Remote Proxy",
            Some(&provider_dir),
            "node",
            None,
            None,
            None,
            Some(&ProxyConfig {
                kind: ProxyKind::Socks5,
                url: "socks5h://localhost:10818".to_string(),
            }),
            crate::config::DEFAULT_REMOTE_PROVIDER_TIMEOUT_SECONDS,
            &temp.path().join("config.quotaBarWin.json"),
            &HashMap::new(),
            &HashMap::new(),
            &[],
            None,
        );

        assert_eq!(providers[0].status, "ok");
        assert_eq!(providers[0].windows[0].label, "[REDACTED]");
    }

    #[test]
    fn remote_provider_environment_proxy_overrides_global_proxy() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider_dir = temp.path().join("provider");
        std::fs::create_dir(&provider_dir).expect("create provider dir");
        std::fs::write(
            provider_dir.join("provider.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "id": "remote-proxy-precedence",
                "displayName": "Remote Proxy Precedence",
                "runtime": "node",
                "entry": "provider.cjs",
                "requiredEnvVars": [],
                "output": "provider-snapshot-v1"
            })
            .to_string(),
        )
        .expect("write manifest");
        std::fs::write(
            provider_dir.join("provider.cjs"),
            r#"console.log(JSON.stringify({windows:[{id:"proxy",label:process.env.QBWIN_PROXY_URL || "",remainingPercent:50,confidence:"exact"}]}));"#,
        )
        .expect("write source");

        let env_vars = HashMap::from([(
            "QBWIN_PROXY_URL".to_string(),
            "socks5h://provider:1080".to_string(),
        )]);
        let global_proxy = ProxyConfig {
            kind: ProxyKind::Http,
            url: "http://global:8080".to_string(),
        };
        let providers = run_remote_provider(
            "remote-proxy-precedence",
            "Remote Proxy Precedence",
            Some(&provider_dir),
            "node",
            None,
            None,
            None,
            Some(&global_proxy),
            crate::config::DEFAULT_REMOTE_PROVIDER_TIMEOUT_SECONDS,
            &temp.path().join("config.quotaBarWin.json"),
            &env_vars,
            &HashMap::new(),
            &[],
            None,
        );

        assert_eq!(providers[0].status, "ok");
        assert_eq!(providers[0].windows[0].label, "[REDACTED]");
    }

    #[test]
    fn cache_pairing_allows_execution_input_changes_and_rejects_runtime_drift() {
        let temp = tempfile::tempdir().expect("temp dir");
        let provider_dir = temp.path().join("provider");
        std::fs::create_dir_all(&provider_dir).expect("create provider dir");
        let manifest = serde_json::json!({
            "schemaVersion": 1,
            "id": "pairing-check",
            "displayName": "Pairing Check",
            "runtime": "builtin-js",
            "entry": "provider.js",
            "requiredEnvVars": [],
            "output": "provider-snapshot-v1"
        })
        .to_string();
        let source = r#"
            function main(qb) {
              return { windows: [{ id: "w", label: "ok", remainingPercent: 50, confidence: "exact" }] };
            }
        "#;

        // Publish the cache the way install does: an immutable generation plus
        // a pointer carrying the fingerprint of the installed config entry.
        let prepared = crate::provider_cache_generation::prepare_generation(
            &provider_dir,
            &[
                ("provider.json", manifest.as_bytes()),
                ("provider.js", source.as_bytes()),
            ],
        )
        .expect("prepare generation");
        let installed_fingerprint = crate::remote_provider::provider_cache_fingerprint_parts(
            "pairing-check",
            "builtin-js",
            None,
            Some("sha256:installed"),
            Some("1.0.0"),
        );
        crate::provider_cache_generation::activate_generation_with_fingerprint(
            &provider_dir,
            &prepared,
            Some(&installed_fingerprint),
        )
        .expect("activate generation");

        let run = |runtime: &str, env: &HashMap<String, String>, timeout: u64| {
            run_remote_provider(
                "pairing-check",
                "Pairing Check",
                Some(&provider_dir),
                runtime,
                None,
                Some("sha256:installed"),
                Some("1.0.0"),
                None,
                timeout,
                &temp.path().join("config.quotaBarWin.json"),
                env,
                &HashMap::new(),
                &[],
                None,
            )
        };

        // Acceptance 1 + 2: an adopt-style binding change (literal -> managed
        // placeholder) and a timeout edit are per-run execution inputs, not
        // cache identity; the installed generation stays runnable.
        crate::managed_secret_store::ManagedSecretStore::new(
            temp.path(),
            crate::config::SecretStorageMode::Plaintext,
        )
        .write("pairing-check", "API_KEY", "adopted-secret")
        .expect("write managed secret");
        let adopted_env = HashMap::from([(
            "API_KEY".to_string(),
            "${secret:providers/pairing-check/API_KEY}".to_string(),
        )]);
        let providers = run("builtin-js", &adopted_env, 77);
        assert_eq!(providers[0].status, "ok", "{:?}", providers[0]);

        // Acceptance 3: a config entry whose runtime no longer matches the
        // published generation must be rejected instead of executed.
        let drifted = run("node", &HashMap::new(), 30);
        assert_eq!(drifted[0].status, "error");
        assert!(drifted[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("out of date"));
    }

    // -----------------------------------------------------------------
    // Process-tree teardown and bounded pipes (§10).
    // -----------------------------------------------------------------

    /// Waits until the heartbeat file stops growing (three identical samples)
    /// or `timeout` elapses. `Ok(false)` when it never beat at all.
    fn wait_for_heartbeat_to_stop(path: &Path, timeout: Duration) -> Result<bool, ()> {
        let size = || std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        let mut last = size();
        if last == 0 {
            return Err(());
        }
        let deadline = Instant::now() + timeout;
        let mut stable = 0;
        while stable < 3 {
            if Instant::now() >= deadline {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(150));
            let now = size();
            if now == last {
                stable += 1;
            } else {
                stable = 0;
                last = now;
            }
        }
        Ok(true)
    }

    #[cfg(windows)]
    fn wait_until_process_exits(pid: u32, timeout: Duration) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let deadline = Instant::now() + timeout;
        loop {
            // SAFETY: plain Win32 queries on a pid; the handle is closed again.
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if handle.is_null() {
                return true;
            }
            let mut exit_code: u32 = 0;
            let queried = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
            unsafe { CloseHandle(handle) };
            if queried == 0 || exit_code != STILL_ACTIVE as u32 {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[cfg(not(windows))]
    fn wait_until_process_exits(_pid: u32, _timeout: Duration) -> bool {
        true
    }

    #[test]
    fn timeout_kills_the_whole_process_tree_and_returns() {
        let temp = tempfile::tempdir().expect("temp dir");
        let pid_path = temp.path().join("grandchild.pid");
        let heartbeat_path = temp.path().join("heartbeat.txt");
        // The parent spawns a grandchild that inherits stdout/stderr and
        // beats every 50 ms, waits for its first beat, then idles forever.
        let script = format!(
            r#"
            const {{ spawn }} = require("node:child_process");
            const fs = require("node:fs");
            const heartbeat = process.env.QBWIN_HEARTBEAT;
            const sleeper = new Int32Array(new SharedArrayBuffer(4));
            const grandchild = spawn(process.execPath, ["-e",
              "const fs = require('node:fs'); const beat = () => {{ try {{ fs.appendFileSync(process.env.QBWIN_HEARTBEAT, 'x'); }} catch {{}} }}; beat(); setInterval(beat, 50);"
            ], {{ stdio: "inherit" }});
            fs.writeFileSync(process.env.QBWIN_GRANDCHILD_PID, String(grandchild.pid));
            const deadline = Date.now() + 20000;
            while (Date.now() < deadline && !(fs.existsSync(heartbeat) && fs.statSync(heartbeat).size > 0)) {{ Atomics.wait(sleeper, 0, 0, 10); }}
            setInterval(() => {{}}, 1000);
            "#
        );
        let mut command = node_command(&script);
        // Generous enough that node boots and spawns the grandchild even on a
        // loaded CI agent; the kill-on-close job is what is under test, not
        // the timeout precision.
        command.timeout_ms = 5000;
        command.env.insert(
            "QBWIN_GRANDCHILD_PID".to_string(),
            pid_path.display().to_string(),
        );
        command.env.insert(
            "QBWIN_HEARTBEAT".to_string(),
            heartbeat_path.display().to_string(),
        );

        let started = Instant::now();
        let providers = run_remote_command(
            "tree-timeout",
            "Tree Timeout",
            &command,
            &RemoteOutputSpec::ProviderSnapshotV1,
            &HashMap::new(),
            &[],
            None,
        );
        let elapsed = started.elapsed();

        assert_eq!(providers[0].status, "error");
        assert_eq!(
            providers[0].error.as_deref(),
            Some("Remote provider timed out")
        );
        let diagnostics = providers[0].diagnostics.as_ref().expect("diagnostics");
        assert_eq!(diagnostics.timed_out, Some(true));
        assert!(
            elapsed >= Duration::from_millis(5000),
            "the timeout is honoured: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(15),
            "the run returns right after the timeout even though a grandchild holds the pipes: {elapsed:?}"
        );

        let Some(grandchild_pid) = std::fs::read_to_string(&pid_path)
            .ok()
            .and_then(|raw| raw.trim().parse::<u32>().ok())
        else {
            // Extreme load: the parent was torn down before node could spawn
            // the grandchild. The timeout behaviour above still holds.
            eprintln!("grandchild was never spawned before the timeout");
            return;
        };
        // If the tree was alive when the timeout fired, its heartbeat must
        // stop growing afterwards. (Under extreme load the host may tear the
        // tree down before node's grandchild ever beat; then only the
        // process check below applies.)
        match wait_for_heartbeat_to_stop(&heartbeat_path, Duration::from_secs(5)) {
            Ok(true) => {}
            Ok(false) => panic!(
                "the grandchild kept beating after the timeout: {} bytes",
                std::fs::metadata(&heartbeat_path)
                    .map(|meta| meta.len())
                    .unwrap_or(0)
            ),
            Err(()) => eprintln!("grandchild never produced a heartbeat before the kill"),
        }
        assert!(
            wait_until_process_exits(grandchild_pid, Duration::from_secs(5)),
            "grandchild {grandchild_pid} is still running"
        );
    }

    #[test]
    fn a_grandchild_holding_the_pipes_does_not_block_a_finished_parent() {
        // Before the kill-on-close job this hung forever: the parent exits 0
        // but the grandchild keeps the pipes open, so the readers never saw
        // EOF. Now the rest of the tree is torn down when the parent exits
        // and the parsed result is returned promptly. (Node keeps a parent
        // alive while a spawned child handle is refed, hence the explicit
        // exit once stdout has flushed.)
        let script = r#"const { spawn } = require("node:child_process"); spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "inherit" }); process.stdout.write(JSON.stringify({windows:[{id:"weekly",label:"Weekly",remainingPercent:50,confidence:"exact"}]}), () => process.exit(0));"#;
        let mut command = node_command(script);
        command.timeout_ms = 5000;

        let started = Instant::now();
        let providers = run_remote_command(
            "straggler",
            "Straggler",
            &command,
            &RemoteOutputSpec::ProviderSnapshotV1,
            &HashMap::new(),
            &[],
            None,
        );
        let elapsed = started.elapsed();

        assert_eq!(providers[0].status, "ok", "{:?}", providers[0].error);
        assert_eq!(providers[0].windows[0].remaining_percent, Some(50.0));
        assert_eq!(
            providers[0].diagnostics.as_ref().and_then(|d| d.timed_out),
            Some(false),
            "a clean parent exit is not a timeout"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "the run must not wait for the grandchild (it must return before the 5 s timeout): {elapsed:?}"
        );
    }

    #[test]
    fn oversized_stdout_fails_without_hanging() {
        let script = r#"process.stdout.write("x".repeat(20 * 1024 * 1024)); console.log(JSON.stringify({windows:[]}));"#;
        let mut command = node_command(script);
        command.timeout_ms = 10_000;

        let started = Instant::now();
        let providers = run_remote_command(
            "oversized",
            "Oversized",
            &command,
            &RemoteOutputSpec::ProviderSnapshotV1,
            &HashMap::new(),
            &[],
            None,
        );
        let elapsed = started.elapsed();

        assert_eq!(providers[0].status, "error");
        assert_eq!(providers[0].windows.len(), 0);
        assert_eq!(providers[0].error.as_deref(), Some(STDOUT_EXCEEDED_MESSAGE));
        let diagnostics = providers[0].diagnostics.as_ref().expect("diagnostics");
        assert_eq!(diagnostics.timed_out, Some(false));
        assert!(
            !crate::provider_execution::should_retry_provider_result(&providers),
            "an oversized stdout is classified non-retryable like a parse failure"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "the run ends as soon as the cap is hit: {elapsed:?}"
        );
    }

    #[test]
    fn oversized_stderr_is_capped_and_the_run_still_completes() {
        // ~2.4 MiB of short stderr lines: past the 1 MiB read cap the pipe is
        // released (the script tolerates the broken pipe), the captured
        // diagnostics stay bounded and the valid stdout still parses.
        let script = r#"
        process.stderr.on("error", () => {});
        process.stderr.write("noisy stderr line\n".repeat(120000));
        setTimeout(() => { console.log(JSON.stringify({windows:[{id:"weekly",label:"Weekly",remainingPercent:50,confidence:"exact"}]})); }, 300);
        "#;
        let mut command = node_command(script);
        command.timeout_ms = 10_000;

        let started = Instant::now();
        let providers = run_remote_command(
            "loud-stderr",
            "Loud Stderr",
            &command,
            &RemoteOutputSpec::ProviderSnapshotV1,
            &HashMap::new(),
            &[],
            None,
        );
        let elapsed = started.elapsed();

        assert_eq!(providers[0].status, "ok", "{:?}", providers[0].error);
        assert_eq!(providers[0].windows.len(), 1);
        let captured = providers[0]
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.stderr.as_deref())
            .unwrap_or("");
        assert!(
            captured.len() <= MAX_CAPTURED_STDERR_BYTES,
            "{} bytes captured",
            captured.len()
        );
        assert!(
            captured.contains("noisy stderr line"),
            "the stderr tail is kept: {captured:?}"
        );
        assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    }

    #[test]
    fn read_child_stdout_caps_at_the_limit_on_a_character_boundary() {
        /// Endless UTF-8 stream: one ASCII byte, then `é` pairs. The odd
        /// prefix shifts the pairs so the byte cap lands inside a character.
        struct ShiftedUtf8Stream {
            offset: usize,
        }
        impl Read for ShiftedUtf8Stream {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                for slot in buf.iter_mut() {
                    *slot = if self.offset == 0 {
                        b'x'
                    } else if (self.offset - 1) % 2 == 0 {
                        0xC3
                    } else {
                        0xA9
                    };
                    self.offset += 1;
                }
                Ok(buf.len())
            }
        }

        let (output, truncated) =
            read_child_stdout(ShiftedUtf8Stream { offset: 0 }).expect("read stdout");
        assert!(truncated, "the stream never ends, so the cap must hit");
        assert_eq!(output.len(), MAX_CAPTURED_STDOUT_BYTES - 1);
        assert!(output.starts_with('x'));
        assert!(output.chars().skip(1).all(|character| character == 'é'));

        let (small, truncated) = read_child_stdout(&b"{\"windows\":[]}"[..]).expect("read stdout");
        assert_eq!(small, "{\"windows\":[]}");
        assert!(!truncated);

        let error = read_child_stdout(&[0xC3, 0x28][..]).expect_err("invalid UTF-8");
        assert_eq!(error, "stream did not contain valid UTF-8");
    }
}
