import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import path from "node:path";
import { createContext, runInContext } from "node:vm";
import { describe, expect, test } from "vitest";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const providerSource = await readFile(
  path.join(repoRoot, "examples", "remote-providers", "kimi-coding", "provider.js"),
  "utf8"
);
const providerModule = `${providerSource}\nthis.__providerMain = main;`;

async function runProvider(fixtureName) {
  const body = await readFile(
    path.join(repoRoot, "fixtures", "provider_outputs", fixtureName),
    "utf8"
  );
  const logs = [];
  const context = createContext({
    logStep: () => {},
    __providerMain: null
  });
  runInContext(providerModule, context);
  return context.__providerMain({
    env: { get: () => "test-token" },
    http: { request: () => ({ ok: true, status: 200, body }) },
    log: (entry) => logs.push(entry),
    now: () => "2026-12-24T11:00:00Z"
  });
}

async function readExpectedWindows(fixtureName) {
  const expected = JSON.parse(
    await readFile(path.join(repoRoot, "fixtures", "expected", fixtureName), "utf8")
  );
  return expected.windows;
}

describe("Kimi provider response compatibility", () => {
  test("keeps the legacy weekly window for old payloads", async () => {
    const snapshot = await runProvider("kimi_coding_usage.json");
    expect(snapshot.windows.map((window) => window.id)).toEqual([
      "300-minute",
      "usage",
      "total-quota"
    ]);
    expect(snapshot.windows[1]).toMatchObject({
      id: "usage",
      label: "Weekly limit",
      used: 15,
      limit: 100
    });
  });

  test("maps the new monthly ratio and never labels it weekly", async () => {
    const snapshot = await runProvider("kimi_coding_monthly_usage.json");
    expect(snapshot.windows.map((window) => window.id)).toEqual(["300-minute", "monthly"]);
    expect(snapshot.windows).toEqual(await readExpectedWindows("kimi_provider_monthly_snapshot.json"));
  });

  test("falls back to the monthly code pool", async () => {
    const snapshot = await runProvider("kimi_coding_monthly_code_fallback.json");
    expect(snapshot.windows).toHaveLength(2);
    expect(snapshot.windows[1]).toMatchObject({
      id: "monthly",
      used: 0.61,
      resetAt: "2027-01-01T00:00:00Z"
    });
  });

  test("uses the ratio 5h fallback when limits are absent", async () => {
    const snapshot = await runProvider("kimi_coding_5h_ratio_only.json");
    expect(snapshot.windows).toHaveLength(2);
    expect(snapshot.windows[0]).toMatchObject({
      id: "300-minute",
      used: 12.35,
      remaining: 87.65,
      usedPercent: 12.35,
      remainingPercent: 87.65,
      resetAt: "2026-12-24T12:00:00Z"
    });
  });

  test("falls back from an invalid monthly total and clamps ratios", async () => {
    const snapshot = await runProvider("kimi_coding_invalid_monthly_total.json");
    expect(snapshot.windows).toHaveLength(2);
    expect(snapshot.windows[1]).toMatchObject({
      id: "monthly",
      used: 100,
      remaining: 0,
      usedPercent: 100,
      remainingPercent: 0
    });
  });

  test("does not duplicate total quota when the monthly pool is present", async () => {
    const snapshot = await runProvider("kimi_coding_monthly_with_total_quota.json");
    expect(snapshot.windows.map((window) => window.id)).toEqual(["300-minute", "monthly"]);
  });

  test("returns an error when the response has no usable quota window", async () => {
    const snapshot = await runProvider("kimi_coding_empty.json");
    expect(snapshot).toMatchObject({
      status: "error",
      error: "Kimi usage response contained no quota windows",
      windows: []
    });
  });
});
