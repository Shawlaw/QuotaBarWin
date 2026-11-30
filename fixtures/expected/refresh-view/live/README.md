# Live refresh-view envelopes (recorded from the real pipeline)

These are **not** hand-written. Every `NN-*.json` here was published by the
production refresh pipeline of `docs/refresh-pipeline.md` §4–§8 and recorded by
`src-tauri/src/refresh_live_chain.rs`:

- the real `RefreshCoordinator` (tickets, single-flight, generation bumps,
  ownership state machine, round bookkeeping);
- the real `ProductionRunner`, which spawns `node` child processes running the
  Provider scripts below (with the real 1 s / 2 s retry back-off);
- the real `SnapshotStore` (owner mapping, legacy adoption, stale fallback,
  revision assignment);
- the real `FileSnapshotWriter`, `TransitionEventRecorder`,
  `FileOwnershipGate` (`.refresh.quotaBarWin.lock`) and `FileLegacyCacheReader`
  (`last_snapshot.quotaBarWin.json`), all in a temp directory.

Only the `ViewPublisher` is a recorder and the clock is a `TestClock`, so
every stamp the pipeline assigns is fixed. Fake accounts only; no secrets.

`cargo test --manifest-path src-tauri/Cargo.toml refresh_live_chain` reruns the
whole scenario against real child processes and asserts that the live output
equals these files exactly (after the normalization below). Set
`QBW_RECORD_LIVE_FIXTURES=1` to re-record them.

## Scenario

Config order `fixture-a`, `fixture-b`, `fixture-c`, `fixture-d`; the legacy disk
cache is seeded with the rows of `../01-pending.json` (80/70/60/50, one
`weekly` window each, `updatedAt` 09:50, `refreshedAt` 10:00). Each Provider
script prints one `weekly` window whose `usedPercent` and `updatedAt` come from
a `stamp.txt` the test writes before each run (so no wall-clock time leaks into
rows). Rounds are one minute apart on the test clock (10:01, 10:02, 10:03)
because the tray prints "last refreshed" with minute precision; commits inside
a round are sub-second apart. Scripts block on a per-run file barrier
(`release-<run>.txt`, bounded at 20 s): A on every run, B and D on their first
run only, C never. `fail.txt` makes a script print to stderr and exit 2.

| Step | What happened | Envelope shows |
|---|---|---|
| `01-running` | Round 1 requested; all four scripts announced themselves and are blocked on their barrier | All four `running` on the cached rows; `lastSuccessAt` is the legacy row's `updatedAt`; round 1 open, `refreshedAt` unchanged |
| `02-c-accepted` | C (fast script) commits 55 | C idle/accepted; A, B, D still `running`; round 1 terminal 1/4; `refreshedAt` unchanged |
| `03-d-accepted` | D is released and commits 45 | A and B still `running` on 80/70; round 1 terminal 2/4. `read_view` at this instant equals this envelope (asserted in Rust: store and emit agree before the slow ones release) |
| `04-a-accepted` | A is released and commits 75 | Only B still `running`; round 1 terminal 3/4; `refreshedAt` still unchanged |
| `05-b-failed-stale` | `fail.txt` is set, B is released: the script exits 2, the runner retries twice (1 s, 2 s) and gives up | B keeps its cached row (70, original `updatedAt`) as `stale` with the redacted error and `exitCode: 2`; **round 1 finishes in the same envelope** (`refreshedAt` moves to 10:01:00.600) |
| `07-presentation-change` | Round 2 requested with A held; B, C, D commit (B recovers). B is renamed and moved first in the config; `config_changed` | Rows re-projected in the new order with the new name at once; A still `running`; no generation moved, no row dropped; `configPresentationRevision` 2 |
| `08-second-finished` | A is released and commits | Round 2 finished (4 accepted); `refreshedAt` 10:02:00.500 |
| `09-generation-change` | Round 3 requested with A held; B, C, D commit. An env binding of A changes (`config_changed`) | A is generation 2, `idle`, `outcome: superseded`, `rowIds: []`, no `lastSuccessAt`; its rows are gone from the view **and from disk** (urgent flush); round 3 still open (the generation-1 worker is still running) |
| `10-requeued-behind-old-flight` | A provider ticket for A is registered | A `queued` (flight 13) behind the still-running generation 1; rounds 3 and 4 are both open |
| `11-superseded-then-requeued` | The generation-1 flight is released | Its result is rejected: round 3 finishes with `superseded: 1`, `refreshedAt` 10:03:00.400; A is still `queued` for generation 2, no old row landed |
| `12-gen2-running` | The old worker exited | Generation 2 starts (same flight id); A is still without a row |
| `13-gen2-accepted` | Generation 2 is released and commits 40 | A is back with the new account's value in config order; round 4 finished; `refreshedAt` 10:03:00.600 |

`manifest.json` lists every envelope with its revision, rounds and an
`assert` block derived from the normalized view (row order, per-row
`usedPercent`/`status`/`name`/`updatedAt`, per-instance generation/phase/
outcome, `refreshedAt`, whether a round is still active). The frontend live
tests replay the envelopes through the real store/reducer and assert both
windows against that block.

## What the real pipeline did (differences from the hand-written fixtures)

- **There is no `06`.** The hand-written brief expected a
  "B failed with cache" envelope followed by a separate "round finished"
  envelope. The coordinator publishes B's commit and the round bookkeeping
  (which moves `refreshedAt`) as **one** view (`complete()` runs both before
  its single `Action::Publish`), so `05-b-failed-stale.json` is also the
  round-finish envelope. The global indicator is therefore already off at 05.
- **Accepted rows carry `diagnostics`.** The real runner attaches
  `{checkedAt, messages: [], commandPath, exitCode: 0, durationMs, timedOut:
  false, stderr: null}` to every accepted row; only the adopted legacy rows
  have `diagnostics: null`. The hand-written fixtures omit `diagnostics` on
  accepted rows.
- **A failed row keeps its original `updatedAt` but gets fresh
  `diagnostics`** (`exitCode: 2`, the redacted stderr of the last attempt), and
  the instance keeps `lastSuccessAt` from the legacy row while `lastAttemptAt`
  moves. Matches the hand-written `03-failed-stale.json` semantics, with real
  values instead of a timeout.
- **`config_changed` alone does not requeue.** After an identity change the
  instance is `idle` with `outcome: "superseded"` while its old worker is still
  running (09); only a new ticket queues the new generation (10). The
  hand-written `05-generation-change.json` merges both moments into one
  envelope with a provider round already present.
- **`refreshedAt` moves whenever a ticket finishes**, even when one of its
  targets ended `superseded` (11: 10:03:00.400) — it is a "round finished"
  stamp, not a "every row is fresh" stamp.
- **Finished rounds accumulate** in `rounds[]` (up to 16); the hand-written
  fixtures show at most two.
- **Revisions are not consecutive** (9, 10, 11, 12, 14, 26, 28, 40 …): phase
  changes and config syncs bump the store revision without publishing. The
  frontend only requires a strictly greater revision.

## Normalization

Compared as JSON, byte for byte. The recorder replaces exactly:

- `sessionId` → `fixture-session-0001`, `contextId` → `fixturectx00000001`;
- `snapshot.providers[].diagnostics.checkedAt` → `<TS>` (the runner's own
  wall-clock stamp);
- `diagnostics.durationMs` → `0`;
- `diagnostics.commandPath` → `<NODE_EXE>`.

Row `updatedAt` values are **not** masked: they come from the scripts'
`stamp.txt`, and the recorder fails if any other value appears. Object keys are
sorted (`serde_json::Value`); the key order of the wire payload is pinned by
`refresh_types` tests on the hand-written fixtures.
