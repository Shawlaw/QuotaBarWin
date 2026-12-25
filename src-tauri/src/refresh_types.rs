//! RefreshViewV1 envelope and context/session identity for the concurrent
//! refresh pipeline (`docs/refresh-pipeline.md` §1 and §8).
//!
//! The wire shape is frozen by `fixtures/expected/refresh-view/*.json`: the
//! tests below parse every fixture and pin the emitted field names.
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

use rand::RngExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::quota::AppSnapshot;

pub const REFRESH_VIEW_SCHEMA_VERSION: u8 = 1;

/// Process-wide budget of actual Provider executions. An internal constant,
/// never a user setting (§4).
pub const MAX_CONCURRENT_PROVIDER_RUNS: usize = 8;

/// Authoritative view published by the store. The frontend only accepts a view
/// whose session and context match and whose revision is strictly greater.
///
/// `snapshot` follows the contract's `AppSnapshot | null`: the key is always
/// present and serializes as `null` until a group has been accepted. Fields
/// marked `?` in the contract are omitted while unset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshView {
    pub schema_version: u8,
    pub session_id: String,
    pub context_id: String,
    pub revision: u64,
    pub snapshot: Option<AppSnapshot>,
    pub instances: Vec<RefreshInstance>,
    pub rounds: Vec<RefreshRound>,
    pub config_presentation_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshInstance {
    pub instance_id: String,
    pub generation: u64,
    pub phase: InstancePhase,
    /// Opaque id of the latest flight; kept after the flight finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flight_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TerminalOutcome>,
    pub stale: bool,
    pub row_ids: Vec<String>,
    /// Redacted reason of the latest failed attempt when the instance has no
    /// row that carries it (worker panic/spawn failure, unattributable
    /// output). Never contains secrets or raw stderr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InstancePhase {
    Idle,
    Queued,
    Running,
}

/// The single terminal state of a task (§4). Each task reaches exactly one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalOutcome {
    Accepted,
    Failed,
    Superseded,
    Disabled,
    Canceled,
    #[serde(rename = "internal-error")]
    InternalError,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshRound {
    pub refresh_id: u64,
    pub scope: RefreshScope,
    /// Present only for `scope: "provider"` rounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    pub total: usize,
    pub terminal: usize,
    pub accepted: usize,
    pub failed: usize,
    pub superseded: usize,
    pub canceled: usize,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RefreshScope {
    All,
    Provider,
}

/// The in-memory isolation key of a config file (ContextKey, §1): the
/// canonicalized parent directory plus the file name, lowercased with `\`
/// separators on Windows. Different config directories never share state.
///
/// Windows `canonicalize` yields verbatim (`\\?\`) paths; the prefix is dropped
/// so the key is identical whether or not the parent directory existed when it
/// was computed. The parent is canonicalized through its deepest *existing*
/// ancestor: a directory that does not exist yet (fresh profile, new portable
/// folder) and one that exists by now must agree even when the un-canonicalized
/// spelling differs from the canonical form — for example a Temp/AppData path
/// that carries an 8.3 short name (`C:\Users\runner~1\…`) which `canonicalize`
/// expands to the long name. The result is non-secret but still never leaves
/// the backend (the frontend receives `context_id` instead).
pub fn context_key(config_path: &Path) -> String {
    let parent = config_path.parent().unwrap_or_else(|| Path::new("."));
    let mut key_path = canonicalize_through_existing_ancestor(parent);
    if let Some(file_name) = config_path.file_name() {
        key_path.push(file_name);
    }
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut key = key_path.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        if let Some(rest) = key.strip_prefix(r"\\?\UNC\") {
            key = format!(r"\\{rest}");
        } else if let Some(rest) = key.strip_prefix(r"\\?\") {
            key = rest.to_string();
        }
        key = key.replace('/', "\\").to_lowercase();
    }
    key
}

/// Canonical form of `path` when it exists; otherwise the canonical form of
/// its deepest existing ancestor followed by the not-yet-existing components
/// in their given spelling (which cannot carry a generated short name, since
/// those are only minted when the directory is created).
fn canonicalize_through_existing_ancestor(path: &Path) -> PathBuf {
    let mut pending: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        match current.canonicalize() {
            Ok(mut canonical) => {
                for component in pending.iter().rev() {
                    canonical.push(component);
                }
                return canonical;
            }
            Err(_) => match (current.file_name(), current.parent()) {
                (Some(name), Some(parent)) => {
                    pending.push(name.to_os_string());
                    current = parent.to_path_buf();
                }
                // A drive/root that cannot be canonicalized: keep the input.
                _ => return path.to_path_buf(),
            },
        }
    }
}

/// The non-secret, irreversible frontend identifier of a context: the first
/// 16 hex characters of `sha256(ContextKey)`.
pub fn context_id(context_key: &str) -> String {
    hex::encode(Sha256::digest(context_key.as_bytes()))[..16].to_string()
}

/// The per-process session identifier: 32 lowercase hex characters (non-secret)
/// generated once per process. The frontend uses it to detect backend restarts.
pub fn session_id() -> &'static str {
    static SESSION_ID: OnceLock<String> = OnceLock::new();
    SESSION_ID.get_or_init(|| {
        let mut bytes = [0_u8; 16];
        rand::rng().fill(&mut bytes);
        hex::encode(bytes)
    })
}

impl RefreshView {
    /// Same backend process and same config context.
    pub fn same_identity(&self, other: &RefreshView) -> bool {
        self.session_id == other.session_id && self.context_id == other.context_id
    }

    /// True only when both views belong to the same session and context and
    /// this revision is strictly greater. Views from another session are never
    /// "newer": they can only be adopted through an authoritative read.
    pub fn is_newer_than(&self, other: &RefreshView) -> bool {
        self.same_identity(other) && self.revision > other.revision
    }

    /// Phase of one instance; `Idle` for ids the view does not list.
    pub fn instance_phase(&self, instance_id: &str) -> InstancePhase {
        self.instances
            .iter()
            .find(|instance| instance.instance_id == instance_id)
            .map(|instance| instance.phase)
            .unwrap_or(InstancePhase::Idle)
    }

    /// Terminal outcome of the latest flight of one instance, if any.
    pub fn instance_outcome(&self, instance_id: &str) -> Option<TerminalOutcome> {
        self.instances
            .iter()
            .find(|instance| instance.instance_id == instance_id)
            .and_then(|instance| instance.outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::ProviderDiagnostics;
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

    fn parse_fixture(raw: &str) -> (RefreshView, Value) {
        let view: RefreshView =
            serde_json::from_str(raw).unwrap_or_else(|error| panic!("fixture must parse: {error}"));
        let value: Value = serde_json::from_str(raw).expect("fixture is valid JSON");
        (view, value)
    }

    /// Drops `null` members and compares every number as `f64`. The embedded
    /// `AppSnapshot` is the legacy `quota` type, which emits explicit `null`
    /// for absent optionals and `80.0` for whole-number percentages, while the
    /// fixtures omit absent keys and write integers.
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

    fn view(session: &str, context: &str, revision: u64) -> RefreshView {
        RefreshView {
            schema_version: REFRESH_VIEW_SCHEMA_VERSION,
            session_id: session.to_string(),
            context_id: context.to_string(),
            revision,
            snapshot: None,
            instances: Vec::new(),
            rounds: Vec::new(),
            config_presentation_revision: 1,
        }
    }

    fn instance(id: &str) -> RefreshInstance {
        RefreshInstance {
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
        }
    }

    fn round(refresh_id: u64) -> RefreshRound {
        RefreshRound {
            refresh_id,
            scope: RefreshScope::All,
            target_id: None,
            total: 0,
            terminal: 0,
            accepted: 0,
            failed: 0,
            superseded: 0,
            canceled: 0,
            started_at: "2026-11-30T10:00:01.000Z".to_string(),
            finished_at: None,
        }
    }

    #[test]
    fn every_fixture_parses_into_refresh_view() {
        for (name, raw) in FIXTURES {
            let (parsed, _) = parse_fixture(raw);
            assert_eq!(parsed.schema_version, REFRESH_VIEW_SCHEMA_VERSION, "{name}");
            assert!(parsed.snapshot.is_some(), "{name}");
            assert_eq!(parsed.instances.len(), 4, "{name}");
            assert!(!parsed.rounds.is_empty(), "{name}");
        }
    }

    #[test]
    fn fixtures_round_trip_envelope_instances_and_rounds_exactly() {
        for (name, raw) in FIXTURES {
            let (parsed, fixture) = parse_fixture(raw);
            let emitted = serde_json::to_value(&parsed).expect("serialize view");
            for key in [
                "schemaVersion",
                "sessionId",
                "contextId",
                "revision",
                "configPresentationRevision",
                "instances",
                "rounds",
            ] {
                assert_eq!(emitted[key], fixture[key], "{name}: {key}");
            }
            assert!(
                emitted.get("snapshot").is_some(),
                "{name}: snapshot key present"
            );
            assert_eq!(
                emitted["snapshot"].is_null(),
                fixture["snapshot"].is_null(),
                "{name}"
            );
            assert_eq!(
                key_set(&emitted),
                key_set(&fixture),
                "{name}: top-level key set"
            );
        }
    }

    fn key_set(value: &Value) -> BTreeSet<&str> {
        value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect()
    }

    #[test]
    fn fixtures_snapshot_round_trips_every_present_field() {
        for (name, raw) in FIXTURES {
            let (parsed, fixture) = parse_fixture(raw);
            let legacy: AppSnapshot =
                serde_json::from_value(fixture["snapshot"].clone()).expect("legacy AppSnapshot");
            assert_eq!(parsed.snapshot.as_ref(), Some(&legacy), "{name}");

            let emitted = serde_json::to_value(&parsed).expect("serialize view");
            assert_eq!(
                normalize(emitted["snapshot"].clone()),
                normalize(fixture["snapshot"].clone()),
                "{name}: every non-null field keeps its name and value"
            );
        }
    }

    #[test]
    fn fixtures_carry_their_scenarios() {
        let (pending, _) = parse_fixture(FIXTURES[0].1);
        let (c_first, _) = parse_fixture(FIXTURES[1].1);
        let (failed_stale, _) = parse_fixture(FIXTURES[2].1);
        let (stale_revision, _) = parse_fixture(FIXTURES[3].1);
        let (generation_change, _) = parse_fixture(FIXTURES[4].1);

        assert_eq!(pending.revision, 1);
        assert!(
            pending
                .instances
                .iter()
                .all(|instance| instance.phase == InstancePhase::Running
                    && instance.outcome.is_none())
        );

        // C and D accepted while A and B still run; refreshedAt unchanged.
        assert_eq!(c_first.revision, 3);
        assert_eq!(c_first.rounds[0].terminal, 2);
        assert_eq!(c_first.rounds[0].accepted, 2);
        assert_eq!(
            c_first
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.refreshed_at.as_str()),
            pending
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.refreshed_at.as_str())
        );

        // B failed with cache: stale, original updatedAt, error + diagnostics.
        let snapshot = failed_stale.snapshot.as_ref().expect("snapshot");
        assert_eq!(snapshot.refreshed_at, "2026-11-30T10:00:04.000Z");
        let b = snapshot
            .providers
            .iter()
            .find(|provider| provider.id == "fixture-b")
            .expect("fixture-b");
        assert_eq!(b.status, "stale");
        assert_eq!(b.updated_at.as_deref(), Some("2026-11-30T09:50:00.000Z"));
        assert_eq!(
            b.error.as_deref(),
            Some("Remote provider timed out after 30 seconds")
        );
        let diagnostics: &ProviderDiagnostics = b.diagnostics.as_ref().expect("diagnostics");
        assert_eq!(diagnostics.timed_out, Some(true));
        assert_eq!(diagnostics.exit_code, None);
        assert_eq!(diagnostics.stderr, None);
        assert_eq!(
            diagnostics.command_path.as_deref(),
            Some(r"C:\\fake\\node.exe")
        );
        let b_instance = failed_stale
            .instances
            .iter()
            .find(|instance| instance.instance_id == "fixture-b")
            .expect("fixture-b instance");
        assert_eq!(b_instance.outcome, Some(TerminalOutcome::Failed));
        assert!(b_instance.stale);
        assert_eq!(
            failed_stale.rounds[0].finished_at.as_deref(),
            Some("2026-11-30T10:00:04.000Z")
        );

        // Revision 2 after revision 3 must be rejected.
        assert!(!stale_revision.is_newer_than(&c_first));
        assert!(c_first.is_newer_than(&stale_revision));

        // Generation change: A's rows dropped and re-queued on a provider round.
        assert_eq!(generation_change.config_presentation_revision, 2);
        let a = generation_change
            .instances
            .iter()
            .find(|instance| instance.instance_id == "fixture-a")
            .expect("fixture-a instance");
        assert_eq!(a.generation, 2);
        assert_eq!(a.phase, InstancePhase::Queued);
        assert_eq!(a.outcome, Some(TerminalOutcome::Superseded));
        assert!(a.row_ids.is_empty() && a.flight_id.is_none() && a.last_success_at.is_none());
        let snapshot = generation_change.snapshot.as_ref().expect("snapshot");
        assert!(snapshot
            .providers
            .iter()
            .all(|provider| provider.id != "fixture-a"));
        assert_eq!(snapshot.providers[0].name, "Fixture B renamed");
        assert_eq!(
            generation_change.rounds[1],
            RefreshRound {
                refresh_id: 105,
                scope: RefreshScope::Provider,
                target_id: Some("fixture-a".to_string()),
                total: 1,
                terminal: 0,
                accepted: 0,
                failed: 0,
                superseded: 0,
                canceled: 0,
                started_at: "2026-11-30T10:00:05.000Z".to_string(),
                finished_at: None,
            }
        );
    }

    #[test]
    fn snapshot_none_serializes_as_null_and_round_trips() {
        let empty = view("session-a", "context-a", 0);
        let emitted = serde_json::to_value(&empty).expect("serialize");
        assert_eq!(
            emitted.get("snapshot"),
            Some(&Value::Null),
            "always present, null when unset"
        );
        assert!(emitted["instances"].is_array() && emitted["rounds"].is_array());
        let back: RefreshView = serde_json::from_value(emitted).expect("deserialize");
        assert_eq!(back, empty);
    }

    #[test]
    fn optional_instance_and_round_fields_are_omitted_while_unset() {
        let minimal = instance("fixture-a");
        let emitted = serde_json::to_value(&minimal).expect("serialize");
        assert_eq!(
            emitted,
            json!({ "instanceId": "fixture-a", "generation": 1, "phase": "idle", "stale": false, "rowIds": [] })
        );

        let full = RefreshInstance {
            flight_id: Some(11),
            last_attempt_at: Some("2026-11-30T10:00:01.700Z".to_string()),
            last_success_at: Some("2026-11-30T10:00:01.700Z".to_string()),
            outcome: Some(TerminalOutcome::Accepted),
            stale: true,
            row_ids: vec!["fixture-a".to_string()],
            ..instance("fixture-a")
        };
        assert_eq!(
            serde_json::to_value(&full).expect("serialize"),
            json!({
                "instanceId": "fixture-a",
                "generation": 1,
                "phase": "idle",
                "flightId": 11,
                "lastAttemptAt": "2026-11-30T10:00:01.700Z",
                "lastSuccessAt": "2026-11-30T10:00:01.700Z",
                "outcome": "accepted",
                "stale": true,
                "rowIds": ["fixture-a"],
            })
        );

        let all_round = round(100);
        assert_eq!(
            serde_json::to_value(&all_round).expect("serialize"),
            json!({
                "refreshId": 100,
                "scope": "all",
                "total": 0,
                "terminal": 0,
                "accepted": 0,
                "failed": 0,
                "superseded": 0,
                "canceled": 0,
                "startedAt": "2026-11-30T10:00:01.000Z",
            })
        );
        let provider_round = RefreshRound {
            scope: RefreshScope::Provider,
            target_id: Some("fixture-a".to_string()),
            finished_at: Some("2026-11-30T10:00:04.000Z".to_string()),
            ..round(105)
        };
        let emitted = serde_json::to_value(&provider_round).expect("serialize");
        assert_eq!(emitted["scope"], json!("provider"));
        assert_eq!(emitted["targetId"], json!("fixture-a"));
        assert_eq!(emitted["finishedAt"], json!("2026-11-30T10:00:04.000Z"));
        assert_eq!(
            serde_json::from_value::<RefreshRound>(emitted).expect("round"),
            provider_round
        );
    }

    #[test]
    fn wire_names_are_frozen() {
        let names: Vec<Value> = [
            InstancePhase::Idle,
            InstancePhase::Queued,
            InstancePhase::Running,
        ]
        .iter()
        .map(|phase| serde_json::to_value(phase).expect("phase"))
        .collect();
        assert_eq!(
            names,
            vec![json!("idle"), json!("queued"), json!("running")]
        );

        let names: Vec<Value> = [
            TerminalOutcome::Accepted,
            TerminalOutcome::Failed,
            TerminalOutcome::Superseded,
            TerminalOutcome::Disabled,
            TerminalOutcome::Canceled,
            TerminalOutcome::InternalError,
        ]
        .iter()
        .map(|outcome| serde_json::to_value(outcome).expect("outcome"))
        .collect();
        assert_eq!(
            names,
            vec![
                json!("accepted"),
                json!("failed"),
                json!("superseded"),
                json!("disabled"),
                json!("canceled"),
                json!("internal-error"),
            ]
        );

        assert_eq!(
            serde_json::to_value(RefreshScope::All).expect("scope"),
            json!("all")
        );
        assert_eq!(
            serde_json::to_value(RefreshScope::Provider).expect("scope"),
            json!("provider")
        );

        for (raw, expected) in [
            (r#""internal-error""#, TerminalOutcome::InternalError),
            (r#""canceled""#, TerminalOutcome::Canceled),
        ] {
            assert_eq!(
                serde_json::from_str::<TerminalOutcome>(raw).expect("outcome"),
                expected
            );
        }
        assert!(serde_json::from_str::<TerminalOutcome>(r#""internalError""#).is_err());
        assert!(serde_json::from_str::<TerminalOutcome>(r#""cancelled""#).is_err());
    }

    #[test]
    fn legacy_snapshot_keeps_its_null_keys_inside_the_view() {
        // Characterizes the one intentional difference from the fixtures: the
        // embedded snapshot is the legacy `quota::AppSnapshot`, which always
        // emits its optional keys (as `null`) rather than omitting them. The
        // RefreshView never reshapes it, so the payload matches what
        // `get_cached_snapshot` already returns.
        let (_, fixture) = parse_fixture(FIXTURES[0].1);
        let (parsed, _) = parse_fixture(FIXTURES[0].1);
        let emitted = serde_json::to_value(&parsed).expect("serialize view");
        let window = &emitted["snapshot"]["providers"][0]["windows"][0];
        assert_eq!(
            window
                .as_object()
                .expect("window")
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            [
                "confidence",
                "id",
                "label",
                "limit",
                "remainingPercent",
                "resetAt",
                "resetText",
                "unit",
                "used",
                "usedPercent",
            ]
            .into_iter()
            .collect::<BTreeSet<_>>()
        );
        let provider = &emitted["snapshot"]["providers"][0];
        for key in ["error", "diagnostics", "metadata"] {
            assert_eq!(provider[key], Value::Null, "legacy key {key}");
            assert!(fixture["snapshot"]["providers"][0].get(key).is_none());
        }
        assert_eq!(window["usedPercent"], json!(80.0));
        assert_eq!(
            fixture["snapshot"]["providers"][0]["windows"][0]["usedPercent"],
            json!(80)
        );
    }

    #[test]
    fn frozen_constants_match_the_architecture_contract() {
        assert_eq!(REFRESH_VIEW_SCHEMA_VERSION, 1);
        assert_eq!(
            MAX_CONCURRENT_PROVIDER_RUNS, 8,
            "process-wide budget (§4), not a user setting"
        );
    }

    #[test]
    fn context_key_is_case_insensitive_and_stable_on_windows() {
        let temp = tempfile::tempdir().expect("temp dir");
        let base = temp.path();
        let path = base.join("Config.quotaBarWin.json");

        let key = context_key(&path);
        assert_eq!(key, context_key(&path), "stable across calls");
        let expected_file_name = if cfg!(windows) {
            "config.quotabarwin.json"
        } else {
            "Config.quotaBarWin.json"
        };
        assert!(key.ends_with(expected_file_name), "{key}");

        // The file name is never canonicalized (it may not exist yet), so only
        // the case fold makes different spellings agree.
        let upper = base.join("CONFIG.QUOTABARWIN.JSON");
        let dotted = base.join(".").join("Config.quotaBarWin.json");
        if cfg!(windows) {
            assert_eq!(key, context_key(&upper));
            assert_eq!(key, context_key(&dotted));
            assert_eq!(key, key.to_lowercase(), "lowercased");
            assert!(!key.contains('/'), "backslash separators: {key}");
            assert!(!key.contains(r#"\\?"#), "no verbatim prefix: {key}");

            // Different casing of the existing parent resolves to the same
            // canonical directory.
            let recased_parent =
                Path::new(&base.to_string_lossy().to_uppercase()).join("Config.quotaBarWin.json");
            assert_eq!(key, context_key(&recased_parent));

            // The key does not depend on whether the parent existed at the time.
            let missing = base.join("missing").join("config.quotaBarWin.json");
            let before = context_key(&missing);
            std::fs::create_dir_all(base.join("missing")).expect("create dir");
            assert_eq!(before, context_key(&missing));
        } else {
            assert_eq!(key, context_key(&dotted));
            assert_ne!(key, context_key(&upper), "case-sensitive file systems");
        }

        // Contexts never mix: a different directory or file is a different key.
        assert_ne!(key, context_key(&base.join("other.json")));
        assert_ne!(
            key,
            context_key(&base.join("sub").join("Config.quotaBarWin.json"))
        );
    }

    #[test]
    fn context_key_is_stable_for_missing_directories_under_a_recased_base() {
        let temp = tempfile::tempdir().expect("temp dir");
        let base = temp.path();
        // Two not-yet-existing levels under a differently spelled (recased)
        // existing base: the key must not change once they are created.
        let recased_base = PathBuf::from(base.to_string_lossy().to_uppercase());
        let missing = recased_base
            .join("Fresh")
            .join("profile")
            .join("config.quotaBarWin.json");
        let before = context_key(&missing);
        std::fs::create_dir_all(missing.parent().expect("parent")).expect("create dirs");
        assert_eq!(before, context_key(&missing));
        assert_eq!(
            context_key(&missing),
            context_key(
                &base
                    .join("fresh")
                    .join("PROFILE")
                    .join("config.quotaBarWin.json")
            ),
            "spelling of the existing and the fresh components does not matter"
        );
        assert!(before.contains("fresh"), "{before}");
    }

    /// Reproduces the GitHub-runner failure: a Temp path spelled with an 8.3
    /// short name (`runner~1`) canonicalizes to the long name (`runneradmin`),
    /// so a key computed before the directory existed used to differ from the
    /// one computed afterwards. On volumes without short names the short
    /// spelling equals the long one and the test passes trivially.
    #[cfg(windows)]
    #[test]
    fn context_key_ignores_short_name_spelling_of_missing_directories() {
        fn short_path(path: &Path) -> Option<PathBuf> {
            use std::os::windows::process::CommandExt;
            // `cmd` parses quotes itself; raw args bypass Rust's MSVC-style
            // escaping, which cmd would otherwise see as literal backslashes.
            let output = std::process::Command::new("cmd")
                .raw_arg("/C")
                .raw_arg(format!("for %I in (\"{}\") do @echo %~sI", path.display()))
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            (!text.is_empty()).then(|| PathBuf::from(text))
        }

        let temp = tempfile::tempdir().expect("temp dir");
        let long_dir = temp.path().join("long-directory-name");
        std::fs::create_dir_all(&long_dir).expect("create long dir");
        let Some(short_dir) = short_path(&long_dir) else {
            return;
        };
        let missing = short_dir.join("missing").join("config.quotaBarWin.json");
        let before = context_key(&missing);
        std::fs::create_dir_all(missing.parent().expect("parent")).expect("create missing dir");
        assert_eq!(
            before,
            context_key(&missing),
            "the key must not depend on whether the directory existed"
        );
        assert_eq!(
            context_key(&missing),
            context_key(&long_dir.join("missing").join("config.quotaBarWin.json")),
            "short and long spellings of the same directory agree"
        );
    }

    #[test]
    fn context_id_is_the_first_16_hex_chars_of_sha256() {
        // FIPS 180-2 vector: sha256("abc") starts with ba7816bf8f01cfea.
        assert_eq!(context_id("abc"), "ba7816bf8f01cfea");
        let id = context_id(r"\\?\c:\users\fixture\config.quotabarwin.json");
        assert_eq!(id.len(), 16);
        assert!(id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
        assert_eq!(id, id.to_lowercase());
        assert_eq!(context_id("abc"), context_id("abc"), "deterministic");
        assert_ne!(context_id("abc"), context_id("abd"));
        assert_ne!(
            context_id("ABC"),
            context_id("abc"),
            "key is hashed verbatim"
        );
    }

    #[test]
    fn session_id_is_32_lowercase_hex_and_stable() {
        let first = session_id();
        assert_eq!(first.len(), 32);
        assert!(
            first
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "{first}"
        );
        assert_eq!(first, session_id());
        assert!(
            std::ptr::eq(first.as_ptr(), session_id().as_ptr()),
            "computed once"
        );
    }

    #[test]
    fn is_newer_than_requires_same_identity_and_strictly_greater_revision() {
        let current = view("session-a", "context-a", 3);
        assert!(view("session-a", "context-a", 4).is_newer_than(&current));
        assert!(
            !view("session-a", "context-a", 3).is_newer_than(&current),
            "same revision is idempotent"
        );
        assert!(!view("session-a", "context-a", 2).is_newer_than(&current));
        assert!(
            !view("session-b", "context-a", 99).is_newer_than(&current),
            "other session"
        );
        assert!(
            !view("session-a", "context-b", 99).is_newer_than(&current),
            "other context"
        );

        assert!(current.same_identity(&view("session-a", "context-a", 9)));
        assert!(!current.same_identity(&view("session-b", "context-a", 3)));
        assert!(!current.same_identity(&view("session-a", "context-b", 3)));

        // Revision is the only discriminator; payload size and timestamps are not.
        let mut richer = view("session-a", "context-a", 2);
        richer.instances = vec![instance("fixture-a")];
        richer.rounds = vec![round(100)];
        assert!(!richer.is_newer_than(&current));
        assert_eq!(
            serde_json::to_value(view("s", "c", 1)).expect("serialize")["revision"],
            json!(1)
        );
    }
}
