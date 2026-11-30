# Refresh view fixtures

Authoritative `RefreshView` envelopes (`schemaVersion: 1`) shared by the Rust
(`include_str!`) and TypeScript tests. They use fake accounts only
(`fixture-a` … `fixture-d`, one `weekly` window each) and contain no secrets.

| File | Scenario | Expected consumer behaviour |
|---|---|---|
| `01-pending.json` | Round 100 started; all four instances running on cached data (80/70/60/50) | Render cached values immediately; global refresh indicator on; no card hidden |
| `02-c-first.json` | Revision 3: C (55) and D (45) accepted while A and B still run | Only C/D rows change; `refreshedAt` unchanged (round not finished) |
| `03-failed-stale.json` | Revision 5: A accepted (75), B failed with cache → `stale`, original `updatedAt`, round finished | B keeps 70 with stale/error style; `refreshedAt` moves only now |
| `04-stale-revision.json` | Revision 2 arriving after revision 3 | Must be rejected by the reducer (older revision, same session/context) |
| `05-generation-change.json` | Revision 7: A's credentials changed → generation 2, rows dropped, queued; B renamed; round 105 targets only A | Old A rows never shown as the new account; name change applies immediately |

Normalization for comparisons: `sessionId`/`contextId` are fixed strings; all
timestamps are fixed RFC 3339 values with milliseconds.

Shape note: the fixtures omit absent optional snapshot fields (`used`, `limit`,
`unit`, `resetText`, `error`, `diagnostics`, `metadata`) and write integers
(`80`) for readability. The live `refresh-view-updated` payload serializes the
legacy snapshot exactly as `get_cached_snapshot` always has — absent optionals
as explicit `null` and percentages as JSON numbers (`80.0`), which TypeScript
and Rust consumers accept identically. The envelope, `instances[]` and
`rounds[]` shapes are byte-exact (Rust `refresh_types` tests pin them).
