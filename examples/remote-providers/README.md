# 远程提供方示例

English version: [`README.en.md`](README.en.md).

这里放的是 QuotaBarWin 可直接托管和安装的远程提供方示例。

## 目录结构

每个子目录包含：

- `provider.json`：远程提供方 manifest。
- `provider.js`：项目维护的提供方使用的 `builtin-js` 源脚本。
- `api.md`：该提供方当前实现依据的请求、响应、字段映射和 fixture。
- `api.en.md`：`api.md` 的英文版本。

`manifest.example.json` 是独立的最小 manifest 模板，创建新提供方时可以复制后修改。使用 `builtin-js` 时必须保留 schema 2 和 `minAppVersion`，否则新提供方会被拒绝；这能让旧版应用在下载新脚本前安全停止更新。

`registry.json` 列出全部示例提供方。启用默认来源时，在 **设置 → 提供方 → 添加提供方** 即可离线安装内置示例。要测试自己托管的副本，请按下文步骤添加来源。

本仓库托管的示例 registry URL：

```text
https://raw.githubusercontent.com/Shawlaw/QuotaBarWin/main/examples/remote-providers/registry.json
```

## 提供方列表

顶层 README 只负责发现和导航。每个提供方目录下的 `api.md` 记录该示例脚本当前依据的请求、响应和字段映射；修改 `provider.js` 时应同步更新同目录 API 文档。

| 提供方 | 数据来源 | 必需环境变量 | API 依据 | 说明 |
|----------|----------|--------------|----------|------|
| `kimi-coding` | `GET https://api.kimi.com/coding/v1/usages` | `KIMI_API_KEY` | [`api.md`](kimi-coding/api.md) / [`EN`](kimi-coding/api.en.md) | Kimi 编程额度用量。 |
| `bigmodel-coding-plan` | `GET https://open.bigmodel.cn/api/monitor/usage/quota/limit` | `BIGMODEL_API_KEY` | [`api.md`](bigmodel-coding-plan/api.md) / [`EN`](bigmodel-coding-plan/api.en.md) | 智谱 / BigModel 编程套餐额度。 |
| `codex-usage` | `GET https://chatgpt.com/backend-api/wham/usage` | 默认无 | [`api.md`](codex-usage/api.md) / [`EN`](codex-usage/api.en.md) | ChatGPT / Codex 5h 与 weekly 用量。凭据来源由 `CODEX_CREDENTIAL_SOURCE` 三选一：ChatGPT 登录、本机 `~/.codex/auth.json`，或手动填写的 `CODEX_ACCESS_TOKEN` / `CODEX_AUTH_FILE`；支持通过 `QBWIN_PROXY_URL` 注入运行时代理。 |
| `opencode-go` | `GET https://opencode.ai/zen/go/v1/usage` | `OPENCODE_GO_API_KEY` | [`api.md`](opencode-go/api.md) / [`EN`](opencode-go/api.en.md) | OpenCode Go 订阅的 5 小时 / 本周 / 本月额度用量。只返回百分比，不返回余额；API Key 在 OpenCode Console 的 Go 页面创建。 |
| `deepseek-balance` | `GET https://api.deepseek.com/user/balance` | `DEEPSEEK_API_KEY` | [`api.md`](deepseek-balance/api.md) / [`EN`](deepseek-balance/api.en.md) | DeepSeek 按量付费余额。可选 `DEEPSEEK_BALANCE_REFERENCE_TOTAL`、`DEEPSEEK_BALANCE_WARNING` 和 `DEEPSEEK_BALANCE_CURRENCY`；也可以追加 `_CNY` 或其他币种代码做按币种覆盖。 |
| `commandcode` | `GET https://api.commandcode.ai/alpha/billing/credits` | `COMMANDCODE_API_KEY` | [`api.md`](commandcode/api.md) / [`EN`](commandcode/api.en.md) | Command Code 订阅的 5 小时 / 本周滚动限与月度 credits 余额。未填写 Key 时读取本机 CLI 登录 `~/.commandcode/auth.json`；月度上限按套餐表或 `COMMANDCODE_MONTHLY_CREDITS` 指定，拿不到分母时只显示剩余量。 |
| `time-flies` | 本机时区与当前时间 | 无 | [`api.md`](time-flies/api.md) / [`EN`](time-flies/api.en.md) | 光阴似箭：以分钟显示本日、本周（周一 / 周日开始）、本月和本年的剩余时间；不访问网络或账号凭据。 |

## 使用方式

1. 将整个 `remote-providers/` 目录上传到静态托管服务，例如 GitHub Raw。
2. 在 QuotaBarWin 中打开 **设置 → 提供方 → 添加提供方**，点击 **管理来源**。
3. 点击 **添加来源**，填写 `registry.json` 的原始文件 URL 或本地路径，测试后保存。
4. 回到添加提供方页，按来源筛选并核对清单地址，点击 **安装**。同一清单可以 **添加账号**。测试同 ID 的不同实现时，请使用不同的清单地址。

Manifest 格式和输出协议见 [`docs/remote-provider-guide.md`](../../docs/remote-provider-guide.md)。

## 解析模式

每个 `provider.js` 都把供应商 API 的解析逻辑留在脚本内部，并从 `main(qb)` 返回标准化的 `provider-snapshot-v1` 对象。它们通过受 manifest permission 约束的 `qb.env`、`qb.fs` 和 `qb.http` 访问宿主能力，不依赖 Node.js。

改造这些示例时，建议沿用这个模式：

1. 通过 `qb.http.request()` 请求原始 API 响应；需要本地文件时，只声明并使用精确的 `fs:` permission。
2. 用简短注释说明解析器期望的原始响应形状。
3. 将原始额度记录转换为 `windows[]`，使用稳定的 `id`、可读的 `label`、可用时提供数值型 `used` / `limit`、百分比和 ISO 重置时间。
4. 将套餐等级、模型用量、账户元数据、原始状态码等提供方专属细节放进 `metadata`。
5. 凭据只保留在本地。这些示例通过 `qb.env.get("NAME")` 读取 manifest 声明的变量；普通用户在安装后的结构化表单中填写凭据，QuotaBarWin 会写入实例隔离的托管 secret 文件，并通过原有 resolver 注入脚本，而不把密钥写进远程源码。

提供方可有 0 到多个配置项：不需要用户输入时，将 `requiredEnvVars` 和 `parameters` 留空；一个 Key 声明一个 `kind: "secret"` 项，多个 Key 声明多个不同名称的项，`required: false` 表示可选。`parameters` 非空时必须列全希望在向导中配置的字段，宿主不会自动补入 `requiredEnvVars`；仅当 `parameters` 缺省或为空时，才从 `requiredEnvVars` 自动生成必填密钥字段。`builtin-js` 还需为每个读取的变量声明环境变量 permission。无配置、多 Key 示例及默认值规则见[开发指南](../../docs/remote-provider-guide.md#向导式配置字段)（[EN](../../docs/remote-provider-guide.en.md#guided-setup-fields)）。

同一提供方配多个账号时，每个账号实例都有独立的 `<config-dir>/secrets/providers/<provider-instance-id>/` 目录。高级用户仍可使用原始 `envVars`，并映射旧 `${secret:NAME}`、`${env:NAME}` 或 `${file:...}`。完整说明见 [`docs/remote-provider-guide.md`](../../docs/remote-provider-guide.md#本地配置与-secret)。

## 稳定窗口 ID

提供方窗口 ID 是面向用户配置的键。QuotaBarWin 支持用 `visibleWindowIds` 选择显示哪些窗口并控制顺序，也支持用 `windowLabelOverrides` 重命名窗口。标签覆盖会优先匹配 `window.id`，所以提供方发布新版本时应保持 ID 稳定。

`label` 只用于友好的 UI 文本，可以更清晰、可本地化，也可以以后重命名；它不应成为唯一稳定身份。优先使用来自供应商 API 语义的 ID，例如 `5h`、`weekly`、`300-minute`、`tokens-limit-6-1` 或 `total-quota`，避免从翻译标签或营销文案生成 ID。

示例：

- BigModel 将 `data.limits[]` 映射到 `windows[]`，使用 `tokens-limit-6-1` 等稳定 ID，并将 `currentValue -> used`、`usage -> limit`、`percentage -> usedPercent`、`nextResetTime -> resetAt`。
- Kimi 将 300 分钟 `limits[].detail` 条目映射为 id `300-minute`、label `5h`，将 `usage` 映射为 id `usage`、label `Weekly limit`，并从 `totalQuota.limit - totalQuota.remaining` 推导总额度用量。
- Codex 优先按 `limit_window_seconds` 将 18000 秒窗口映射为 id/label `5h`、604800 秒窗口映射为 id `weekly`、label `Weekly limit`，避免 API 调换 primary / secondary 位置；缺失该字段时兼容旧的 primary/secondary 映射。因为 API 返回百分比，`used` 和 `limit` 保持为 `null`。
- DeepSeek 将每个 `balance_infos[]` 币种映射为 `balance-cny` 这样的稳定 ID。由于 API 返回的是当前余额而非额度上限，如需进度条和绝对低余额警告，可以设置 `DEEPSEEK_BALANCE_REFERENCE_TOTAL_CNY=200`、`DEEPSEEK_BALANCE_WARNING_CNY=20` 等本地环境变量。

## 更新 checksum

如果修改源脚本，请重新计算 SHA-256 checksum 并更新 `provider.json`：

```bash
sha256sum provider.js
```

然后将 `checksums.source` 设置为 `sha256:<hex>`。

修改 `provider.json` 后，请重新计算清单的 checksum 并更新 `registry.json`。如果只修改清单，记得提高 `version`，这样已安装的账号即使脚本校验值不变也能检测到更新。检查更新时仍须提供 `checksums.source`。

修改示例提供方后，还需要运行 `npm run providers:bundle` 重新生成内置 bundle（`src-tauri/src/provider_bundle.json`）；`npm run providers:bundle:check` 和 `cargo test` 会校验它是否与示例目录一致。
