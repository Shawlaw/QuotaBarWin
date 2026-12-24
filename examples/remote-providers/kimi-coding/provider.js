function main(qb) {
  logStep(qb, "info", "provider.start", "Kimi provider started");
  const raw = fetchKimiUsage(qb);
  const windows = [];
  const fiveHour = (raw.limits || []).find(
    (limit) => Number(limit && limit.window && limit.window.duration) === 300
      && limit.window.timeUnit === "TIME_UNIT_MINUTE"
  );
  if (fiveHour && fiveHour.detail) {
    windows.push(windowFromUsage("300-minute", "5h", fiveHour.detail, { unknownMeansFull: true }));
  } else {
    const fiveHourRatio = ratioUsage(raw.usages && raw.usages.limit_5h);
    if (fiveHourRatio) {
      windows.push(windowFromRatio("300-minute", "5h", fiveHourRatio));
    }
  }
  if (raw.usage) {
    windows.push(windowFromUsage("usage", "Weekly limit", raw.usage));
  }
  const monthly = selectMonthlyUsage(raw.usages);
  if (monthly) {
    windows.push(windowFromRatio("monthly", "Monthly limit", monthly));
  } else if (raw.totalQuota) {
    const limit = numberOrNull(raw.totalQuota.limit);
    const remaining = numberOrNull(raw.totalQuota.remaining);
    windows.push({
      id: "total-quota",
      label: "Total quota",
      used: limit !== null && remaining !== null ? Math.max(0, limit - remaining) : null,
      limit,
      unit: null,
      resetAt: null,
      confidence: "exact"
    });
  }
  if (windows.length === 0) {
    const error = "Kimi usage response contained no quota windows";
    logStep(qb, "warn", "snapshot.empty", error);
    return { status: "error", error, windows };
  }
  logStep(qb, "info", "snapshot.ready", "Kimi snapshot ready", { windowCount: windows.length });
  return {
    status: "ok",
    updatedAt: qb.now(),
    windows,
    metadata: {
      region: raw.user && raw.user.region || null,
      membershipLevel: raw.user && raw.user.membership && raw.user.membership.level || null,
      authMethod: raw.authentication && raw.authentication.method || null,
      authScope: raw.authentication && raw.authentication.scope || null,
      subType: raw.subType || null,
      parallelLimit: numberOrNull(raw.parallel && raw.parallel.limit)
    }
  };
}

function fetchKimiUsage(qb) {
  const token = qb.env.get("KIMI_API_KEY");
  logStep(qb, "info", "http.request.start", "Requesting Kimi usage", {
    endpoint: "api.kimi.com/coding/v1/usages"
  });
  const response = qb.http.request("https://api.kimi.com/coding/v1/usages", {
    headers: { Authorization: `Bearer ${token}` }
  });
  logStep(qb, response.ok ? "info" : "warn", "http.response", "Kimi usage response received", {
    status: response.status
  });
  if (!response.ok) {
    throw new Error(`Kimi usage request failed with ${response.status}`);
  }
  return JSON.parse(response.body);
}

function logStep(qb, level, stage, message, fields) {
  qb.log(Object.assign({ level, stage, message }, fields || {}));
}

function windowFromUsage(id, label, usage, options) {
  const used = numberOrNull(usage.used);
  const remaining = numberOrNull(usage.remaining);
  const limit = numberOrNull(usage.limit);
  const percentages = percentagesFromUsage({ used, remaining, limit }, options || {});
  return {
    id,
    label,
    remaining,
    used,
    limit,
    unit: null,
    usedPercent: percentages.usedPercent,
    remainingPercent: percentages.remainingPercent,
    resetAt: usage.resetTime || usage.reset_time || null,
    confidence: percentages.estimated ? "estimated" : "exact"
  };
}

function selectMonthlyUsage(usages) {
  const candidates = [usages && usages.limit_month_total, usages && usages.limit_month_code];
  return candidates.map(ratioUsage).find(Boolean) || null;
}

function ratioUsage(usage) {
  if (!usage || typeof usage !== "object") return null;
  const ratio = numberOrNull(usage.used_ratio);
  if (ratio === null) return null;
  return {
    ratio,
    resetAt: usage.reset_time || usage.resetTime || null
  };
}

function windowFromRatio(id, label, usage) {
  const usedPercent = clampPercent(roundPercent(usage.ratio * 100));
  const remainingPercent = clampPercent(roundPercent(100 - usedPercent));
  return {
    id,
    label,
    remaining: remainingPercent,
    used: usedPercent,
    limit: 100,
    unit: null,
    usedPercent,
    remainingPercent,
    resetAt: usage.resetAt,
    confidence: "exact"
  };
}

function percentagesFromUsage(values, options) {
  if (values.limit !== null && values.limit > 0 && values.used !== null) {
    const usedPercent = clampPercent(values.used / values.limit * 100);
    return { usedPercent, remainingPercent: clampPercent(100 - usedPercent), estimated: false };
  }
  if (values.limit !== null && values.limit > 0 && values.remaining !== null) {
    const remainingPercent = clampPercent(values.remaining / values.limit * 100);
    return { usedPercent: clampPercent(100 - remainingPercent), remainingPercent, estimated: false };
  }
  if (options.unknownMeansFull && values.used === null && values.remaining === null && values.limit === null) {
    return { usedPercent: 0, remainingPercent: 100, estimated: true };
  }
  return { usedPercent: null, remainingPercent: null, estimated: false };
}

function clampPercent(value) {
  return Math.min(100, Math.max(0, value));
}

function roundPercent(value) {
  return Math.round(value * 100) / 100;
}

function numberOrNull(value) {
  if (value === null || value === undefined || value === "") return null;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : null;
}
