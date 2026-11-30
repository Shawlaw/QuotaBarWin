# Legacy baseline goldens (T01)

Baseline contract goldens for the `quotabarwin-cli` stdout/exit codes, the
on-disk snapshot cache, the config file shape and the Local Integration API
bodies, captured from the **legacy** serial refresh pipeline at `fc3bea3`
(identical runtime behaviour to the v1.9.1 release commit `a309a43`). Later
tasks that introduce the concurrent refresh pipeline regenerate this directory
from their build and diff it: any difference is a contract change that must be
explained or reverted.

Everything here comes from fake `node` Providers in a throw-away temp
directory: no network, no real accounts, no secrets, no real config directory.
Every golden is text (UTF-8, LF, no BOM).

## How they were generated

```powershell
cargo build --manifest-path src-tauri/Cargo.toml --bin quotabarwin-cli   # dev profile, baseline commit
pwsh -File fixtures/expected/legacy/generate.ps1 -Exe <target>\debug\quotabarwin-cli.exe -WithApi
```

The committed goldens come from the `fc3bea3` build, which prints
`QuotaBarWin CLI 1.9.1(fc3bea3)` for `--version`. Point `-Exe` at that build to
reproduce the directory byte-for-byte (verified across independent runs), or at
a candidate build and diff to prove the contract is unchanged. Without
`-WithApi` the `api-*.json` files are left untouched (see "Local Integration
API goldens" below for what the switch does).

`generate.ps1` is the authoritative command list. It performs, in order:

1. **Phase 1.** `get --cached` against an empty temp config dir:
   `load_or_create_config` writes the default schema-29 config
   (`config-default-schema29.json`), then `--cached` fails with exit 20. The
   three fake Providers are spliced into that config and the two healthy
   provider caches are written as flat legacy layouts (`provider.json` +
   `provider.cjs`) under `<CONFIG_DIR>\providers/remote/<id>`, exactly like the
   `quota.rs` test helpers `remote_provider` / `broken_remote_provider`. A
   schema-28 copy of the spliced config is migrated back to 29 by the CLI itself
   and must be byte-identical to the splice, which proves
   `config-schema29-fake.json` is exactly what `save_config_to_path` emits.
   Then the first full refresh, the cached reads, the `check` decisions, the
   argument errors, `--version` and `--help`.
2. **Phase 1b (`-WithApi`).** The API harness runs against the healthy
   post-refresh state (below).
3. **Phase 2.** Single-provider refresh (`--provider … --refresh`) and the
   missing-provider refresh.
4. **Phase 3.** `validate`: manifest ok, manifest with a bad
   `checksums.source` (`sha256:deadbeef`), installed provider with `--run`,
   installed provider whose cache dir is missing.
5. **Phase 4.** `--refresh --cached` conflict and a `check` window lookup miss.
6. **Phase 5.** A fourth fake Provider `golden-nopct` is spliced in, refreshed
   once and checked (transient: config and cache dir are restored after it).
7. **Phase 6 (last).** `golden-ok-b` is pointed at a locally failing manifest
   (`missing-test-manifest/provider.json`, so the self-heal never touches the
   network), its cache dir is deleted and a full refresh runs; the failed run is
   merged with the cached row, which keeps its windows but becomes `stale`. The
   healthy cache dir and the canonical config are restored afterwards.

Every CLI call passes `--config` except the ones that fail during argument
parsing. The refresh never rewrites the config, the `%APPDATA%` config is
verified untouched, stderr must be empty in every scenario, and the temp dir is
deleted at the end (`-KeepTemp` keeps the raw captures for inspection).

Fake Providers (config order): `golden-ok-a` "Golden A" (`usedPercent` 28),
`golden-ok-b` "Golden B" (`usedPercent` 64), both with one `weekly` window
(`confidence: "exact"`, `updatedAt: null`); `golden-broken` "Golden Broken" with
no cache dir and manifest URL `missing-test-manifest/provider.json`, which fails
locally with `Network error: unsupported URL or file path` and then
`Failed to load remote provider manifest` (non-retryable, empty windows); and
the transient `golden-nopct` "Golden NoPct" whose only window has no
percentages (`confidence` defaults to `"unknown"`).

## CLI scenarios and exit codes

`<CFG>` = `<CONFIG_DIR>\config.quotaBarWin.json`. Every JSON/TXT golden holds
the exact stdout bytes after normalization; each has a sibling `.meta.json`
with `{"exitCode": N, "stderrEmpty": true}`.

| Golden | Arguments | Exit | Notes |
|---|---|---:|---|
| `cli-get-cached-no-cache.json` | `get --config <CFG> --cached` (before any refresh) | 20 | `error.code = get_failed`, "No cached snapshot is available; retry without --cached". Identical before and after the providers are configured. |
| `cli-get-refresh.json` | `get --config <CFG>` (default `--refresh`) | 0 | `dataSource: "refresh"`; all three providers in config order; `golden-broken` has `status: "error"`, `windows: []`, `updatedAt: <TS>` on this **first** refresh |
| `cli-get-cached-after-refresh.json` | `get --config <CFG> --cached` | 0 | `dataSource: "cache"`; same providers as the refresh output |
| `cli-get-provider-cached.json` | `get --config <CFG> --provider golden-ok-a --cached` | 0 | one provider |
| `cli-get-provider-missing.json` | `get --config <CFG> --provider does-not-exist --cached` | 20 | `get_failed`, "Provider does-not-exist was not found" |
| `cli-get-provider-refresh.json` | `get --config <CFG> --provider golden-ok-a --refresh` | 0 | single-provider refresh path: `dataSource: "refresh"`, one provider; takes the refresh lock and rewrites the snapshot cache |
| `cli-get-provider-missing-refresh.json` | `get --config <CFG> --provider does-not-exist --refresh` | 20 | `get_failed`, "Provider does-not-exist was not found" (fails after taking the lock, before any Provider runs) |
| `cli-check-ready.json` | `check --config <CFG> --provider golden-ok-a --window weekly --min-remaining-percent 50 --cached` | 0 | `decision: "continue"` (remaining 72 >= 50) |
| `cli-check-low.json` | `check --config <CFG> --provider golden-ok-b --window weekly --min-remaining-percent 50 --cached` | 10 | `decision: "defer"` (remaining 36 < 50) |
| `cli-check-unknown.json` | `check --config <CFG> --provider golden-broken --window weekly --min-remaining-percent 50 --cached` | 20 | **not 11**: the window lookup runs before the decision, the provider has no windows, so `check_failed` "Quota window weekly was not found" |
| `cli-check-window-missing.json` | `check --provider golden-ok-a --window nope --min-remaining-percent 50 --cached --config <CFG>` | 20 | `check_failed`, "Quota window nope was not found" |
| `cli-check-stale-unknown.json` | `check --provider golden-ok-b --window weekly --min-remaining-percent 50 --cached --config <CFG>` after phase 6's refresh | 11 | `decision: "unknown"`; the provider is `status: "stale"` but keeps its cached window (64 % used) |
| `cli-check-missing-percent.json` | `check --provider golden-nopct --window weekly --min-remaining-percent 50 --cached --config <CFG>` | 11 | `decision: "unknown"`; `status: "ok"` but `usedPercent`/`remainingPercent` are `null` |
| `cli-get-refresh-stale.json` | `get --config <CFG>` (phase 6 full refresh) | 0 | `golden-ok-b` is `stale` with its cached window; `golden-broken` is now also `stale` (see contract details) |
| `cli-get-nopct-refresh.json` | `get --config <CFG> --provider golden-nopct --refresh` | 0 | one provider whose window has only `id`, `label` and `confidence: "unknown"` |
| `cli-validate-manifest-ok.json` | `validate --manifest <CONFIG_DIR>\providers/remote/golden-ok-a\provider.json --source …\provider.cjs` | 0 | `valid: true`; one warning (no `checksums.source`); `runtime.resolved: "<NODE_EXE>"`; `scriptRun: "notRun"` |
| `cli-validate-manifest-bad.json` | `validate --manifest <CONFIG_DIR>\validate-fixtures\bad-checksum\provider.json --source …\provider.cjs` | 30 | `valid: false`; "Checksum mismatch: expected sha256:deadbeef, got sha256:5e9c…"; `checksum.matches: false` |
| `cli-validate-run.json` | `validate --provider golden-ok-a --run --config <CFG>` | 0 | `valid: true`, `scriptRun: "passed"`, `runtime.configured: "node"` |
| `cli-validate-provider-missing-cache.json` | `validate --provider golden-broken --config <CFG>` | 20 | `validate_failed`; the cache dir is `[REDACTED]` because `emit_error` redacts paths |
| `cli-check-invalid-threshold.json` | `check --config <CFG> --min-remaining-percent 200 --cached` | 64 | `invalid_arguments`, "--min-remaining-percent must be a number from 0 through 100" (fails during parsing; no config access) |
| `cli-get-refresh-and-cached.json` | `get --refresh --cached --config <CFG>` | 64 | `invalid_arguments`, "--refresh and --cached cannot be used together" |
| `cli-get-usage.json` | `get --bogus-flag` | 64 | `invalid_arguments`, "Unknown option: --bogus-flag" |
| `cli-version.txt` | `--version` | 0 | `QuotaBarWin CLI 1.10.0(6ee2b69)` (regenerated for the 1.10.0 version bump; every other golden in this set is v1.9.1 baseline output). Embeds the build's git short hash (`build.rs`, `git rev-parse --short=7 HEAD`), so it changes with every commit and must be regenerated on version bumps; it is deliberately not normalized |
| `cli-help.txt` | `--help` | 0 | verbatim help text (LF, trailing newline) |

Exit codes are documented in `docs/cli.en.md`; they were not changed by this task.

## On-disk goldens

| Golden | Content |
|---|---|
| `cache-after-refresh.json` | `last_snapshot.quotaBarWin.json` after the first refresh, pretty-printed by the CLI; `metadata` is `null`, `error`/`diagnostics` are kept |
| `config-schema29-fake.json` | the config used for every scenario; byte-identical to `save_config_to_path` output |
| `config-default-schema29.json` | default config written by `load_or_create_config`; `providers: []` |
| `events-after-refresh.json` | a record, not a copy: the baseline does **not** write `events.quotaBarWin.json` on a first refresh |

Refresh (`--refresh`, the default) runs all enabled Providers serially under
`<CONFIG_DIR>\.refresh.quotaBarWin.lock` (the 0-byte lock file stays behind) and
writes, beside the config: `last_snapshot.quotaBarWin.json` (pretty-printed),
`quotabarwin.log`, plus any provider cache it successfully heals (none in these
scenarios; `golden-broken` fails to heal).

`--cached` takes no lock and never writes the snapshot cache or the log, but
it **does** create a default schema-29 config file when none exists, because
every read goes through `load_or_create_config` (that is how phase 1 obtains
`config-default-schema29.json`).

## Local Integration API goldens

The server only starts inside the Tauri app, so the bodies were produced by a
throwaway `#[cfg(test)]` harness that drives the **real** `handle_request` over
a loopback listener with an ephemeral port (no `AppHandle` is needed under
`cfg(test)`: `RequestState` carries `test_snapshot` instead of `app`, and
`refresh_response` only flips the in-flight flag). The harness source is kept
as `api-harness.rs.txt` (not compiled by cargo). `generate.ps1 -WithApi`
appends it to `src-tauri/src/local_api.rs`, runs **one `cargo test --lib
api_golden_harness::<case>` process per case** (a fresh process has an empty
in-memory snapshot cache, like a fresh app start), and restores the file
byte-for-byte, also on failure. If a run is interrupted, `git checkout --
src-tauri/src/local_api.rs` restores it.

| Golden | Request | State | Status |
|---|---|---|---:|
| `api-health.json` | `GET /v1/health` | healthy post-refresh config dir | 200 |
| `api-snapshot-200.json` | `GET /v1/snapshot` | same state; the public projection of `cache-after-refresh.json` | 200 |
| `api-refresh-202.json` | `POST /v1/refresh` | same state | 202 |
| `api-404-route.json` | `GET /v1/nope` | same state | 404 |
| `api-health-no-snapshot.json` | `GET /v1/health` | fresh default config, no snapshot file | 200 |
| `api-snapshot-404.json` | `GET /v1/snapshot` | same state | 404 |
| `api-snapshot-503.json` | `GET /v1/snapshot` | config path whose parent is a regular file, so `load_or_create_config` fails | 503 |
| `api-refresh-in-progress.json` | `POST /v1/refresh` | refresh flag already set | 202 |
| `api-401.json` | `GET /v1/snapshot` | listener with a fake token, no `Authorization` header | 401 |

Each `api-*.json` is the exact body bytes after normalization (**no trailing
newline**: the server writes raw `serde_json::to_vec` bytes, unlike the
LF-terminated CLI lines). `api-*.meta.json` records `status`, `method`, `path`
and the deterministic headers (`server`, `contentType`, `cacheControl`).
`api-status-codes.md` is the route → method → status → when table. The harness
also asserts, without goldens, that a wrong token, a missing `Bearer ` prefix
and an unknown route on a token listener all return the same 401 body, that a
correct token returns 200, that `POST /v1/health` is 404 and that
`/v1/health?x=1` routes to health.

Source of truth in `src-tauri/src/local_api.rs` (quoted; `apiVersion` is the
constant `API_VERSION = 1`):

```rust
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
```

`handle_request` checks `is_authorized` first (401 `unauthorized`), strips the
query string, then routes `GET /v1/health` → `health_response`,
`GET /v1/snapshot` → `snapshot_response`, `POST /v1/refresh` →
`refresh_response`, anything else → 404 `not_found`. `snapshot_response`
returns `public_snapshot`, which sets `metadata` and `diagnostics` to `None`
and redacts `error`, or 404/503 `snapshot_unavailable`. Every response goes
through `json_response`, which adds `Content-Type: application/json;
charset=utf-8` and `Cache-Control: no-store`.

## Stdout contract

For every command except `--help` and `--version`, stdout is **exactly one
line**: a compact JSON object (`serde_json::to_string`) terminated by a single
LF, with no trailing spaces and nothing else. The line keeps serde's key order
and number formatting (`28.0`, not `28`). `metadata`, `diagnostics` and Provider
stderr are never emitted on stdout; provider `error` text is not emitted by
`get`/`check`, and command-level error messages pass through `redact_sensitive`
(paths become `[REDACTED]`). A test should compare the normalized stdout string
for equality, including the final LF.

## Normalization rules

Applied to the raw text, in this order, before comparison. All regexes are
shown exactly as used (`replace_all`; `.*?` is lazy):

```text
R1  \d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})   ->  <TS>
R2  ("durationMs"\s*:\s*)\d+                                            ->  ${1}"<DURATION_MS>"
R3  <CONFIG_DIR path>                                                   ->  <CONFIG_DIR>
R4  <resolved node executable path>                                     ->  <NODE_EXE>
R5  <CLI executable path>                                               ->  <EXE>
R6  (IO error: ).*?\s(\(os error \d+\))                                 ->  ${1}<OS_ERROR_MESSAGE> ${2}
R7  ("appVersion":")[^"]*(")                                            ->  ${1}<APP_VERSION>${2}
```

| # | Why |
|---|---|
| R1 | `Utc::now().to_rfc3339()` nanosecond timestamps (`refreshedAt`, `updatedAt`, `checkedAt`), `Z` or `+00:00` suffixed |
| R2 | Provider run time varies per run; the value stays a JSON string so the result still parses |
| R3 | temp config directory |
| R4 | machine-specific `commandPath` in the disk cache and `runtime.resolved` in `validate` reports (`C:\Program Files\nodejs\node.exe` here) |
| R5 | machine-specific exe path (defensive; not observed in these outputs) |
| R6 | `std::io::Error` embeds the OS UI-language message (zh-CN here, "The system cannot find the path specified." on en-US); the `(os error N)` code is kept |
| R7 | `GET /v1/health` reports the build's display version (`CARGO_PKG_VERSION` + git short hash) |

For R3-R5 the path is matched in three forms, in this order, because the
JSON-escaped form is the longest: with every `\` doubled (JSON string), then
as-is, then with every `\` replaced by `/`. Each form is regex-escaped and
matched case-insensitively. In a Rust test use `regex::escape` on the path and
`RegexBuilder::case_insensitive(true)`.

Everything else is byte-identical.

## Contract details worth knowing

- `check` never reaches the `unknown` decision (exit 11) for a Provider whose
  windows are empty: `run_check` looks the window up first and fails with
  exit 20 `check_failed`. Exit 11 needs a present window with `status`
  `error`/`stale` or no `remainingPercent` (`cli-check-stale-unknown.json`,
  `cli-check-missing-percent.json`).
- A Provider that fails on a **subsequent** full refresh is reported as
  `status: "stale"`, not `"error"`: `merge_failed_provider_with_cache` reuses
  its previous cached row (keeping the windows and `updatedAt`, replacing
  `error`/`diagnostics`). Only the very first refresh, with nothing cached,
  yields `"error"`. `cli-get-refresh-stale.json` shows both effects
  (`golden-ok-b` stale with windows, `golden-broken` stale without).
- The disk cache and the API snapshot omit `remaining` and `warningRemaining`
  when `None` (`skip_serializing_if`), while stdout always emits
  `"remaining":null`. All of them carry `used`, `limit`, `unit`, `resetAt`,
  `resetText` as `null` when the Provider did not supply them.
- `remainingPercent` is derived client-side as `clamp(100 - usedPercent)`;
  a window without any percentage or `used`/`limit` pair stays `null` and
  `confidence` defaults to `"unknown"`.
- `providerDir` is persisted with mixed separators (`...\providers/remote/<id>`)
  because `PathBuf::join("providers/remote")` keeps the forward slash. It is
  migration bookkeeping only; the CLI resolves caches beside `--config` and
  ignores the persisted value (`golden-broken` has `null`).
- The broken Provider's cache error is locale dependent (R6); its error
  status is non-retryable, so the refresh does not sleep before reporting it.
- `validate` never echoes secrets or Provider stderr; `--manifest` reports the
  warning "Manifest has no checksums.source…" when the manifest has no
  checksum, and a mismatching `checksums.source` is a validation error
  (exit 30). `scriptRun` is `notRun`, `passed` or `failed`.
- A first refresh produces no quota events: `detect_provider_events` only diffs
  Providers present in both the previous and the current snapshot, and
  `append_events` persists nothing for an empty batch, so
  `events.quotaBarWin.json` is not created.
- The local API checks auth before routing, strips query strings, and answers
  unknown routes and wrong methods with the same 404 `not_found` body.
