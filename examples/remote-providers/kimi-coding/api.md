# Kimi Coding API 依据

English version: [`api.en.md`](api.en.md).

本文记录 `kimi-coding/provider.js`（`builtin-js`）当前实现依据的请求、响应形状和字段映射。它是示例提供方的实现说明，不代表第三方 API 的稳定公开契约；接口变化时应同步更新脚本和本文档。

## 请求

| 项目 | 值 |
|------|----|
| Method | `GET` |
| URL | `https://api.kimi.com/coding/v1/usages` |
| 鉴权 | `Authorization: Bearer <KIMI_API_KEY>` |
| 必需环境变量 | `KIMI_API_KEY` |

## 响应形状

接口目前存在两种响应形状。旧套餐返回顶层 `usage` 周限对象，新套餐省略该字段，并在 `usages` 中返回月度比例。解析器兼容两种形状。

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

## 字段映射

| 原始字段 | 输出位置 | 说明 |
|----------|----------|------|
| `limits[].window.duration == 300` 且 `timeUnit == "TIME_UNIT_MINUTE"` | `windows[].id = "300-minute"` | 300 分钟窗口显示为 `5h`。 |
| `limits[].detail.used` | `windows[].used` | 转为数字；空值或非数字转为 `null`。 |
| `limits[].detail.remaining` | `windows[].remaining` | 转为数字；用于计算剩余百分比。 |
| `limits[].detail.limit` | `windows[].limit` | 转为数字；与 `used` 或 `remaining` 计算百分比。 |
| `limits[].detail.resetTime` | `windows[].resetAt` | 原样使用 ISO 时间字符串。 |
| `usages.limit_5h.used_ratio` | `windows[].id = "300-minute"` | 当 300 分钟 `limits[]` 条目缺失时使用。比例乘以 100 后作为用量百分比，`limit` 固定为 100。 |
| `usage` | `windows[].id = "usage"` | 旧套餐的周限窗口，映射为 `Weekly limit`。接口没有该字段时不创建周限窗口。 |
| `usages.limit_month_total.used_ratio` | `windows[].id = "monthly"` | 新套餐的月度共享额度，比例乘以 100 后作为 `used` 和 `usedPercent`，`limit` 固定为 100。 |
| `usages.limit_month_code.used_ratio` | `windows[].id = "monthly"` | `limit_month_total` 缺失或无效时使用的月度 Kimi Code 额度。 |
| `usages.*.reset_time` | `windows[].resetAt` | 新响应使用的下划线命名重置时间。 |
| `totalQuota.limit - totalQuota.remaining` | `windows[].id = "total-quota"` 的 `used` | 旧响应的总额度只输出绝对用量。新响应已解析月度比例时不重复输出。 |
| `user.region` | `metadata.region` | 账户区域。 |
| `user.membership.level` | `metadata.membershipLevel` | 会员等级。 |
| `authentication.method` | `metadata.authMethod` | 鉴权方式。 |
| `authentication.scope` | `metadata.authScope` | 鉴权范围。 |
| `subType` | `metadata.subType` | 套餐或额度来源类型。 |
| `parallel.limit` | `metadata.parallelLimit` | 并发限制，转为数字。 |

如果 300 分钟窗口的 `used`、`remaining`、`limit` 都缺失，脚本按“未知视为满额可用”处理：`usedPercent = 0`、`remainingPercent = 100`、`confidence = "estimated"`。

## 输出窗口

| 窗口 ID | Label | 来源 |
|---------|-------|------|
| `300-minute` | `5h` | `limits[].detail` 中的 300 分钟窗口。 |
| `usage` | `Weekly limit` | 旧套餐的顶层 `usage`，仅字段存在时输出。 |
| `monthly` | `Monthly limit` | 新套餐的 `usages.limit_month_total`，无效或缺失时回退到 `limit_month_code`。比例按百分比保留两位小数。 |
| `total-quota` | `Total quota` | 顶层 `totalQuota`。 |

## 错误与状态

- 缺少 `KIMI_API_KEY` 时脚本退出并报错。
- HTTP 非 2xx 响应会抛出 `Kimi usage request failed with <status>`。
- 至少解析出一个额度窗口时输出 `status: "ok"`。零窗口会返回 `status: "error"`，应用会继续显示已有的历史额度。

## 本地参考

- 示例脚本：[`provider.js`](provider.js)
- Manifest：[`provider.json`](provider.json)
- 原始响应 fixture：[`../../../fixtures/provider_outputs/kimi_coding_usage.json`](../../../fixtures/provider_outputs/kimi_coding_usage.json)
