# Codex Usage API 依据

English version: [`api.en.md`](api.en.md).

本文记录 `codex-usage/provider.js`（`builtin-js`）当前实现依据的请求、响应形状和字段映射。它是示例提供方的实现说明，不代表第三方 API 的稳定公开契约；接口变化时应同步更新脚本和本文档。

## 请求

| 项目 | 值 |
|------|----|
| Method | `GET` |
| URL | `https://chatgpt.com/backend-api/wham/usage` |
| 鉴权 | `Authorization: Bearer <access token>` |
| 固定请求头 | `User-Agent: QuotaBarWin/1.1` |
| 可选请求头 | `ChatGPT-Account-Id: <account id>` |
| 超时 | 提供方实例的 `timeoutSeconds`（默认 30 秒） |

## 登录与凭据

在 Codex Usage 的配置页，「凭据来源」是三选一：**使用 ChatGPT 登录**、**本机 Codex 凭据**（读取 `~/.codex/auth.json`）和**手动填写**。选中哪个就展开哪个的内容，保存后运行时只使用这个来源。没有做过选择时（升级上来的旧配置），按自动顺序依次尝试：ChatGPT 登录、手动凭据、本机凭据。进入页面时如果检测到 `~/.codex/auth.json`，「本机 Codex 凭据」会默认选中并提示「已检测到并使用」；要换成独立登录，改选「使用 ChatGPT 登录」即可。

选择「使用 ChatGPT 登录」后点击登录按钮，用浏览器打开 OpenAI 的设备授权页并输入应用显示的代码。若网页要求启用设备码授权，请在 ChatGPT 的安全设置里开启。授权完成后，点击「保存并测试」读取该账号的额度。使用自定义聚合网关时，也可以单独授权要监控的 ChatGPT 账号。

设备授权和续期由应用宿主按本清单 `auth` 块里声明的步骤发往 `auth.openai.com`。会话按提供方实例用 Windows DPAPI 加密保存。宿主在 access token 临近到期或用量接口拒绝旧 token 时续期，并先保存轮换后的凭据再读取额度。授权过期或撤销后，可以从配置页重新登录。脚本通过 `auth:session` 权限调用 `qb.auth.request()` 读取用量数据：宿主附加上会话的请求头，access token 不进入脚本，宿主代码里也没有本提供方的专属逻辑。`auth` 块里的端点、client id、字段映射和配置页文案都在本清单中维护。

来源由参数 `CODEX_CREDENTIAL_SOURCE` 保存，取值 `chatgpt`、`local` 或 `manual`。手动凭据指 `CODEX_ACCESS_TOKEN`（可搭配 `CODEX_ACCOUNT_ID`）或 `CODEX_AUTH_FILE` 指向的 auth 文件。本机凭据和手动凭据都读取 auth 文件里的 `tokens.access_token` 和 `tokens.account_id`，续期仍由原凭据来源负责；本机凭据只有 Codex 桌面端或 CLI 运行时才会续期，过期后页面会提示改用 ChatGPT 登录。

运行期代理同时用于设备授权、续期和读取额度。提供方的 `QBWIN_PROXY_URL` 优先，项目全局代理兜底。安装源代理只用于下载 registry、manifest 和脚本。支持 `socks5:`、`socks5h:`、`http:` 和 `https:`。

## 响应形状

当前解析器依赖下面这些字段：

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

`reset_at` 以 Unix epoch 秒表示。没有 `reset_at` 但存在 `reset_after_seconds` 时，脚本用当前时间加相对秒数生成 ISO 时间。

## 字段映射

| 原始字段 | 输出位置 | 说明 |
|----------|----------|------|
| `rate_limit.*_window.limit_window_seconds` | `windows[].id` | 优先按 `18000` 秒识别为 `5h`，按 `604800` 秒识别为 `weekly`，不依赖 primary / secondary 位置。 |
| `rate_limit.primary_window` / `secondary_window` | `windows[]` | `limit_window_seconds` 缺失或未知时，兼容旧响应：primary 映射为 `5h`、secondary 映射为 `weekly`。 |
| `used_percent` | `windows[].usedPercent` | 转为数字。 |
| `100 - used_percent` | `windows[].remainingPercent` | 剩余百分比，下限为 0。 |
| `reset_at` | `windows[].resetAt` | Unix epoch 秒转 ISO 时间。 |
| `reset_after_seconds` | `windows[].resetAt` | 当前时间加相对秒数后转 ISO 时间。 |
| `plan_type` | `metadata.planType` | 账户套餐类型。 |
| `credits` | `metadata.credits` | 原样保留额度信息。 |

Codex usage API 当前主要返回百分比，不返回绝对计数，所以脚本将 `used` 和 `limit` 保持为 `null`，`unit` 设为 `percent`。

## 输出窗口

| 窗口 ID | Label | 来源 |
|---------|-------|------|
| `5h` | `5h` | `limit_window_seconds = 18000` 的窗口；缺失时回退为 `primary_window`。 |
| `weekly` | `Weekly limit` | `limit_window_seconds = 604800` 的窗口；缺失时回退为 `secondary_window`。 |

## 错误与状态

- 所选来源没有可用凭据时（例如选了 ChatGPT 登录但尚未登录，或选了本机凭据但 `~/.codex/auth.json` 不存在），提供方指出缺的是什么，不会退回到其他来源，并提示改选。
- HTTP 状态码不是 `200` 时抛出 `Codex usage API returned <status>`。
- 响应无法解析为 JSON 时抛出解析错误。
- 至少解析出一个有有效使用百分比的窗口时输出 `status: "ok"`。没有可用窗口时返回 `status: "error"`，应用继续显示已有的历史额度。

## 本地参考

- 示例脚本：[`provider.js`](provider.js)
- Manifest：[`provider.json`](provider.json)
- 输出协议说明：[`../../../docs/remote-provider-guide.md`](../../../docs/remote-provider-guide.md)
