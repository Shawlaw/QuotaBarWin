const COMMANDCODE_ORIGIN = "https://api.commandcode.ai";
const COMMANDCODE_CREDITS_PATH = "/alpha/billing/credits";
const COMMANDCODE_USAGE_PATH = "/alpha/usage/summary";
const COMMANDCODE_SUBSCRIPTION_PATH = "/alpha/billing/subscriptions";
const COMMANDCODE_WHOAMI_PATH = "/alpha/whoami";
// Sent so the service does not treat the caller as an abandoned CLI build.
// It is a client-compatibility hint only, never part of the API key.
const COMMANDCODE_CLI_VERSION = "1.54.2";
const COMMANDCODE_AUTH_FILE = "~/.commandcode/auth.json";

// planId -> plan name and nominal monthly credits. `billing/credits` only
// reports what is left of the monthly allowance, so this table supplies the
// denominator of the monthly progress bar when the plan is recognized. The
// Provider plan is metered pay-as-you-go and has no included allowance.
const COMMANDCODE_PLANS = {
  "individual-go": { name: "Go", monthlyCredits: 10 },
  "individual-goat": { name: "GOAT", monthlyCredits: 70 },
  "individual-pro": { name: "Pro", monthlyCredits: 80 },
  "individual-pro-v1": { name: "Pro", monthlyCredits: 80 },
  "individual-pro-v2": { name: "Pro", monthlyCredits: 80 },
  "individual-max": { name: "Max", monthlyCredits: 150 },
  "individual-ultra": { name: "Ultra", monthlyCredits: 300 },
  "teams-pro": { name: "Teams Pro", monthlyCredits: 40 },
  "individual-provider": { name: "Provider" }
};

function main(qb) {
  logStep(qb, "info", "provider.start", "Command Code provider started");

  const auth = resolveApiKey(qb);
  if (!auth.apiKey) {
    throw new Error(
      "Command Code API key is required. Create one in Command Code Studio and paste it into the provider setup form, or point COMMANDCODE_AUTH_FILE at the CLI auth file."
    );
  }
  logStep(qb, "info", "auth.loaded", "Command Code API key loaded", {
    source: auth.source
  });

  // whoami runs first because team accounts scope the other endpoints by orgId.
  const failures = [];
  const whoami = requestJson(qb, COMMANDCODE_WHOAMI_PATH, auth.apiKey, { limits: "1" }, failures);
  const org = whoami && isRecord(whoami.org) ? whoami.org : null;
  const orgId = org ? stringOrNull(org.id) : null;
  const scope = orgId ? { orgId: orgId } : {};

  const credits = requestRequired(
    qb,
    COMMANDCODE_CREDITS_PATH,
    auth.apiKey,
    scope,
    "Command Code billing"
  );
  // Plan and period are nice to have: a failure only degrades the monthly
  // denominator and its reset time, so it never fails the whole snapshot.
  const subscription = requestJson(qb, COMMANDCODE_SUBSCRIPTION_PATH, auth.apiKey, scope, failures);
  const usage = requestJson(qb, COMMANDCODE_USAGE_PATH, auth.apiKey, scope, failures);

  const subscriptionData = subscription && isRecord(subscription.data) ? subscription.data : null;
  const creditData = isRecord(credits.credits) ? credits.credits : null;
  const windowLimits = isRecord(credits.windowLimits) ? credits.windowLimits : null;

  const planId = stringOrNull(subscriptionData && subscriptionData.planId)
    || stringOrNull(creditData && creditData.planId);
  const plan = planId && Object.prototype.hasOwnProperty.call(COMMANDCODE_PLANS, planId)
    ? COMMANDCODE_PLANS[planId]
    : null;

  const windows = [];
  pushWindowLimit(windows, "5h", "5h", windowLimits, "fiveHour");
  pushWindowLimit(windows, "weekly", "Weekly limit", windowLimits, "weekly");
  pushMonthlyWindow(windows, qb, creditData, plan, subscriptionData);

  if (windows.length === 0) {
    const error = "Command Code returned no usable quota windows";
    logStep(qb, "warn", "snapshot.empty", error);
    return { status: "error", error, windows };
  }

  const exhausted = exhaustedWindows(windowLimits);
  const status = exhausted.length > 0 ? "warning" : "ok";
  logStep(qb, exhausted.length > 0 ? "warn" : "info", "snapshot.ready", "Command Code snapshot ready", {
    status,
    windowCount: windows.length,
    failureCount: failures.length
  });
  return {
    status,
    updatedAt: qb.now(),
    windows,
    diagnostics: exhausted.length > 0 || failures.length > 0
      ? { checkedAt: qb.now(), messages: exhausted.concat(failures) }
      : null,
    metadata: metadataFrom(planId, plan, subscriptionData, creditData, usage, orgId, failures)
  };
}

function resolveApiKey(qb) {
  const configured = qb.env.getOptional("COMMANDCODE_API_KEY");
  if (configured && configured.trim() !== "") {
    return { apiKey: configured.trim(), source: "managed" };
  }
  const override = qb.env.getOptional("COMMANDCODE_AUTH_FILE");
  const authPath = override && override.trim() !== "" ? override.trim() : COMMANDCODE_AUTH_FILE;
  try {
    const auth = JSON.parse(qb.fs.readText(authPath));
    const nested = isRecord(auth) && isRecord(auth["command-code"]) ? auth["command-code"] : null;
    const apiKey = stringOrNull(auth && auth.apiKey)
      || stringOrNull(nested && nested.key)
      || stringOrNull(auth && auth.key);
    if (apiKey) return { apiKey: apiKey, source: "auth-file" };
    logStep(qb, "warn", "auth.file.read", "Command Code auth file has no api key");
    return { apiKey: "", source: "auth-file" };
  } catch (_) {
    logStep(qb, "warn", "auth.file.read", "Command Code auth file could not be read");
    return { apiKey: "", source: "missing" };
  }
}

function requestRequired(qb, path, apiKey, query, label) {
  const response = httpGetJson(qb, path, apiKey, query);
  if (response.error === null) return response.body;
  throw new Error(describeFailure(label, response));
}

function requestJson(qb, path, apiKey, query, failures) {
  const response = httpGetJson(qb, path, apiKey, query);
  if (response.error !== null) {
    const message = describeFailure(path, response);
    failures.push(message);
    logStep(qb, "warn", "endpoint.degraded", message);
    return null;
  }
  return response.body;
}

function httpGetJson(qb, path, apiKey, query) {
  const url = COMMANDCODE_ORIGIN + path + queryString(query);
  let response;
  try {
    response = qb.http.request(url, {
      headers: {
        Authorization: "Bearer " + apiKey,
        Accept: "application/json",
        "User-Agent": "QuotaBarWin/1.10",
        "x-command-code-version": COMMANDCODE_CLI_VERSION,
        "x-cli-environment": "production"
      }
    });
  } catch (error) {
    return { body: null, status: 0, error: error && error.message ? error.message : String(error) };
  }
  logStep(qb, response.ok ? "info" : "warn", "http.response", "Command Code response received", {
    path: path,
    status: response.status,
    bodyBytes: typeof response.body === "string" ? response.body.length : 0
  });
  if (!response.ok) {
    return { body: null, status: response.status, error: snippet(response.body) };
  }
  try {
    const parsed = JSON.parse(response.body);
    if (!isRecord(parsed)) {
      return { body: null, status: response.status, error: "response is not a JSON object" };
    }
    return { body: parsed, status: response.status, error: null };
  } catch (_) {
    return { body: null, status: response.status, error: "response is not valid JSON" };
  }
}

function describeFailure(label, response) {
  const status = response.status;
  if (status === 401 || status === 403) {
    return label + ": Command Code rejected the API key (HTTP " + status + "). Create a new key in Command Code Studio and save it again.";
  }
  if (status === 404) {
    return label + ": Command Code returned HTTP 404. The current plan may not include API access.";
  }
  if (status === 429) {
    return label + ": Command Code rate limited the request (HTTP 429). It retries on the next refresh.";
  }
  if (status >= 500) {
    return label + ": Command Code is unavailable (HTTP " + status + ").";
  }
  if (status === 0) {
    return label + ": request failed (" + response.error + ").";
  }
  return label + ": HTTP " + status + (response.error ? " (" + response.error + ")" : "");
}

function queryString(query) {
  const keys = Object.keys(query || {});
  if (keys.length === 0) return "";
  const parts = [];
  for (const key of keys) {
    parts.push(encodeURIComponent(key) + "=" + encodeURIComponent(String(query[key])));
  }
  return "?" + parts.join("&");
}

/** Maps one rolling `windowLimits` bucket (used/cap in credits) to a window. */
function pushWindowLimit(windows, id, label, windowLimits, key) {
  const block = windowLimits && isRecord(windowLimits[key]) ? windowLimits[key] : null;
  if (!block) return;
  const used = numberOrNull(block.used);
  const cap = numberOrNull(block.cap);
  if (used === null && cap === null) return;
  const remaining = used !== null && cap !== null ? Math.max(0, cap - used) : null;
  const percent = used !== null && cap !== null && cap > 0 ? clamp((used / cap) * 100, 0, 100) : null;
  windows.push({
    id: id,
    label: label,
    used: used === null ? null : roundCredits(used),
    limit: cap === null ? null : roundCredits(cap),
    remaining: remaining === null ? null : roundCredits(remaining),
    unit: "credits",
    usedPercent: percent === null ? null : roundPercent(percent),
    remainingPercent: percent === null ? null : roundPercent(100 - percent),
    resetAt: isoTimestamp(block.resetAt),
    resetText: null,
    confidence: "exact"
  });
}

/**
 * Builds the monthly allowance window.
 *
 * The API has no monthly window object: `credits.monthlyCredits` is what is
 * left of the plan allowance. The denominator comes from
 * COMMANDCODE_MONTHLY_CREDITS when set, otherwise from the plan table. Without
 * either, the window still reports the remaining credits but no percentage, so
 * the card never invents a progress bar.
 */
function pushMonthlyWindow(windows, qb, creditData, plan, subscriptionData) {
  const remaining = numberOrNull(creditData && creditData.monthlyCredits);
  const override = numberOrNull(qb.env.getOptional("COMMANDCODE_MONTHLY_CREDITS"));
  const nominal = override !== null
    ? override
    : plan && typeof plan.monthlyCredits === "number"
      ? plan.monthlyCredits
      : null;
  const extra = (numberOrNull(creditData && creditData.freeCredits) || 0)
    + (numberOrNull(creditData && creditData.purchasedCredits) || 0);
  const cap = nominal === null ? null : nominal + extra;
  // Without a real remaining value the window would only show a bare
  // denominator, so skip it and let the rolling windows carry the card.
  if (remaining === null) return;
  const used = cap !== null && remaining !== null ? Math.max(0, cap - remaining) : null;
  const percent = used !== null && cap > 0 ? clamp((used / cap) * 100, 0, 100) : null;
  windows.push({
    id: "monthly",
    label: plan && plan.name ? "Monthly credits (" + plan.name + ")" : "Monthly credits",
    used: used === null ? null : roundCredits(used),
    limit: cap === null ? null : roundCredits(cap),
    remaining: remaining === null ? null : roundCredits(remaining),
    unit: "credits",
    usedPercent: percent === null ? null : roundPercent(percent),
    remainingPercent: percent === null ? null : roundPercent(100 - percent),
    resetAt: stringOrNull(subscriptionData && subscriptionData.currentPeriodEnd),
    resetText: null,
    confidence: "exact"
  });
}

function exhaustedWindows(windowLimits) {
  const messages = [];
  if (!windowLimits) return messages;
  for (const entry of [["fiveHour", "5h"], ["weekly", "Weekly"]]) {
    const block = windowLimits[entry[0]];
    if (isRecord(block) && block.exceeded === true) {
      messages.push("Command Code " + entry[1] + " limit is exhausted");
    }
  }
  return messages;
}

function metadataFrom(planId, plan, subscriptionData, creditData, usage, orgId, failures) {
  const data = usage && isRecord(usage.data) ? usage.data : usage;
  return {
    plan: planId,
    planName: plan ? plan.name : null,
    subscriptionStatus: stringOrNull(subscriptionData && subscriptionData.status),
    periodStart: stringOrNull(subscriptionData && subscriptionData.currentPeriodStart),
    periodEnd: stringOrNull(subscriptionData && subscriptionData.currentPeriodEnd),
    periodBasis: stringOrNull(data && data.periodBasis),
    orgScoped: orgId !== null,
    monthlyCredits: creditData ? numberOrNull(creditData.monthlyCredits) : null,
    freeCredits: creditData ? numberOrNull(creditData.freeCredits) : null,
    purchasedCredits: creditData ? numberOrNull(creditData.purchasedCredits) : null,
    belowThreshold: creditData ? creditData.belowThreshold === true : null,
    totals: {
      requests: numberOrNull(data && data.totalCount),
      failed: numberOrNull(data && data.failedCount),
      tokensIn: numberOrNull(data && data.totalTokensIn),
      tokensOut: numberOrNull(data && data.totalTokensOut),
      cost: numberOrNull(data && data.totalCost)
    },
    endpointFailures: failures.slice()
  };
}

function isoTimestamp(value) {
  const millis = numberOrNull(value);
  if (millis === null || millis <= 0) return null;
  const date = new Date(millis);
  return Number.isFinite(date.getTime()) ? date.toISOString() : null;
}
function snippet(body) {
  if (typeof body !== "string") return "";
  const text = body.trim();
  return text.length > 160 ? text.slice(0, 160) + "..." : text;
}
function isRecord(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
function numberOrNull(value) {
  if (typeof value !== "number" && (typeof value !== "string" || value.trim() === "")) return null;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : null;
}
function stringOrNull(value) {
  return typeof value === "string" && value.trim() !== "" ? value.trim() : null;
}
function roundCredits(value) {
  return Math.round(value * 100) / 100;
}
function roundPercent(value) {
  return Math.round(value * 100) / 100;
}
function clamp(value, min, max) {
  return Math.min(Math.max(value, min), max);
}
function logStep(qb, level, stage, message, fields) {
  qb.log(Object.assign({ level: level, stage: stage, message: message }, fields || {}));
}
