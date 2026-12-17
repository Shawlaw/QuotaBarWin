# Remote Provider Examples

Default documentation is Simplified Chinese: [`README.md`](README.md).

These are complete, hostable remote provider examples for QuotaBarWin.

## Structure

Each subdirectory contains:

- `provider.json` — the remote provider manifest.
- `provider.js` — the `builtin-js` source script used by project-maintained Providers.
- `api.md` — request, response, field mapping, and fixture notes for the provider.
- `api.en.md` — English version of `api.md`.

`manifest.example.json` is a standalone, minimal manifest template you can copy when creating your own provider. Keep schema 2 and `minAppVersion` for `builtin-js`; otherwise the new Provider is rejected. This lets older apps stop safely before downloading an incompatible script.

`registry.json` lists all example providers. With the default source enabled, open **Settings → Providers → Add Provider** to install bundled examples offline. To test your own copy, add a source as described below.

## Providers

The top-level README is only an index. Each provider directory's `api.md` records the request, response, and field mapping used by the current example script. Update that API note whenever `provider.js` changes.

| Provider | Data source | Required env var | API notes | Description |
|----------|-------------|------------------|-----------|-------------|
| `kimi-coding` | `GET https://api.kimi.com/coding/v1/usages` | `KIMI_API_KEY` | [`api.md`](kimi-coding/api.md) / [`EN`](kimi-coding/api.en.md) | Kimi coding quota usage. |
| `bigmodel-coding-plan` | `GET https://open.bigmodel.cn/api/monitor/usage/quota/limit` | `BIGMODEL_API_KEY` | [`api.md`](bigmodel-coding-plan/api.md) / [`EN`](bigmodel-coding-plan/api.en.md) | Zhipu/BigModel coding plan quota. |
| `codex-usage` | `GET https://chatgpt.com/backend-api/wham/usage` | none by default | [`api.md`](codex-usage/api.md) / [`EN`](codex-usage/api.en.md) | ChatGPT/Codex 5h and weekly usage. `CODEX_CREDENTIAL_SOURCE` picks one of three credential sources: the ChatGPT sign-in, the local `~/.codex/auth.json`, or manually entered `CODEX_ACCESS_TOKEN` / `CODEX_AUTH_FILE`. Supports runtime proxy injection via `QBWIN_PROXY_URL`. |
| `opencode-go` | `GET https://opencode.ai/zen/go/v1/usage` | `OPENCODE_GO_API_KEY` | [`api.md`](opencode-go/api.md) / [`EN`](opencode-go/api.en.md) | OpenCode Go subscription 5-hour, weekly, and monthly quota usage. Percentages only, no balance; create the API key on the Go page in the OpenCode Console. |
| `deepseek-balance` | `GET https://api.deepseek.com/user/balance` | `DEEPSEEK_API_KEY` | [`api.md`](deepseek-balance/api.md) / [`EN`](deepseek-balance/api.en.md) | DeepSeek pay-as-you-go balance. Optional `DEEPSEEK_BALANCE_REFERENCE_TOTAL`, `DEEPSEEK_BALANCE_WARNING`, and `DEEPSEEK_BALANCE_CURRENCY`; append `_CNY` or another currency code for per-currency overrides. |
| `commandcode` | `GET https://api.commandcode.ai/alpha/billing/credits` | `COMMANDCODE_API_KEY` | [`api.md`](commandcode/api.md) / [`EN`](commandcode/api.en.md) | Command Code subscription rolling 5-hour and weekly limits plus monthly credit balance. Without a key it reads the local CLI login at `~/.commandcode/auth.json`; the monthly denominator comes from the plan table or `COMMANDCODE_MONTHLY_CREDITS`, and without one only the remaining credits are shown. |
| `time-flies` | Local timezone and current time | none | [`api.md`](time-flies/api.md) / [`EN`](time-flies/api.en.md) | Shows the remaining minutes in the current day, week, month, and year without network access or account credentials. |

## Usage

1. Upload the whole `remote-providers/` directory to a static host (e.g., GitHub Raw).
2. In QuotaBarWin, open **Settings → Providers → Add Provider** and click **Manage Sources**.
3. Click **Add Source**, enter the raw URL or local path of `registry.json`, test the source, and save.
4. Return to Add Provider, filter by source, verify the manifest address, and click **Install**. Choose **Add account** to reuse a manifest. Use distinct manifest addresses to test different implementations with the same ID.

For this repository, the hosted example registry URL is:

```text
https://raw.githubusercontent.com/Shawlaw/QuotaBarWin/main/examples/remote-providers/registry.json
```

For the manifest format and output contract, see [`docs/remote-provider-guide.md`](../../docs/remote-provider-guide.md).

## Parsing pattern

Each `provider.js` keeps provider-specific API parsing local to the script and returns the normalized `provider-snapshot-v1` object from `main(qb)`. They use manifest-permission-gated `qb.env`, `qb.fs`, and `qb.http` host capabilities and do not depend on Node.js.

Use this pattern when adapting the examples:

1. Fetch the raw API response with `qb.http.request()`; for a local file, declare and use an exact `fs:` permission.
2. Add a short comment showing the raw response shape that the parser expects.
3. Convert raw quota records into `windows[]` entries with stable `id`, readable `label`, numeric `used`/`limit` values where available, percentages, and ISO reset times.
4. Move provider-specific details such as plan level, model usage, account metadata, or raw status codes into `metadata`.
5. Keep credentials local. These examples call `qb.env.get("NAME")` for manifest-declared variables. In the normal flow, users enter credentials in the structured post-install form; QuotaBarWin writes instance-isolated managed secret files and injects them through the existing resolver instead of embedding secrets in remote source.

For multiple accounts on the same Provider, every instance gets its own
`<config-dir>/secrets/providers/<provider-instance-id>/` directory. Advanced
users can still edit raw `envVars` and map legacy `${secret:NAME}`,
`${env:NAME}`, or `${file:...}` expressions. See
[`docs/remote-provider-guide.en.md`](../../docs/remote-provider-guide.en.md#local-config-and-secrets).

## Stable window IDs

Provider window IDs are user-facing configuration keys. QuotaBarWin supports `visibleWindowIds` to choose which windows are shown and to display them in the configured order, and `windowLabelOverrides` to rename windows. Label overrides match `window.id` first, so keep IDs stable across provider releases.

Use `label` for friendly UI text only. It can be clearer, localized, or renamed later; it should not be the only stable identity. Prefer IDs derived from provider API semantics, such as `5h`, `weekly`, `300-minute`, `tokens-limit-6-1`, or `total-quota`, and avoid deriving IDs from translated labels or marketing copy.

Examples:

- BigModel maps `data.limits[]` to `windows[]`, with stable IDs like `tokens-limit-6-1`, plus `currentValue -> used`, `usage -> limit`, `percentage -> usedPercent`, and `nextResetTime -> resetAt`.
- Kimi maps the 300-minute `limits[].detail` entry to id `300-minute` with label `5h`, maps `usage` to id `usage` with label `Weekly limit`, and derives total quota usage from `totalQuota.limit - totalQuota.remaining`.
- Codex prefers `limit_window_seconds`: 18000 seconds maps to id/label `5h`, and 604800 seconds maps to id `weekly` with label `Weekly limit`, avoiding an API swap of primary / secondary positions. When the field is absent, it retains the legacy primary/secondary mapping. Because the API reports percentages, `used` and `limit` remain `null`.
- DeepSeek maps each `balance_infos[]` currency to a stable id like `balance-cny`. Because the API reports current balance rather than a quota limit, set optional local env vars such as `DEEPSEEK_BALANCE_REFERENCE_TOTAL_CNY=200` and `DEEPSEEK_BALANCE_WARNING_CNY=20` when you want a progress bar and absolute low-balance warning.

## Updating checksums

If you edit a source script, recompute the SHA-256 checksum and update `provider.json`:

```bash
sha256sum provider.js
```

Then set `checksums.source` to `sha256:<hex>`.

After editing `provider.json`, recompute its manifest checksum and update `registry.json`.
For manifest-only changes, raise `version` so installed accounts detect the update even when the script checksum stays the same. Update checks still require `checksums.source`.

After changing an example provider, run `npm run providers:bundle` to regenerate
the embedded bundle (`src-tauri/src/provider_bundle.json`).
`npm run providers:bundle:check` and `cargo test` verify it matches the examples
directory.
