# Kimi Coding API Notes

Default documentation is Simplified Chinese: [`api.md`](api.md).

This file documents the request, response shape, and field mapping used by `kimi-coding/provider.js` (`builtin-js`). It describes the example provider implementation, not a stable public third-party API contract. If the API changes, update the script and this document together.

## Request

| Item | Value |
|------|-------|
| Method | `GET` |
| URL | `https://api.kimi.com/coding/v1/usages` |
| Auth | `Authorization: Bearer <KIMI_API_KEY>` |
| Required env var | `KIMI_API_KEY` |

## Response Shape

The endpoint currently has two response shapes. Legacy plans return a top-level `usage` weekly block. New plans omit that field and expose a monthly ratio in `usages`. The parser supports both shapes.

```json
{
  "limits": [
    {
      "window": {
        "duration": 300,
        "timeUnit": "TIME_UNIT_MINUTE"
      },
      "detail": {
        "used": "10",
        "remaining": "90",
        "limit": "100",
        "resetTime": "2026-06-07T16:35:14.207781Z"
      }
    }
  ],
  "usage": {
    "used": "15",
    "remaining": "85",
    "limit": "100",
    "resetTime": "2026-06-12T02:35:14.207781Z"
  },
  "usages": {
    "limit_5h": {
      "used_ratio": 0.05,
      "reset_time": "2026-06-07T16:35:14.207781Z"
    },
    "limit_month_total": {
      "used_ratio": 0.2529,
      "reset_time": "2026-07-01T00:00:00Z"
    },
    "limit_month_code": {
      "used_ratio": 0.2,
      "reset_time": "2026-07-01T00:00:00Z"
    }
  },
  "totalQuota": {
    "limit": "100",
    "remaining": "99"
  },
  "user": {
    "region": "REGION_CN",
    "membership": {
      "level": "LEVEL_INTERMEDIATE"
    }
  },
  "parallel": {
    "limit": "20"
  },
  "authentication": {
    "method": "METHOD_API_KEY",
    "scope": "FEATURE_CODING"
  },
  "subType": "TYPE_PURCHASE"
}
```

## Field Mapping

| Raw field | Output | Notes |
|-----------|--------|-------|
| `limits[].window.duration == 300` and `timeUnit == "TIME_UNIT_MINUTE"` | `windows[].id = "300-minute"` | The 300-minute window is shown as `5h`. |
| `limits[].detail.used` | `windows[].used` | Converted to a number; empty or invalid values become `null`. |
| `limits[].detail.remaining` | `windows[].remaining` | Converted to a number and used for remaining percentage. |
| `limits[].detail.limit` | `windows[].limit` | Converted to a number and used with `used` or `remaining` for percentages. |
| `limits[].detail.resetTime` | `windows[].resetAt` | Used as the ISO timestamp. |
| `usages.limit_5h.used_ratio` | `windows[].id = "300-minute"` | Used when the 300-minute `limits[]` entry is absent. The ratio is multiplied by 100, with `limit` fixed at 100. |
| `usage` | `windows[].id = "usage"` | The legacy weekly window, mapped to `Weekly limit`. No weekly window is created when this field is absent. |
| `usages.limit_month_total.used_ratio` | `windows[].id = "monthly"` | The new monthly shared quota. The ratio is multiplied by 100 for `used` and `usedPercent`, with `limit` fixed at 100. |
| `usages.limit_month_code.used_ratio` | `windows[].id = "monthly"` | Monthly Kimi Code fallback when `limit_month_total` is missing or invalid. |
| `usages.*.reset_time` | `windows[].resetAt` | Snake-case reset time used by the new response. |
| `totalQuota.limit - totalQuota.remaining` | `windows[].id = "total-quota"` `used` | The legacy total quota emits absolute usage. It is skipped when a monthly ratio was parsed. |
| `user.region` | `metadata.region` | Account region. |
| `user.membership.level` | `metadata.membershipLevel` | Membership level. |
| `authentication.method` | `metadata.authMethod` | Auth method. |
| `authentication.scope` | `metadata.authScope` | Auth scope. |
| `subType` | `metadata.subType` | Plan or quota source type. |
| `parallel.limit` | `metadata.parallelLimit` | Parallel limit, converted to a number. |

If the 300-minute window has no `used`, `remaining`, or `limit`, the script treats unknown usage as fully available: `usedPercent = 0`, `remainingPercent = 100`, and `confidence = "estimated"`.

## Output Windows

| Window ID | Label | Source |
|-----------|-------|--------|
| `300-minute` | `5h` | The 300-minute entry in `limits[].detail`. |
| `usage` | `Weekly limit` | Legacy top-level `usage`, only when present. |
| `monthly` | `Monthly limit` | `usages.limit_month_total`, falling back to `limit_month_code` when missing or invalid. Ratios are rounded to two decimal places as percentages. |
| `total-quota` | `Total quota` | Top-level `totalQuota`. |

## Errors And Status

- Missing `KIMI_API_KEY` exits with an error.
- Non-2xx responses throw `Kimi usage request failed with <status>`.
- The provider emits `status: "ok"` when it parses at least one quota window. With zero windows it emits `status: "error"`, so the app can keep displaying any cached quota.

## Local References

- Script: [`provider.js`](provider.js)
- Manifest: [`provider.json`](provider.json)
- Raw response fixture: [`../../../fixtures/provider_outputs/kimi_coding_usage.json`](../../../fixtures/provider_outputs/kimi_coding_usage.json)
