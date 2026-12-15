<p align="center">
  <img src="src-tauri/icons/source.png" width="128" alt="QuotaBarWin icon">
</p>

<h1 align="center">QuotaBarWin</h1>

QuotaBarWin is a Windows-only desktop app for monitoring AI usage and quota windows across multiple services, with both a main window and a quick tray popup.

If you are on macOS, consider [CodexBar](https://github.com/steipete/CodexBar), a macOS menu bar app for monitoring AI usage.

Default documentation is Simplified Chinese: [README.md](README.md).

---

## Documentation

- [Simplified Chinese README](README.md)
- [Changelog](CHANGELOG.en.md) ([Simplified Chinese](CHANGELOG.md))
- [Remote Provider Guide](docs/remote-provider-guide.en.md)
- [Local Integration API](docs/local-integration-api.en.md)
- [Agent / CLI Guide](docs/cli.en.md)
- [Remote Provider Examples](examples/remote-providers/)
- [Remote Provider registry example](examples/remote-providers/registry.json)
- [Contribution Guide](CONTRIBUTING.md)
- [Security Policy](SECURITY.md)
- [Code of Conduct](CODE_OF_CONDUCT.md)
- [Open Source Readiness Audit](docs/open-source-checklist.md)

---

## Release Shape

- Platform: **Windows**
- Distribution: **portable zip + single exe**
- Current version: **v1.12.0**
- Stack: Tauri 2, Rust 2021, React 19, TypeScript, Vite
- Current config schema version: **29**

---

## Screenshots

The main window includes the overview, event history, and categorized settings pages. The tray popup is optimized for quick quota checks.

<p align="center">
  <img src="assets/screenshots/readme-zh-overview.png" alt="QuotaBarWin overview screenshot" width="49%">
  <img src="assets/screenshots/readme-zh-settings-providers.png" alt="QuotaBarWin Add Provider page with its installed providers list" width="49%">
</p>

<p align="center">
  <img src="assets/screenshots/readme-zh-settings-general.png" alt="QuotaBarWin settings General category screenshot" width="49%">
  <img src="assets/screenshots/readme-zh-settings-notification.png" alt="QuotaBarWin settings Notifications category screenshot" width="49%">
</p>

<p align="center">
  <img src="assets/screenshots/readme-zh-events.png" alt="QuotaBarWin event history screenshot" width="49%">
  <img src="assets/screenshots/readme-zh-tray-popup.png" alt="QuotaBarWin tray popup screenshot" width="42%">
</p>

---

## Quick Start

The QuotaBarWin release package does not include your account credentials and does not enable any service account by default. The app is configured with the QuotaBarWin-maintained remote Provider source, and Settings loads installable Providers from this registry:

[QuotaBarWin-maintained Provider registry](https://raw.githubusercontent.com/Shawlaw/QuotaBarWin/main/examples/remote-providers/registry.json)

**Security notice: only install and use Providers you trust. `builtin-js` can access only manifest-declared environment values, files, and network origins; external-runtime Providers run with the permissions of their own runtime. Project-maintained Providers bundled with the release only read the credentials you enter and save for them; you never have to install the ones you do not need, and installed ones can be removed in Settings.**

The release package embeds the project-maintained Provider scripts in the executable. First launch is equivalent to having fetched the `main` registry above once: opening the **Add Provider** page lists every embedded Provider offline, and clicking **Install / Add account** walks you through the guided setup — no network access or manual refresh needed first; upgrades add newly embedded Providers to that catalog automatically. Updates for installed Providers are still checked and applied manually from the `main` registry. Bundled Providers: Kimi Coding Usage, BigModel Coding Plan, Codex Usage, OpenCode Go, DeepSeek Balance, and 光阴似箭 (Time Flies).

The same guide is available in the app at any time: **Settings → "Open guide" at the bottom of the navigation rail** opens it in the system browser (the page is bilingual with a built-in language switch).

### 1. Install And Run

1. Download the Windows portable zip from GitHub Releases and extract it to any folder.
2. Run `QuotaBarWin.exe`. For the portable zip, config, logs, secrets, and Provider cache are stored beside the exe by default.
3. Project-maintained example Providers use the embedded `builtin-js` runtime, so installing and refreshing them does not require Node.js. A third-party Provider needs `node`, `python`, `pwsh`, `bash`, or another executable only when its manifest declares that runtime.

### 2. Choose A Project-Maintained Provider

The QuotaBarWin-maintained Providers currently include these manifests; release packages embed their scripts, while the actual installable list is still loaded from the registry:

| Manifest ID | Display name | What it monitors | Common credential / config |
|---|---|---|---|
| `kimi-coding` | Kimi Coding Usage | Kimi coding quota usage | `KIMI_API_KEY` |
| `bigmodel-coding-plan` | BigModel Coding Plan | Zhipu / BigModel coding plan quota | `BIGMODEL_API_KEY` |
| `codex-usage` | Codex Usage | ChatGPT / Codex 5h and weekly usage | One choice per account in setup: independent ChatGPT sign-in with automatic renewal, local Codex credentials, or manually entered credentials. See section 5 for proxy settings. |
| `opencode-go` | OpenCode Go | OpenCode Go subscription 5h, weekly, and monthly quota | `OPENCODE_GO_API_KEY` (create it on the Go page in the OpenCode Console; percentages only, no balance). |
| `deepseek-balance` | DeepSeek Balance | DeepSeek pay-as-you-go balance | `DEEPSEEK_API_KEY`, with optional reference total, low-balance threshold, and currency. |
| `commandcode` | Command Code | Command Code subscription rolling 5h and weekly limits plus monthly credits | `COMMANDCODE_API_KEY` (create it in Command Code Studio); when empty the local `~/.commandcode/auth.json` is read, overridable through `COMMANDCODE_AUTH_FILE`, and the monthly allowance can be set with `COMMANDCODE_MONTHLY_CREDITS`. |
| `time-flies` | 光阴似箭 (Time Flies) | Minutes remaining today, this week, this month, and this year | None; uses only the local timezone and current time. |

### 3. Install Or Configure A Provider

**Before installing, confirm that the source is trusted. Provider scripts run on your machine, can read the tokens, API keys, cookies, account IDs, and other credentials configured for them, and can access the network.**

Release packages already embed the project-maintained Providers: the first launch materializes them into the add-provider catalog, so they are ready to install offline.

The **Installed providers** section at the top of **Add Provider** lists every installed instance, including those installed from a local manifest or manifest URL. Here you can configure Providers, add accounts, check for and apply updates, and remove Providers. Click **Save** after changing an instance’s enabled checkbox.

1. Open **Settings → Providers → Add Provider**, pick the Provider you want, and click **Install** (or **Add account**) to enter its account and credentials.
2. To add another Provider, or another account for an existing one, open **Settings → Providers → Add Provider** again.
3. The Add page loads the QuotaBarWin-maintained Provider source by default. If the list is empty, open **Manage Source** and paste the registry URL above. The first load and every explicit **Refresh List** action download the registry, manifests, and provider scripts, then retain the successfully validated content in a local cache.
4. Later visits prefer the last successfully cached catalog and show its cache time instead of checking for a newer version online. Click **Refresh List** when you want new upstream content. A failed refresh keeps the previous cached list. Catalog installs and **Add account** on catalog cards both prefer this cache, so either action can continue while offline after a successful cache download.
5. Click **Install** on the Provider you want. The app opens that account's setup form, and the new instance starts disabled. Click **Done** or go back from setup to see it on the **Add Provider** page.
6. If you already have a manifest URL or local path, enter it under **Custom install**. When you click **Add account** under **Installed providers**, the app uses the saved manifest address and prefers a catalog cache entry for that same address when available.

### 4. Configure Credentials

After installation, enter the account name and required API Key in the form, then click **Save and test**. On success the Provider is enabled automatically and shows a short quota preview. On failure, the safely saved configuration is retained and the form offers a retry path.

**Sign in with a device code:** Providers that need an account sign-in (today Codex Usage) offer **Sign in with ChatGPT** on the setup page. Click **Sign in**, copy the device code, open the verification page, and enter it; once you finish, the app stores the sign-in and renews it, so Codex Desktop or the CLI does not have to run on the machine. When a local `~/.codex/auth.json` is detected the page selects **Local Codex credentials** by default; choose **Sign in with ChatGPT** to switch. The runtime proxy is used for the sign-in and its renewal as well; see section 5.

The normal path does not require creating a `secrets` directory or txt file, entering `${secret:...}`, or editing raw environment variables. The app writes every account's secret automatically to:

```text
<config-dir>\secrets\providers\<provider-instance-id>\<parameter-name>.txt
```

The main config stores only the `${secret:providers/<provider-instance-id>/<parameter-name>}` reference, and existing secret values are never shown in the UI. These files are encrypted with Windows data protection (DPAPI) by default, and the ciphertext can only be decrypted by the current Windows account — after copying the configuration directory to another PC or account (including portable installs moved between machines), re-enter the secrets in Provider settings. The **Secret security** section under **Settings → Advanced** can enable or disable encryption and migrate existing files at any time. The migration also covers user-managed `secrets\NAME.txt` files (see the secret placeholders below): once encrypted they still resolve through the same `${secret:NAME}` placeholder, but they can no longer be edited directly in a text editor — disable encryption in Settings first to restore plaintext. When encryption is already enabled but plaintext secret files remain (for example left over from an earlier upgrade), Secret security additionally offers an "Encrypt remaining plaintext secrets" one-click migration. Users upgrading from older versions see a one-time confirmation prompt on first launch asking whether to migrate existing plaintext secrets; choosing "Not now" keeps plaintext storage, and encryption can still be enabled later in Settings.

**Advanced compatibility:** existing `${secret:NAME}`, `${env:NAME}`, `${file:C:\path\secret.txt}`, literal values, and the raw **Environment variables** editor remain available for third-party Providers and automation. Upgrading never forces a migration.

### 5. Proxies

When Codex usage needs a proxy, set it in the Provider form's **Advanced settings**. Existing raw environment-variable configuration also remains valid, for example:

```text
HTTPS_PROXY=http://127.0.0.1:7890
```

The embedded runtime host handles Codex usage proxies: Provider `QBWIN_PROXY_URL` takes priority and the project-wide proxy is the fallback. When the project proxy is set to System, it reads the Windows process `HTTPS_PROXY` / `HTTP_PROXY` environment. Supported protocols are `socks5:`, `socks5h:`, `http:`, and `https:`. An installation-source proxy is used only to download registries, manifests, and scripts. For complete request, auth, and proxy notes, see [`examples/remote-providers/codex-usage/api.en.md`](examples/remote-providers/codex-usage/api.en.md).

Use **Settings → Advanced → Network proxy → Test proxy** to test the current, even unsaved, proxy settings. The default target is the GitHub homepage. If an enterprise network or GitHub restriction makes that unsuitable, expand the advanced option and enter another HTTPS URL for this test only. The target is not saved, response content is discarded, and raw transport errors are not shown.

### 6. Multiple Accounts

Find the same Provider in the recommended catalog or under **Installed providers** and click **Add account**. Each new account gets its own Provider instance and managed secret directory. Advanced users can keep their own `${secret:...}` / `${env:...}` / `${file:...}` mappings.

### 7. Save And View

Click **Save and test** in the setup form. On success, click **Done** to go back. Providers left in **Pending setup** are excluded from background refreshes. Use **Save** (or Ctrl+S) for general settings and advanced raw configuration.

---

## Local Integration API

Enable the HTTP API under **Settings → Advanced → Local Integration API**. When enabled, it listens only on the loopback address by default: `http://127.0.0.1:41833`. Local automation, scripts, browser extensions, and other desktop tools can consume the normalized quota snapshot directly instead of exchanging files in the application directory.

- `GET /v1/health` reports service and snapshot availability.
- `GET /v1/snapshot` returns the latest normalized quota snapshot.
- `POST /v1/refresh` schedules a refresh; read the snapshot afterwards.

The default loopback listener is reachable only from the same computer and does not require authentication. In the same settings page, you can disable it, change its port, bind it to one or more active network interfaces with IPv4 or IPv6 addresses, or listen on every active interface; network modes keep `127.0.0.1` available without a token by default. When loopback remains selected, an empty external-interface selection is valid and runs as a local-only service. Before enabling non-loopback addresses, save either a manually entered or randomly generated Bearer token in the settings page. Network listener settings cannot be saved until a token exists; a saved token is shown in masked form and can be copied, replaced, or rotated. It is never written to the main configuration, logs, or API responses. This API exposes only read-only snapshots and refresh scheduling: it cannot change Providers, settings, or credentials.

See the [Local Integration API guide](docs/local-integration-api.en.md) for requests, responses, and security boundaries.

---

## Event History And Notifications

The **Events** tab in the main window is an in-app event history that records:

- application starts and applied application updates;
- quota resets, quota expiry-time changes (a rolling window that consumed nothing), unexpected mid-cycle quota recoveries, quota exhaustion, and quota dropping below the warning threshold;
- Provider refresh failures and recoveries.

Events are detected by diffing consecutive snapshots after each refresh; transient spikes go through a confirmation pass first, so only confirmed transitions are recorded. Quota resets are only recorded for windows that actually consumed quota in the previous cycle; an idle rolling window at 0% is instead recorded as a low-severity "quota expiry time changed" event (info level, excluded from notification defaults, but selectable in the notification settings), a provider that temporarily stops reporting its reset time right after a boundary does not lose the reset event, a window that rolls earlier than previously announced (reset time moved and quota emptied) still counts as a reset, and "unexpected recovery" is reserved for quota returning mid-cycle while the reset time is unchanged. The history supports category filters, manual refresh, and one-click clearing. It is stored locally next to the active configuration (`events.quotaBarWin.json`, capped at 200 entries) and never contains Provider metadata or credentials.

Under **Settings → Notifications** you can enable two delivery channels (both off by default):

- **Windows notifications**: shows a toast for the selected events, with the local event time (`MM-DD HH:mm`) appended to the body; the portable build registers the app's AppUserModelID in the current user's registry, so no installer is required, and turning the channel off automatically removes that local registration.
- **Webhook**: supports multiple endpoints (each with its own URL, body template, and timeout); events fan out to every enabled endpoint and one failing endpoint never blocks the others. By default, POSTs the selected events as a JSON batch to your endpoint. The URL supports `${secret:NAME}`, `${env:NAME}`, and `${file:...}` placeholders (for example, keep token-bearing webhook addresses in your `secrets` folder), follows the global proxy settings, and has a configurable timeout; delivery failures are only written to redacted local logs. You can also configure a custom body template: each selected event is then rendered and delivered as its own request, with placeholders such as `{{message}}` (the localized notification text including the event time), `{{eventType}}`, `{{providerName}}`, `{{windowLabel}}`, `{{occurredAt}}`, and `{{eventJson}}`; a rendered body that parses as JSON is sent as JSON, otherwise as plain text. Leave the template empty to keep the JSON batch format. The full placeholder list, the default JSON batch schema, and per-platform template examples are documented in the built-in guide (offline HTML, Chinese and English) opened via the button next to the template field in Settings.

Notifications arrive on the **next refresh** after a change happens (default interval 300 seconds, adjustable in settings); nothing is sent retroactively while the app is not running. A webhook sends your quota event data to an external address you choose, so only point it at services you trust.

Notifications can also be turned off per provider: expand a provider under **Settings → Providers** and toggle "Send notifications for this provider's events" (participating by default; a provider's manifest may carry a different initial default at install time, after which the choice is yours and updates never overwrite it). Turning it off only affects delivery — that provider's events are still recorded in the local event history.

---

## Agent / CLI

The portable release also includes `QuotaBarWin.Cli.exe`. It reuses installed Providers, credentials, and configuration to give agents and scripts JSON-only quota queries and threshold decisions. It does not open a window or tray, or start another desktop-app instance.

For example, have an agent refresh Codex's five-hour window before a quota-intensive step:

```powershell
.\QuotaBarWin.Cli.exe check --provider codex-usage --window 5h --min-remaining-percent 20
```

Exit code `0` means work can continue, `10` means the quota is below the threshold and work should be deferred or switched, `11` means the data cannot be safely assessed (for example, a stale Provider), and `20` means refresh or configuration failed. The default is a live refresh; explicitly pass `--cached` to read only the latest disk snapshot.

See the [Agent / CLI Guide](docs/cli.en.md) for commands, JSON output, and agent orchestration examples. `resetAt` is a Provider-reported reset or suggested recheck time, not a guarantee that quota will be full then.

The CLI can also validate Provider configuration, manifest, source checksum, and runtime before installation or during troubleshooting: `QuotaBarWin.Cli.exe validate --provider codex-usage`. See the Provider validation section of the guide.

---

## Core Features

- Shows quota windows, remaining usage, reset times, status, and progress bars per Provider.
- Includes a local HTTP API and a JSON CLI for agents and scripts, with refresh, cached reads, and remaining-percent threshold decisions.
- Supports per-Provider manual refresh and global interval-based auto refresh. If a refresh fails, the app keeps displaying any cached quota and marks it as stale.
- Providers refresh concurrently (up to 8 at a time) and each account updates as soon as it finishes. Opening the tray popup or the main window shows the cached quota immediately instead of waiting for the whole batch; screenshots, scrolling, and settings stay usable during a refresh. Changing an account's credentials or Provider source drops that account's old data and fetches it again right away.
- Device-code sign-in: Providers that need an account can be signed in to from the setup page, the device code is copied with one click, and the app stores the sign-in encrypted and renews it, so Codex Usage no longer depends on a running Codex on the machine.
- In-app event history records app starts/updates, quota resets/unexpected recoveries/exhaustion/low quota, and Provider failures/recoveries; stored locally, filterable, and clearable.
- Supports event notifications via Windows toasts (body includes the event time) and webhooks (JSON POST, with an optional custom body template), with per-event-type selection and a test-notification button.
- Includes Windows tray integration, hidden startup, single-instance behavior, and a resizable tray popup.
- Recovers from UI process failures on its own: a window whose renderer crashed or stayed unresponsive is reloaded automatically, and when the shared WebView2 browser process exits, the main window and the tray popup are rebuilt in place while background refresh, the scheduler, and the Local API keep running; if the rebuild fails, the app restarts itself. Automatic recovery runs at most 3 times in 10 minutes and then stops retrying — choose **Restart QuotaBarWin** from the tray menu to recover by hand. When the renderer cannot answer, the main window's close button still hides the window to the tray. The failure kind, reason, and exit code are written to `quotabarwin.log` under the `webview` source.
- The tray popup can copy one Provider's display or all Provider displays as an image with the app icon, name, version, capture time, and the cards' shadow styling. Camera actions fade in on hover or keyboard focus, and images go directly to the clipboard without being saved as files. Each Provider's details offer a permanent per-provider screenshot opt-out (the Provider stays visible in the tray popup itself). When a reset time uses a weekday-and-time label, hovering reveals the full local date and time.
- The Settings page is organized into Provider / General / Notifications / Application update / Advanced categories: General keeps the refresh interval, display mode, language, theme, and launch-at-startup; the low-quota warning threshold is edited under Notifications, with a summary and shortcut in General; the network proxy, local integration API, secret security, config storage, and logging live under Advanced. The theme follows Windows by default and can be fixed to light or dark.
- Supports AppData storage and portable mode. Portable mode keeps config, logs, secrets, and cached remote providers beside the exe.
- Supports enabling and disabling Providers, custom ordering, window visibility, and custom window labels. The main window and tray popup apply display-only changes as soon as you save.
- Installs Providers from remote registries/manifests with caching, SHA-256 verification, and update checks.
- Supports global and per-Provider proxies with HTTP and SOCKS5, including a pre-save global proxy connectivity test.
- Supports secret placeholders so real credentials do not need to be stored directly in config or logs.
- Suppresses the WebView default page context menu (including easy-to-misclick entries like Reload); right-clicking editable fields keeps the system cut/copy/paste menu, and shortcuts such as Ctrl+C still work.

---

## Provider Model

QuotaBarWin keeps one public data abstraction: **Provider**.

User-facing Providers are installed from remote registries/manifests. Provider scripts can use API calls, CLI tools, JSON parsing, text parsing, or other internals, but the UI only consumes normalized `AppSnapshot`, `ProviderSnapshot`, and `QuotaWindow` data.

Provider configuration type:

| Kind | Source | Notes |
|---|---|---|
| `remote` | Cached Provider script | Installed from a registry/manifest. Project-maintained Providers use embedded `builtin-js`; `node`, `python`, `pwsh`, `bash`, and absolute executable paths remain supported. |

---

## Runtime And Software Dependencies

QuotaBarWin has three separate dependency surfaces: the app itself, remote Providers, and the development environment.

| Scenario | Required software | Notes |
|---|---|---|
| Running the released `QuotaBarWin.exe` / `QuotaBarWin.Cli.exe` | Windows; the GUI needs Microsoft Edge WebView2 Runtime | The portable zip contains the desktop app and CLI. The CLI does not require WebView2. Neither requires users to install Node.js, npm, Rust, or the Tauri CLI. |
| Installing / running remote Providers | No extra software for `builtin-js`; matching software for any other runtime | `builtin-js` uses embedded QuickJS, and every project-maintained Provider currently uses it. External runtimes are resolved from `PATH` or an absolute path and validated during install / update; a Provider declaring `"runtime": "node"` needs a working `node`. |
| Developing, testing, or building this repo | Node.js 22+, npm, Rust stable / Cargo, Windows MSVC build tools | `package.json` requires `node >=22`, and the release workflow also uses Node 22. `npm run tauri ...` and `cargo test ...` need the Rust toolchain; full E2E also needs `tauri-driver`. |

External-runtime Provider scripts may also call additional CLIs or read local credential files. Those are not universal QuotaBarWin dependencies and should be documented by the individual Provider. `builtin-js` provides neither subprocesses nor arbitrary file access; see the [remote Provider guide](docs/remote-provider-guide.en.md#embedded-javascript-runtime-builtin-js).

---

## Config And Privacy

Windows AppData config:

```text
%APPDATA%\QuotaBarWin\config.quotaBarWin.json
```

Portable config, when portable mode is enabled:

```text
<app-exe-dir>\config.quotaBarWin.json
```

Remote provider script cache:

```text
%APPDATA%\QuotaBarWin\providers\remote\<provider-id>\
```

In portable mode, the remote provider cache is stored beside the exe with the rest of the portable data. The cache always resolves beside the active config directory: switching storage modes migrates existing Provider caches (a migration or config-write failure rolls back to avoid a partial move), while regular startups only rebind the recorded cache paths to the active directory and never move files. A missing or corrupted cache directory is re-downloaded automatically from the configured manifest URL on the next refresh.

Secret placeholders:

- `${secret:NAME}`: reads `<config-dir>\secrets\NAME.txt`, then falls back to the environment variable `NAME`. The file may hold plaintext or a DPAPI-encrypted payload migrated through the "Secret security" settings; both formats resolve the same way.
- `${env:NAME}`: reads the environment variable `NAME`.
- `${file:C:\path\secret.txt}`: reads a local file and trims surrounding whitespace.

For multiple accounts on the same provider, set each account instance's
Environment variables to map the script's env var to a different secret, such as
`KIMI_API_KEY=${secret:KIMI_WORK_API_KEY}`, which reads
`<config-dir>\secrets\KIMI_WORK_API_KEY.txt`. See
[`docs/remote-provider-guide.en.md`](docs/remote-provider-guide.en.md#local-config-and-secrets).

Do not put real API keys, tokens, cookies, account IDs, or proxy credentials in code, docs, fixtures, or tests.

---

## Development

Before starting, make sure the development prerequisites above are installed.

Install dependencies:

```powershell
npm install
```

Run the browser preview:

```powershell
npm run dev
```

Run the Tauri desktop app:

```powershell
npm run tauri dev
```

Preview the application-update UI (it does not make a network request, download anything, or modify the update cache):

```powershell
$env:QBWIN_DEMO_APP_UPDATE="1"
npm run tauri -- build --features update-preview --no-bundle
& .\src-tauri\target\release\quotabarwin.exe
```

Open the main window or tray popup after startup. About 700ms later, one simulated update notice lets you try the entrance animation, **Go to update**, and **Later**. Set the environment variable to `manual` instead to start without a notice; **Settings → Application update → Check for updates** will then simulate the update discovery, which is useful for verifying that the main window and tray popup synchronize a manual result. Normal Release builds do not include this preview capability; only an internal build made explicitly with the `update-preview` feature reads this environment variable.

Build frontend assets:

```powershell
npm run build
```

Run tests:

```powershell
npm run test -- --run
cargo test --manifest-path src-tauri/Cargo.toml
```

Check icons:

```powershell
npm run icons:check
```

The E2E runner uses `tauri-driver` and WebDriverIO. For daily development, use the isolated Dev channel; it can run alongside both the release app and a normal Dev build:

```powershell
npm run e2e:dev
```

To rehearse the release identity, run:

```powershell
npm run e2e
```

Install `tauri-driver` first if needed:

```powershell
cargo install tauri-driver --locked
```

Note: E2E is currently an optional maintainer check and does not replace the regular build and unit test checks above. `e2e:dev` uses the dedicated `com.quotabarwin.app.dev.e2e` identity and `target/e2e-dev` build directory. It follows Dev behavior and writes its temporary portable config and local remote Provider cache independently, never reading or overwriting release or normal Dev config. Its results are reliable for UI and Provider workflow regression coverage, but do not cover release-only behavior such as the production identity/AUMID, autostart, or application updates. `npm run e2e` builds the release app; quit all other QuotaBarWin instances first so Tauri single-instance behavior cannot redirect startup to an existing process. Set `QBWIN_E2E_KEEP_ARTIFACTS=1` when debugging to keep temporary files.

The automatic recovery from UI process failures has a live check of its own, without `tauri-driver`: build the Dev binary with `npm run tauri:preview`, then run `npm run smoke:webview-recovery`. The script starts that Dev instance, ends its WebView2 browser and renderer processes in several ways, presses close, and verifies the app log, process tree, and rendered window after each step. It only accepts a binary under `src-tauri/target`, so it never affects the release app or another Dev instance.

---

## Build And Release

Local release exe build:

```powershell
npm run tauri -- build --no-bundle
```

Windows releases are produced by `.github/workflows/release.yml`. The current release workflow builds `QuotaBarWin.exe`, `QuotaBarWin.Cli.exe`, and `QuotaBarWin.Updater.exe`, then packages them as a portable zip with this filename format:

```text
QuotaBarWin_<version>_windows_x64_portable_<commit>.zip
```

The zip includes `quotabarwin.portable`, so extracted releases use portable config beside the executable by default. On `v*` tags, the zip is uploaded as a GitHub Release asset and the matching `CHANGELOG.md` section becomes the Release notes; the same notes (Chinese plus the English counterpart) are also committed back to the `main` branch as `updates/notes/<version>.md` / `<version>.en.md`, and the update manifest's `notesUrl` points at that raw file so the in-app application-update settings page can render it. Manual workflow runs keep the zip as an Actions artifact.

### Application-update release setup

Application updates use DeskFoundry's `desktop-updater`. The client reads signed `updates/stable.json` and `.sig` data from GitHub Raw and downloads the ZIP from GitHub Releases. It replaces only allow-listed executables; the `quotabarwin.portable` marker, configuration, logs, secrets, Provider caches, and user files are retained.

Before enabling the first production update, maintainers must create a distinct QuotaBarWin Ed25519 key as described in the [DeskFoundry portable-update guide](https://github.com/Shawlaw/DeskFoundry/blob/main/docs/portable-update-guide.md). Store the private key as repository Actions secret `DESKTOP_UPDATE_PRIVATE_KEY`, and set its public key as repository variable `QUOTABARWIN_UPDATE_PUBLIC_KEY`. The Release workflow compiles that public key into the client, packages `QuotaBarWin.Updater.exe`, and uses the fixed `DeskFoundry@v0.1.4` Action to sign and commit the Raw update pointer; before doing so, the Action verifies that the secret private key matches this public key. `desktop-update.toml` defines only the ZIP replacement allow-list.

---

## Install And Uninstall

Install: download the portable zip from GitHub Releases, extract it to any folder, and run `QuotaBarWin.exe`.

The first release containing the updater must still be installed manually. Later releases can be checked from **Settings → Application update** and installed with **Download and restart to update**.

**Settings → Application update** enables automatic checks by default. Once after 08:00 local time each day, the first opening of either the main window or tray popup checks in the background; if a check temporarily fails, the app retries later. When a new version is found, whether automatically or manually, both windows show an update notice; **Later** closes it and silences that version. **Go to update** opens Settings and focuses the **Application update** section so the user can continue with **Download and restart to update**. Download always uses the signed candidate represented by the notice, rather than a version that may be published later; manually checking again refreshes that candidate. Automatic checks never download, install, or restart the app. Users can turn this feature off at any time in Settings.

Uninstall: quit QuotaBarWin from the tray menu, then delete the extracted folder.

The portable zip stores settings, logs, secrets, and cached remote Providers in the extracted folder by default. If you previously used AppData mode, you can also remove `%APPDATA%\QuotaBarWin`.

---

## Troubleshooting

- If quota data stops updating, first check whether the Provider is enabled in settings, then try a per-Provider refresh or global refresh.
- If remote Provider installation or update fails, check the registry/manifest URL, network proxy, and SHA-256 checksum.
- If a Provider needs credentials, prefer secret placeholders instead of writing secrets directly into config.
- When reporting an issue, include the relevant time range from the app log and manually remove sensitive information.

---

## Open Source

- License: [MIT](LICENSE)
- Contribution flow: [CONTRIBUTING.md](CONTRIBUTING.md)
- Security vulnerability reporting: [SECURITY.md](SECURITY.md)
- Code of Conduct: [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)

Before opening an issue or pull request, make sure it does not include real API keys, tokens, cookies, account IDs, sensitive log excerpts, or proxy credentials.
