//! T10a — legacy CLI / on-disk cache contract goldens.
//!
//! Pins the `quotabarwin-cli` stdout, exit codes and on-disk artefacts of the
//! v1.10.0 refresh coordinator to the v1.9.1 baseline captured in
//! `fixtures/expected/legacy`. That directory's `README.md` and
//! `generate.ps1` are the authoritative scenario list, fixture layout and
//! normalization rules; this file reproduces them in Rust so the contract can
//! be checked by `cargo test` instead of by regenerating and diffing.
//!
//! Every assertion is against a committed golden. Each test rebuilds, in its
//! own temp directory, exactly the state `generate.ps1` reaches before its
//! scenario (the phase order is preserved inside the test), spawns the CLI
//! with the README's exact arguments and compares the normalized stdout with
//! the golden byte for byte. stdout must be exactly one LF-terminated line:
//! the coordinator must never print there. Nothing talks to the network or to
//! the real `%APPDATA%` config (every call that reaches the config passes
//! `--config`; the argument-error scenarios never touch a config file).

use std::{
    fs,
    io::Read,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;

const GOLDEN_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../fixtures/expected/legacy");
const CONFIG_FILE_NAME: &str = "config.quotaBarWin.json";
const SNAPSHOT_FILE_NAME: &str = "last_snapshot.quotaBarWin.json";
const EVENTS_FILE_NAME: &str = "events.quotaBarWin.json";
const LOG_FILE_NAME: &str = "quotabarwin.log";

/// `generate.ps1` started every CLI call with `CreateNoWindow = $true`.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Watchdog for one CLI call (the per-Provider timeout is 30 s).
const WATCHDOG: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Goldens
// ---------------------------------------------------------------------------

fn golden_path(name: &str) -> PathBuf {
    Path::new(GOLDEN_DIR).join(name)
}

fn golden_bytes(name: &str) -> Vec<u8> {
    fs::read(golden_path(name)).unwrap_or_else(|error| panic!("read golden {name}: {error}"))
}

fn golden_text(name: &str) -> String {
    String::from_utf8(golden_bytes(name)).unwrap_or_else(|_| panic!("golden {name} is not UTF-8"))
}

/// Sibling `*.meta.json` of a CLI golden (`cli-get-refresh.json` →
/// `cli-get-refresh.meta.json`, `cli-help.txt` → `cli-help.meta.json`).
fn meta_name(golden: &str) -> String {
    let stem = golden
        .strip_suffix(".json")
        .or_else(|| golden.strip_suffix(".txt"))
        .unwrap_or_else(|| panic!("{golden} is not a CLI golden"));
    format!("{stem}.meta.json")
}

/// `{"exitCode": N, "stderrEmpty": true}`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CliMeta {
    exit_code: i32,
    stderr_empty: bool,
}

fn cli_meta(golden: &str) -> CliMeta {
    serde_json::from_str(&golden_text(&meta_name(golden)))
        .unwrap_or_else(|error| panic!("parse {}: {error}", meta_name(golden)))
}

/// One provider row of a compact `get` golden (`{"id":…,"windows":[…]}`).
fn provider_row(json: &str, id: &str) -> String {
    let start = json
        .find(&format!("{{\"id\":\"{id}\""))
        .unwrap_or_else(|| panic!("{id} row in {json}"));
    let end = start
        + json[start..]
            .find("]}")
            .unwrap_or_else(|| panic!("end of the {id} row"))
        + 1;
    json[start..end].to_string()
}

/// The golden with `golden-broken` in its `stale` shape taken from
/// `cli-get-refresh-stale.json` (M24: a cached error row exists, so the
/// failed rerun is reported `stale`, never `error` — README "Contract
/// details"). Built from committed goldens only.
fn with_stale_broken(base_golden: &str) -> String {
    let base = golden_text(base_golden);
    base.replace(
        &provider_row(&base, "golden-broken"),
        &provider_row(&golden_text("cli-get-refresh-stale.json"), "golden-broken"),
    )
}

/// `cache-after-refresh.json` as the v1.9.1 binary left it on disk: the
/// non-deterministic values get realistic stand-ins (any RFC 3339 stamp, run
/// duration, node path and en-US OS message would do; they are normalized
/// away again on comparison).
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

// ---------------------------------------------------------------------------
// Fake Providers and the temp layout of generate.ps1
// ---------------------------------------------------------------------------

const HEALTHY_MANIFEST: &str = "https://example.com/provider.json";
const HEALTHY_SOURCE: &str = "https://example.com/provider.cjs";
const MISSING_MANIFEST: &str = "missing-test-manifest/provider.json";
const MISSING_SOURCE: &str = "missing-test-manifest/provider.cjs";

/// Same fake `node` Providers as `generate.ps1` (`quota.rs` test helpers
/// `remote_provider` / `broken_remote_provider`).
#[derive(Clone, Copy)]
struct FakeProvider {
    id: &'static str,
    name: &'static str,
    used_percent: Option<i32>,
    version: Option<&'static str>,
    with_cache: bool,
    manifest_url: &'static str,
    source_url: &'static str,
    /// Overrides the generated `provider.cjs` (only `golden-nopct`).
    source: Option<&'static str>,
}

const OK_A: FakeProvider = FakeProvider {
    id: "golden-ok-a",
    name: "Golden A",
    used_percent: Some(28),
    version: Some("1.0.0"),
    with_cache: true,
    manifest_url: HEALTHY_MANIFEST,
    source_url: HEALTHY_SOURCE,
    source: None,
};
const OK_B: FakeProvider = FakeProvider {
    id: "golden-ok-b",
    name: "Golden B",
    used_percent: Some(64),
    version: Some("1.0.0"),
    with_cache: true,
    manifest_url: HEALTHY_MANIFEST,
    source_url: HEALTHY_SOURCE,
    source: None,
};
const BROKEN: FakeProvider = FakeProvider {
    id: "golden-broken",
    name: "Golden Broken",
    used_percent: None,
    version: None,
    with_cache: false,
    manifest_url: MISSING_MANIFEST,
    source_url: MISSING_SOURCE,
    source: None,
};
const NO_PCT: FakeProvider = FakeProvider {
    id: "golden-nopct",
    name: "Golden NoPct",
    used_percent: None,
    version: Some("1.0.0"),
    with_cache: true,
    manifest_url: HEALTHY_MANIFEST,
    source_url: HEALTHY_SOURCE,
    source: Some(
        r#"console.log(JSON.stringify({id:"golden-nopct",name:"Golden NoPct",status:"ok",updatedAt:null,windows:[{id:"weekly",label:"Weekly"}]}));"#,
    ),
};

/// Config order of the canonical scenarios.
const FAKE_PROVIDERS: [FakeProvider; 3] = [OK_A, OK_B, BROKEN];

/// Phase 6: `golden-ok-b` pointed at the locally failing manifest.
fn broken_ok_b() -> FakeProvider {
    FakeProvider {
        manifest_url: MISSING_MANIFEST,
        source_url: MISSING_SOURCE,
        ..OK_B
    }
}

/// `<config-dir>\providers/remote/<id>` by string concatenation on purpose:
/// `PathBuf::join("providers/remote")` keeps the forward slash, so the
/// persisted `providerDir` and the CLI output use mixed separators.
fn provider_dir(cfg_dir: &str, id: &str) -> String {
    format!("{cfg_dir}\\providers/remote/{id}")
}

/// `serde_json::json!({...}).to_string()`: compact, key order as written.
fn provider_manifest_text(p: &FakeProvider) -> String {
    format!(
        "{{\"schemaVersion\":1,\"id\":\"{}\",\"displayName\":\"{}\",\"version\":\"1.0.0\",\"runtime\":\"node\",\"entry\":\"provider.cjs\",\"requiredEnvVars\":[],\"output\":\"provider-snapshot-v1\"}}",
        p.id, p.name
    )
}

fn provider_source_text(p: &FakeProvider) -> String {
    if let Some(source) = p.source {
        return source.to_string();
    }
    // PowerShell interpolated the integer `usedPercent` without a decimal point.
    format!(
        "console.log(JSON.stringify({{id:\"{}\",name:\"{}\",status:\"ok\",updatedAt:null,windows:[{{id:\"weekly\",label:\"Weekly\",usedPercent:{},confidence:\"exact\"}}]}}));",
        p.id,
        p.name,
        p.used_percent.expect("used_percent for the generated source")
    )
}

/// Exactly the on-disk bytes `Write-ProviderCache` wrote (UTF-8, no BOM, no
/// trailing newline): the flat legacy layout `provider.json` + `provider.cjs`.
fn write_provider_cache(cfg_dir: &str, p: &FakeProvider) {
    let dir = provider_dir(cfg_dir, p.id);
    fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("create {dir}: {error}"));
    fs::write(
        Path::new(&dir).join("provider.json"),
        provider_manifest_text(p),
    )
    .expect("write provider manifest");
    fs::write(
        Path::new(&dir).join("provider.cjs"),
        provider_source_text(p),
    )
    .expect("write provider source");
}

/// `Format-ProviderJson`: field order and indentation mirror
/// `serde_json::to_string_pretty` of `ProviderConfig::Remote`.
fn format_provider_json(p: &FakeProvider, cfg_dir: &str) -> String {
    let provider_dir_json = if p.with_cache {
        format!("\"{}\"", provider_dir(cfg_dir, p.id).replace('\\', "\\\\"))
    } else {
        "null".to_string()
    };
    let version_json = p
        .version
        .map(|version| format!("\"{version}\""))
        .unwrap_or_else(|| "null".to_string());
    vec![
        "    {".to_string(),
        "      \"kind\": \"remote\",".to_string(),
        format!("      \"id\": \"{}\",", p.id),
        format!("      \"name\": \"{}\",", p.name),
        "      \"enabled\": true,".to_string(),
        format!("      \"version\": {version_json},"),
        format!("      \"manifestUrl\": \"{}\",", p.manifest_url),
        format!("      \"sourceUrl\": \"{}\",", p.source_url),
        format!("      \"providerDir\": {provider_dir_json},"),
        "      \"runtime\": \"node\",".to_string(),
        "      \"resolvedRuntime\": null,".to_string(),
        "      \"proxyUrl\": null,".to_string(),
        "      \"autoUpdate\": false,".to_string(),
        "      \"updateIntervalSeconds\": 3600,".to_string(),
        "      \"timeoutSeconds\": 30,".to_string(),
        "      \"trustedChecksum\": null,".to_string(),
        "      \"installedAt\": null,".to_string(),
        "      \"updatedAt\": null,".to_string(),
        "      \"lastCheckedAt\": null,".to_string(),
        "      \"windowLabelOverrides\": {},".to_string(),
        "      \"visibleWindowIds\": [],".to_string(),
        "      \"showInTray\": true,".to_string(),
        "      \"notificationsEnabled\": true,".to_string(),
        "      \"showInScreenshot\": true,".to_string(),
        "      \"envVars\": {},".to_string(),
        "      \"setupState\": \"ready\"".to_string(),
        "    }".to_string(),
    ]
    .join("\n")
}

/// `New-FakeConfigText`: the head of the default config up to and including
/// `"providers": [`, one `Format-ProviderJson` per provider joined with `,\n`,
/// then `\n  ]\n}` and no trailing newline. The head is taken from the
/// committed `config-schema29-fake.json`, which is byte-identical to what
/// `save_config_to_path` emits (pinned by `config_splice_…` below).
fn fake_config_text(cfg_dir: &str, providers: &[FakeProvider]) -> String {
    let canonical = golden_text("config-schema29-fake.json");
    let marker = "  \"providers\": [\n";
    let (head, _) = canonical
        .split_once(marker)
        .expect("providers marker in config-schema29-fake.json");
    let providers_text = providers
        .iter()
        .map(|provider| format_provider_json(provider, cfg_dir))
        .collect::<Vec<_>>()
        .join(",\n");
    format!("{head}{marker}{providers_text}\n  ]\n}}")
}

/// Same lookup as `remote_provider::find_executable_in_path("node")`, so R4
/// replaces exactly the path the CLI reports (`runtime.resolved`,
/// `commandPath`).
fn resolve_node_exe() -> String {
    let path_var = std::env::var_os("PATH").expect("PATH");
    for dir in std::env::split_paths(&path_var) {
        for extension in ["", ".exe", ".cmd", ".bat"] {
            let candidate = dir.join(format!("node{extension}"));
            if candidate.is_file() {
                return candidate.display().to_string();
            }
        }
    }
    panic!("node was not found on PATH; the fake Providers need it");
}

// ---------------------------------------------------------------------------
// Normalization (README "Normalization rules", ported literally)
// ---------------------------------------------------------------------------

const TIMESTAMP_TOKEN: &str = "<TS>";
const DURATION_TOKEN: &str = "\"<DURATION_MS>\"";
const OS_ERROR_TOKEN: &str = "<OS_ERROR_MESSAGE>";
const APP_VERSION_TOKEN: &str = "<APP_VERSION>";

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

/// End of the match of `\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})`
/// starting at `start` (leftmost-first; the optional fraction is greedy, so
/// it is tried before the plain form).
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
                out.push_str(TIMESTAMP_TOKEN);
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
            out.push_str(DURATION_TOKEN);
            copied_up_to = digits_end;
            search_from = digits_end;
            continue;
        }
        search_from = start + 1;
    }
    out.push_str(&text[copied_up_to..]);
    out
}

/// Literal, case-insensitive (`RegexOptions.IgnoreCase`) replacement of
/// `needle` by `replacement`, like `[regex]::Replace` of an escaped literal.
fn replace_ignore_case(text: &str, needle: &str, replacement: &str) -> String {
    assert!(!needle.is_empty(), "an empty needle would match everywhere");
    let bytes = text.as_bytes();
    let needle_bytes = needle.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        let candidate = bytes.get(index..index + needle_bytes.len());
        if candidate.is_some_and(|candidate| candidate.eq_ignore_ascii_case(needle_bytes)) {
            out.push_str(replacement);
            index += needle_bytes.len();
            continue;
        }
        let ch = text[index..].chars().next().expect("char boundary");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// R3-R5: the path in three forms, in this order, because the JSON-escaped
/// form is the longest: every `\` doubled (JSON string), as-is, then every
/// `\` replaced by `/`. Each form is matched case-insensitively.
fn replace_path_forms(text: &str, path: &str, token: &str) -> String {
    let forms = [
        path.replace('\\', "\\\\"),
        path.to_string(),
        path.replace('\\', "/"),
    ];
    forms.iter().fold(text.to_string(), |text, form| {
        replace_ignore_case(&text, form, token)
    })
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
/// returns `(start of the code group, end of the whole match)`. The `.*?`
/// expands lazily and never crosses a line feed.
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
            out.push_str(OS_ERROR_TOKEN);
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
            out.push_str(APP_VERSION_TOKEN);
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

/// The README's rules in order: R1, R2, R3 (`<CONFIG_DIR>`), R4 (`<NODE_EXE>`),
/// R5 (`<EXE>`), R6, R7.
fn normalize(text: &str, cfg_dir: &str, node_exe: &str, exe: &str) -> String {
    let text = replace_timestamps(text);
    let text = replace_duration_ms(&text);
    let text = replace_path_forms(&text, cfg_dir, "<CONFIG_DIR>");
    let text = replace_path_forms(&text, node_exe, "<NODE_EXE>");
    let text = replace_path_forms(&text, exe, "<EXE>");
    let text = replace_os_error_messages(&text);
    replace_app_version(&text)
}

// ---------------------------------------------------------------------------
// Fixture: generate.ps1's temp layout (<root>\cfg is <CONFIG_DIR>, <root>\cwd the cwd)
// ---------------------------------------------------------------------------

struct Fixture {
    root: tempfile::TempDir,
    /// Exact text passed to the CLI as the directory of `--config`; R3 matches it.
    cfg_dir: String,
    work_dir: PathBuf,
    exe: String,
    node_exe: String,
}

struct Capture {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit: i32,
}

fn read_to_end(reader: &mut impl Read) -> Vec<u8> {
    let mut buffer = Vec::new();
    reader.read_to_end(&mut buffer).expect("read child output");
    buffer
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let cfg_dir = root.path().join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        let work_dir = root.path().join("cwd");
        fs::create_dir_all(&work_dir).expect("create work dir");
        Self {
            root,
            cfg_dir: cfg_dir.display().to_string(),
            work_dir,
            exe: env!("CARGO_BIN_EXE_quotabarwin-cli").to_string(),
            node_exe: resolve_node_exe(),
        }
    }

    fn config_path(&self) -> String {
        format!("{}\\{CONFIG_FILE_NAME}", self.cfg_dir)
    }

    fn file_in_cfg_dir(&self, name: &str) -> PathBuf {
        Path::new(&self.cfg_dir).join(name)
    }

    fn snapshot_cache_path(&self) -> PathBuf {
        self.file_in_cfg_dir(SNAPSHOT_FILE_NAME)
    }

    /// Writes the spliced config for `providers` and a cache for every
    /// Provider that has one (phase 1, phase 5 and phase 6 start here).
    fn install(&self, providers: &[FakeProvider]) {
        self.write_config(providers);
        for provider in providers.iter().filter(|provider| provider.with_cache) {
            write_provider_cache(&self.cfg_dir, provider);
        }
    }

    /// Returns the bytes written, so tests can prove the CLI never rewrote it.
    fn write_config(&self, providers: &[FakeProvider]) -> Vec<u8> {
        let text = fake_config_text(&self.cfg_dir, providers);
        fs::write(self.file_in_cfg_dir(CONFIG_FILE_NAME), &text).expect("write config");
        text.into_bytes()
    }

    /// Removes a provider cache dir only when it really is `<CONFIG_DIR>\providers/remote/<id>`.
    fn remove_provider_cache(&self, id: &str) {
        let dir = provider_dir(&self.cfg_dir, id);
        let path = Path::new(&dir);
        assert!(
            dir.starts_with(&self.cfg_dir) && path.starts_with(&self.cfg_dir),
            "refusing to remove unexpected path {dir}"
        );
        if path.is_dir() {
            fs::remove_dir_all(path).unwrap_or_else(|error| panic!("remove {dir}: {error}"));
        }
    }

    fn normalize(&self, text: &str) -> String {
        normalize(text, &self.cfg_dir, &self.node_exe, &self.exe)
    }

    /// Spawns the CLI with `CREATE_NO_WINDOW`, cwd `<root>\cwd`, a 60 s
    /// watchdog, and the exact scenario arguments.
    fn run(&self, args: &[&str]) -> Capture {
        let mut command = Command::new(&self.exe);
        command
            .args(args)
            .current_dir(&self.work_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW);
        let mut child = command
            .spawn()
            .unwrap_or_else(|error| panic!("spawn {}: {error}", self.exe));
        let mut stdout_pipe = child.stdout.take().expect("piped stdout");
        let mut stderr_pipe = child.stderr.take().expect("piped stderr");
        let stdout_reader = thread::spawn(move || read_to_end(&mut stdout_pipe));
        let stderr_reader = thread::spawn(move || read_to_end(&mut stderr_pipe));
        let deadline = Instant::now() + WATCHDOG;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(20));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("CLI watchdog: {args:?} did not exit within {WATCHDOG:?}");
                }
                Err(error) => panic!("wait for CLI {args:?}: {error}"),
            }
        };
        Capture {
            stdout: stdout_reader.join().expect("stdout reader thread"),
            stderr: stderr_reader.join().expect("stderr reader thread"),
            exit: status.code().unwrap_or(-1),
        }
    }
}

// ---------------------------------------------------------------------------
// Scenario assertions
// ---------------------------------------------------------------------------

/// stdout is exactly one line: a single terminating LF and no other LF or CR
/// (no debug output leaked into stdout).
fn assert_single_line(name: &str, stdout: &[u8]) {
    assert!(
        stdout.ends_with(b"\n"),
        "{name}: stdout must end with LF, got {stdout:?}"
    );
    let line = &stdout[..stdout.len() - 1];
    assert!(
        !line.contains(&b'\n') && !line.contains(&b'\r'),
        "{name}: stdout must be exactly one line, got {stdout:?}"
    );
}

/// Runs one README scenario and asserts it against `expected` (the committed
/// golden, possibly spliced from other goldens): exit code and empty-stderr
/// flag from the `.meta.json`, stdout exactly one line, and the normalized
/// stdout equal to `expected` (which itself must be a fixed point of the
/// normalizer).
fn assert_scenario_expected(fx: &Fixture, golden: &str, expected: &str, args: &[&str]) -> Capture {
    let meta = cli_meta(golden);
    let capture = fx.run(args);
    assert_eq!(
        capture.exit, meta.exit_code,
        "{golden}: exit code for {args:?}"
    );
    assert_eq!(
        capture.stderr.is_empty(),
        meta.stderr_empty,
        "{golden}: stderr = {:?}",
        String::from_utf8_lossy(&capture.stderr)
    );
    assert_single_line(golden, &capture.stdout);
    assert_eq!(
        fx.normalize(expected),
        expected,
        "{golden}: the normalizer must leave the golden unchanged"
    );
    let actual = fx.normalize(&String::from_utf8_lossy(&capture.stdout));
    assert_eq!(
        actual, expected,
        "{golden}: normalized stdout differs for {args:?}"
    );
    capture
}

fn assert_scenario(fx: &Fixture, golden: &str, args: &[&str]) -> Capture {
    assert_scenario_expected(fx, golden, &golden_text(golden), args)
}

/// Phase 1 up to and including the first full refresh: the canonical three
/// fake Providers, the cached read without a snapshot, then the refresh.
fn phase1_full_refresh(fx: &Fixture) {
    fx.install(&FAKE_PROVIDERS);
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-get-cached-no-cache.json",
        &["get", "--config", &cfg, "--cached"],
    );
    assert_scenario(&fx, "cli-get-refresh.json", &["get", "--config", &cfg]);
}

fn refreshed() -> Fixture {
    let fx = Fixture::new();
    phase1_full_refresh(&fx);
    fx
}

/// Phase 5 on top of phase 1: `golden-nopct` is spliced in and refreshed once.
fn phase5_nopct_refreshed(fx: &Fixture) {
    let mut providers = FAKE_PROVIDERS.to_vec();
    providers.push(NO_PCT);
    fx.write_config(&providers);
    write_provider_cache(&fx.cfg_dir, &NO_PCT);
    let cfg = fx.config_path();
    assert_scenario(
        fx,
        "cli-get-nopct-refresh.json",
        &[
            "get",
            "--config",
            &cfg,
            "--provider",
            "golden-nopct",
            "--refresh",
        ],
    );
}

/// Phase 6 on top of phase 1: `golden-ok-b` is pointed at the locally failing
/// manifest, its cache is deleted and a full refresh runs.
fn phase6_stale_refresh(fx: &Fixture) {
    fx.write_config(&[OK_A, broken_ok_b(), BROKEN]);
    fx.remove_provider_cache("golden-ok-b");
    let cfg = fx.config_path();
    assert_scenario(fx, "cli-get-refresh-stale.json", &["get", "--config", &cfg]);
}

fn read_text(path: &Path) -> String {
    String::from_utf8(
        fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display())),
    )
    .expect("UTF-8 file")
}

// ---------------------------------------------------------------------------
// CLI scenarios, in README order
// ---------------------------------------------------------------------------

#[test]
fn cli_get_cached_no_cache() {
    let fx = Fixture::new();
    let cfg = fx.config_path();
    // Step 1 (empty config dir): every read goes through load_or_create_config,
    // so --cached writes the default schema-29 config, then fails with exit 20.
    let before_providers = assert_scenario(
        &fx,
        "cli-get-cached-no-cache.json",
        &["get", "--config", &cfg, "--cached"],
    );
    assert_eq!(
        fs::read(fx.file_in_cfg_dir(CONFIG_FILE_NAME)).expect("default config"),
        golden_bytes("config-default-schema29.json"),
        "the default config the CLI writes"
    );
    assert!(
        !fx.snapshot_cache_path().exists(),
        "--cached must not write the snapshot cache"
    );
    assert!(
        !fx.file_in_cfg_dir(LOG_FILE_NAME).exists(),
        "--cached must not write the log"
    );
    assert!(!fx.file_in_cfg_dir(EVENTS_FILE_NAME).exists());
    // Step 2 (Providers configured, still no snapshot): identical output.
    fx.install(&FAKE_PROVIDERS);
    let after_providers = assert_scenario(
        &fx,
        "cli-get-cached-no-cache.json",
        &["get", "--config", &cfg, "--cached"],
    );
    assert_eq!(after_providers.stdout, before_providers.stdout);
    assert!(!fx.snapshot_cache_path().exists());
}

#[test]
fn cli_get_refresh() {
    let fx = Fixture::new();
    fx.install(&FAKE_PROVIDERS);
    let config_before = fs::read(fx.file_in_cfg_dir(CONFIG_FILE_NAME)).expect("config");
    let cfg = fx.config_path();
    assert_scenario(&fx, "cli-get-refresh.json", &["get", "--config", &cfg]);
    // On-disk artefacts of the first full refresh.
    let cache = read_text(&fx.snapshot_cache_path());
    assert_eq!(
        fx.normalize(&cache),
        golden_text("cache-after-refresh.json"),
        "last_snapshot.quotaBarWin.json after the first refresh"
    );
    assert_eq!(
        fs::read(fx.file_in_cfg_dir(CONFIG_FILE_NAME)).expect("config"),
        config_before,
        "the refresh must not rewrite the config"
    );
    let events_golden: serde_json::Value =
        serde_json::from_str(&golden_text("events-after-refresh.json")).expect("events golden");
    assert_eq!(
        fx.file_in_cfg_dir(EVENTS_FILE_NAME).exists(),
        events_golden["exists"].as_bool().expect("exists flag"),
        "events.quotaBarWin.json after a first refresh"
    );
    assert!(
        fx.file_in_cfg_dir(LOG_FILE_NAME).is_file(),
        "quotabarwin.log is written"
    );
}

#[test]
fn cli_get_cached_after_refresh() {
    let fx = refreshed();
    let cache_before = fs::read(fx.snapshot_cache_path()).expect("snapshot cache");
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-get-cached-after-refresh.json",
        &["get", "--config", &cfg, "--cached"],
    );
    assert_eq!(
        fs::read(fx.snapshot_cache_path()).expect("snapshot cache"),
        cache_before,
        "--cached must not rewrite the snapshot cache"
    );
}

#[test]
fn cli_get_provider_cached() {
    let fx = refreshed();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-get-provider-cached.json",
        &[
            "get",
            "--config",
            &cfg,
            "--provider",
            "golden-ok-a",
            "--cached",
        ],
    );
}

#[test]
fn cli_get_provider_missing() {
    let fx = refreshed();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-get-provider-missing.json",
        &[
            "get",
            "--config",
            &cfg,
            "--provider",
            "does-not-exist",
            "--cached",
        ],
    );
}

#[test]
fn cli_check_ready() {
    let fx = refreshed();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-check-ready.json",
        &[
            "check",
            "--config",
            &cfg,
            "--provider",
            "golden-ok-a",
            "--window",
            "weekly",
            "--min-remaining-percent",
            "50",
            "--cached",
        ],
    );
}

#[test]
fn cli_check_low() {
    let fx = refreshed();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-check-low.json",
        &[
            "check",
            "--config",
            &cfg,
            "--provider",
            "golden-ok-b",
            "--window",
            "weekly",
            "--min-remaining-percent",
            "50",
            "--cached",
        ],
    );
}

#[test]
fn cli_check_unknown() {
    // Not 11: the window lookup runs before the decision and the Provider has no windows.
    let fx = refreshed();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-check-unknown.json",
        &[
            "check",
            "--config",
            &cfg,
            "--provider",
            "golden-broken",
            "--window",
            "weekly",
            "--min-remaining-percent",
            "50",
            "--cached",
        ],
    );
}

#[test]
fn cli_check_invalid_threshold() {
    // Fails during parsing: no config access at all.
    let fx = Fixture::new();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-check-invalid-threshold.json",
        &[
            "check",
            "--config",
            &cfg,
            "--min-remaining-percent",
            "200",
            "--cached",
        ],
    );
    assert!(
        !fx.file_in_cfg_dir(CONFIG_FILE_NAME).exists(),
        "an argument error must not touch the config"
    );
}

#[test]
fn cli_get_usage() {
    let fx = Fixture::new();
    assert_scenario(&fx, "cli-get-usage.json", &["get", "--bogus-flag"]);
}

#[test]
fn cli_version() {
    let fx = Fixture::new();
    let capture = fx.run(&["--version"]);
    let meta = cli_meta("cli-version.txt");
    assert_eq!(capture.exit, meta.exit_code);
    assert!(capture.stderr.is_empty() == meta.stderr_empty);
    assert_single_line("cli-version.txt", &capture.stdout);
    let version_part = |text: &str| {
        text.trim_end()
            .strip_prefix("QuotaBarWin CLI ")
            .expect("version line")
            .to_string()
    };
    let line = version_part(&String::from_utf8_lossy(&capture.stdout));
    let golden_line = version_part(&golden_text("cli-version.txt"));
    // `QuotaBarWin CLI <semver>` or `QuotaBarWin CLI <semver>(<build hash>)`:
    // the build's git short hash is deliberately not compared.
    let (version, hash) = match line.split_once('(') {
        Some((version, hash)) => (
            version,
            Some(hash.strip_suffix(')').expect("closing paren")),
        ),
        None => (line.as_str(), None),
    };
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    if let Some(hash) = hash {
        assert!(
            hash.len() >= 7 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "build hash {hash:?}"
        );
    }
    // The committed golden carries the same version, only its build hash differs.
    assert!(
        golden_line == version || golden_line.starts_with(&format!("{version}(")),
        "golden {golden_line:?} vs {line:?}"
    );
}

#[test]
fn cli_help() {
    let fx = Fixture::new();
    let capture = fx.run(&["--help"]);
    let meta = cli_meta("cli-help.txt");
    assert_eq!(capture.exit, meta.exit_code);
    assert!(capture.stderr.is_empty() == meta.stderr_empty);
    assert_eq!(
        capture.stdout,
        golden_bytes("cli-help.txt"),
        "verbatim help text"
    );
}

#[test]
fn cli_get_provider_refresh() {
    // Phase 2: single-provider refresh path after the healthy full refresh.
    let fx = refreshed();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-get-provider-refresh.json",
        &[
            "get",
            "--config",
            &cfg,
            "--provider",
            "golden-ok-a",
            "--refresh",
        ],
    );
}

#[test]
fn cli_get_provider_missing_refresh() {
    let fx = refreshed();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-get-provider-missing-refresh.json",
        &[
            "get",
            "--config",
            &cfg,
            "--provider",
            "does-not-exist",
            "--refresh",
        ],
    );
}

#[test]
fn cli_validate_manifest_ok() {
    // Phase 3: manifest + source files, no config involved.
    let fx = Fixture::new();
    fx.install(&FAKE_PROVIDERS);
    let dir = provider_dir(&fx.cfg_dir, "golden-ok-a");
    let manifest = format!("{dir}\\provider.json");
    let source = format!("{dir}\\provider.cjs");
    assert_scenario(
        &fx,
        "cli-validate-manifest-ok.json",
        &["validate", "--manifest", &manifest, "--source", &source],
    );
}

#[test]
fn cli_validate_manifest_bad() {
    let fx = Fixture::new();
    fx.install(&FAKE_PROVIDERS);
    // A manifest whose checksums.source does not match the source file.
    let bad_dir = format!("{}\\validate-fixtures\\bad-checksum", fx.cfg_dir);
    fs::create_dir_all(&bad_dir).expect("create bad-checksum dir");
    fs::write(
        Path::new(&bad_dir).join("provider.json"),
        r#"{"schemaVersion":1,"id":"golden-ok-a","displayName":"Golden A","version":"1.0.0","runtime":"node","entry":"provider.cjs","requiredEnvVars":[],"output":"provider-snapshot-v1","checksums":{"source":"sha256:deadbeef"}}"#,
    )
    .expect("write bad manifest");
    fs::copy(
        Path::new(&provider_dir(&fx.cfg_dir, "golden-ok-a")).join("provider.cjs"),
        Path::new(&bad_dir).join("provider.cjs"),
    )
    .expect("copy source");
    let manifest = format!("{bad_dir}\\provider.json");
    let source = format!("{bad_dir}\\provider.cjs");
    assert_scenario(
        &fx,
        "cli-validate-manifest-bad.json",
        &["validate", "--manifest", &manifest, "--source", &source],
    );
}

#[test]
fn cli_validate_run() {
    let fx = refreshed();
    let cache_before = fs::read(fx.snapshot_cache_path()).expect("snapshot cache");
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-validate-run.json",
        &[
            "validate",
            "--provider",
            "golden-ok-a",
            "--run",
            "--config",
            &cfg,
        ],
    );
    // `validate --run` shares the runner but never commits to the store.
    assert_eq!(
        fs::read(fx.snapshot_cache_path()).expect("snapshot cache"),
        cache_before,
        "validate --run must not rewrite the snapshot cache"
    );
}

#[test]
fn cli_validate_provider_missing_cache() {
    let fx = refreshed();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-validate-provider-missing-cache.json",
        &["validate", "--provider", "golden-broken", "--config", &cfg],
    );
}

#[test]
fn cli_get_refresh_and_cached() {
    let fx = Fixture::new();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-get-refresh-and-cached.json",
        &["get", "--refresh", "--cached", "--config", &cfg],
    );
    assert!(
        !fx.file_in_cfg_dir(CONFIG_FILE_NAME).exists(),
        "an argument error must not touch the config"
    );
}

#[test]
fn cli_check_window_missing() {
    // Phase 4: a check window lookup miss.
    let fx = refreshed();
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-check-window-missing.json",
        &[
            "check",
            "--provider",
            "golden-ok-a",
            "--window",
            "nope",
            "--min-remaining-percent",
            "50",
            "--cached",
            "--config",
            &cfg,
        ],
    );
}

#[test]
fn cli_get_nopct_refresh() {
    // Phase 5: the transient fourth Provider, refreshed once on its own.
    let fx = refreshed();
    phase5_nopct_refreshed(&fx);
}

#[test]
fn cli_check_missing_percent() {
    // Phase 5: status ok but no percentages → exit 11.
    let fx = refreshed();
    phase5_nopct_refreshed(&fx);
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-check-missing-percent.json",
        &[
            "check",
            "--provider",
            "golden-nopct",
            "--window",
            "weekly",
            "--min-remaining-percent",
            "50",
            "--cached",
            "--config",
            &cfg,
        ],
    );
}

#[test]
fn cli_get_refresh_stale() {
    // Phase 6: a Provider that fails on a subsequent refresh is `stale`, not `error`.
    let fx = refreshed();
    phase6_stale_refresh(&fx);
}

#[test]
fn cli_check_stale_unknown() {
    // Phase 6: the stale Provider keeps its cached window but cannot be assessed → exit 11.
    let fx = refreshed();
    phase6_stale_refresh(&fx);
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-check-stale-unknown.json",
        &[
            "check",
            "--provider",
            "golden-ok-b",
            "--window",
            "weekly",
            "--min-remaining-percent",
            "50",
            "--cached",
            "--config",
            &cfg,
        ],
    );
}

// ---------------------------------------------------------------------------
// M24: the new binary reads the v1.9.1 config and snapshot cache unchanged
// ---------------------------------------------------------------------------

#[test]
fn m24_upgrade_path_reads_the_v1_9_1_config_and_cache() {
    let fx = Fixture::new();
    // A v1.9.1 installation: the canonical config (byte-identical to
    // config-schema29-fake.json, pinned below), its provider caches and the
    // snapshot cache the v1.9.1 refresh wrote.
    fx.install(&FAKE_PROVIDERS);
    let config_before = fs::read(fx.file_in_cfg_dir(CONFIG_FILE_NAME)).expect("config");
    fs::write(fx.snapshot_cache_path(), v1_9_1_cache_text(&fx.node_exe))
        .expect("write v1.9.1 cache");
    let cfg = fx.config_path();
    assert_scenario(
        &fx,
        "cli-get-cached-after-refresh.json",
        &["get", "--config", &cfg, "--cached"],
    );
    // The refresh yields the cli-get-refresh provider set; golden-broken is
    // merged with its cached (error) row, so it is `stale` like in phase 6.
    assert_scenario_expected(
        &fx,
        "cli-get-refresh.json",
        &with_stale_broken("cli-get-refresh.json"),
        &["get", "--config", &cfg],
    );
    assert_scenario_expected(
        &fx,
        "cli-get-cached-after-refresh.json",
        &with_stale_broken("cli-get-cached-after-refresh.json"),
        &["get", "--config", &cfg, "--cached"],
    );
    assert_eq!(
        fs::read(fx.file_in_cfg_dir(CONFIG_FILE_NAME)).expect("config"),
        config_before,
        "neither read nor refresh may rewrite the v1.9.1 config"
    );
}

// ---------------------------------------------------------------------------
// Fixture and normalizer self-checks
// ---------------------------------------------------------------------------

#[test]
fn fixture_builder_reproduces_the_committed_fake_config() {
    let fx = Fixture::new();
    fx.install(&FAKE_PROVIDERS);
    let expected = golden_text("config-schema29-fake.json")
        .replace("<CONFIG_DIR>", &fx.cfg_dir.replace('\\', "\\\\"));
    assert_eq!(
        read_text(&fx.file_in_cfg_dir(CONFIG_FILE_NAME)),
        expected,
        "the spliced config must be byte-identical to config-schema29-fake.json"
    );
    assert_eq!(
        fs::read(Path::new(&provider_dir(&fx.cfg_dir, "golden-ok-a")).join("provider.cjs"))
            .expect("source"),
        provider_source_text(&OK_A).into_bytes()
    );
}

#[test]
fn config_splice_is_byte_identical_to_what_the_cli_writes() {
    // generate.ps1's verify step: a schema-28 copy of the spliced config is
    // migrated back to 29 by the CLI itself, so the rewritten file is Rust's
    // rendering and must equal the splice.
    let fx = Fixture::new();
    fx.install(&FAKE_PROVIDERS);
    let spliced = fs::read(fx.file_in_cfg_dir(CONFIG_FILE_NAME)).expect("config");
    let verify_dir = fx.root.path().join("verify");
    fs::create_dir_all(&verify_dir).expect("create verify dir");
    let verify_config = verify_dir.join(CONFIG_FILE_NAME);
    let schema_28 = fake_config_text(&fx.cfg_dir, &FAKE_PROVIDERS).replacen(
        "\"schemaVersion\": 29",
        "\"schemaVersion\": 28",
        1,
    );
    fs::write(&verify_config, schema_28).expect("write schema-28 config");
    let verify = verify_config.display().to_string();
    assert_scenario(
        &fx,
        "cli-get-cached-no-cache.json",
        &["get", "--config", &verify, "--cached"],
    );
    assert_eq!(
        fs::read(&verify_config).expect("verify config"),
        spliced,
        "the spliced config must be byte-identical to save_config_to_path output"
    );
}

#[test]
fn normalizer_implements_the_readme_rules() {
    // R1 `\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})`
    for (input, expected) in [
        ("2026-11-30T15:07:53.792Z", "<TS>"),
        ("2026-11-30T15:07:53.611796300+00:00", "<TS>"),
        ("x2026-01-02T03:04:05.5+08:00y", "x<TS>y"),
        ("12026-01-02T03:04:05Z", "1<TS>"),
        ("2026-01-02T03:04:05", "2026-01-02T03:04:05"),
        ("2026-01-02T03:04:05.", "2026-01-02T03:04:05."),
        ("2026-01-02T03:04:05.123", "2026-01-02T03:04:05.123"),
        ("2026-01-02 03:04:05Z", "2026-01-02 03:04:05Z"),
        ("2026-01-02t03:04:05z", "2026-01-02t03:04:05z"),
    ] {
        assert_eq!(replace_timestamps(input), expected, "R1 {input:?}");
    }
    // R2 `("durationMs"\s*:\s*)\d+`
    for (input, expected) in [
        (r#""durationMs": 150"#, r#""durationMs": "<DURATION_MS>""#),
        (r#""durationMs":150,"#, r#""durationMs":"<DURATION_MS>","#),
        // `${1}` keeps the captured whitespace.
        (
            "\"durationMs\" :\n\t7",
            "\"durationMs\" :\n\t\"<DURATION_MS>\"",
        ),
        (r#""durationMs": null"#, r#""durationMs": null"#),
        (r#""durationMs": "x""#, r#""durationMs": "x""#),
        (
            r#""durationMs""durationMs": 1"#,
            r#""durationMs""durationMs": "<DURATION_MS>""#,
        ),
    ] {
        assert_eq!(replace_duration_ms(input), expected, "R2 {input:?}");
    }
    // R3-R5: JSON-escaped form, raw form, forward-slash form, case-insensitive.
    let path = "C:\\Temp\\x\\cfg";
    assert_eq!(
        replace_path_forms(
            "C:\\\\Temp\\\\x\\\\cfg\\\\p | C:\\TEMP\\X\\CFG\\q | C:/Temp/x/cfg/r",
            path,
            "<T>"
        ),
        "<T>\\\\p | <T>\\q | <T>/r"
    );
    // R6 `(IO error: ).*?\s(\(os error \d+\))`
    for (input, expected) in [
        (
            "IO error: 系统找不到指定的路径。 (os error 3)",
            "IO error: <OS_ERROR_MESSAGE> (os error 3)",
        ),
        (
            "IO error: a b (os error 123) x (os error 4)",
            "IO error: <OS_ERROR_MESSAGE> (os error 123) x (os error 4)",
        ),
        ("IO error: no code here", "IO error: no code here"),
        ("IO error: x\ny (os error 3)", "IO error: x\ny (os error 3)"),
        (
            "IO error: x\n(os error 3)",
            "IO error: <OS_ERROR_MESSAGE> (os error 3)",
        ),
        // No whitespace between `IO error: ` and the code → `.*?\s` cannot match.
        ("IO error: (os error 3)", "IO error: (os error 3)"),
        ("IO error: (os error 3x)", "IO error: (os error 3x)"),
    ] {
        assert_eq!(replace_os_error_messages(input), expected, "R6 {input:?}");
    }
    // R7 `("appVersion":")[^"]*(")`
    assert_eq!(
        replace_app_version(
            r#"{"apiVersion":1,"appVersion":"1.9.1(2870669)","snapshotAvailable":true}"#
        ),
        r#"{"apiVersion":1,"appVersion":"<APP_VERSION>","snapshotAvailable":true}"#
    );
    assert_eq!(
        replace_app_version(r#""appVersion": "1""#),
        r#""appVersion": "1""#
    );
}
