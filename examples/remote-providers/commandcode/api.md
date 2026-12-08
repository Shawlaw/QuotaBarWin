# Command Code Usage API 依据

English version: [`api.en.md`](api.en.md).

本文记录 `commandcode/provider.js`（`builtin-js`）当前实现依据的请求、响应形状和字段映射。它是示例提供方的实现说明，不代表 Command Code 内部接口的稳定公开契约；这些端点属于官方 CLI 自用接口，字段有变更风险，接口变化时应同步更新脚本和本文档。

## 请求

| 项目 | 值 |
|------|----|
| Method | `GET` |
| 主机 | `https://api.commandcode.ai` |
| 鉴权 | `Authorization: Bearer <COMMANDCODE_API_KEY>` |
| 固定请求头 | `Accept: application/json`、`User-Agent: QuotaBarWin/1.10`、`x-command-code-version: 1.54.2`、`x-cli-environment: production` |
| 超时 | 提供方实例的 `timeoutSeconds`（默认 30 秒） |

四个端点都在**主机根路径**上，不在 `/provider/v1` 下：

| 端点 | 给什么 | 失败影响 |
|---|---|---|
| `GET /alpha/whoami?limits=1` | 账号身份；团队账号的 `org.id` 用来给其它三个端点加 `orgId` | 降级：不按组织作用域请求 |
| `GET /alpha/billing/credits` | `windowLimits.fiveHour` / `windowLimits.weekly`（`used` / `cap` / `exceeded` / `resetAt`），外加 `credits.monthlyCredits` | **必需**：失败即整体报错 |
| `GET /alpha/billing/subscriptions` | `data.planId`、`data.status`、计费周期起止 | 降级：月度上限只能用 env 覆盖值或不显示百分比 |
| `GET /alpha/usage/summary` | 计费周期累计的请求数、token、花费 | 降级：不在卡片上显示这些统计 |

密钥只来自提供方配置或本机 CLI 登录：安装后在「保存并测试」表单里填写 Command Code API Key，应用会写入实例隔离的托管 secret 并注入为 `COMMANDCODE_API_KEY`；没有配置 Key 时脚本回退读取 CLI 的 `~/.commandcode/auth.json`（可用 `COMMANDCODE_AUTH_FILE` 指向别的路径），兼容 `{"apiKey": "..."}`、`{"command-code": {"type": "api", "key": "..."}}` 和 `{"key": "..."}` 三种形状。

代理由宿主处理：提供方 Proxy URL 优先，项目全局代理兜底；脚本看不到代理凭据。安装源代理只用于下载 registry、manifest 和脚本。

## 响应形状

`billing/credits` 是额度窗口的唯一来源，滚动窗口的 `used` / `cap` 单位是 credits：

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

`resetAt` 是 epoch 毫秒；`0` 或缺失表示当前没有窗口在跑（空闲的滚动窗口就是这么答的），脚本统一归一成不输出重置时间，而不是渲染 1970 年。

`billing/subscriptions` 提供套餐与计费周期：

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

`usage/summary` 是 2–3 分钟一批的聚合，比 `billing/credits` 滞后，脚本只把它的统计放进 `metadata`，不参与额度计算。

## 字段映射

| 原始字段 | 输出 | 说明 |
|-----------|--------|------|
| `windowLimits.fiveHour` | `windows[]` 中 id 为 `5h` 的窗口 | `used` -> `used`、`cap` -> `limit`、`cap - used` -> `remaining`。 |
| `windowLimits.weekly` | `windows[]` 中 id 为 `weekly` 的窗口 | 同上。 |
| `used / cap` | `usedPercent` | 0–100，夹在区间内并对超过字符串截断。 |
| `windowLimits.<窗口>.resetAt` | `resetAt` | epoch 毫秒转 ISO；`<= 0` 视为没有窗口在跑。 |
| `credits.monthlyCredits` | `monthly` 窗口的 `remaining` | 本期剩余额度。接口没有月窗口对象，只有剩余值。 |
| `COMMANDCODE_MONTHLY_CREDITS` 或套餐表 | `monthly` 窗口的 `limit` | 月度上限。两者都没有时该窗口不给百分比。 |
| `credits.freeCredits + purchasedCredits` | 计入月度 `limit` | 赠送/加购额度抬高真实上限。 |
| `data.planId` | `metadata.plan` / 月度窗口 label | 仅完整 id 精确匹配套餐表。 |
| `data.currentPeriodEnd` | 月度窗口 `resetAt` | 计费周期结束时间。 |
| `usage/summary` | `metadata.totals` | 只做展示，不参与额度计算。 |

## 月度上限从哪来

月度没有窗口对象，`credits.monthlyCredits` 只给「本期还剩多少」。因此分母按下面顺序取：

1. 提供方参数 `COMMANDCODE_MONTHLY_CREDITS`（官方调档或走加油包时手动指定）；
2. 套餐表的名义额度：Go 10、GOAT 70、Pro 80、Max 150、Ultra 300、Teams Pro 40，Provider 档按量计费没有内含额度；
3. 都没有时不给百分比，只显示剩余 credits。

套餐表只是名义值。若实际额度与它不符（官方调档），用参数 1 覆盖即可，不要按偏离度猜。

## 输出窗口

| 窗口 ID | Label | 来源 |
|---------|-------|------|
| `5h` | `5h` | `windowLimits.fiveHour`。 |
| `weekly` | `Weekly limit` | `windowLimits.weekly`。 |
| `monthly` | `Monthly credits (<套餐名>)` | `credits.monthlyCredits` 与上节的面分母。 |

窗口按 5h、weekly、monthly 顺序输出；响应里缺失的窗口不会创建成空窗口。`defaultConfig.visibleWindowIds` 同时展示三者，用户仍可在设置中调整可见窗口和标签。

## 错误与状态

- 既没有配置 Key 又读不到 CLI auth 文件时脚本退出，并提示在 Command Code Studio 创建 Key。
- `billing/credits` 返回 `401` / `403` 时报错说明 Key 被拒绝；`404` 说明当前套餐可能不含 API 权限；`429` 与 `5xx` 分别提示限流和服务不可用。
- 其它端点失败不阻断快照，只在 diagnostics 里列出「哪些请求降级了」。
- 任一滚动窗口 `exceeded: true` 时输出 `status: "warning"`，卡片显示该窗口已用尽。
- 一个可用窗口都没有时返回 `status: "error"`，应用继续显示已有的历史额度。

## 本地参考

- 原始响应 fixture：[`../../../fixtures/provider_outputs/commandcode_credits.json`](../../../fixtures/provider_outputs/commandcode_credits.json)
- 示例脚本：[`provider.js`](provider.js)
- Manifest：[`provider.json`](provider.json)
- 输出协议说明：[`../../../docs/remote-provider-guide.md`](../../../docs/remote-provider-guide.md)
