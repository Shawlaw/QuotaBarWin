# Command Code Usage API notes

Chinese version: [`api.md`](api.md).

This document records the request, response shapes, and field mapping currently used by `commandcode/provider.js` (`builtin-js`). It describes this example provider, not a stable public contract for Command Code's internal endpoints; those belong to the official CLI and their fields can change. Update the script and this document together when the endpoint changes.

## Request

| Item | Value |
|------|-------|
| Method | `GET` |
| Host | `https://api.commandcode.ai` |
| Auth | `Authorization: Bearer <COMMANDCODE_API_KEY>` |
| Fixed headers | `Accept: application/json`, `User-Agent: QuotaBarWin/1.10`, `x-command-code-version: 1.54.2`, `x-cli-environment: production` |
| Timeout | The provider instance's `timeoutSeconds` (30 seconds by default) |

All four endpoints live on the **host root**, not under `/provider/v1`:

| Endpoint | Purpose | Failure behavior |
|---|---|---|
| `GET /alpha/whoami?limits=1` | Account identity; a team account's `org.id` scopes the other three endpoints | Degraded: requests skip the org scope |
| `GET /alpha/billing/credits` | `windowLimits.fiveHour` / `windowLimits.weekly` (`used` / `cap` / `exceeded` / `resetAt`) plus `credits.monthlyCredits` | **Required**: a failure fails the whole snapshot |
| `GET /alpha/billing/subscriptions` | `data.planId`, `data.status`, billing period start and end | Degraded: the monthly denominator falls back to an env override or shows no percentage |
| `GET /alpha/usage/summary` | Period totals for requests, tokens, and cost | Degraded: those totals are omitted |

The key comes only from provider configuration or a local CLI login: paste the Command Code API key into the post-install **Save and test** form, and the app stores it as an instance-isolated managed secret injected as `COMMANDCODE_API_KEY`. When no key is configured the script falls back to the CLI's `~/.commandcode/auth.json`, overridable through `COMMANDCODE_AUTH_FILE`, accepting `{"apiKey": "..."}`, `{"command-code": {"type": "api", "key": "..."}}`, and `{"key": "..."}`.

The host handles proxying: the provider Proxy URL wins, then the global proxy. Scripts never see proxy credentials. The install-source proxy is only used to download the registry, manifest, and script.

## Response shapes

`billing/credits` is the only source of quota windows; `used` and `cap` are credits:

```json
{
  "credits": {
    "belowThreshold": false,
    "creditThreshold": 0,
    "monthlyCredits": 69.62,
    "purchasedCredits": 0,
    "freeCredits": 0
  },
  "windowLimits": {
    "limited": true,
    "exceeded": null,
    "fiveHour": { "used": 0.38, "cap": 14, "exceeded": false, "resetAt": 1790453209051 },
    "weekly": { "used": 0.38, "cap": 35, "exceeded": false, "resetAt": 1791040009051 }
  }
}
```

`resetAt` is epoch milliseconds; `0` or missing means no window is currently running (that is how an idle rolling window answers), so the script omits the reset time instead of rendering 1970.

`billing/subscriptions` supplies the plan and the billing period:

```json
{
  "success": true,
  "data": {
    "status": "active",
    "cancelAtPeriodEnd": false,
    "currentPeriodStart": "2026-11-26T14:53:38.000Z",
    "currentPeriodEnd": "2026-12-26T14:53:38.000Z",
    "planId": "individual-goat"
  }
}
```

`usage/summary` is aggregated in 2–3 minute batches and therefore lags `billing/credits`; the script keeps its totals in `metadata` and never uses them for quota math.

## Field mapping

| Raw field | Output | Notes |
|-----------|--------|-------|
| `windowLimits.fiveHour` | The `5h` window in `windows[]` | `used` -> `used`, `cap` -> `limit`, `cap - used` -> `remaining`. |
| `windowLimits.weekly` | The `weekly` window in `windows[]` | Same mapping. |
| `used / cap` | `usedPercent` | 0–100, clamped. |
| `windowLimits.<window>.resetAt` | `resetAt` | Epoch milliseconds converted to ISO; `<= 0` means no running window. |
| `credits.monthlyCredits` | `remaining` of the `monthly` window | Remaining allowance; the API has no monthly window object. |
| `COMMANDCODE_MONTHLY_CREDITS` or the plan table | `limit` of the `monthly` window | Monthly allowance. With neither, the window reports no percentage. |
| `credits.freeCredits + purchasedCredits` | Added to the monthly `limit` | Bonus and purchased credits raise the real ceiling. |
| `data.planId` | `metadata.plan`, monthly window label | Only exact ids match the plan table. |
| `data.currentPeriodEnd` | Monthly window `resetAt` | Billing period end. |
| `usage/summary` | `metadata.totals` | Display only, never part of quota math. |

## Where the monthly denominator comes from

There is no monthly window object; `credits.monthlyCredits` only says how much of the current period is left. The denominator therefore resolves in this order:

1. the `COMMANDCODE_MONTHLY_CREDITS` provider parameter (for an official allowance change or a top-up);
2. the plan table's nominal allowance: Go 10, GOAT 70, Pro 80, Max 150, Ultra 300, Teams Pro 40; the Provider plan is metered pay-as-you-go and has no included allowance;
3. with neither, no percentage is shown and only the remaining credits appear.

The plan table is a nominal value. When the real allowance differs, override it with option 1 instead of guessing from the deviation.

## Output windows

| Window ID | Label | Source |
|-----------|-------|--------|
| `5h` | `5h` | `windowLimits.fiveHour`. |
| `weekly` | `Weekly limit` | `windowLimits.weekly`. |
| `monthly` | `Monthly credits (<plan name>)` | `credits.monthlyCredits` and the denominator above. |

Windows are emitted in 5h, weekly, monthly order; a window missing from the response is never created as an empty window. `defaultConfig.visibleWindowIds` shows all three initially, and users can still adjust visible windows and labels in Settings.

## Errors and status

- With neither a configured key nor a readable CLI auth file, the script exits asking for a key from Command Code Studio.
- When `billing/credits` returns `401` or `403` the error says the key was rejected; `404` says the current plan may lack API access; `429` and `5xx` report rate limiting and an unavailable service respectively.
- Other endpoint failures never block the snapshot; they only list which requests degraded.
- Any rolling window reporting `exceeded: true` yields `status: "warning"` for that exhausted window.
- With no usable window at all the provider returns `status: "error"` so the app keeps displaying cached quota.

## Local references

- Raw response fixture: [`../../../fixtures/provider_outputs/commandcode_credits.json`](../../../fixtures/provider_outputs/commandcode_credits.json)
- Example script: [`provider.js`](provider.js)
- Manifest: [`provider.json`](provider.json)
- Output protocol: [`../../../docs/remote-provider-guide.en.md`](../../../docs/remote-provider-guide.en.md)
