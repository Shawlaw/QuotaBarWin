# QuotaBarWin 远程提供方指南

默认语言：简体中文。English documentation:
[`remote-provider-guide.en.md`](remote-provider-guide.en.md).

远程提供方机制允许你通过托管的 `registry.json` / `provider.json` 安装额度提供方，
而无需把提供方查询逻辑打包进 QuotaBarWin 主程序。这适合第三方提供方接入、
快速迭代提供方脚本，或在多台机器之间共享提供方配置。

发布包内置了项目维护的提供方脚本。启用默认来源时，打开「添加提供方」即可离线浏览和安装。
升级应用会补充目录中缺少的内置提供方，已安装的账号仍需手动检查并应用更新。

## 工作方式

1. 在 **设置 → 提供方 → 添加提供方 → 管理来源** 中添加一个或多个目录（`registry.json`），测试后保存。支持 `https://`、
   `file://` 和普通本地路径。
2. QuotaBarWin 读取 registry，拉取每个提供方 manifest，校验可选 checksum，
   并下载 source script。
3. Source script 会缓存到本机，并使用 manifest 声明的 runtime 执行。`builtin-js`
   使用应用内置的 QuickJS，不需要用户安装 Node.js；`node`、`python`、`pwsh`、`bash`
   和绝对路径仍会启动对应的外部进程。项目维护的提供方脚本全部使用 `builtin-js`，
   普通用户无需安装任何运行时。
4. 每次刷新时，QuotaBarWin 运行缓存脚本，并归一化为标准额度窗口。

同一个 manifest 可以安装多次，用于查询同一提供方的多个账号。QuotaBarWin 会为
每个本地账号实例生成稳定的提供方 id，例如 `kimi-coding`、`kimi-coding-2`，
每个实例可以配置不同的名称、环境变量、超时和窗口显示偏好。运行期代理通过提供方
环境变量配置；项目全局代理只在该变量未配置时作为兜底。

## 通过 manifest URL 或本地路径安装

打开 **设置 → 提供方 → 添加提供方**，在 **自定义安装** 中填写 `provider.json` 的 raw URL
或本地路径，然后点击 **安装提供方**。安装后会打开账号配置页。在 **设置 → 提供方** 中可以逐个配置、改名、启停、排序或移除账号。

**已安装提供方** 按来源和清单地址归组，标题取自清单的 `displayName`。点击 **添加账号** 可使用原清单创建独立账号。不同来源的同 ID 提供方只要清单地址不同，就可以分别安装。

停用或移除目录会保留账号、凭据和脚本，手动检查更新仍可能访问原清单地址。可以恢复原来源，也可以在 **重新关联** 时选择可信的同 ID 清单。确认前请核对受影响的账号、新旧来源、版本和权限。新脚本可能读取这些账号的凭据。来源不明确时，应用会提示确认，不会仅凭 ID 自动切换。

## Manifest 格式（`provider.json`）

```json
{
  "schemaVersion": 2,
  "id": "kimi-coding",
  "displayName": "Kimi Coding Usage",
  "version": "1.2.0",
  "minAppVersion": "1.1.0",
  "description": "Kimi coding quota usage via remote provider script",
  "runtime": "builtin-js",
  "entry": "provider.js",
  "requiredEnvVars": ["KIMI_API_KEY"],
  "output": "provider-snapshot-v1",
  "permissions": ["env:KIMI_API_KEY", "net:https://api.kimi.com"],
  "defaultConfig": {
    "name": "Kimi",
    "visibleWindowIds": ["300-minute", "usage"],
    "windowLabelOverrides": {
      "300-minute": "5小时限",
      "usage": "周限"
    },
    "envVars": {
      "KIMI_API_KEY": "${secret:KIMI_API_KEY}"
    }
  },
  "parameters": [
    {
      "name": "KIMI_API_KEY",
      "label": "Kimi API Key",
      "kind": "secret",
      "required": true,
      "defaultValue": "${secret:KIMI_API_KEY}",
      "description": "Kimi coding quota API token.",
      "helpUrl": "https://provider.example.com/api-keys"
    }
  ],
  "checksums": {
    "source": "sha256:<hex>"
  }
}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `schemaVersion` | 是 | `1` 是旧格式；当前应用仍可加载已缓存的 schema 1 `builtin-js` 脚本以完成升级，但远程安装或更新 `builtin-js` 必须使用 `2`，以便旧本体在下载脚本前安全拒绝不兼容更新。 |
| `id` | 是 | 稳定 manifest id。重复安装同一 manifest 时，QuotaBarWin 会自动生成不冲突的本地提供方 id。 |
| `displayName` | 是 | UI 中显示的人类可读名称。 |
| `version` | 否 | 人类可读版本号，会显示在设置页，建议使用 SemVer。缺省时 UI 会回退显示短 checksum。 |
| `description` | 否 | 简短说明。 |
| `minAppVersion` | schema 2 是 | 运行此提供方所需的最低 QuotaBarWin 版本，使用不带 `v` 前缀的 SemVer，例如 `1.1.0`。当前本体低于此版本时会拒绝更新且不改写缓存。 |
| `runtime` | 是 | 执行 `entry` 的 runtime。`builtin-js` 使用内置 QuickJS；也可用 `node`、`python`、`pwsh`、`bash` 或绝对路径。 |
| `entry` | 是 | Source 文件名。相对路径按 manifest 所在位置解析；也支持 HTTPS / file / 本地路径。 |
| `requiredEnvVars` | 否 | 脚本需要的环境变量。刷新时会先查 provider `envVars`，再解析 `${secret:NAME}`。 |
| `output` | 是 | 当前仅支持 `provider-snapshot-v1`。 |
| `permissions` | 否 | 对外部 runtime 是说明字段；对 `builtin-js` 是强制能力边界，格式和用法见下一节。 |
| `defaultConfig` | 否 | 首次安装时写入本地 provider 配置的默认值，例如 `name`、`timeoutSeconds`、`notificationsEnabled`（事件通知参与开关，默认 `true`；纯展示类提供方可声明 `false`，安装后用户仍可自行修改）、`showInScreenshot`（托盘截图参与开关，默认 `true`；不希望额度细节进入截图的提供方可声明 `false`，安装后用户仍可自行修改）、`visibleWindowIds`、`windowLabelOverrides`、`envVars`。后续 provider 更新不会覆盖用户本地修改。 |
| `parameters` | 否 | 设置页展示的结构化参数。每项可包含 `name`、`label`、`kind`、`required`、`defaultValue`、`placeholder`、`description`、`options`、`helpUrl`、`advanced`。不要放真实凭据。 |
| `checksums.source` | 否 | 脚本的 SHA-256，格式为 `sha256:<hex>`。检查和应用更新时必需。目录中的 `providers[].checksum` 校验清单文件，不能替代脚本校验值。 |

### 向导式配置字段

当前版本会基于 `parameters` 生成安装后的配置表单：`secret` 为密码框，`string` 为文本框，`number` 为数字框，`select` 为下拉框。必填字段会先校验，已保存的 secret 默认不回传、不回显给前端；用户在配置页显式操作时可以查看或隐藏明文，也可以复制（不进入 Windows 剪贴板历史与云剪贴板同步）。

配置项可以为 0 到多个，名称必须唯一，建议使用 `API_KEY`、`CLIENT_SECRET` 这样的 ASCII 环境变量标识符（`[A-Za-z_][A-Za-z0-9_]*`）。每个需要用户配置的变量声明一个同名 parameter；普通字符串、数字和下拉选项也按同样方式声明。

- `parameters` 非空时，向导只展示其中声明的字段，**不会自动合并 `requiredEnvVars`**。需要通过向导配置的必填变量也必须逐项写进 `parameters`；其他已配置但未声明的变量只显示名称，仍可在高级面板的原始 `envVars` 编辑器中管理。
- `parameters` 省略或为 `[]` 时，应用从 `requiredEnvVars` 为每个名称生成一个必填 `secret` 字段，兼容旧 manifest。
- `required: true` 表示表单必填；省略或设为 `false` 表示可选。可选凭据默认收在“可选凭据”中，其他可选字段默认收在“高级设置”中。可选变量不要放进 `requiredEnvVars`，否则运行前仍会尝试解析它。

`helpUrl` 是获取 API Key 或参数说明的外部帮助链接。`advanced: true` 将非 secret 字段收进“高级设置”；必填 secret 始终显示，可选 secret 放在“可选凭据”中。不要将正常首次配置所需的普通字段标为高级。

#### 无配置、单 Key 与多个 Key

不需要用户配置的提供方可以同时省略以下两个数组，或明确写空；安装后用户仍需保存并测试，脚本自行获取所需数据或本地登录信息：

```json
{ "requiredEnvVars": [], "parameters": [] }
```

上面的完整 manifest 示例展示单个 Key。多个 Key 则声明多个 `secret` 项，例如下面的 manifest 片段包含两个必填凭据、一个可选凭据和一个普通参数：

```json
{
  "requiredEnvVars": ["CLIENT_ID", "CLIENT_SECRET"],
  "parameters": [
    { "name": "CLIENT_ID", "kind": "secret", "required": true, "label": "Client ID" },
    { "name": "CLIENT_SECRET", "kind": "secret", "required": true, "label": "Client secret" },
    { "name": "ACCESS_TOKEN", "kind": "secret", "required": false, "label": "Optional access token" },
    { "name": "REGION", "kind": "string", "defaultValue": "global" }
  ],
  "permissions": ["env:CLIENT_ID", "env:CLIENT_SECRET", "env:ACCESS_TOKEN", "env:REGION"]
}
```

`builtin-js` 必须为脚本读取的每个变量声明匹配的 `env:NAME` 或 `env-prefix:` permission；声明 `parameters` 不会自动授予权限。脚本通过 `qb.env.get("CLIENT_ID")` 读取必填值，通过 `qb.env.getOptional("ACCESS_TOKEN")` 读取可选值（未配置时返回 `null`）。外部 runtime 从进程环境读取同名变量。所有字段均可选时也可不填内容直接保存并测试，由脚本处理缺省情况。

#### 默认值与现有绑定

- 非 secret 参数的普通 `defaultValue` 是表单默认值：当前未配置该字段时显示它，保存表单后才写入 `envVars` 并注入运行环境；不是脚本直接运行时的自动默认值。
- secret 参数的 `defaultValue` 不回显，也不会自动写入托管文件或 `envVars`。仅声明 `defaultValue: "${secret:NAME}"` 不会把凭据标记为已配置。
- 某些占位符默认值会作为空表单处理，不能把 `defaultValue` 当作通用的绑定声明。确需预置外部来源时，使用安装时的 `defaultConfig.envVars`（例如 `{ "API_KEY": "${env:API_KEY}" }`）；来源必须实际可解析。面向普通用户的 Key 应留给用户在配置页输入。
- 脚本需要运行时默认值时，应自行实现，例如 `qb.env.getOptional("REGION") || "global"`；仍需声明对应的环境变量权限。

新实例会以“待配置”、停用状态安装。用户点击“保存并测试”时，宿主会把 secret 写入该实例独立的本地文件，并把 `${secret:providers/<provider-instance-id>/<parameter-name>}` 写入主配置；解析仍由同一套 `${secret:...}` resolver 和正式提供方 runner 完成。提供方作者不应要求用户手工创建文件或输入占位符。

凭据管理说明：

- 应用托管的凭据在提供方「配置」页统一管理（替换、清除、查看、复制）；高级面板的 `envVars` 编辑器默认隐藏托管绑定，勾选「显示托管绑定」可临时查看。
- 写进配置的明文凭据（literal）可以一键「转为托管」；来自 `${env:}`、`${file:}`、`${secret:名称}` 的外部来源不提供自动转换，请引导用户用「替换」重新输入。
- 仅修改账号名称保存不会把提供方置为未验证；改变凭据绑定或运行参数后，提供方需要重新测试才会启用。

每个 Key 按参数名分别管理，并按提供方实例隔离。已有托管 Key 的输入框留空表示保留原值，输入新值表示替换；只有显式点击“清除”才会删除绑定。查看与复制只面向应用托管凭据，外部来源不会被自动读取成可编辑明文。

## 内置 JavaScript runtime（`builtin-js`）

`builtin-js` 面向不想让普通用户额外安装 Node.js 的提供方作者。它运行在应用内置的
QuickJS 沙箱中。新发布或远程更新的 manifest 必须使用 `schemaVersion: 2` 并声明 `minAppVersion`；入口必须是 `.js` 文件，`output` 必须为 `provider-snapshot-v1`，并导出
一个同步的全局函数 `main(qb)`：函数直接返回快照对象，**不使用** `console.log`、stdout
或 `process.exit`。项目维护的提供方都使用此 runtime。

```js
function main(qb) {
  const token = qb.env.get("EXAMPLE_API_TOKEN");
  const response = qb.http.request("https://api.example.com/usage", {
    headers: { Authorization: `Bearer ${token}` }
  });
  if (!response.ok) throw new Error(`Usage API returned ${response.status}`);
  const raw = JSON.parse(response.body);
  qb.log({ level: "info", stage: "snapshot.ready", message: "Usage loaded" });
  return {
    status: "ok",
    updatedAt: qb.now(),
    windows: [{ id: "monthly", label: "Monthly", remainingPercent: raw.remaining, confidence: "exact" }]
  };
}
```

对应 manifest 至少要显式授予脚本使用的能力：

```json
{
  "schemaVersion": 2,
  "minAppVersion": "1.1.0",
  "runtime": "builtin-js",
  "entry": "provider.js",
  "output": "provider-snapshot-v1",
  "requiredEnvVars": ["EXAMPLE_API_TOKEN"],
  "permissions": ["env:EXAMPLE_API_TOKEN", "net:https://api.example.com"]
}
```

### `qb` API 与权限

| API | 所需 permission | 行为与边界 |
|---|---|---|
| `qb.env.get(name)` | `env:NAME` 或 `env-prefix:PREFIX_` | 读取已配置的值；未配置时抛错。`requiredEnvVars` 中的每项必须有匹配的 env permission。 |
| `qb.env.getOptional(name)` | 同上 | 未配置时返回 `null`；未声明仍会抛错。适用于可选阈值或筛选项。 |
| `qb.fs.readText(path)` | `fs:C:\exact\path`、`fs:~/.codex/auth.json` 或 `fs:env:NAME` | 只读 UTF-8 文本；宿主会规范化实际路径并拒绝未授权路径。`fs:env:NAME` 允许读取该环境变量指向的一个文件。 |
| `qb.auth.signedIn()` | `auth:session` | 是否有可用的登录会话（已登录且未失效）。需要 manifest 声明 `auth` 块，见下文。 |
| `qb.auth.request(url, options)` | `auth:session`，且 URL 的 origin 在 `auth.request.origins` 里 | 参数和返回值与 `qb.http.request` 相同；宿主附加上会话的请求头，并在需要时续期后重试一次。不跟随重定向。没有会话时抛错。 |
| `qb.http.request(url, options)` | `net:http`、`net:https`，或精确 origin 如 `net:https://api.example.com` | 同步 HTTP 请求，返回 `{ status, ok, body }`。提供方专用代理或项目全局代理由宿主使用；脚本看不到代理凭据。请求体最多 1 MiB，响应文本最多 2 MiB。 |
| `qb.now()` / `qb.timezone()` | 无 | 分别返回当前 UTC ISO 时间和本机 UTC 偏移（如 `UTC+08:00`）。 |
| `qb.log(entry)` | 无 | 写入本地结构化应用日志。建议传 `{ level, stage, message }`，不要传 secret、token 或完整响应。 |
| `qb.meta` | 无 | 只读通用元信息：`providerId`、`manifestId`、`name`、`version`、`sourceChecksum`、`timeoutSeconds`。 |

`net:https://api.example.com` 只允许该 scheme、主机和端口，路径由脚本决定；`net:https`
允许任意 HTTPS origin，应只在确有需要时使用。`env-prefix:` 适合
`DEEPSEEK_BALANCE_WARNING_` 这种按币种动态命名的可选参数。`QBWIN_` 是宿主保留前缀，
不能通过 `env:` 或 `fs:env:` 授权；通用元信息用 `qb.meta` 读取，代理由 `qb.http` 自动使用。

`qb.http.request` 失败时，宿主会区分超时和连接失败，并把失败主机写进错误信息，例如
`HTTP request timed out after 30.0s with no response from api.example.com`，便于区分链路
问题和接口返回的错误状态码；配置了代理时还会标注 `(via the configured proxy)`，提示
优先排查代理链路。日志和 UI 中出现的 URL 只保留 scheme、主机和端口，路径、查询串和
凭据会被替换为 `[REDACTED]`，因此不要把凭据放在 URL 路径或查询串里。

### 登录会话（`auth` 块）

需要交互式登录的提供方可以在 manifest 里声明 `auth` 块。宿主只提供机制：按清单声明的步骤完成设备码登录、把会话按提供方实例加密保存、在 access token 临近到期或被接口拒绝时续期，以及让脚本用保存的会话发请求。端点、client id、字段名和请求头都写在清单里；token 不会交给脚本，宿主代码里也没有任何提供方专属的逻辑。

```json
{
  "permissions": ["auth:session", "net:https://auth.example.com", "net:https://api.example.com"],
  "auth": {
    "deviceCode": {
      "verificationUrl": "https://auth.example.com/device",
      "start": {
        "url": "https://auth.example.com/device/code",
        "body": { "client_id": "{clientId}" },
        "deviceCodeField": "device_code",
        "userCodeField": "user_code",
        "intervalField": "interval"
      },
      "poll": {
        "url": "https://auth.example.com/device/token",
        "body": { "device_code": "{deviceCode}", "user_code": "{userCode}" },
        "pendingStatus": [400, 404]
      }
    },
    "clientId": "public-client-id",
    "refresh": {
      "url": "https://auth.example.com/token",
      "body": { "grant_type": "refresh_token", "refresh_token": "{refreshToken}" }
    },
    "request": {
      "origins": ["https://api.example.com"],
      "headers": [{ "name": "Authorization", "value": "Bearer {accessToken}" }]
    }
  }
}
```

- 设备码登录分三步：`start` 申请设备码，`poll` 轮询到授权完成为止，可选的 `exchange` 把轮询拿到的授权码换成 token。标准设备码授权（轮询直接返回 token）不需要 `exchange`。每个步骤的 `body` 是字符串模板，`form: true` 表示以表单编码发送，默认 JSON。
- `refresh` 用保存的 refresh token 换新的 access token。HTTP 401/403 和其他 4xx（429 除外）视为登录失效，宿主记为「需要重新登录」，不会反复重放失效的 refresh token；网络错误、5xx 和 429 只当作临时失败，会话保留。轮换后的 token 先落盘，再重试被拒绝的请求；续期成功后仍被拒绝，同样记为需要重新登录。
- `tokens` 给出 token 响应里的字段名，默认是 `access_token`、`refresh_token`、`id_token`、`expires_in`。`accountClaim` 是一个 JWT claim 名，宿主从 id token（其次 access token）里读出账号标识，供请求头模板的 `{account}` 使用。
- `request.origins` 列出脚本可以用会话访问的 origin；`auth` 块里出现的每个 origin 都必须同时出现在 `permissions` 的 `net:` 里。`request.headers` 是附带到 `qb.auth.request` 请求上的请求头模板。

| 模板变量 | 含义 |
|---|---|
| `{clientId}`、`{redirectUri}` | 清单里的 `clientId` 和 `redirectUri` |
| `{deviceCode}`、`{userCode}`、`{authorizationCode}`、`{codeVerifier}` | 设备码登录过程中的中间值 |
| `{refreshToken}`、`{accessToken}`、`{account}` | 保存的会话 |

会话保存在 `<配置目录>\secrets\providers\<实例>\.auth-session`，始终用 Windows DPAPI 加密，不受密钥存储明文/加密设置影响。脚本、密钥占位符、查看和复制都拿不到它；删除提供方时一并删除。清单决定了宿主把 token 发往哪些地址，所以 `auth` 块和提供方脚本一样，只应来自可信来源。

#### 凭据来源选择

一个提供方往往不止一种拿到凭据的方式。`auth.methods` 把它们声明为并列的选项，配置页会把这组选项渲染成单选，选中哪个就展开哪个的内容：

```json
"methods": {
  "field": "EXAMPLE_CREDENTIAL_SOURCE",
  "list": [
    { "id": "account", "kind": "session", "label": "Sign in", "fields": [] },
    {
      "id": "local",
      "kind": "file",
      "label": "Local credentials",
      "path": "~/.example/auth.json",
      "accessTokenPointer": "tokens.access_token",
      "fields": []
    },
    {
      "id": "manual",
      "kind": "fields",
      "label": "Enter manually",
      "fields": ["EXAMPLE_API_TOKEN"],
      "requiredFields": ["EXAMPLE_API_TOKEN"]
    }
  ]
}
```

- `field` 必须是清单里声明的 `select` 参数，它的 `options` 要包含所有方法 id。用户的选择保存在这个参数里；每种取值怎么读凭据由脚本自己决定，取值为空时的默认顺序也由脚本实现。
- `session`：使用上面声明的登录会话，最多声明一个。`file`：读取本机的一个凭据文件，`path` 支持开头的 `~`，`accessTokenPointer` 是文件里的点分路径；宿主检测文件是否存在、其中的 token 是否已过期，并显示在选项上。`fields`：由用户填写，`fields` 列出的参数在该选项下渲染，`requiredFields` 中任一项已配置就算可用。
- 选中某个方法后，运行器只解析该方法 `fields` 里的参数；没有选择时解析全部。切换到不需要手动凭据的方法后，失效的旧占位符不会再让刷新报错。
- `label`、`description`、`hint`、`expiredHint` 是默认文案；`localized` 按应用语言（`en`、`zh-CN`）提供覆盖，例如 `"zh-CN": { "label": "手动填写" }`。

### 支持范围与非目标

可使用标准同步 JavaScript 及 `Date`、`JSON`、`RegExp`、`Map`、`Set`。`main(qb)` 必须
同步返回可 JSON 序列化的对象；不支持 Promise、顶层 await、ES module/import、`require`、
Node/Bun/Deno API、`process`、`console`、子进程、任意 socket、任意文件访问或动态加载。
`eval` 也不是受支持能力。运行时限制为 16 MiB 内存、512 KiB JS 栈，以及实例配置中的整体
`timeoutSeconds`；每个 HTTP 请求还会受剩余总时间限制。

这套边界是平台能力，不包含任何提供方专属 API、鉴权格式或响应解析。URL、Header、
本地 auth 文件格式和 `windows[]` 映射都仍由提供方脚本维护。外部 runtime 继续可用，
但不获得这套强制沙箱。

## Registry 格式（`registry.json`）

Registry 可以用一个 URL 安装多个提供方：

```json
{
  "schemaVersion": 1,
  "providers": [
    {
      "id": "kimi-coding",
      "providerUrl": "kimi-coding/provider.json",
      "checksum": "sha256:<manifest-sha256>"
    }
  ]
}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `schemaVersion` | 是 | 必须为 `1`。 |
| `providers` | 是 | 提供方条目数组。 |
| `providers[].id` | 是 | 提供方 id，必须与引用的 manifest 中的 id 一致。 |
| `providers[].providerUrl` | 是 | `provider.json` 的 URL 或本地路径。相对路径按 registry 所在位置解析。 |
| `providers[].checksum` | 否 | Manifest 文本 SHA-256；提供后安装前会校验。 |

## 用 CLI 校验提供方

编写或更新提供方后，建议在安装和发布前使用 `QuotaBarWin.Cli.exe validate`
校验 manifest、source、checksum 和 runtime。此命令的 stdout 始终是 JSON，适合在
CI 或脚本中根据退出码处理。

```powershell
# 校验本地 manifest；entry 是相对本地路径时会自动找到 source
.\QuotaBarWin.Cli.exe validate --manifest .\provider.json

# entry 为 HTTPS / file URL 时，明确指定本地待校验 source
.\QuotaBarWin.Cli.exe validate --manifest .\provider.json --source .\provider.js

# 提供方已安装后，校验实际配置、缓存 manifest、source checksum 和 runtime
.\QuotaBarWin.Cli.exe validate --provider my-provider

# 额外执行一次已安装脚本，校验 provider-snapshot-v1 输出；可能访问账户 API
.\QuotaBarWin.Cli.exe validate --provider my-provider --run
```

默认校验不会运行脚本或发起提供方 API 请求。`--run` 只适用于已安装的提供方，
会沿用该实例配置的 runtime、secret 占位符和代理；不要在命令行中传入 token、Cookie、
API key 或代理凭据。

校验会检查 `schemaVersion`、非空 `displayName`、`output` 协议、runtime、source 是否
存在、`checksums.source` 是否匹配，以及已安装提供方所需环境变量是否已配置。
`checksums.source` 在当前公共协议中仍是可选项：缺失会给出 warning，不会单独导致失败。
`--run` 还会确认 stdout 能被当前的 `provider-snapshot-v1` 解析器接受；提供方 stderr、
secret 和环境变量值不会写入报告。

校验不通过时退出码为 `30`；manifest 或配置无法读取等命令级错误退出码为 `20`。详情请见
[`cli.md`](cli.md)。

## Source Script 输出协议

当 `output` 为 `provider-snapshot-v1` 时，外部 runtime 脚本必须向 stdout 输出一个 JSON
对象，且 stdout 只能包含这个最终对象；流程、调试和错误日志请写 stderr。`builtin-js`
不使用 stdout/stderr：它的 `main(qb)` 直接返回同形状对象，并使用 `qb.log()` 写日志。
`id`、`name` 和 `source` 可以省略；即使脚本提供，QuotaBarWin 也会优先使用本地安装
配置中的提供方 id 和名称，以支持同一 manifest 的多账号实例。

```json
{
  "status": "ok",
  "updatedAt": "2026-06-12T10:00:00.000Z",
  "windows": [
    {
      "id": "weekly",
      "label": "Weekly limit",
      "remaining": 88,
      "used": 12,
      "limit": 100,
      "unit": "requests",
      "usedPercent": 12,
      "remainingPercent": 88,
      "warningRemaining": 20,
      "resetAt": "2026-06-19T10:00:00.000Z",
      "resetText": null,
      "confidence": "exact"
    }
  ],
  "metadata": {}
}
```

### 流程日志与宿主元信息

QuotaBarWin 会逐行读取脚本 stderr，并把日志转发到本地应用日志
`quotabarwin.log`。脚本失败、返回非 0 退出码或被宿主超时终止时，最近约 16 KiB 的
stderr 摘要会进入提供方 diagnostics 的 `stderr` 字段，方便区分提供方内部
失败和宿主进程超时。普通文本会原样转发；更推荐每行写一个结构化 JSON 对象。

推荐字段：

| 字段 | 说明 |
|---|---|
| `level` | `debug`、`info`、`warn` 或 `error`；写入日志时会受应用 `logLevel` 过滤。 |
| `stage` | 当前阶段，例如 `auth.loaded`、`usage.request.start`、`usage.response`、`snapshot.ready`。 |
| `message` | 简短的人类可读说明。 |
| `providerId` | 可选；宿主日志本身也会带 provider id。 |
| `version` | 可选；建议读取 `QBWIN_PROVIDER_VERSION`。 |
| `sourceChecksum` | 可选；建议读取 `QBWIN_PROVIDER_SOURCE_CHECKSUM`。宿主日志会显示短 checksum。 |
| 其他字段 | 仅建议记录布尔值、数字和短字符串。嵌套对象不会进入日志摘要。 |

宿主会在执行脚本前注入这些保留环境变量：

| 环境变量 | 说明 |
|---|---|
| `QBWIN_PROVIDER_ID` | 当前安装配置中的 provider id。 |
| `QBWIN_PROVIDER_MANIFEST_ID` | manifest 声明的 provider id。 |
| `QBWIN_PROVIDER_NAME` | UI 显示名。 |
| `QBWIN_PROVIDER_VERSION` | manifest `version`，缺省时不设置。 |
| `QBWIN_PROVIDER_SOURCE_CHECKSUM` | manifest `checksums.source`，缺省时不设置。 |
| `QBWIN_PROVIDER_TIMEOUT_SECONDS` | 当前宿主等待脚本退出的秒数。 |
| `QBWIN_PROXY_URL` | 可选；优先使用提供方环境变量中的该值；未配置时宿主注入项目全局代理。安装源代理只用于下载 registry、manifest 和脚本。日志中只记录是否启用或协议，不要输出完整值。 |

Node.js 示例：

```js
function logStep(level, stage, message, fields = {}) {
  process.stderr.write(`${JSON.stringify({
    level,
    providerId: process.env.QBWIN_PROVIDER_ID || "my-provider",
    version: process.env.QBWIN_PROVIDER_VERSION || null,
    sourceChecksum: process.env.QBWIN_PROVIDER_SOURCE_CHECKSUM || null,
    stage,
    message,
    ...fields,
  })}\n`);
}

logStep("info", "usage.request.start", "Fetching usage", {
  timeoutSeconds: process.env.QBWIN_PROVIDER_TIMEOUT_SECONDS || null,
});

console.log(JSON.stringify({
  status: "ok",
  updatedAt: new Date().toISOString(),
  windows: [],
  metadata: {},
}));
```

如果 provider 自己设置 HTTP / CLI 超时，建议低于 `QBWIN_PROVIDER_TIMEOUT_SECONDS`，
这样脚本有机会先输出 `level=error` 的失败日志并正常退出；否则只能由宿主记录
`timeoutOrigin=host`。不要在日志里输出 token、API key、Cookie、授权头、账号 ID、
代理凭据或完整代理 URL。即使宿主会做基础脱敏，provider 仍应从源头避免泄露敏感值。

### Window 字段

| 字段 | 必填 | 说明 |
|---|---|---|
| `id` | 是 | 稳定窗口 ID，会被用户配置引用。 |
| `label` | 是 | UI 显示名称，可以更友好或本地化，但不能作为唯一稳定身份。 |
| `used` | 否 | 已用数量。 |
| `remaining` | 否 | 剩余数量，余额型提供方很常用。 |
| `limit` | 否 | 总额度。 |
| `unit` | 否 | 单位，例如 `requests`、`tokens`、`percent`、`CNY`。 |
| `usedPercent` | 否 | 0-100。 |
| `remainingPercent` | 否 | 0-100。 |
| `warningRemaining` | 否 | 剩余数量低于该值时进入 warning 状态。 |
| `resetAt` | 否 | ISO 8601 时间。 |
| `resetText` | 否 | 人类可读重置说明。 |
| `confidence` | 否 | `exact`、`estimated` 或 `unknown`。 |

## 稳定窗口 ID 与用户自定义

请把每个 `windows[].id` 当成提供方的兼容性契约。用户可以通过本地配置中的
`visibleWindowIds` 和 `windowLabelOverrides` 控制显示顺序、可见性和名称；如果你随意
改 ID，会破坏这些偏好。

```json
{
  "kind": "remote",
  "id": "kimi-coding-2",
  "name": "Kimi Coding - Work",
  "timeoutSeconds": 30,
  "visibleWindowIds": ["300-minute", "usage", "total-quota"],
  "windowLabelOverrides": {
    "300-minute": "5h",
    "usage": "Weekly"
  },
  "envVars": {
    "KIMI_API_KEY": "${secret:KIMI_API_KEY}"
  }
}
```

- `visibleWindowIds` 控制展示哪些窗口以及顺序。
- `windowLabelOverrides` 优先匹配 `window.id`，再兼容旧 label 匹配。
- `timeoutSeconds` 控制 QuotaBarWin 宿主进程等待脚本退出的时间，默认 `30` 秒。
- `label` 只是展示文案，可以变得更清晰或本地化；`id` 应来自稳定 API 语义，例如
  `weekly`、`300-minute`、`tokens-limit-6-1`、`total-quota`。

## 解析供应商原始响应

远程提供方应把供应商 API 的解析逻辑留在脚本内部。QuotaBarWin 只需要脚本最终
输出标准 `provider-snapshot-v1`。

推荐流程：

1. 请求供应商原始 API，或在测试中读取 fixture。
2. 选择用户真正需要看到的 quota / balance 记录。
3. 将供应商字段转换成稳定的 `windows[]` 字段。
4. 将 plan、usageDetails、account metadata 等附加信息放进 `metadata`。
5. stdout 只输出一个 JSON 对象；诊断信息写 stderr。

示例映射：

- BigModel：将 `data.limits[]` 映射为 `windows[]`，用 `type/unit/number` 组合稳定
  ID，`currentValue -> used`，`usage -> limit`，`percentage -> usedPercent`，
  `nextResetTime -> resetAt`。
- Kimi：将 300-minute `limits[].detail` 映射为 `300-minute` / `5h`，将 `usage`
  映射为 weekly，并从 `totalQuota.limit - totalQuota.remaining` 推导总额度用量。
- Codex：优先按 `limit_window_seconds` 识别 5 小时和周窗口，避免 API 调换
  `primary_window` / `secondary_window` 的位置；该字段缺失时兼容旧的位置映射。因为 API
  主要返回百分比，`used` 和 `limit` 可以为 `null`。
- DeepSeek：将每个 `balance_infos[]` 货币映射为类似 `balance-cny` 的窗口，
  `remaining` 为 `total_balance`，`unit` 为币种。可用本地 env var 提供参考总额和
  低余额阈值。
- Command Code：将 `windowLimits.fiveHour` / `windowLimits.weekly`（`used` / `cap`，
  单位 credits）映射为 `5h` 与 `weekly` 窗口，`resetAt` 是 epoch 毫秒且 `0` 表示当前
  没有窗口在跑。月度没有窗口对象，只有 `credits.monthlyCredits` 剩余量，分母来自套餐表
  或 `COMMANDCODE_MONTHLY_CREDITS`；拿不到分母时该窗口不给百分比。

## 本地配置与 Secret

远程脚本不应该包含凭据。外部 runtime 脚本读取 `process.env.NAME`；`builtin-js` 脚本
通过受 permission 约束的 `qb.env.get("NAME")` 或 `qb.env.getOptional("NAME")` 读取。
QuotaBarWin 只会解析和提供实例配置中的环境变量。

对于带 `parameters` 的安装后表单，普通用户输入的 secret 会自动保存到：

```text
<config-dir>/secrets/providers/<provider-instance-id>/<parameter-name>.txt
```

对应 `envVars` 只保存 `${secret:providers/<provider-instance-id>/<parameter-name>}`。该文件默认使用 Windows 数据保护（DPAPI）加密保存（仅当前 Windows 账户可解密，换机或换账户后需重新输入），应用不会把其内容写入 config、日志、诊断或表单回显。这个应用托管形式也通过下述既有 `${secret:...}` resolver 读取。

`${secret:NAME}` 会优先读取 `<config-dir>/secrets/NAME.txt`，找不到时回退到环境变量
`NAME`。这些用户自管文件默认是明文，也可以在设置页的「密钥安全」中随托管密钥一起
加密迁移；加密后仍按同一占位符解析，但需要先关闭加密才能再用文本编辑器直接编辑。
`${env:NAME}` 和 `${file:C:\path\secret.txt}` 也仍然支持。

单账号时，如果 manifest 声明了 `requiredEnvVars: ["KIMI_API_KEY"]`，并且你没有在
设置页填写 `envVars`，QuotaBarWin 会默认尝试读取：

```text
<config-dir>/secrets/KIMI_API_KEY.txt
```

多账号时，请在每个本地提供方实例的 **设置 → 提供方 → 高级 → 环境变量** 中显式
填写映射。等号左侧仍然是脚本需要的环境变量名；等号右侧才是这个账号使用的本地
secret 文件名。

例如同一个 Kimi 提供方的两个账号：

```json
{
  "kind": "remote",
  "id": "kimi-coding",
  "name": "Kimi Personal",
  "envVars": {
    "KIMI_API_KEY": "${secret:KIMI_API_KEY_PERSONAL}"
  }
}
```

```json
{
  "kind": "remote",
  "id": "kimi-coding-2",
  "name": "Kimi Work",
  "envVars": {
    "KIMI_API_KEY": "${secret:KIMI_API_KEY_WORK}"
  }
}
```

对应的本地文件是：

```text
<config-dir>/secrets/KIMI_API_KEY_PERSONAL.txt
<config-dir>/secrets/KIMI_API_KEY_WORK.txt
```

这样两个实例都会向脚本注入同一个 `process.env.KIMI_API_KEY`，但值来自不同的
secret 文件；配置文件中只保存占位符，不保存明文 token。

## 实现示例：Zhipu / BigModel

以下示例调用 Zhipu / BigModel quota endpoint，并输出 `provider-snapshot-v1`。
它们都从 `BIGMODEL_API_KEY` 读取 API key。项目维护的提供方均使用 `builtin-js`，
推荐新提供方也走这条路（用户零依赖）；随后的外部 runtime 示例供兼容参考。

### 内置 JavaScript（`builtin-js`，推荐）

manifest 需声明 `schemaVersion: 2`、`minAppVersion`、`permissions`（如
`env:BIGMODEL_API_KEY`、`net:https://open.bigmodel.cn`），完整字段见上文 manifest
格式。脚本入口是 `.js`，定义同步 `main(qb)` 并直接返回快照对象：

```js
function main(qb) {
  const token = qb.env.get("BIGMODEL_API_KEY");
  const response = qb.http.request(
    "https://open.bigmodel.cn/api/monitor/usage/quota/limit",
    { headers: { Authorization: "Bearer " + token } }
  );
  if (!response.ok) {
    throw new Error("BigModel quota request failed with " + response.status);
  }
  const raw = JSON.parse(response.body);
  if (raw.success === false) {
    return {
      status: "error",
      updatedAt: qb.now(),
      windows: [],
      error: raw.msg || "BigModel quota request failed",
      metadata: {}
    };
  }
  const limits = raw.data && raw.data.limits || [];
  qb.log({
    level: "info",
    stage: "snapshot.ready",
    message: "BigModel snapshot ready",
    windowCount: limits.length
  });
  return {
    status: "ok",
    updatedAt: qb.now(),
    windows: limits.map(limitToWindow),
    metadata: {}
  };
}

function limitToWindow(limit) {
  const usedPercent = numberOrNull(limit.percentage);
  return {
    id: (limit.type + "-" + limit.unit + "-" + limit.number).toLowerCase(),
    label: limit.type,
    used: numberOrNull(limit.currentValue),
    limit: numberOrNull(limit.usage),
    usedPercent: usedPercent,
    remainingPercent: usedPercent === null ? null : Math.max(0, 100 - usedPercent),
    resetAt: typeof limit.nextResetTime === "number"
      ? new Date(limit.nextResetTime).toISOString()
      : null,
    confidence: "exact"
  };
}

function numberOrNull(value) {
  return typeof value === "number" ? value : null;
}
```

### Node.js（外部 runtime）

```js
const token = process.env.BIGMODEL_API_KEY;
if (!token) {
  console.error("BIGMODEL_API_KEY is required");
  process.exit(1);
}

fetch("https://open.bigmodel.cn/api/monitor/usage/quota/limit", {
  headers: { Authorization: `Bearer ${token}` },
})
  .then((res) => {
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return res.json();
  })
  .then((body) => {
    const limits = body.data?.limits ?? [];
    const windows = limits.map((l) => ({
      id: `${l.type}-${l.unit}-${l.number}`.toLowerCase(),
      label: `${l.type} / ${l.unit}`,
      used: l.currentValue ?? null,
      limit: l.usage ?? null,
      unit: l.type === "TOKENS_LIMIT" ? "tokens" : null,
      usedPercent: l.percentage ?? null,
      remainingPercent:
        l.percentage == null ? null : Math.max(0, 100 - l.percentage),
      resetAt: l.nextResetTime
        ? new Date(l.nextResetTime).toISOString()
        : null,
      resetText: null,
      confidence: "exact",
    }));
    console.log(JSON.stringify({
      status: "ok",
      updatedAt: new Date().toISOString(),
      windows,
      metadata: {},
    }));
  })
  .catch((err) => {
    console.error(err.message);
    process.exit(1);
  });
```

### Python（外部 runtime）

```python
import json, os, sys, urllib.request, datetime

token = os.environ.get("BIGMODEL_API_KEY")
if not token:
    sys.exit("BIGMODEL_API_KEY is required")

req = urllib.request.Request(
    "https://open.bigmodel.cn/api/monitor/usage/quota/limit",
    headers={"Authorization": f"Bearer {token}"}
)

with urllib.request.urlopen(req) as res:
    body = json.load(res)

limits = body.get("data", {}).get("limits", [])
windows = []
for l in limits:
    pct = l.get("percentage")
    windows.append({
        "id": f"{l['type']}-{l['unit']}-{l['number']}".lower(),
        "label": f"{l['type']} / {l['unit']}",
        "used": l.get("currentValue"),
        "limit": l.get("usage"),
        "unit": "tokens" if l.get("type") == "TOKENS_LIMIT" else None,
        "usedPercent": pct,
        "remainingPercent": None if pct is None else max(0, 100 - pct),
        "resetAt": datetime.datetime.fromtimestamp(
            l["nextResetTime"] / 1000, tz=datetime.timezone.utc
        ).isoformat() if l.get("nextResetTime") else None,
        "resetText": None,
        "confidence": "exact"
    })

print(json.dumps({
    "status": "ok",
    "updatedAt": datetime.datetime.now(datetime.timezone.utc).isoformat(),
    "windows": windows,
    "metadata": {}
}, ensure_ascii=False))
```

### PowerShell（外部 runtime）

```powershell
$token = $env:BIGMODEL_API_KEY
if (-not $token) { throw "BIGMODEL_API_KEY is required" }

$res = Invoke-RestMethod -Uri "https://open.bigmodel.cn/api/monitor/usage/quota/limit" -Headers @{
  Authorization = "Bearer $token"
}

$windows = @()
foreach ($l in $res.data.limits) {
  $pct = $l.percentage
  $windows += @{
    id = "$($l.type)-$($l.unit)-$($l.number)".ToLower()
    label = "$($l.type) / $($l.unit)"
    used = $l.currentValue
    limit = $l.usage
    unit = if ($l.type -eq "TOKENS_LIMIT") { "tokens" } else { $null }
    usedPercent = $pct
    remainingPercent = if ($null -eq $pct) { $null } else { [math]::Max(0, 100 - $pct) }
    resetAt = if ($l.nextResetTime) {
      ([DateTimeOffset]::FromUnixTimeMilliseconds($l.nextResetTime).UtcDateTime).ToString("o")
    } else { $null }
    resetText = $null
    confidence = "exact"
  }
}

@{
  status = "ok"
  updatedAt = (Get-Date).ToString("o")
  windows = $windows
  metadata = @{}
} | ConvertTo-Json -Depth 10
```

### Bash（Git Bash，外部 runtime）

```bash
#!/usr/bin/env bash
set -euo pipefail

TOKEN="${BIGMODEL_API_KEY:-}"
[ -z "$TOKEN" ] && { echo "BIGMODEL_API_KEY is required" >&2; exit 1; }

RESPONSE=$(curl -fsS -H "Authorization: Bearer $TOKEN" \
  "https://open.bigmodel.cn/api/monitor/usage/quota/limit")

UPDATED_AT=$(date -u +"%Y-%m-%dT%H:%M:%SZ")

WINDOWS=$(echo "$RESPONSE" | jq '[.data.limits[] | {
  id: "\(.type)-\(.unit)-\(.number)" | ascii_downcase,
  label: "\(.type) / \(.unit)",
  used: .currentValue,
  limit: .usage,
  unit: (if .type == "TOKENS_LIMIT" then "tokens" else null end),
  usedPercent: .percentage,
  remainingPercent: (if .percentage == null then null else [0, 100 - .percentage] | max end),
  resetAt: (if .nextResetTime == null then null else (.nextResetTime / 1000 | strflocaltime("%Y-%m-%dT%H:%M:%SZ")) end),
  resetText: null,
  confidence: "exact"
}]')

jq -n --arg updatedAt "$UPDATED_AT" --argjson windows "$WINDOWS" \
  '{status: "ok", updatedAt: $updatedAt, windows: $windows, metadata: {}}'
```

Bash 示例需要 `jq`。Windows 上 Git Bash 通常会随附它。

## 安全检查清单

- **只安装使用可信任的远程提供方。提供方脚本可以直接读取你配置给它的各类
  AI 鉴权信息，并发起网络通讯。** 随发布包内置的项目维护提供方只在你安装并
  完成配置后才会读取对应凭据；不需要的可以不安装，已安装的可以在设置中删除。
- 安装前检查 source URL、runtime 和 required env vars。
- 优先使用带 `providers[].checksum` 的 registry。
- 优先使用带 `checksums.source` 的 manifest；否则无法安全校验更新。
- 缓存的 source 文件位于 app data 目录下的 `providers/remote/<id>/`，这里的
  `<id>` 是本地安装实例 id；同一个 manifest 的多个账号会使用不同目录。

## 示例

完整示例见 [`examples/remote-providers/`](../examples/remote-providers/)：

- `kimi-coding`：Kimi coding quota，需要 `KIMI_API_KEY`。
- `bigmodel-coding-plan`：Zhipu / BigModel coding plan quota，需要
  `BIGMODEL_API_KEY`。
- `codex-usage`：ChatGPT/Codex 5h 和 weekly usage，默认读取
  `~/.codex/auth.json`，也支持 `CODEX_ACCESS_TOKEN` 等覆盖。
- `opencode-go`：OpenCode Go 订阅的 5 小时 / 本周 / 本月额度，需要
  `OPENCODE_GO_API_KEY`；接口只返回百分比。
- `deepseek-balance`：DeepSeek pay-as-you-go balance，需要
  `DEEPSEEK_API_KEY`，支持余额参考值和低余额阈值配置。
- `commandcode`：Command Code 订阅额度和月度余额，使用 `COMMANDCODE_API_KEY` 或本机 CLI 登录。
- `time-flies`：本机时区与当前时间，不需要凭据。

要托管自己的提供方，上传包含 `provider.json` 与源脚本的目录，然后按
[通过 manifest URL 或本地路径安装](#通过-manifest-url-或本地路径安装)中的说明安装。

## 更新远程提供方

在 **添加提供方** 中点击 **刷新列表并检查更新**，即可刷新已启用的来源，并按各账号保存的清单地址检查更新。单个来源刷新失败时可继续使用上次校验成功的目录，其他来源仍可刷新。只有成功联网刷新后才能确认条目下架或地址变更。

在 **已安装提供方** 中可以一起更新同组内有更新的账号，也可以在 **设置 → 提供方** 中逐个检查和应用更新。应用不会在后台自动升级脚本。

检查更新要求新清单包含 `checksums.source`。缺失时请联系提供方维护者补齐后重试。版本升高或同版本脚本校验值变化都会提示更新。可比较的较低版本不会作为更新提供。若只修改了清单，请提高 `version`。

### 应用版本兼容性

发布或远程更新 `builtin-js` 提供方时必须使用 manifest schema 2，并设置其实际所需的
`minAppVersion`。更新前，宿主会先校验 schema 与最低版本；若本体版本不足，会保留当前
缓存、配置和旧脚本不变，并提示用户先升级 QuotaBarWin。旧版应用只支持 schema 1，因此也会
在下载新 source **之前**拒绝 schema 2 manifest；这避免了更新将还能工作的 Node 提供方
覆盖为旧本体无法执行的 `builtin-js` 脚本。为平滑升级，当前版本仍可运行已缓存的 schema 1
`builtin-js` 提供方，但不会从远程安装或更新这类旧 manifest。
