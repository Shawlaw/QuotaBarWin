# 刷新管线架构（v1.10.0 起）

本文描述 QuotaBarWin 后端刷新管线的逻辑边界与冻结契约：并发单位、所有权、代际（generation）、修订号（revision）、票据（ticket）生命周期、锁顺序、事件接口以及与既有 CLI / Local API / 通知的兼容规则。前端通过 `refresh-view-updated` 事件与 `get_refresh_view` / `request_refresh` 命令消费同一权威视图。英文对照版见 [refresh-pipeline.en.md](refresh-pipeline.en.md)。

设计核心：**Cache First + Bounded Concurrent Fetch + Per-Provider Atomic Commit + Revision-aware Reactive UI**。

- 并发单位是一个已配置的 Provider **实例**（账户/凭据边界），不是每根额度条、每个返回行或每种 Provider 类型。
- 一次执行返回多个逻辑行时，作为同一实例的一个**完整组**原子提交；同一实例同一时刻最多一个实际执行。
- 进程级并发上限为内部常量 `8`（不新增用户配置）。

## 1. 键与身份

| 键 | 定义 | 说明 |
|---|---|---|
| ContextKey | 规范化后的配置文件路径：父目录 `canonicalize`（解析符号链接）+ 文件名，Windows 下小写、统一分隔符 | 内存缓存按 ContextKey 隔离；不同配置目录绝不共享状态 |
| contextId | `sha256(ContextKey)` 前 16 个十六进制字符 | 暴露给前端的非秘密标识，不可逆推路径 |
| sessionId | 进程启动时生成的 32 位随机十六进制串（非秘密） | 前端据此识别后端进程切换；不同 session 的事件只能通过权威读取切换 |
| InstanceId | `ProviderConfig::Remote.id`（配置实例 ID） | 不是类型名、label 或输出行 ID |
| RowId | `ProviderSnapshot.id` | 公开协议 `provider-snapshot-v1` 下恒等于 InstanceId（运行器丢弃脚本自报的 id/name） |
| Generation | 每个 context 内每个实例的单调递增 `u64`，从 1 开始 | 见 §3 |
| Revision | 每个 context 内单调递增 `u64`，由 store 分配 | 覆盖数据、状态、配置展示变化；前端只能接受更大的 revision |

## 2. 行所有权（owner mapping）

- store 维护 `row id → instance id` 的 owner 表。一次执行被接受后，该实例返回的**全部行**构成其权威输出组；提交时删除该实例先前的全部行，再把新组插入到该实例在当前配置顺序中的位置（动态子行消失即删除，不残留）。
- 对**无 owner 记录的既有缓存**（旧版磁盘缓存或外进程写入）：行 R 属于实例 X 当且仅当 `R.id == X.id`（精确相等，与既有缓存读取/失败回退规则一致）。无法确定归属的行既不展示，也不得作为任何实例的失败回退。
- ID 冲突：若某行 id 等于**另一个**已配置实例的 id，该行被丢弃并记录仅含计数的脱敏诊断；若主行（`id == InstanceId`）因此被丢弃，整组按 `internal-error` 处理。重复归属不得污染其他实例。
- 失败回退只复用**同一有效身份**（同 InstanceId 且同 generation）的历史组：保留原 `windows`、`updated_at`、`name`，`status` 置为 `stale`，覆盖 `error` 与 `diagnostics`。无缓存的失败显示 `error`/未知，绝不生成 0% 或伪造更新时间。

## 3. 代际（generation）与配置变更

每个实例保存 `(generation, signature)`。`signature` 是对下列内容规范序列化后的 SHA-256（仅内部使用，不进入 UI/日志/事件）：

- `provider_refresh_signature` 的全部字段：`version`、`manifestUrl`、`sourceUrl`、`providerDir`、`runtime`、`resolvedRuntime`、`proxyUrl`、`timeoutSeconds`、`trustedChecksum`、`envVars`（绑定表达式，非解析值）；
- 全局 `networkProxy`；
- 凭据文件指纹：`envVars` 引用的 `${file:…}` 路径与用户自管 `${secret:NAME}` 文件的 `(len, mtime)`——只统计元数据，不读取内容。

规则：

| 变更 | generation | 对已接受数据的影响 |
|---|---|---|
| 纯展示变更（顺序、名称、颜色、缩小/重排隐藏窗口、label 覆盖、托盘/截图开关、语言、主题、通知设置） | 不变 | 立即按当前配置重新投影，网络任务不受影响，旧结果不得回写旧展示配置 |
| `visibleWindowIds` **扩大**（重新显示此前被运行器丢弃的窗口） | +1 | 保留行并标记 `stale`：在途任务没有该窗口的数据，必须重新获取 |
| `envVars`、`version`、`manifestUrl`、`sourceUrl`、`providerDir`、`runtime`、`resolvedRuntime`、`trustedChecksum`、凭据文件元数据变化（**身份集**） | +1 | 丢弃该实例已接受的行（显示未知，直到新代际结果被接受）；新代际完成前旧缓存不得冒充新账号 |
| 仅 `proxyUrl`、`timeoutSeconds`、全局 `networkProxy` 变化 | +1 | 保留行，实例标记 `stale`，等待新代际结果 |
| 删除 / 禁用 | 保留计数（tombstone） | 行不再投影；禁用项不发网络请求 |
| 同 ID 重新添加 / 重新启用 | +1（绝不复用旧代际） | 同"身份集"变更：丢弃旧行 |
| 托管密钥写入（`secrets/providers/INSTANCE/…`） | +1 | 同"身份集"变更 |

配置保存与提交使用**共同线性化点**：提交在短临界区内持有 `CONFIG_WRITE_MUTEX` 重新读取磁盘配置并校验实例仍存在、仍启用、generation 未变；校验失败的结果按 `superseded` / `disabled` / `canceled` 终止，不写 store。该临界区不跨越任何网络周期，因此不会阻塞 GUI 保存。

## 4. 调度器（RefreshCoordinator）

进程内唯一协调器，所有刷新入口（Tauri 命令、后台定时、托盘、主窗口、同进程 Local API）共用；独立 CLI 是另一进程，通过文件锁协调（§6）。

```
request(scope, reason) -> ticket      立即返回；只登记，不做网络
await_ticket(ticket) -> FinalizedRefresh   阻塞直到该票据目标集合全部终态（只能在非 UI/非 async reactor 线程调用）
read_view() -> RefreshView            只读、无网络、不等文件锁
on_completion(flight, outcome)        每个 worker 结束时立即调用，不等待其他实例
```

- `scope`：`All`（冻结目标 = 当前全部已启用实例）或 `Single(instanceId)`。`reason`：`manual`、`scheduled`、`api`（仅作记录；托盘展示经 `request_refresh` 到达，按 manual 处理并加入活跃轮次）。
- **同代际 single-flight**：目标实例若已有同 generation 的 queued/running flight，则新票据只挂接等待者，不再调度；`all+all`、`all+one`、`one+all`、`tray+timer+api` 的组合对同一实例至多一个实际执行。
- **旧代际运行中**：新代际任务最多一个待运行（queued），必须等旧 worker 真正退出后才能开始；同一实例绝不并行执行。
- **presentation 加入活跃轮次**：托盘展示到达时若存在未结束的全量轮次，则只挂接该轮次，已完成的实例不得再次入队；若没有活跃轮次，则按既有节奏发起新的全量轮次（不新增 TTL）。
- **手动 force 在在途时合并**：手动单项遇同代际在途 flight 时挂接而非发第二个；手动全量遇活跃全量轮次时挂接。
- **配置变更**：旧代际票据按 `superseded` 终止；更新后的目标不偷偷加入已开始的旧票据。
- **空集合**：零启用实例的票据立即完成。
- **有界并发**：进程级最多 `MAX_CONCURRENT_PROVIDER_RUNS = 8` 个实际执行；只有取得全部资源许可的任务才消耗名额；等待同一资源的任务不占名额（调度器只挑选可运行实例）。重试与稳定性确认在该任务生命周期内完成（沿用 1 s / 2 s 重试与一次确认运行）。
- **终态**：`accepted` / `failed` / `superseded` / `disabled` / `canceled` / `internal-error`，每个任务有且只有一个终态；重复 completion 不重复计数。panic、spawn 失败、超时、锁获取失败、shutdown 都必须收尾并唤醒等待者；长时间运行后 rounds / flights / 票据注册表有界。
- **公平性**：队列按入队时间 FIFO；单 context 不得饥饿其他 context。
- **窗口 hide/unmount 不取消**已接受的后台任务；应用 shutdown 停止接受新任务、唤醒等待者、有界等待 writer。

## 5. Snapshot Store

- 后端唯一权威 store（按 ContextKey 隔离）。每次 commit 从**最新** state 按 owner 合并，绝不从 worker 捕获的整批旧快照重建；A/B 任意完成顺序不互相覆盖。
- 行顺序由当前配置顺序决定，不按完成顺序追加；展示过滤/隐藏按当前配置；网络 runner 不依赖展示顺序。
- 每次提交：校验 generation → 按完整权威组合并 → 分配下一个 revision → 生成不可变 `RefreshView` → 更新内存 → 按 commit 顺序把持久化与事件记录入队 → 立即发布事件 → 通知票据目标终态。
- `lastAttemptAt`、`lastSuccessAt`、phase/outcome 属于实例的进度状态；legacy `ProviderSnapshot.updatedAt` 与 `AppSnapshot.refreshedAt` 语义不变：`refreshedAt` 只在一个票据的目标集合全部终态时更新（与 v1.9.1 全量/单项刷新一致），部分提交不得冒充全量完成。
- 线程安全读：读视图只取 store 短锁，不在网络期间持有 cache mutex；读取磁盘缓存只读原子发布的完整文件。

## 6. 锁顺序与跨进程

**锁顺序（冻结）**——状态锁只能在 commit 锁**之后**取得，永不反向：

```
链 A（登记/派发/记帐）：owner 文件锁（整轮持有；获取时不持有任何其他锁）
  → coordinator 状态锁（短；绝不跨越文件锁获取、Provider 执行、磁盘写入、网络、通知）
      → store 锁（读视图 / 更新 phase，短）

链 B（提交）：commit 锁（保证 commit 顺序）
  → CONFIG_WRITE_MUTEX（短；重读磁盘配置校验）→ store 锁（sync + merge + 分配 revision）
  → 释放 CONFIG_WRITE_MUTEX / store 锁后，仍在 commit 锁内按顺序入队 writer 与事件记录
  → 仍在 commit 锁内重新取得状态锁做 round/ticket 记帐并发布视图（保证每个发布的 envelope 自洽：
     `instances[]` 与 `rounds[]` 来自同一完成序列；commit 锁 → 状态锁是唯一方向，所有权转换在锁外执行）
```

状态锁与 commit 锁只按"commit 锁 → 状态锁"一个方向嵌套；提交线程在进入链 B 之前必须已释放状态锁；读写 store 时若同时需要状态锁，只能按"状态锁 → store 锁"的顺序。

既有 `provider_op_lock` 规则不变（portable → provider → config；不在 provider 锁内做网络 I/O），只在 runner 执行内部短暂获取，此时不持有 coordinator/commit/store 锁。

- **跨进程刷新所有权**：保留同 profile 的 `.refresh.quotaBarWin.lock` 独占文件锁。GUI 协调器在后台线程获取（阻塞等待，不占全局名额、不阻塞 GUI 与缓存读取），在"无在途任务、无未完成票据且 writer 已刷新"后释放；释放与新请求的竞态由状态机 `None → Acquiring → Held → Releasing` 解决，不留无所有权运行。
- **外进程基线**：CLI 是独立进程，获锁后天然从磁盘读取最新基线；GUI 每次取得所有权时比较磁盘缓存的 `(len, mtime)` 与自己上次写入的戳记，不一致即从磁盘重建 store（owner 按精确 id 规则），绝不以进程内旧 cache 覆盖另一进程结果。
- **缓存读取不等待**：`get_cached_snapshot` / `get_refresh_view` / Local API `GET /v1/snapshot` 只读内存或原子发布的磁盘文件。
- **持久化**：保留 `last_snapshot.quotaBarWin.json` 路径与 schema；单 writer 按 revision 顺序写入，可合并未落盘的相邻 revision 到最新完整值，禁止回退；临时文件名唯一，`rename` 直接替换（Windows `MoveFileEx REPLACE_EXISTING`）；失败保留旧完整文件并记录脱敏错误，按原有错误语义重试/最终 flush；快结果在慢任务运行期间即落盘。
- **紧急落盘**：当某实例的行因身份集变更、删除或禁用被丢弃时（`ConfigSync.urgent`），协调器在发布新视图前**同步**等待 writer 刷到该 revision（非 UI 线程、有界超时）。这样旧账号的行不会在下次冷启动时按精确 id 规则被重新认领。残余风险：进程在"配置已保存、紧急落盘尚未完成"的毫秒窗口内崩溃；本版不引入 sidecar，该窗口记录为已知限制。
- **配置写入**：GUI 内所有写入口继续使用 `CONFIG_WRITE_MUTEX`；提交校验与之互斥，构成共同线性化点。独立 CLI 在**未持有刷新文件锁**时也可能通过 `load_or_create_config` 创建/迁移/重置配置文件（一次性 temp+rename 原子替换）；提交校验在 `CONFIG_WRITE_MUTEX` 下重读磁盘，因此不会出现"校验与写入之间被插入"的交错，但 CLI 的这类写入不与 GUI 的 generation 同步信号协调——下一次 `request`/`read_view`/提交时的 `sync_config` 会补齐。这是已知残余，不是 P0 阻塞。
- **同一协调器**：独立 CLI 在自己的进程内运行**同一个** `RefreshCoordinator`（发布器为空实现），旧的 `build_app_snapshot_from_config_path` / `refresh_provider_from_config_path` 仅作为 wrapper 保留，不存在第二套 fetch 逻辑。

## 7. 事件与通知

- 事件检测只在**已接受组的提交**时进行：使用该组 commit 前最近有效状态与之后状态做按 id 的差异检测（沿用 `quota_events::detect_provider_events`），未变化的其他组不纳入检测；final 阶段不再整批二次检测。
- 失败保留缓存不伪造额度恢复/阈值越界事件（沿用既有失败状态规则）；历史 append、200 条上限、去重语义不变，按 commit 顺序串行记录；通知投递沿用已有后台派发，不阻塞任何组的 UI 提交。
- 不承诺外部 webhook 在任意崩溃/网络中断下 exactly-once；要求正常并发、重复 UI 事件、重试与重启不额外重复记录/调度。

## 8. 事件协议（RefreshViewV1）

```
RefreshView {
  schemaVersion: 1,
  sessionId, contextId,
  revision,                             // 单调；前端只接受更大
  snapshot: AppSnapshot | null,         // 已按当前配置过滤/排序/命名的最新接受快照
  instances: [{ instanceId, generation, phase: "idle"|"queued"|"running",
                flightId?, lastAttemptAt?, lastSuccessAt?,
                outcome?: "accepted"|"failed"|"superseded"|"disabled"|"canceled"|"internal-error",
                stale, rowIds: [], lastError? }],
  rounds: [{ refreshId, scope: "all"|"provider", targetId?, total, terminal,
             accepted, failed, superseded, canceled, startedAt, finishedAt? }],
  configPresentationRevision
}
```

- Tauri 命令：`get_refresh_view() -> RefreshView`（只读、无网络、立即返回）；`request_refresh({scope:"all"} | {scope:"provider", providerId}) -> RefreshView`（登记票据并立即返回当前视图；无效 ID 返回与既有单项刷新相同的错误）。Tauri 事件：`refresh-view-updated`，payload 为完整 `RefreshView`，每次组提交立即发送（不等整批）；queued/running 等不涉及额度的状态可批处理。
- payload 只含脱敏字段：不含配置明文、token、原始请求/响应或可能含凭据的 stderr（`ProviderSnapshot.diagnostics` 字段沿用既有脱敏规则）。`instances[].lastError` 仅在该实例没有可承载错误的行（例如 worker 崩溃/无法归属的输出）时出现，内容已脱敏。
- 前端规则：先注册监听（等待成功）再读权威视图；读与事件全部经过同一 reducer：同 session/context 只接受更大 revision，同 revision 幂等；不同 session 或不同 context 只能由权威读取切换；完整 envelope 可跳过中间 revision；focus/presentation/reopen 主动读取；监听失败退化为有界缓存读/重连，不轮询网络。
- 既有 `snapshot-refreshed` 事件保持原 payload 与完成时机（每个 legacy 完成边界只 emit 一次：后台定时与 Local API 刷新），**不再**直接驱动新版 UI 的无条件覆盖；legacy `get_cached_snapshot` / 命令返回值同样不得无条件替换前端状态。

## 9. 既有入口与兼容合同

| 入口 | v1.10.0 行为 | 保持不变的合同 |
|---|---|---|
| `refresh_snapshot` 命令 | `request(all)` + 等待票据 | 全部目标终态后返回 `AppSnapshot` |
| `refresh_provider` 命令 | `request(single)` + 等待 | 只等待自身；无效 ID 错误文本不变 |
| `get_cached_snapshot` 命令 | 读 store（内存，否则磁盘） | 立即返回；`Option<AppSnapshot>` |
| 后台定时刷新 | `request(all, scheduled)` + 等待 | 间隔/最小间隔不变；完成后 emit `snapshot-refreshed` 一次 |
| Local API `POST /v1/refresh` | 同进程 `request(all, api)` | 202 + 立即返回；完成后 emit 一次 |
| Local API `GET /v1/snapshot`、`/v1/health` | 读 store | 状态码、字段、`Cache-Control: no-store`、`appVersion` 不变 |
| CLI `get` / `check` / `validate` | 不变（独立进程：文件锁 + 磁盘基线） | 退出码 0/10/11/20/30/64、stdout 仅一行 JSON、`--refresh` 等锁、`--cached` 不等锁 |
| Provider 设置"测试连接" / `validate --run` | 共用 runner，不提交正式 store | 不写快照缓存；沿用安全资源约束 |
| 配置 schema | 不变（无新增用户设置） | 29 |

## 10. 运行时隔离

- `builtin-js`：每次执行新建引擎，QuickJS 无进程级可变状态，可并行。
- `node` / `python` / `pwsh` / `bash` / 绝对路径可执行文件：每次执行独立进程、独立 cwd 与管道，可并行；超时必须终止整个进程树并有界回收管道，保证 worker 一定返回。
- 禁止进程级 env/cwd 改动；临时目录按任务隔离；日志写入串行化；读凭据与写凭据分离，两个实例不会读到对方的托管密钥。

## 11. 可观察性

仅脱敏调试信息：round/flight 的不透明 ID、实例匿名编号、queuedAt / startedAt / validatedAt / committedAt / emitAt、终态原因、在途数、队列深度、writer 延迟、通知入队。本地耗时用单调时钟；不新增常驻高频日志，不默认记录真实额度。
