# AGENTS.md

This file is the handoff guide for coding agents working in this repository.
Read it before changing code.

## Project Snapshot

QuotaBarWin is a Windows-only Tauri 2 desktop app for monitoring AI usage and
quota windows. The stack is:

- Frontend: React 19, TypeScript, Vite, Vitest, Testing Library.
- Backend: Rust 2021, Tauri 2, reqwest, serde, zip.
- Packaging: Windows portable zip plus a single exe. Tauri bundling is disabled;
  do not assume MSI, NSIS, updater artifacts, or signing are part of the current
  release flow.

Core invariant: **Provider is the only public data abstraction.** User-facing
providers are installed from remote registries/manifests. Remote provider
scripts can use API calls, CLI tools, JSON/text parsing, or other internals, but
the UI consumes only normalized `AppSnapshot`, `ProviderSnapshot`, and
`QuotaWindow` data.

Default project docs are Simplified Chinese. Link to English counterparts when
they exist.

## Release Notes

- `CHANGELOG.md` is the source of GitHub Release notes; keep
  `CHANGELOG.en.md` (the English counterpart) in sync when adding entries.
- Release notes describe only user-visible differences from the immediately
  preceding released version. They are not an internal iteration log.
- Exclude implementation details, preview/demo switches, test or build steps,
  schema or migration mechanics, and other internal history unless users need
  to take action because of it.
- Keep the Chinese notes concise and group them as Added, Changed, Fixed, or
  Security only when that improves clarity.
- **Write the notes from the commit range, never from memory.** Run
  `npm run release:audit` before writing the version section and again before
  committing `chore(release): prepare`. It lists every commit since the
  previous tag that could be user-visible, and fails until each one has a
  recorded decision in that section of `CHANGELOG.md`:
  - a bullet that ends with `<!-- <hash> -->` maps the commit to that note
    (one bullet may carry several hashes);
  - a standalone `<!-- no-note <hash>: <reason> -->` line at the end of the
    section records that the commit is not user-visible, and why.
  Read each listed commit's message and diff to make the decision and to write
  the bullet. The script does not understand commits and never writes a note;
  it only makes an omission impossible.
- `feat`, `fix`, and `perf` commits and breaking changes always need a
  decision. `chore`, `docs`, and `refactor` need one as soon as they touch
  product code or user-facing docs (`src/`, `src-tauri/src/`,
  `examples/remote-providers/`, `docs/`, `README*`), which is why commit
  types must be honest. `ci`, `build`, `test`, `style`, the `chore(release)`
  and `chore(update)` commits, and soft types outside product paths are
  internal by rule; a commit with no conventional type always needs one.
- The release workflow strips the comments from the published notes, so they
  never reach the GitHub Release or the in-app notes view (whose minimal
  renderer would print them). References go into `CHANGELOG.md`; mirror the
  bullets in `CHANGELOG.en.md`, which the audit checks for the same groups
  and bullet counts. The audit also fails when `updates/notes/<version>.md`
  no longer matches its section. To correct a version that is already
  released, edit its CHANGELOG section, run
  `npm run release:audit -- --write-published` to regenerate both published
  files exactly as the workflow would, push them to `main` (the in-app view
  reads them), and update the Release page with
  `gh release edit v<version> --notes-file updates/notes/<version>.md`; the
  Release page never needs a manual edit.
- When the section is for a version that `package.json` does not name yet,
  pass it explicitly: `npm run release:audit -- --version 1.12.0`.

## Release Checklist

These are the version facts and cross-references that actually got missed in
past releases; verify them before pushing a release tag.

- **Tag from a quiescent main.** The release workflow regenerates
  `updates/notes/<version>.md` from the tag checkout and pushes that commit to
  `main`, which only fast-forwards while `main` sits exactly on the tag commit.
  Do not add any commit after `chore(release): prepare` before the workflow
  finishes (the v1.9.0 first attempt failed exactly this way); release notes
  and `updates/stable.json` (+`.sig`) are published by the workflow itself,
  never by hand.
- Code version fields move together: `src-tauri/tauri.conf.json`,
  `package.json`, `src-tauri/Cargo.toml` (plus `Cargo.lock`), and the static
  window `title` (`V<version>`) in `tauri.conf.json`, which should match the
  tag being pushed.
- Documented version facts lag code. The README release-shape blocks (both
  languages) state the app version and the config schema version — compare
  the schema number against `CURRENT_CONFIG_SCHEMA_VERSION` in
  `src-tauri/src/config.rs`. The `/v1/health` examples in
  `docs/local-integration-api*.md` embed an `appVersion` that must match.
- Settings-path references live beyond the README. When the Settings
  information architecture changes, grep the whole repo for `设置 →` and
  `Settings →` path mentions (`README*` and `docs/*`), not just the file that
  was edited.
- E2E follows the rendered DOM. `e2e/tauri.e2e.mjs` drives the app via test
  ids, and the categorized Settings page only renders the active category's
  controls. After UI restructuring, audit its selectors even though the suite
  needs `tauri-driver` and cannot run in every environment.
- Screenshots age. `assets/screenshots/readme-zh-*.png` are referenced by both
  READMEs; a release that reshapes the Settings page or tray popup needs fresh
  screenshots. Tell the maintainer when they must be captured manually.
- A provider manifest that uses something released clients cannot parse (a new
  permission, a new manifest block) must raise that provider's `minAppVersion`
  to the app version being released, inside the `chore(release): prepare`
  commit, and the registry checksum and the embedded bundle are regenerated
  with it. The registry on `main` is what released clients read, and
  clients predating per-account error handling can fail the entire update
  check when one manifest fails validation. `cargo test` rejects an
  example manifest whose `minAppVersion` exceeds the app's own version, which
  is why the bump can only land together with the version fields. v1.11.0 hit
  this with Codex Usage 1.3.0's `auth:session`.
- Installed Providers never upgrade themselves. When a release's feature needs
  a new provider script version, the release notes must say that the user has
  to check and apply the Provider updates after upgrading the app.
- **Release notes cover the whole range.** v1.11.0 shipped notes written
  around the last feature that landed (the device-code sign-in): the WebView2
  recovery and the new Command Code Provider were left out and noticed only
  after the release. `npm run release:audit` walks `v<previous>..<version>`
  and fails on every commit that could be user-visible but has no recorded
  decision (see Release Notes). The release workflow runs it on the tag before
  building anything, and it refuses a shallow clone instead of auditing an
  incomplete range.

## Source Of Truth

Start with these files:

- `README.md` for current user/developer-facing behavior.
- `README.en.md` only when you need the English version.
- `src/types.ts` for frontend data contracts, including the `RefreshView`
  envelope (`instances[]` progress, `rounds[]`, monotonic `revision`).
- `src/lib/api.ts` for Tauri command bindings and browser-preview fallbacks.
- `src/lib/refreshView.ts` and `src/lib/refreshViewStore.ts` for the shared
  per-webview refresh view store: the listener-first handshake, the revision
  reducer (same session/context, strictly greater revision only; a session or
  context switch is adopted from an authoritative read, never from an event),
  and the legacy `snapshot-refreshed` signal that only triggers a re-read.
- `src/App.tsx` and `src/components/TrayPopup.tsx` for the overview and tray
  UI. Both render `useRefreshView()`; neither sets snapshot state from command
  results or events directly, refresh buttons register tickets through
  `request_refresh`, and cards are memoized with row identity restored across
  envelopes (IPC deserialization yields fresh objects per event).
- `src-tauri/src/lib.rs` for registered Tauri commands, startup, single
  instance behavior, hidden startup, tray setup, and background scheduler setup.
- `src-tauri/src/config.rs` for config schema, migration, portable mode, storage
  paths, startup sync, guide export, and secret placeholders.
- `src-tauri/src/managed_secret_store.rs`, `src-tauri/src/secret_encryption.rs`,
  `src-tauri/src/managed_secret_commands.rs`, `src-tauri/src/provider_setup.rs`,
  and `src-tauri/src/provider_error.rs` for instance-isolated managed secrets,
  DPAPI at-rest encryption and mode migration, structured setup/save/test
  behavior, rollback, and actionable error categories.
- `docs/refresh-pipeline.md` (and `.en.md`) for the frozen refresh pipeline
  contract: one `RefreshCoordinator` per process (`refresh_coordinator.rs`)
  that every refresh entry shares — Tauri commands, the scheduler, the Local
  API, and the standalone CLI — with per-instance single-flight, a process-wide
  budget of 8 concurrent Provider runs, tickets, and the cross-process
  `.refresh.quotaBarWin.lock` owner lease.
- `src-tauri/src/refresh_runtime.rs` for the production wiring (runner, file
  ownership gate, snapshot writer, event recorder, Tauri view publisher), the
  `get_refresh_view` / `request_refresh` commands, the `refresh-view-updated`
  event, and the shutdown drain. `src-tauri/src/quota.rs` now only holds the
  snapshot types and the legacy `refresh_snapshot` / `refresh_provider` /
  `get_cached_snapshot` wrappers over it; there is no second fetch path.
- `src-tauri/src/snapshot_store.rs` for the authoritative per-context store:
  row ownership by instance (legacy rows by exact id), per-instance generation
  (identity-set changes drop the instance's rows, proxy/timeout-only changes
  mark them stale, `visibleWindowIds` expansion needs fresh data), commit
  validation against the config re-read under `CONFIG_WRITE_MUTEX`, the
  monotonic revision, and the legacy/progressive projections.
- `src-tauri/src/provider_execution.rs` for one instance's execution (the
  existing retry, non-retryable classification, and stabilization), and
  `src-tauri/src/refresh_durability.rs` for the single ordered snapshot writer
  with atomic replace, the owner lease gate, and the transition event recorder.
- `src-tauri/src/quota_events.rs` and `src-tauri/src/notifications.rs` for the
  quota event history (edge-triggered detection per accepted Provider commit,
  `events.quotaBarWin.json` persistence capped at 200 entries) and notification
  delivery (Windows toast via the `desktop-notify` DeskFoundry crate, which
  owns the HKCU AppUserModelID registration for the portable build; webhook
  fan-out to multiple endpoints with secret-placeholder URLs, global proxy,
  per-endpoint timeout and optional per-event body template, and redacted
  failures).
- `src-tauri/src/remote_provider.rs`,
  `src-tauri/src/remote_provider_commands.rs`, and
  `src-tauri/src/remote_provider_runner.rs` for remote provider install/update,
  cache metadata, runtime resolution, execution, timeout, stderr diagnostics,
  and environment injection.
- `src-tauri/src/bundled_providers.rs` and
  `src-tauri/src/provider_bootstrap.rs` for the embedded Provider bundle
  generated from `examples/remote-providers` and first-run/upgrade seeding,
  which materializes the bundle into the add-page catalog cache without
  installing anything.
- `src-tauri/src/proxy.rs`, `src-tauri/src/logger.rs`, and
  `src-tauri/src/diagnostics.rs` for proxy priority, structured redacted logs,
  log rotation, and diagnostics export.
- `src-tauri/src/provider_auth.rs` for the generic Provider sign-in
  mechanism: a manifest `auth` block declares the device-code steps, the
  token refresh, the authenticated-request headers, and the credential
  methods offered as one choice; the host stores the session per instance,
  renews it, and exposes it to builtin-js as `qb.auth`.
- `src-tauri/src/refresh_scheduler.rs` and `src-tauri/src/tray.rs` for automatic
  refresh events, tray menu, tray popup routing, position, and size persistence.
- `src-tauri/src/webview_health.rs` for WebView2 process-failure detection and
  recovery: the `ProcessFailed` / `BrowserProcessExited` subscriptions, the
  reload-one-window / rebuild-every-webview policy, the per-failure recovery
  budget, and the in-place rebuild that keeps background refresh running.
  `src-tauri/src/main_window_close.rs` owns the close-request acknowledgement
  (the backend hides the main window when the renderer cannot answer), and
  `src-tauri/src/app_restart.rs` the detached restart shared by the tray menu
  and the rebuild fallback.
- `docs/remote-provider-guide.md`,
  `docs/remote-provider-guide.en.md`, and
  `examples/remote-providers/README.md` for the public remote provider
  contract.

Historical planning specs were removed from the open-source tree. Treat
README, current docs, and source code as the project facts.

## Current Provider Model

Current config schema version: `29`.

Supported persisted provider config kind:

- `remote`: cached external script installed from a registry or manifest.

Do not add or depend on `mock`, `codex`, `command`, or `script` provider configs
unless the task is explicitly to revive that design. Migration from schema
versions before `11` drops non-remote providers, and current config
deserialization rejects those legacy kinds. Codex usage is provided as the
`codex-usage` remote provider example.

Remote provider public contract:

- Registry schema: `schemaVersion: 1`.
- Manifest schema `1` remains supported for legacy external-runtime Providers.
  Current `builtin-js` installs and updates use schema `2` with
  `minAppVersion`; cached legacy schema `1` builtin Providers remain runnable
  for upgrade compatibility.
- Public output protocol: `provider-snapshot-v1`.
- Runtime can be `builtin-js`, `node`, `python`, `pwsh`, `bash`, or an absolute
  executable path. External-runtime installation resolves and validates the
  runtime, then stores `resolvedRuntime`.
- `timeoutSeconds` is part of remote provider config and defaults to `30`.
  Schema `13 -> 14` migration adds it to existing remote providers.
- `showInTray` defaults to `true`; Schema `14 -> 15` adds it to existing remote providers.
- Schema `15 -> 16` removes the legacy Provider runtime proxy field.
- Schema `16 -> 17` adds Provider setup state. Existing Providers migrate as
  `ready`; newly installed Providers start disabled and `pending`.
- Schema `17 -> 18` adds the application-update automatic-check setting.
  New configurations enable it; migrated configurations preserve the prior
  manual-only behaviour by disabling it.
- Schema `18 -> 19` enables application-update automatic checks for migrated
  configurations, matching the current default.
- Schema `19 -> 20` adds local integration API settings. New configurations
  default to a disabled loopback-only listener on port `41833`.
- Schema `20 -> 21` adds the application theme preference. New and migrated
  configurations default to `system`; users can also select `light` or `dark`.
- Schema `21 -> 22` adds managed secret storage settings (`secretsStorage`,
  `secretsEncryptionPromptPending`). New configurations default to encrypted
  storage; migrated configurations keep plaintext with a one-time upgrade
  prompt. Encrypted managed secret files are DPAPI blobs (magic prefix
  `QBWSEC1`) bound to the current Windows user and the secret reference.
- Schema `22 -> 23` adds notification settings (`notifications`: `toastEnabled`,
  `webhookEnabled`, `webhookUrl`, `webhookTimeoutSeconds`, `events`). Both new
  and migrated configurations default to both channels disabled; the local
  event history is recorded regardless of the channels.
- Schema `23 -> 24` added the optional single-webhook body template
  (`notifications.webhookTemplate`).
- Schema `24 -> 25` turns webhook notifications into a list of endpoints
  (`notifications.webhooks`: `id`, `name`, `url`, `timeoutSeconds`,
  `template`, `enabled`). The schema-24 single webhook migrates into the first
  endpoint. Delivery fans out to every enabled endpoint with a non-empty URL;
  each endpoint's template renders one request per event
  (`{{message}}`, `{{eventJson}}`, ...), sent as JSON when the rendered body
  parses, otherwise as plain text.
- Schema `25 -> 26` adds the per-provider notification opt-out
  (`notificationsEnabled` on each remote provider, default `true`). The remote
  provider manifest `defaultConfig` may declare `notificationsEnabled` to seed
  the flag when the provider is installed; updates never re-apply it. Events
  from opted-out providers are still recorded in the local event history but
  are filtered out of toast and webhook delivery
  (`notifications::dispatch_events`).
- Schema `26 -> 27` added `providerBundle.seededProviderIds` and startup
  installation of embedded Providers (disabled and `pending`).
- Schema `27 -> 28` replaces that design: seeding no longer installs anything.
  `provider_bootstrap::seed_bundled_providers` materializes the embedded
  bundle (release builds embed `src-tauri/src/provider_bundle.json`, generated
  from `examples/remote-providers` by `npm run providers:bundle`) into the
  add-page catalog cache for the configured official registry — merging only
  missing ids and preserving `refreshedAt` — so the enabled official source
  is available offline. An explicitly empty source list with a null registry
  URL stays empty across restarts. Adding an account uses the add-provider page and the
  guided setup flow. The `providerBundle` config state is removed, and the
  migration drops never-configured (`enabled: false` + `pending`) Providers
  whose id or `manifestUrl` matches the embedded bundle; they carry no user
  data and can be re-added from the add-provider page at any time.
- Schema `28 -> 29` adds the per-provider screenshot opt-out
  (`showInScreenshot` on each remote provider, default `true`). Turning it
  off removes the Provider's quota details from tray popup capture images —
  both its own capture button (hidden) and the copy-all image — while it
  stays visible in the tray popup itself. The remote provider manifest
  `defaultConfig` may declare `showInScreenshot` to seed the flag when the
  provider is installed (the bundled `time-flies` Provider ships `false`);
  updates never re-apply it.
- The host injects `QBWIN_PROVIDER_ID`, `QBWIN_PROVIDER_MANIFEST_ID`,
  `QBWIN_PROVIDER_NAME`, optional version/checksum vars,
  `QBWIN_PROVIDER_TIMEOUT_SECONDS`, and optional `QBWIN_PROXY_URL`.
- A `builtin-js` manifest may declare an `auth` block (`provider_auth.rs`).
  The host is mechanism only: it runs the declared device-code sign-in,
  stores the session per Provider instance, renews it, and lets the script
  call `qb.auth.signedIn()` / `qb.auth.request()` under the `auth:session`
  permission. `auth.methods` lists the ways a Provider can get its
  credentials (`session`, `file`, `fields`) and the select parameter that
  stores the choice; the setup page renders that list as one radio group,
  and `remote_provider_runner::resolve_provider_env` resolves only the
  selected method's parameters. Endpoints, client ids, field names, and
  texts belong to the manifest, never to the app. The public contract is in
  `docs/remote-provider-guide.md`; do not add Provider-specific sign-in code
  to the host.

`remote_provider_runner.rs` has an internal parser path for `app-snapshot-v1`,
but the public docs currently only advertise `provider-snapshot-v1`. Do not
treat `app-snapshot-v1` as a supported external contract unless the task also
updates docs and tests.

## Config, Storage, And Secrets

Windows AppData config:

```text
%APPDATA%\QuotaBarWin\config.quotaBarWin.json
```

Portable config, selected when `quotabarwin.portable` exists beside the app
executable:

```text
<app-exe-dir>\config.quotaBarWin.json
```

Legacy `config.json` paths are migrated to `config.quotaBarWin.json`.

Important storage details:

- `set_portable_mode` writes or removes the `quotabarwin.portable` marker and
  copies the current config when enabling portable mode.
- `quotabarwin.log` is written beside the active config and rotates to
  `quotabarwin.log.1`; `logMaxBytes` defaults to `10 * 1024 * 1024`.
- `last_snapshot.quotaBarWin.json` is written beside the active config by a
  single ordered writer (atomic temp-file replace) after every accepted
  Provider commit, not only when a round ends. Provider `metadata` is stripped
  from this disk cache. A refresh takes the exclusive
  `.refresh.quotaBarWin.lock` in the same directory for the duration of a
  round; the standalone CLI waits for it, and cache reads never do.
- `events.quotaBarWin.json` is written beside the active config and keeps the
  newest 200 recorded quota events. Never write provider `metadata` or secret
  values into it.
- Installed remote provider cache paths are resolved by
  `remote_provider_commands::remote_provider_dir`; do not duplicate this path
  logic by hand. Cached provider dirs contain `provider.json`, the source file,
  `.meta.json`, and a `.bak` copy of the previous source when overwritten.
  The cache always resolves beside the active config directory; the persisted
  `providerDir` field is migration bookkeeping only and is never trusted at
  run/update/remove time. Refresh self-heals a missing or corrupted cache by
  re-downloading from the configured manifest URL
  (`remote_provider_commands::ensure_remote_provider_cache`); update checks
  treat a higher manifest version as an update even when the source checksum
  is unchanged. Checks require `checksums.source`, detect same-version script
  changes, and reject comparable downgrades. A 304 must preserve pending updates.
- `src-tauri/src/provider_origin.rs` resolves the optional `installSource`
  on schema 29 accounts. Recover legacy origins only from unambiguous evidence
  for the saved manifest address. Removing a registry preserves accounts,
  credentials, and scripts. Checks use each account's saved manifest address.
  Changing sources requires explicit confirmation and a verified target.
  `src/lib/providerCatalog.ts` projects accounts and catalogs for the Add
  Provider page. Keep account names separate from manifest display names.
- Add-page catalog caches live at
  `<config-dir>\providers\catalog\<registry-url-sha256>.json` and contain the
  registry entries, original manifest text, provider source, source URLs,
  checksums, and fetch timestamps. `preview_remote_provider_registry` prefers a
  validated cache unless `forceRefresh` is true; a failed manual refresh keeps
  the previous cache. Catalog installs pass the registry URL and displayed
  `catalogCachedAt` snapshot token, revalidate the manifest/source checksums,
  and only fall back to the network when that exact cached snapshot cannot be
  used. Custom manifest-URL installs and Provider update flows remain online.

Secret placeholders:

- `${secret:NAME}` reads `<config-dir>\secrets\NAME.txt`, then env var `NAME`.
  These user-managed files are plaintext by hand and may also hold a DPAPI
  payload (`QBWSEC1`) sealed with entropy derived from the secret name when
  the user migrates them through the secret-security settings; reads accept
  both formats, and only the batch mode migration rewrites them.
- `${secret:providers/INSTANCE/PARAMETER}` reads the application-managed,
  instance-isolated file under
  `<config-dir>\secrets\providers\INSTANCE\PARAMETER.txt`. When
  `secretsStorage` is `encrypted`, the file content is a DPAPI payload with the
  `QBWSEC1` magic prefix, sealed with entropy derived from the reference
  (`secret_encryption.rs`); reads always accept both encrypted and legacy
  plaintext files, and writes follow the configured mode
  (`managed_secret_store.rs`). Migration between modes is user-consented via
  the startup prompt (`managed_secret_commands.rs` plus
  `SecretEncryptionPrompt`/`SecretSecuritySettings` on the frontend).
- `${env:NAME}` reads env var `NAME`.
- `${file:C:\path\secret.txt}` reads a local file and trims whitespace. Quoted
  paths with spaces are accepted.
- Sign-in sessions (`provider_auth.rs`) live at
  `<config-dir>\secrets\providers\INSTANCE\.auth-session` and are always
  DPAPI-encrypted, whatever `secretsStorage` is set to. Secret placeholders,
  reveal, and copy never resolve them; the file is deleted with its Provider
  and is not copied by the Dev release-config clone.

Never hard-code real API keys, tokens, cookies, account IDs, authorization
headers, or proxy credentials in code, docs, fixtures, logs, diagnostics, or
tests. Keep diagnostics and provider stderr redacted.

## Development Commands

Install dependencies:

```powershell
npm install
```

Frontend/browser preview:

```powershell
npm run dev
```

Tauri desktop dev app:

```powershell
npm run tauri dev
```

Local preview builds with the dev identity:

```powershell
npm run tauri:dev
npm run tauri:preview
```

These pass `src-tauri/tauri.dev.conf.json`, which swaps the identifier to
`com.quotabarwin.app.dev`: the exe gets its own single-instance mutex (it runs
alongside an installed release), its config directory is always resolved
beside the dev exe (never the release AppData directory), its Windows toast
notifications are sent under the dev AppUserModelID
(`com.quotabarwin.app.dev`, display name `QuotaBarWin Dev`) so they group
separately from the release app and can be muted independently in Windows
notification settings (see `app_identity::configure_process_identity`; the
release AUMID `com.quotabarwin.app` must never change), and the runtime
disables release-only features — autostart registration and application
updates — through `app_identity::is_dev_build`. A dev build also never
removes the shared `QuotaBarWin` autostart Run entry when it points at the
release exe (see `sync_launch_at_startup_for_app`); it only cleans up an
entry that references the dev exe itself. Never hand-edit
`tauri.conf.json`'s identifier to build a local variant; `tauri.conf.json`
stays pinned to the release identity and the release workflow verifies it.

A dev build also exposes a Settings → Advanced → Configuration storage action
that copies a release's config, provider cache, and secrets into the dev
exe's directory and restarts, rehearsing the real upgrade/migration path with
production data. The source prefers the directory of a running
`QuotaBarWin.exe` process that stores a portable config beside it (case-
insensitive name match, this process excluded), and falls back to the AppData
installation. The command (`dev_clone_release_config`) refuses to run
outside a dev build.

Frontend build:

```powershell
npm run build
```

Release-style app build without bundling (production identity — this is also
how you rehearse a release build locally):

```powershell
npm run tauri -- build --no-bundle
```

Tests:

```powershell
npm run test -- --run
cargo test --manifest-path src-tauri/Cargo.toml
```

Embedded Provider bundle:

```powershell
npm run providers:bundle
npm run providers:bundle:check
```

Run `providers:bundle` whenever `examples/remote-providers` changes; the
generated `src-tauri/src/provider_bundle.json` is embedded into the exe and
`cargo test` fails when it drifts.

Release notes audit:

```powershell
npm run release:audit
npm run release:audit -- --version 1.12.0
npm run release:audit -- --write-published
```

`scripts/release-notes-audit.mjs` audits the `package.json` version (or
`--version`) against every commit since the previous release tag. Each commit
that could be user-visible must map to a bullet of that version's CHANGELOG
section through a `<!-- hash -->` comment or carry a
`<!-- no-note <hash>: <reason> -->` exclusion, both languages must have the
same groups and bullet counts, and a published `updates/notes/<version>.md`
must still match its section. `--write-published` regenerates both published
files from the sections for a version that is already tagged, and refuses an
unreleased version or a failing audit. The script has no dependencies, needs a
full clone, and the release workflow runs it on the tag before building
anything.

Icons:

```powershell
npm run icons:check
npm run icons:generate
```

E2E:

```powershell
npm run e2e:dev
npm run e2e
```

Both runners require `tauri-driver` and WebDriverIO. `e2e:dev` builds the
`tauri.dev.conf.json` variant with the additional
`tauri.e2e.dev.conf.json` override (`com.quotabarwin.app.dev.e2e`) into the
isolated `target/e2e-dev` directory, so it can run alongside release and normal
Dev instances without sharing their mutex or config. It covers Dev behavior and
shared UI/Provider flows, not release-only identity, autostart, notification
AUMID, or application-update behavior. `npm run e2e` remains the release-shaped
check and requires other QuotaBarWin instances to be closed.
The runner seeds schema `17` remote Provider fixtures, including current setup
state, and exercises settings save, guided Provider save/test/enable, secret
non-disclosure, refresh/timeout, tray behavior, and managed-secret removal.
The seeded legacy config migrates to the current schema, so the runner defers
the one-time secret encryption upgrade prompt at startup to keep exercising
the plaintext storage path.

WebView2 recovery live check (no `tauri-driver` needed):

```powershell
npm run tauri:preview
npm run smoke:webview-recovery
```

`scripts/webview-recovery.smoke.ps1` starts the `tauri:preview` build, kills
its WebView2 browser and renderer processes in several ways, presses close,
and verifies the app's own log, process tree, and rendered window after each
step. It refuses any exe outside `src-tauri/target`, so it never touches a
release installation, and it must not run while another Dev instance is open.

## Testing Expectations

- Frontend changes should usually include or update Vitest tests next to the
  affected component or library.
- Rust backend changes should include focused unit tests in the touched module.
- Remote provider manifest/source changes must keep `checksums.source` in
  `provider.json` in sync. If `provider.json` changes, update the corresponding
  manifest checksum in `examples/remote-providers/registry.json`.
- `cargo test --manifest-path src-tauri/Cargo.toml` validates example provider
  manifests, source checksums, productization assumptions, release metadata, and
  many config/refresh behaviors.
- If you touch config migration, test old schema inputs and rollback behavior.
- If you touch refresh behavior, test stale fallback, disk cache behavior,
  metadata stripping, retry decisions, and single-provider refresh ordering.
  Pipeline-level tests live next to the coordinator (`refresh_coordinator.rs`
  for single-flight, budget, tickets and ownership with barrier-based fakes),
  the store (`snapshot_store.rs` for ownership, generation and revision), and
  durability (`refresh_durability.rs`, including a real second process for the
  lock); `refresh_pipeline_tests.rs` and `refresh_live_chain.rs` drive the
  production pipeline with real child processes, and
  `fixtures/expected/refresh-view/live` holds envelopes recorded from the real
  pipeline that the frontend live tests replay. Use latches/barriers, never
  sleeps, for ordering; the coordinator's commit lock must stay the outermost
  lock of the commit path (commit lock → state lock is the only nesting).
- If you touch remote provider execution, test stdout parsing, stderr capture,
  timeout behavior, environment/secret injection, proxy injection, and redaction.
- If you touch tray behavior, test the tray menu labels, popup route, focus-hide
  behavior, position clamping, and size persistence.
- If you touch webview recovery (`webview_health.rs`) or the main-window close
  flow (`main_window_close.rs`), keep the policy unit tests next to the state
  machine and run `npm run smoke:webview-recovery` against a fresh
  `npm run tauri:preview` build: it exercises real WebView2 process exits
  that unit tests cannot.

## Coding Guidance

- Prefer existing patterns over new abstractions.
- Keep provider-specific parsing inside provider implementations or remote
  provider scripts; do not leak provider-specific fields into UI logic.
- Preserve stable `QuotaWindow.id` values. User customization depends on them.
- Keep UI rendering generic over `provider.windows`; do not hard-code `5h` and
  `weekly` as the only quota windows.
- When projecting config onto snapshots, preserve provider order, enabled state,
  `visibleWindowIds`, and `windowLabelOverrides` behavior.
- Use structured JSON parsing instead of string slicing when data is structured.
- Remote provider stdout must be the final JSON payload only. Put progress,
  debug, and failure details on stderr, preferably as one JSON object per line.
- Avoid shell command string concatenation for execution paths and arguments.
  Use structured `Command` args and env maps.
- On Windows, be careful with portable paths, AppData paths, path separators,
  hidden subprocess windows, and executable resolution.
- Keep log and diagnostics output redacted. Do not persist live provider
  `metadata` to the snapshot disk cache.
- Maintain Chinese docs first. When adding or changing public docs, update the
  English counterpart if one exists.

## Useful Local Files

- `examples/remote-providers/registry.json` installs the example remote
  providers as a registry.
- `examples/remote-providers/*/api.md` and `api.en.md` describe the API/fixture
  contract for each example provider.
- `fixtures/provider_outputs/` contains raw provider response JSON fixtures used
  by example provider docs.
- `fixtures/expected/` contains expected normalized snapshot fixtures used by
  tests.
- `fixtures/commands/` contains command fixture helpers used by older local
  command examples.
- `src-tauri/icons/source.png` is the source icon; generated icon outputs should
  be updated with `npm run icons:generate`.
- `.github/workflows/release.yml` builds the Windows portable zip
  `QuotaBarWin_<version>_windows_x64_portable_<commit>.zip` and includes the
  `quotabarwin.portable` marker.
- `src-tauri/src/productization.rs` tests the current portable-only release
  assumptions.

## Final Checks Before Handoff

Run the narrowest meaningful checks first, then broaden when risk warrants it.
For typical code changes, report whether these passed:

```powershell
npm run build
npm run test -- --run
cargo test --manifest-path src-tauri/Cargo.toml
```

If you touched release packaging, also consider:

```powershell
npm run tauri -- build --no-bundle
```

If you prepared a release or edited a CHANGELOG section, the audit must pass
for the version you touched:

```powershell
npm run release:audit
```

If a check cannot run locally, state why and name the residual risk.
