const CODEX_USAGE_URL = "https://chatgpt.com/backend-api/wham/usage";
const CODEX_SESSION_WINDOW_SECONDS = 5 * 60 * 60;
const CODEX_WEEKLY_WINDOW_SECONDS = 7 * 24 * 60 * 60;

function main(qb) {
  logStep(qb, "info", "provider.start", "Codex provider started");
  const raw = readUsage(qb);
  const normalized = normalizeRateLimitWindows(raw.rate_limit);
  const windows = [];
  if (normalized.session) windows.push(windowFromUsage("5h", "5h", normalized.session));
  if (normalized.weekly) windows.push(windowFromUsage("weekly", "Weekly limit", normalized.weekly));
  if (windows.length === 0) {
    const error = "Codex usage response contained no usable quota windows";
    logStep(qb, "warn", "snapshot.empty", error);
    return { status: "error", error, windows };
  }
  logStep(qb, "info", "snapshot.ready", "Codex snapshot ready", {
    status: "ok",
    windowCount: windows.length,
    planType: raw.plan_type || null
  });
  return {
    status: "ok",
    updatedAt: qb.now(),
    windows,
    metadata: { planType: raw.plan_type || null, credits: raw.credits || null }
  };
}

// CODEX_CREDENTIAL_SOURCE selects where the credentials come from. "chatgpt",
// "local" and "manual" are mutually exclusive; anything else keeps the
// automatic order that configurations saved before the choice existed rely on.
function readUsage(qb) {
  const source = (qb.env.getOptional("CODEX_CREDENTIAL_SOURCE") || "").trim().toLowerCase();
  if (source === "chatgpt") {
    return fetchWithSession(qb);
  }
  if (source === "local") {
    const auth = readCodexAuth(qb, null);
    if (!auth.accessToken) {
      throw new Error("Local Codex credentials were not found at ~/.codex/auth.json. Sign in to Codex Desktop or the CLI, or choose another credential source.");
    }
    return fetchUsingAuth(qb, auth.accessToken, auth.accountId, "auth-file");
  }
  if (source === "manual") {
    const manual = readManualAuth(qb, false);
    if (!manual.token && !manual.authFile) {
      throw new Error("No manually entered credentials. Enter an access token or an auth file path, or choose another credential source.");
    }
    return fetchWithManualAuth(qb, manual, "The configured Codex auth file has no access token.");
  }
  return qb.auth.signedIn() ? fetchWithSession(qb) : fetchAutomatically(qb);
}

// Uses the session the host keeps for the ChatGPT sign-in. The tokens never
// reach this script: the host attaches them to the request and renews them.
function fetchWithSession(qb) {
  if (!qb.auth.signedIn()) {
    throw new Error("ChatGPT sign-in is required by the selected credential source. Sign in from the Codex Usage setup page, or choose another source.");
  }
  logStep(qb, "info", "auth.loaded", "Codex auth loaded", { tokenSource: "session" });
  return parseUsageResponse(qb, qb.auth.request(CODEX_USAGE_URL, { headers: { "Accept": "application/json" } }));
}

// Automatic order: the entered access token, then the configured auth file,
// then the current user's ~/.codex/auth.json.
function fetchAutomatically(qb) {
  const manual = readManualAuth(qb, true);
  return fetchWithManualAuth(
    qb,
    manual,
    "Missing credentials. Sign in to ChatGPT in Codex Usage setup, or configure local Codex credentials.",
  );
}

function fetchWithManualAuth(qb, manual, missingError) {
  const token = manual.token || manual.file.accessToken;
  if (!token) throw new Error(missingError);
  return fetchUsingAuth(qb, token, manual.accountId, manual.token ? "env" : "auth-file");
}

// Credentials entered by the user: an access token with an optional account
// id, or the path to a Codex auth.json.
function readManualAuth(qb, fallbackToDefaultFile) {
  const authFile = (qb.env.getOptional("CODEX_AUTH_FILE") || "").trim();
  const file = authFile
    ? readCodexAuth(qb, authFile)
    : fallbackToDefaultFile
      ? readCodexAuth(qb, null)
      : { accessToken: "", accountId: "" };
  const token = (qb.env.getOptional("CODEX_ACCESS_TOKEN") || "").trim();
  const accountId = (qb.env.getOptional("CODEX_ACCOUNT_ID") || file.accountId).trim();
  return { token, accountId, authFile, file };
}

function readCodexAuth(qb, override) {
  const authPath = override || "~/.codex/auth.json";
  try {
    const auth = JSON.parse(qb.fs.readText(authPath));
    logStep(qb, "info", "auth.file.read", "Codex auth file parsed", {
      hasAccessToken: Boolean(auth && auth.tokens && auth.tokens.access_token),
      hasAccountId: Boolean(auth && auth.tokens && auth.tokens.account_id)
    });
    return {
      accessToken: stringOrEmpty(auth && auth.tokens && auth.tokens.access_token),
      accountId: stringOrEmpty(auth && auth.tokens && auth.tokens.account_id)
    };
  } catch (_) {
    logStep(qb, "warn", "auth.file.read", "Codex auth file could not be read");
    return { accessToken: "", accountId: "" };
  }
}

function fetchUsingAuth(qb, token, accountId, tokenSource) {
  logStep(qb, "info", "auth.loaded", "Codex auth loaded", {
    tokenSource,
    accountIdPresent: Boolean(accountId)
  });
  return fetchCodexUsage(qb, token, accountId);
}

function fetchCodexUsage(qb, token, accountId) {
  const headers = { Authorization: `Bearer ${token}`, "User-Agent": "QuotaBarWin/1.1" };
  if (accountId) headers["ChatGPT-Account-Id"] = accountId;
  logStep(qb, "info", "usage.request.start", "Codex usage request started");
  return parseUsageResponse(qb, qb.http.request(CODEX_USAGE_URL, { headers }));
}

function parseUsageResponse(qb, response) {
  logStep(qb, response.ok ? "info" : "warn", "usage.response", "Codex usage response received", {
    status: response.status,
    bodyBytes: response.body.length
  });
  if (!response.ok) {
    throw new Error(`Codex usage API returned ${response.status}`);
  }
  const parsed = JSON.parse(response.body);
  logStep(qb, "info", "usage.parse.done", "Codex usage response parsed");
  return parsed;
}

function windowFromUsage(id, label, usage) {
  const usedPercent = numberOrNull(usage.used_percent);
  return {
    id,
    label,
    used: null,
    limit: null,
    unit: "percent",
    usedPercent,
    remainingPercent: usedPercent === null ? null : Math.max(0, 100 - usedPercent),
    resetAt: resetIsoFromWindow(usage),
    resetText: null,
    confidence: "exact"
  };
}

function normalizeRateLimitWindows(rateLimit) {
  const primary = usageWindowOrNull(rateLimit && rateLimit.primary_window);
  const secondary = usageWindowOrNull(rateLimit && rateLimit.secondary_window);
  const candidates = [primary, secondary].filter(Boolean);
  let session = candidates.find((window) => rateWindowRole(window) === "session") || null;
  let weekly = candidates.find((window) => rateWindowRole(window) === "weekly") || null;
  if (!session) session = [primary, secondary].find((window) => window && window !== weekly) || null;
  if (!weekly) weekly = [secondary, primary].find((window) => window && window !== session) || null;
  return { session, weekly };
}

function usageWindowOrNull(window) { return window && Number.isFinite(window.used_percent) ? window : null; }
function rateWindowRole(window) {
  const seconds = numberOrNull(window && window.limit_window_seconds);
  if (seconds === CODEX_SESSION_WINDOW_SECONDS) return "session";
  if (seconds === CODEX_WEEKLY_WINDOW_SECONDS) return "weekly";
  return "unknown";
}
function resetIsoFromWindow(usage) {
  if (typeof usage.reset_at === "number" && usage.reset_at > 0) return new Date(usage.reset_at * 1000).toISOString();
  if (typeof usage.reset_after_seconds === "number" && usage.reset_after_seconds > 0) return new Date(Date.now() + usage.reset_after_seconds * 1000).toISOString();
  return null;
}
function numberOrNull(value) {
  if (value === null || value === undefined || value === "") return null;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : null;
}
function stringOrEmpty(value) { return typeof value === "string" ? value.trim() : ""; }
function logStep(qb, level, stage, message, fields) { qb.log(Object.assign({ level, stage, message }, fields || {})); }
