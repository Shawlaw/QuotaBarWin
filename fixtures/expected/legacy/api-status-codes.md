# Local Integration API — baseline status codes (T01 legacy goldens)

Derived from `handle_request` and the response builders in
`src-tauri/src/local_api.rs` at `fc3bea3` (the file is unchanged through the
integration base) and from `docs/local-integration-api*.md`. The bodies are the
`api-*.json` goldens in this directory; `api-*.meta.json` records the status,
method, path and the deterministic response headers of each capture.

| Route | Method | Status | When | Body golden |
|---|---|---:|---|---|
| any (token listener) | any | 401 | The listener has a token and the `Authorization: Bearer <token>` header is missing, lacks the `Bearer ` prefix, or does not match. Auth is checked **before** routing, so unknown routes also answer 401. | `api-401.json` |
| `/v1/health` | GET | 200 | Always. `snapshotAvailable` is `true` when the snapshot cache is readable (in memory or `last_snapshot.quotaBarWin.json`). | `api-health.json`, `api-health-no-snapshot.json` |
| `/v1/snapshot` | GET | 200 | A cached snapshot is readable. `metadata` and `diagnostics` are `null`, provider `error` text is redacted. | `api-snapshot-200.json` |
| `/v1/snapshot` | GET | 404 | No snapshot exists yet (`get_cached_snapshot_from_config_path` → `Ok(None)`), e.g. a fresh app start. | `api-snapshot-404.json` |
| `/v1/snapshot` | GET | 503 | Reading the snapshot failed (`Err`), e.g. the config file cannot be loaded or created. | `api-snapshot-503.json` |
| `/v1/refresh` | POST | 202 | Refresh scheduled (`accepted: true`, `status: "scheduled"`); the refresh runs asynchronously in the app. | `api-refresh-202.json` |
| `/v1/refresh` | POST | 202 | Another API refresh is already running (`accepted: false`, `status: "refresh-in-progress"`). | `api-refresh-in-progress.json` |
| any other path, or a known path with another method | any | 404 | Unknown endpoint. The query string is stripped before routing, so `/v1/health?x=1` is the health route. | `api-404-route.json` |

Every response carries `Content-Type: application/json; charset=utf-8` and
`Cache-Control: no-store`, plus tiny_http's `Server: tiny-http (Rust)` and a
`Date` header (the `Date` value is not deterministic and is not recorded).
Bodies are compact JSON (`serde_json::to_vec`) with **no trailing newline**.
Error bodies are `{"error":{"code":…,"message":…}}` with `code` one of
`unauthorized`, `not_found`, `snapshot_unavailable`.
