# Codex Usage API Notes

Default documentation is Simplified Chinese: [`api.md`](api.md).

This file documents the request, response shape, and field mapping used by `codex-usage/provider.js` (`builtin-js`). It describes the example provider implementation, not a stable public third-party API contract. If the API changes, update the script and this document together.

## Request

| Item | Value |
|------|-------|
| Method | `GET` |
| URL | `https://chatgpt.com/backend-api/wham/usage` |
| Auth | `Authorization: Bearer <access token>` |
| Fixed header | `User-Agent: QuotaBarWin/1.1` |
| Optional header | `ChatGPT-Account-Id: <account id>` |
| Timeout | Provider instance `timeoutSeconds` (30 seconds by default) |

## Sign-in and credentials

In Codex Usage setup, **Credential source** is a choice between three: **Sign in with ChatGPT**, **Local Codex credentials** (`~/.codex/auth.json`), and **Enter manually**. The selected option opens its own controls, and after saving the run uses that source only. While nothing has been chosen (configurations that were upgraded), the automatic order applies: ChatGPT sign-in, manually entered credentials, then the local file. When `~/.codex/auth.json` is detected as the page opens, **Local Codex credentials** is selected by default and reported as detected and in use; to switch to the independent sign-in, choose **Sign in with ChatGPT**.

After choosing **Sign in with ChatGPT**, press the sign-in button, open the OpenAI device authorization page in a browser, and enter the code shown in the app. If prompted, enable device code authorization in ChatGPT's security settings. After authorization, choose **Save and test** to read the account's quota. Users of custom gateways can authorize the ChatGPT account they want to monitor separately.

The app host sends device authorization and token renewal requests to `auth.openai.com` following the steps this manifest's `auth` block declares, and stores the session per Provider instance using Windows DPAPI. It renews access tokens near expiry or when the usage endpoint rejects the old token, and saves any rotated credentials before reading usage. Sign in again from setup after expiration or revocation. With the `auth:session` permission the script reads usage through `qb.auth.request()`: the host attaches the session's headers, the access token never enters the script, and the host code has no logic specific to this Provider. The endpoints, client id, field mapping, and setup-page texts all live in this manifest.

The choice is stored in `CODEX_CREDENTIAL_SOURCE` as `chatgpt`, `local`, or `manual`. Manually entered credentials are `CODEX_ACCESS_TOKEN` (optionally with `CODEX_ACCOUNT_ID`) or the auth file at `CODEX_AUTH_FILE`. Both the local and the manual path read `tokens.access_token` and `tokens.account_id` from an auth file and rely on the original credential source for renewal; the local one is renewed only while Codex Desktop or the CLI runs, and the page suggests the ChatGPT sign-in once it has expired.

The runtime proxy applies to device authorization, renewal, and quota reads. Provider `QBWIN_PROXY_URL` takes priority, with the project-wide proxy as fallback. An installation-source proxy is used only to download registries, manifests, and scripts. Supported proxy protocols are `socks5:`, `socks5h:`, `http:`, and `https:`.

## Response Shape

The current parser depends on these fields:

```json
{
  "plan_type": "plus",
  "credits": {
    "granted": 100,
    "used": 12
  },
  "rate_limit": {
    "primary_window": {
      "used_percent": 32,
      "reset_after_seconds": 7200,
      "limit_window_seconds": 18000
    },
    "secondary_window": {
      "used_percent": 18,
      "reset_at": 1781913600,
      "limit_window_seconds": 604800
    }
  }
}
```

`reset_at` is Unix epoch seconds. If `reset_at` is absent but `reset_after_seconds` is present, the script adds that relative value to the current time and emits ISO time.

## Field Mapping

| Raw field | Output | Notes |
|-----------|--------|-------|
| `rate_limit.*_window.limit_window_seconds` | `windows[].id` | Prefer `18000` seconds for `5h` and `604800` seconds for `weekly`, without trusting primary / secondary position. |
| `rate_limit.primary_window` / `secondary_window` | `windows[]` | When `limit_window_seconds` is missing or unknown, retain the legacy mapping: primary is `5h`, secondary is `weekly`. |
| `used_percent` | `windows[].usedPercent` | Converted to a number. |
| `100 - used_percent` | `windows[].remainingPercent` | Remaining percentage, floored at 0. |
| `reset_at` | `windows[].resetAt` | Unix epoch seconds converted to ISO time. |
| `reset_after_seconds` | `windows[].resetAt` | Current time plus relative seconds, converted to ISO time. |
| `plan_type` | `metadata.planType` | Account plan type. |
| `credits` | `metadata.credits` | Preserved as returned. |

The Codex usage API currently reports percentages rather than absolute counters, so the script keeps `used` and `limit` as `null` and sets `unit` to `percent`.

## Output Windows

| Window ID | Label | Source |
|-----------|-------|--------|
| `5h` | `5h` | Window with `limit_window_seconds = 18000`; falls back to `primary_window` when absent. |
| `weekly` | `Weekly limit` | Window with `limit_window_seconds = 604800`; falls back to `secondary_window` when absent. |

## Errors And Status

- When the selected source has no usable credentials (ChatGPT chosen without a sign-in, or the local file chosen while `~/.codex/auth.json` is missing), the Provider says what is missing instead of falling back to another source, and points back to the choice.
- Non-`200` responses throw `Codex usage API returned <status>`.
- Invalid JSON throws a parse error.
- At least one window with a valid usage percentage yields `status: "ok"`. With no usable windows, the provider returns `status: "error"` so the app can keep displaying cached quota.

## Local References

- Script: [`provider.js`](provider.js)
- Manifest: [`provider.json`](provider.json)
- Output contract: [`../../../docs/remote-provider-guide.md`](../../../docs/remote-provider-guide.md)
