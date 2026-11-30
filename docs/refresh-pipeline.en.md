# Refresh pipeline architecture (since v1.10.0)

This document describes the logical boundaries and frozen contracts of the QuotaBarWin backend refresh pipeline: the unit of concurrency, ownership, generations, revisions, ticket life cycle, lock order, the event interface, and the compatibility rules for the existing CLI / Local API / notifications. The frontend consumes the same authoritative view through the `refresh-view-updated` event and the `get_refresh_view` / `request_refresh` commands. Simplified Chinese counterpart: [refresh-pipeline.md](refresh-pipeline.md).

Design core: **Cache First + Bounded Concurrent Fetch + Per-Provider Atomic Commit + Revision-aware Reactive UI**.

- The unit of concurrency is one configured Provider **instance** (an account/credential boundary), not a quota bar, a returned row, or a Provider type.
- When one execution returns several logical rows they are committed atomically as one **complete group** of that instance; at most one actual execution per instance at any time.
- The process-wide concurrency limit is the internal constant `8` (no new user setting).

## 1. Keys and identities

| Key | Definition | Notes |
|---|---|---|
| ContextKey | Normalized config file path: parent directory `canonicalize`d (symlinks resolved) + file name, lower-cased on Windows with unified separators | In-memory state is isolated per ContextKey; different config directories never share state |
| contextId | First 16 hex characters of `sha256(ContextKey)` | Non-secret identifier exposed to the frontend; the path cannot be recovered from it |
| sessionId | 32 random hex characters generated at process start (non-secret) | Lets the frontend detect a backend process switch; events from another session are only adopted through an authoritative read |
| InstanceId | `ProviderConfig::Remote.id` (config instance id) | Not a type name, label, or output row id |
| RowId | `ProviderSnapshot.id` | Under the public `provider-snapshot-v1` protocol it always equals the InstanceId (the runner discards the id/name reported by the script) |
| Generation | Monotonic `u64` per instance per context, starting at 1 | See §3 |
| Revision | Monotonic `u64` per context, assigned by the store | Covers data, status, and presentation changes; the frontend only accepts a greater revision |

## 2. Row ownership (owner mapping)

- The store keeps an owner table `row id → instance id`. Once an execution is accepted, **all rows** it returned form that instance's authoritative output group; the commit removes every previous row of the instance and inserts the new group at the instance's position in the current config order (a dynamic child row that disappears is deleted, never left behind).
- For an **existing cache without owner records** (an older disk cache or a write from another process): row R belongs to instance X if and only if `R.id == X.id` (exact equality, consistent with the existing cache-read and failure-fallback rules). Rows whose owner cannot be determined are neither shown nor used as any instance's failure fallback.
- ID collisions: a row whose id equals **another** configured instance's id is dropped and recorded as a redacted count-only diagnostic; if the main row (`id == InstanceId`) is dropped because of this, the whole group is treated as `internal-error`. Duplicate ownership never pollutes other instances.
- Failure fallback only reuses the history group of the **same effective identity** (same InstanceId and same generation): `windows`, `updated_at`, and `name` are kept, `status` becomes `stale`, `error` and `diagnostics` are replaced. A failure without cache shows `error`/unknown and never produces 0% or a fabricated update time.

## 3. Generations and config changes

Each instance keeps `(generation, signature)`. The `signature` is the SHA-256 of a canonical serialization of the following (internal only; never enters the UI, logs, or events):

- every field of `provider_refresh_signature`: `version`, `manifestUrl`, `sourceUrl`, `providerDir`, `runtime`, `resolvedRuntime`, `proxyUrl`, `timeoutSeconds`, `trustedChecksum`, `envVars` (binding expressions, not resolved values);
- the global `networkProxy`;
- a credential-file fingerprint: `(len, mtime)` of the `${file:…}` paths and user-managed `${secret:NAME}` files referenced by `envVars` — metadata only, contents are never read.

Rules:

| Change | Generation | Effect on accepted data |
|---|---|---|
| Presentation-only change (order, name, colour, shrinking/reordering hidden windows, label overrides, tray/screenshot flags, language, theme, notification settings) | unchanged | Re-projected immediately under the current config; network tasks are unaffected; old results never write back an old presentation config |
| `visibleWindowIds` **expansion** (a window the runner dropped becomes visible again) | +1 | Rows are kept and the instance is marked `stale`: the in-flight task has no data for the restored window, so a fresh fetch is required |
| `envVars`, `version`, `manifestUrl`, `sourceUrl`, `providerDir`, `runtime`, `resolvedRuntime`, `trustedChecksum`, credential-file metadata change (the **identity set**) | +1 | The instance's accepted rows are dropped (shown as unknown until the new generation is accepted); the old cache never poses as the new account |
| Only `proxyUrl`, `timeoutSeconds`, or the global `networkProxy` changed | +1 | Rows are kept, the instance is marked `stale` until the new generation lands |
| Delete / disable | counter kept (tombstone) | Rows are no longer projected; a disabled instance makes no network request |
| Same id re-added / re-enabled | +1 (an old generation is never reused) | Same as an identity-set change: old rows dropped |
| Managed-secret write (`secrets/providers/INSTANCE/…`) | +1 | Same as an identity-set change, and the instance is re-requested at once |

Config saves and commits share **one linearization point**: a commit re-reads the on-disk config under `CONFIG_WRITE_MUTEX` in a short critical section and validates that the instance still exists, is still enabled, and its generation is unchanged; a result that fails validation terminates as `superseded` / `disabled` / `canceled` without touching the store. The critical section never spans a network cycle, so it never blocks a GUI save.

## 4. Scheduler (RefreshCoordinator)

One coordinator per process, shared by every refresh entry (Tauri commands, background timer, tray, main window, in-process Local API); the standalone CLI is another process and coordinates through the file lock (§6).

```
request(scope, reason) -> ticket            returns immediately; registers only, no network
await_ticket(ticket) -> FinalizedRefresh    blocks until every target of the ticket is terminal (non-UI / non-reactor threads only)
read_view() -> RefreshView                  read-only, no network, never waits for the file lock
on_completion(flight, outcome)              called as soon as each worker finishes, without waiting for other instances
```

- `scope`: `All` (frozen target set = every currently enabled instance) or `Single(instanceId)`. `reason`: `manual`, `scheduled`, `api` (informational only; a tray presentation arrives through `request_refresh`, is handled as manual, and joins the active round).
- **Same-generation single-flight**: if the target instance already has a queued/running flight of the same generation, the new ticket only attaches a waiter and schedules nothing; the combinations `all+all`, `all+one`, `one+all`, `tray+timer+api` cause at most one actual execution per instance.
- **Old generation still running**: at most one queued task for the new generation exists, and it starts only after the old worker has actually exited; an instance never executes in parallel.
- **Presentation joins the active round**: when a tray presentation arrives while an unfinished all-scope round exists, it only attaches to that round and completed instances are not queued again; without an active round a new all-scope round starts at the existing cadence (no new TTL).
- **Manual force merges while in flight**: a manual single refresh attaches to a same-generation in-flight flight instead of starting a second one; a manual full refresh attaches to an active full round.
- **Config change**: old-generation tickets terminate as `superseded`; updated targets are never smuggled into a round that already started.
- **Empty set**: a ticket with zero enabled instances completes immediately.
- **Bounded concurrency**: at most `MAX_CONCURRENT_PROVIDER_RUNS = 8` actual executions process-wide; only a task that holds every resource permit consumes a slot; tasks waiting on a resource hold no slot (the scheduler only picks runnable instances). Retries and stabilization happen inside the task's own life cycle (the existing 1 s / 2 s retries and one confirmation run).
- **Terminal outcomes**: `accepted` / `failed` / `superseded` / `disabled` / `canceled` / `internal-error`, exactly one per task; a duplicate completion is never counted twice. Panics, spawn failures, timeouts, lock-acquisition failures, and shutdown all settle and wake their waiters; rounds / flights / the ticket registry stay bounded over a long run.
- **Fairness**: the queue is FIFO by enqueue time; one context never starves another.
- **Window hide/unmount does not cancel** accepted background work; application shutdown stops accepting work, wakes waiters, and waits a bounded time for the writer.

## 5. Snapshot store

- The single authoritative backend store (isolated per ContextKey). Every commit merges into the **latest** state by owner and never rebuilds from a whole-batch snapshot captured by a worker; A and B finishing in either order never overwrite each other.
- Row order follows the current config order, not completion order; presentation filtering/hiding follows the current config; the network runner does not depend on presentation order.
- Every commit: validate the generation → merge the complete authoritative group → assign the next revision → build an immutable `RefreshView` → update memory → enqueue persistence and event recording in commit order → publish the event immediately → notify the ticket target of its terminal state.
- `lastAttemptAt`, `lastSuccessAt`, and phase/outcome are per-instance progress state; the legacy `ProviderSnapshot.updatedAt` and `AppSnapshot.refreshedAt` keep their meaning: `refreshedAt` moves only when every target of a ticket is terminal (as in the v1.9.1 full/single refresh); a partial commit never poses as a completed full refresh.
- Thread-safe reads: reading the view takes the store lock only briefly; the cache mutex is never held across network activity; disk cache reads only see atomically published complete files.

## 6. Lock order and cross-process behaviour

**Lock order (frozen)** — the state lock is only ever taken **after** the commit lock, never the other way around:

```
Chain A (register / dispatch / bookkeeping): owner file lock (held for the round; acquired with no other lock held)
  → coordinator state lock (short; never spans the file lock, Provider execution, disk writes, network, or notifications)
      → store lock (read view / update phase, short)

Chain B (commit): commit lock (guarantees commit order)
  → CONFIG_WRITE_MUTEX (short; re-read and validate the on-disk config) → store lock (sync + merge + assign revision)
  → CONFIG_WRITE_MUTEX / store lock released, still inside the commit lock: enqueue the writer and the event recorder in order
  → still inside the commit lock, take the state lock again for round/ticket bookkeeping and to publish the view, so every
    published envelope is self-consistent (`instances[]` and `rounds[]` come from the same completion sequence);
    commit lock → state lock is the only nesting direction, ownership transitions run outside the lock)
```

The state lock and the commit lock nest only in the direction "commit lock → state lock"; a committing thread must have released the state lock before entering chain B; code that needs the state lock while accessing the store may only take them as "state lock → store lock".

The existing `provider_op_lock` rules are unchanged (portable → provider → config; no network I/O inside a provider lock); it is only taken briefly inside runner execution, while no coordinator/commit/store lock is held.

- **Cross-process refresh ownership**: the exclusive `.refresh.quotaBarWin.lock` file lock of the profile is kept. The GUI coordinator acquires it on a background thread (blocking wait, no global permit consumed, never blocks the GUI or cache reads) and releases it once there are no in-flight tasks, no unfinished tickets, and the writer has flushed; races between release and new requests are resolved by the `None → Acquiring → Held → Releasing` state machine, so nothing runs without ownership.
- **Baseline from another process**: the CLI is a separate process and naturally reads the latest baseline from disk once it holds the lock; every time the GUI acquires ownership it compares the disk cache's `(len, mtime)` with the stamp recorded after its own last write and rebuilds the store from disk on a mismatch (owner by the exact-id rule), never overwriting another process's result with its in-process cache.
- **Cache reads never wait**: `get_cached_snapshot` / `get_refresh_view` / Local API `GET /v1/snapshot` read memory or the atomically published disk file only.
- **Persistence**: the `last_snapshot.quotaBarWin.json` path and schema are kept; a single writer writes in revision order and may coalesce adjacent not-yet-persisted revisions into the newest complete value, never regressing; the temporary file name is unique and `rename` replaces directly (Windows `MoveFileEx REPLACE_EXISTING`); a failure keeps the previous complete file and records a redacted error, retrying / flushing later under the existing error semantics; fast results reach disk while slow tasks are still running.
- **Urgent flush**: when an instance's rows are dropped because of an identity-set change, deletion, or disabling (`ConfigSync.urgent`), the coordinator waits **synchronously** for the writer to reach that revision (off the UI thread, bounded) before publishing the new view, so the old account's rows are never re-adopted by the exact-id rule on the next cold start. Residual risk: the process crashing inside the millisecond window between the config save and the completed urgent flush; this version adds no sidecar, and the window is a documented limitation.
- **Config writes**: every GUI writer keeps using `CONFIG_WRITE_MUTEX`; commit validation is mutually exclusive with it, which forms the shared linearization point. The standalone CLI may also create / migrate / reset the config file through `load_or_create_config` **without holding the refresh file lock** (a one-shot temp+rename atomic replace); commit validation re-reads the disk under `CONFIG_WRITE_MUTEX`, so no "validated in between two writes" interleave can occur, but such CLI writes are not coordinated with the GUI's generation signals — the next `request` / `read_view` / commit runs `sync_config` and catches up. This is a known residual, not a P0 blocker.
- **One coordinator**: the standalone CLI runs the **same** `RefreshCoordinator` in its own process (with a no-op publisher); the old `build_app_snapshot_from_config_path` / `refresh_provider_from_config_path` survive only as wrappers, so there is no second fetch path.

## 7. Events and notifications

- Event detection happens only when an **accepted group is committed**: the group's most recent valid state before the commit is diffed against its new state by id (reusing `quota_events::detect_provider_events`); unchanged groups are not scanned, and there is no second whole-batch detection at the end of a round.
- A failure that keeps the cache never fabricates a quota-recovery or threshold event (the existing failure-state rules apply); history append, the 200-entry cap, and dedupe semantics are unchanged and recorded serially in commit order; notification delivery keeps the existing background dispatch and never blocks another group's UI commit.
- Exactly-once delivery to an external webhook is not promised under arbitrary crashes or network loss; normal concurrency, repeated UI events, retries, and restarts must not record or dispatch anything extra.

## 8. Event protocol (RefreshViewV1)

```
RefreshView {
  schemaVersion: 1,
  sessionId, contextId,
  revision,                             // monotonic; the frontend only accepts greater
  snapshot: AppSnapshot | null,         // latest accepted snapshot, filtered/ordered/named by the current config
  instances: [{ instanceId, generation, phase: "idle"|"queued"|"running",
                flightId?, lastAttemptAt?, lastSuccessAt?,
                outcome?: "accepted"|"failed"|"superseded"|"disabled"|"canceled"|"internal-error",
                stale, rowIds: [], lastError? }],
  rounds: [{ refreshId, scope: "all"|"provider", targetId?, total, terminal,
             accepted, failed, superseded, canceled, startedAt, finishedAt? }],
  configPresentationRevision
}
```

- Tauri commands: `get_refresh_view() -> RefreshView` (read-only, no network, returns immediately); `request_refresh({scope:"all"} | {scope:"provider", providerId}) -> RefreshView` (registers a ticket and returns the current view immediately; an invalid id returns the same error as the existing single refresh). Tauri event: `refresh-view-updated`, payload is the complete `RefreshView`, sent as soon as each group commits (never waiting for the batch); queued/running transitions that carry no quota data may be coalesced.
- The payload only contains redacted fields: no config plaintext, token, raw request/response, or stderr that might carry credentials (the `ProviderSnapshot.diagnostics` field keeps the existing redaction rules). `instances[].lastError` appears only when the instance has no row that carries the error (for example a worker crash or unattributable output) and is redacted.
- Frontend rules: register the listener first (await success), then read the authoritative view; reads and events all pass through one reducer: within the same session/context only a greater revision is accepted, the same revision is idempotent; a different session or context is only adopted through an authoritative read; the complete envelope lets intermediate revisions be skipped; focus/presentation/reopen read proactively; a failed listener degrades to a bounded cache read / reconnect and never polls the network.
- The existing `snapshot-refreshed` event keeps its payload and timing (emitted exactly once per legacy completion boundary: background timer and Local API refreshes) and **no longer** drives unconditional overwrites in the new UI; legacy `get_cached_snapshot` / command results likewise never replace frontend state unconditionally.

## 9. Existing entries and compatibility contracts

| Entry | v1.10.0 behaviour | Contract kept unchanged |
|---|---|---|
| `refresh_snapshot` command | `request(all)` + await the ticket | Returns `AppSnapshot` after every target is terminal |
| `refresh_provider` command | `request(single)` + await | Waits only for itself; invalid-id error text unchanged |
| `get_cached_snapshot` command | Reads the store (memory, else disk) | Returns immediately; `Option<AppSnapshot>` |
| Background timer refresh | `request(all, scheduled)` + await | Interval / minimum interval unchanged; emits `snapshot-refreshed` once on completion |
| Local API `POST /v1/refresh` | In-process `request(all, api)` | 202 + immediate return; emits once on completion |
| Local API `GET /v1/snapshot`, `/v1/health` | Reads the store | Status codes, fields, `Cache-Control: no-store`, `appVersion` unchanged |
| CLI `get` / `check` / `validate` | Unchanged (separate process: file lock + disk baseline) | Exit codes 0/10/11/20/30/64, exactly one JSON line on stdout, `--refresh` waits for the lock, `--cached` does not |
| Provider setup "test connection" / `validate --run` | Shares the runner, never commits to the real store | Writes no snapshot cache; keeps the resource constraints |
| Config schema | Unchanged (no new user settings) | 29 |

## 10. Runtime isolation

- `builtin-js`: a fresh engine per execution and QuickJS has no process-global mutable state, so runs are parallel-safe.
- `node` / `python` / `pwsh` / `bash` / absolute executable path: one process per execution with its own cwd and pipes, parallel-safe; a timeout must terminate the whole process tree and reclaim the pipes within a bound so the worker always returns.
- No process-global env/cwd mutation; temporary directories are per task; log writes are serialized; reading and writing credentials are separated so two instances never read each other's managed secrets.

## 11. Observability

Redacted diagnostics only: opaque round/flight ids, anonymous instance numbers, queuedAt / startedAt / validatedAt / committedAt / emitAt, terminal reason, in-flight count, queue depth, writer latency, notification enqueue. Local durations use a monotonic clock; no new always-on high-frequency logging and real quota values are not logged by default.
