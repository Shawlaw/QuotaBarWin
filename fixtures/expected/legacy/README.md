# Legacy baseline goldens (T01)

Baseline contract goldens for the `quotabarwin-cli` stdout/exit codes, the
on-disk snapshot cache and the config file shape, captured from the **legacy**
serial refresh pipeline at `fc3bea3` (identical runtime behaviour to the
v1.9.1 release commit `a309a43`). Later tasks that introduce the concurrent
refresh pipeline regenerate this directory from their build and diff it: any
difference is a contract change that must be explained or reverted.

Everything here comes from fake `node` Providers in a throw-away temp
directory: no network, no real accounts, no secrets, no real config directory.
Every golden is text (UTF-8, LF, no BOM).

## How they were generated

```powershell
cargo build --manifest-path src-tauri/Cargo.toml --bin quotabarwin-cli   # dev profile, baseline commit
pwsh -File fixtures/expected/legacy/generate.ps1 -Exe <target>\debug\quotabarwin-cli.exe
```

`generate.ps1` is the authoritative command list and reproduces this directory
byte-for-byte (verified across independent runs). It performs, in order:

1. `get --cached` against an empty temp config dir: `load_or_create_config`
   writes the default schema-29 config (`config-default-schema29.json`), then
   `--cached` fails with exit 20.
2. Splices the three fake Providers into that config and writes the two healthy
   provider caches as flat legacy layouts (`provider.json` + `provider.cjs`)
   under `<CONFIG_DIR>\providers/remote/<id>`, exactly like the `quota.rs`
   test helpers `remote_provider` / `broken_remote_provider`. A schema-28 copy
   of the spliced config is migrated back to 29 by the CLI itself and must be
   byte-identical to the splice, which proves `config-schema29-fake.json` is
   exactly what `save_config_to_path` emits.
3. Runs the scenarios below in order against `<CONFIG_DIR>` and captures raw
   stdout/stderr bytes and exit codes per call. The refresh never rewrites the
   config and the `%APPDATA%` config is verified untouched; the temp dir is
   deleted at the end.

Fake Providers (config order): `golden-ok-a` "Golden A" (`usedPercent` 28),
`golden-ok-b` "Golden B" (`usedPercent` 64), both with one `weekly` window
(`confidence: "exact"`, `updatedAt: null`); and `golden-broken` "Golden Broken"
with no cache dir and manifest URL `missing-test-manifest/provider.json`, which
fails locally with `Network error: unsupported URL or file path` and then
`Failed to load remote provider manifest` (non-retryable, empty windows).

## Files and expected exit codes

`<CFG>` = `<CONFIG_DIR>\config.quotaBarWin.json`. Every JSON/TXT golden holds
the exact stdout bytes after normalization; each has a sibling `.meta.json`
with `{"exitCode": N, "stderrEmpty": true}`. stderr is empty in every scenario.

| Golden | Arguments | Exit | Notes |
|---|---|---:|---|
| `cli-get-cached-no-cache.json` | `get --config <CFG> --cached` (before any refresh) | 20 | `error.code = get_failed`, "No cached snapshot is available; retry without --cached". Identical before and after the providers are configured. |
| `cli-get-refresh.json` | `get --config <CFG>` (default `--refresh`) | 0 | `dataSource: "refresh"`; all three providers in config order; `golden-broken` has `status: "error"`, `windows: []`, `updatedAt: <TS>` |
| `cli-get-cached-after-refresh.json` | `get --config <CFG> --cached` | 0 | `dataSource: "cache"`; same providers as the refresh output |
| `cli-get-provider-cached.json` | `get --config <CFG> --provider golden-ok-a --cached` | 0 | one provider |
| `cli-get-provider-missing.json` | `get --config <CFG> --provider does-not-exist --cached` | 20 | `get_failed`, "Provider does-not-exist was not found" |
| `cli-check-ready.json` | `check --config <CFG> --provider golden-ok-a --window weekly --min-remaining-percent 50 --cached` | 0 | `decision: "continue"` (remaining 72 >= 50) |
| `cli-check-low.json` | `check --config <CFG> --provider golden-ok-b --window weekly --min-remaining-percent 50 --cached` | 10 | `decision: "defer"` (remaining 36 < 50) |
| `cli-check-unknown.json` | `check --config <CFG> --provider golden-broken --window weekly --min-remaining-percent 50 --cached` | 20 | **not 11**: the window lookup runs before the decision, the provider has no windows, so `check_failed` "Quota window weekly was not found" |
| `cli-check-invalid-threshold.json` | `check --config <CFG> --min-remaining-percent 200 --cached` | 64 | `invalid_arguments`, "--min-remaining-percent must be a number from 0 through 100" (fails during parsing; no config access) |
| `cli-get-usage.json` | `get --bogus-flag` | 64 | `invalid_arguments`, "Unknown option: --bogus-flag" |
| `cli-version.txt` | `--version` | 0 | `QuotaBarWin CLI 1.9.1(fc3bea3)` verbatim; the suffix is `git rev-parse --short=7 HEAD` baked by `build.rs`, so it changes with the commit |
| `cli-help.txt` | `--help` | 0 | verbatim help text (LF, trailing newline) |
| `cache-after-refresh.json` | copy of `last_snapshot.quotaBarWin.json` after the refresh | — | pretty-printed by the CLI; `metadata` is `null`, `error`/`diagnostics` are kept |
| `config-schema29-fake.json` | the config used for every scenario | — | byte-identical to `save_config_to_path` output |
| `config-default-schema29.json` | default config written by `load_or_create_config` | — | `providers: []` |
| `events-after-refresh.json` | record, not a copy | — | the baseline does **not** write `events.quotaBarWin.json` on a first refresh |

Exit codes are documented in `docs/cli.en.md`; they were not changed by this task.

## Stdout contract

For every command except `--help` and `--version`, stdout is **exactly one
line**: a compact JSON object (`serde_json::to_string`) terminated by a single
LF, with no trailing spaces and nothing else. The line keeps serde's key order
and number formatting (`28.0`, not `28`). `metadata`, `diagnostics`, provider
`error` text and Provider stderr are never emitted on stdout. A test should
compare the normalized stdout string for equality, including the final LF.

Refresh (`--refresh`, the default) runs all enabled Providers serially under
`<CONFIG_DIR>\.refresh.quotaBarWin.lock` (the 0-byte lock file stays behind) and
writes, beside the config: `last_snapshot.quotaBarWin.json` (pretty-printed),
`quotabarwin.log`, plus any provider cache it successfully heals (none in these
scenarios; `golden-broken` fails to heal). `--cached` takes no lock and writes
nothing.

To prove a refactor preserves these contracts:

```powershell
pwsh -File fixtures/expected/legacy/generate.ps1 -Exe <new exe> -OutDir $env:TEMP\legacy-check
git diff --no-index --stat fixtures/expected/legacy $env:TEMP\legacy-check   # ignore README/generate.ps1/.gitattributes
```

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
```

| # | Why |
|---|---|
| R1 | `Utc::now().to_rfc3339()` nanosecond timestamps (`refreshedAt`, `updatedAt`, `checkedAt`), `Z` or `+00:00` suffixed |
| R2 | Provider run time varies per run; the value stays a JSON string so the result still parses |
| R3 | temp config directory |
| R4 | machine-specific `commandPath` in the disk cache (`C:\Program Files\nodejs\node.exe` here) |
| R5 | machine-specific exe path (defensive; not observed in these outputs) |
| R6 | `std::io::Error` embeds the OS UI-language message (zh-CN here, "The system cannot find the path specified." on en-US); the `(os error N)` code is kept |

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
  `error`/`stale` or no `remainingPercent`.
- The disk cache omits `remaining` and `warningRemaining` when `None`
  (`skip_serializing_if`), while stdout always emits `"remaining":null`.
  Both carry `used`, `limit`, `unit`, `resetAt`, `resetText` as `null`.
- `remainingPercent` is derived client-side as `clamp(100 - usedPercent)`.
- `providerDir` is persisted with mixed separators (`...\providers/remote/<id>`)
  because `PathBuf::join("providers/remote")` keeps the forward slash. It is
  migration bookkeeping only; the CLI resolves caches beside `--config` and
  ignores the persisted value (`golden-broken` has `null`).
- The broken Provider's cache error is locale dependent (R6); its error
  status is non-retryable, so the refresh does not sleep before reporting it.
- A first refresh produces no quota events: `detect_provider_events` only diffs
  Providers present in both the previous and the current snapshot, and
  `append_events` persists nothing for an empty batch, so
  `events.quotaBarWin.json` is not created.
