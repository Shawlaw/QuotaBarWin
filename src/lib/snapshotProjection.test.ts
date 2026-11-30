import { describe, expect, it } from "vitest";
import {
  applyVisibleWindowOrder,
  isUsableProvider,
  mergeTestedProviderSnapshot,
  placeholderProviderForInstance,
  projectOverviewRows,
  projectProviderSnapshot,
  projectSnapshotForConfig,
  retainUnchangedProviders,
  testedProviderIsCurrent,
} from "./snapshotProjection";
import type {
  AppConfig,
  AppSnapshot,
  ProviderSnapshot,
  QuotaWindow,
  RefreshInstance,
  RemoteProviderConfig,
} from "../types";
import pending from "../../fixtures/expected/refresh-view/01-pending.json";
import cFirst from "../../fixtures/expected/refresh-view/02-c-first.json";
import failedStale from "../../fixtures/expected/refresh-view/03-failed-stale.json";
import generationChange from "../../fixtures/expected/refresh-view/05-generation-change.json";
import type { RefreshView } from "../types";

function window(id: string, label = id): QuotaWindow {
  return {
    id,
    label,
    used: 10,
    limit: 100,
    unit: "percent",
    usedPercent: 10,
    remainingPercent: 90,
    resetAt: null,
    resetText: "later",
    confidence: "exact",
  };
}

function provider(id: string, windows: QuotaWindow[]): ProviderSnapshot {
  return {
    id,
    name: id,
    status: "ok",
    source: "remote",
    updatedAt: null,
    windows,
  };
}

function providerConfig(
  id: string,
  overrides: Partial<RemoteProviderConfig> = {},
): RemoteProviderConfig {
  return {
    id,
    name: id,
    enabled: true,
    kind: "remote",
    manifestUrl: `https://example.test/${id}/provider.json`,
    sourceUrl: `https://example.test/${id}/provider.cjs`,
    runtime: "node",
    autoUpdate: false,
    updateIntervalSeconds: 3600,
    timeoutSeconds: 30,
    ...overrides,
  };
}

function config(providers: RemoteProviderConfig[]): AppConfig {
  return {
    schemaVersion: 29,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "en",
    remoteProviderRegistry: {
      registryUrl: null,
      providerProxyUrl: null,
      autoUpdate: true,
    },
    providers,
  };
}

describe("applyVisibleWindowOrder", () => {
  it("returns the original order when no windows are configured", () => {
    const windows = [window("daily"), window("weekly")];

    expect(applyVisibleWindowOrder(windows, [])).toEqual(windows);
    expect(applyVisibleWindowOrder(windows, undefined)).toEqual(windows);
  });

  it("reorders configured windows and hides the rest", () => {
    const windows = [window("daily"), window("weekly"), window("monthly")];

    expect(
      applyVisibleWindowOrder(windows, ["weekly", "daily"]).map((item) => item.id),
    ).toEqual(["weekly", "daily"]);
  });

  it("ignores blank and duplicate entries", () => {
    const windows = [window("daily"), window("weekly")];

    expect(
      applyVisibleWindowOrder(windows, ["weekly", " ", "weekly", "daily"]).map(
        (item) => item.id,
      ),
    ).toEqual(["weekly", "daily"]);
  });

  it("matches by label for legacy label-based configuration", () => {
    const windows = [window("daily", "Daily"), window("weekly", "Weekly")];

    expect(
      applyVisibleWindowOrder(windows, ["Weekly", "Daily"]).map((item) => item.id),
    ).toEqual(["weekly", "daily"]);
  });
});

describe("projectProviderSnapshot", () => {
  it("orders windows before applying label overrides", () => {
    const projected = projectProviderSnapshot(provider("remote-a", [window("daily"), window("weekly")]), {
      ...providerConfig("remote-a", { name: "Renamed" }),
      visibleWindowIds: ["weekly", "daily"],
      windowLabelOverrides: { weekly: "This week" },
    });

    expect(projected.name).toBe("Renamed");
    expect(projected.windows.map((item) => item.id)).toEqual(["weekly", "daily"]);
    expect(projected.windows[0].label).toBe("This week");
    expect(projected.windows[1].label).toBe("daily");
  });
});

describe("projectSnapshotForConfig", () => {
  it("follows provider order and drops disabled providers", () => {
    const snapshot: AppSnapshot = {
      schemaVersion: 1,
      refreshedAt: "2026-06-08T10:00:00+08:00",
      providers: [
        provider("remote-a", [window("daily")]),
        provider("remote-b", [window("weekly")]),
      ],
    };

    const projected = projectSnapshotForConfig(
      snapshot,
      config([
        providerConfig("remote-b"),
        providerConfig("remote-a", { enabled: false }),
      ]),
    );

    expect(projected?.providers.map((item) => item.id)).toEqual(["remote-b"]);
  });

  it("keeps a null snapshot null", () => {
    expect(projectSnapshotForConfig(null, config([]))).toBeNull();
  });
});

function fixtureConfig(ids: string[]): AppConfig {
  return config(ids.map((id) => providerConfig(id, { name: id.toUpperCase() })));
}

describe("projectOverviewRows", () => {
  it("follows the backend snapshot when no config is loaded yet", () => {
    const view = pending as unknown as RefreshView;

    expect(projectOverviewRows(view.snapshot, null, view.instances).map((row) => row.id)).toEqual([
      "fixture-a",
      "fixture-b",
      "fixture-c",
      "fixture-d",
    ]);
  });

  it("adds a placeholder for an enabled instance whose rows were dropped", () => {
    const view = generationChange as unknown as RefreshView;
    const rows = projectOverviewRows(view.snapshot, fixtureConfig(["fixture-a", "fixture-b", "fixture-c", "fixture-d"]), view.instances);

    expect(rows.map((row) => [row.id, row.status, row.name])).toEqual([
      ["fixture-a", "unknown", "FIXTURE-A"],
      ["fixture-b", "stale", "FIXTURE-B"],
      ["fixture-c", "ok", "FIXTURE-C"],
      ["fixture-d", "ok", "FIXTURE-D"],
    ]);
    // The dropped account's old numbers (80) never come back as the new account.
    expect(rows[0].windows).toEqual([]);
    expect(rows[0].updatedAt).toBeNull();
    expect(rows[1].windows[0].usedPercent).toBe(70);
  });

  it("marks a failed instance without rows as an error, never as data", () => {
    const failed: RefreshInstance = {
      instanceId: "fixture-a",
      generation: 1,
      phase: "idle",
      outcome: "failed",
      stale: false,
      rowIds: [],
    };

    const rows = projectOverviewRows(null, fixtureConfig(["fixture-a"]), [failed]);

    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ id: "fixture-a", status: "error", windows: [], updatedAt: null, error: null });
  });

  it("never resurrects a deleted or disabled provider from a late envelope", () => {
    const view = failedStale as unknown as RefreshView;
    const lateEnvelope = { ...view, revision: 99 };
    const disabled = fixtureConfig(["fixture-a", "fixture-b", "fixture-c", "fixture-d"]);
    disabled.providers[0].enabled = false;

    const rowsForDeleted = projectOverviewRows(lateEnvelope.snapshot, fixtureConfig(["fixture-b", "fixture-c", "fixture-d"]), lateEnvelope.instances);
    expect(rowsForDeleted.map((row) => row.id)).toEqual(["fixture-b", "fixture-c", "fixture-d"]);

    const rowsForDisabled = projectOverviewRows(lateEnvelope.snapshot, disabled, lateEnvelope.instances);
    expect(rowsForDisabled.map((row) => row.id)).toEqual(["fixture-b", "fixture-c", "fixture-d"]);
  });

  it("keeps a current Save-and-test preview and applies the committed name", () => {
    const view = failedStale as unknown as RefreshView;
    const tested: ProviderSnapshot = {
      ...provider("fixture-a", [window("weekly")]),
      updatedAt: "2026-11-30T10:00:09.000Z",
    };

    const rows = projectOverviewRows(view.snapshot, fixtureConfig(["fixture-a", "fixture-b", "fixture-c", "fixture-d"]), view.instances, tested);

    expect(rows[0]).toMatchObject({ id: "fixture-a", updatedAt: "2026-11-30T10:00:09.000Z", name: "FIXTURE-A" });
    expect(rows).toHaveLength(4);
  });

  it("treats only enabled, set-up providers as usable", () => {
    expect(isUsableProvider(providerConfig("a"))).toBe(true);
    expect(isUsableProvider(providerConfig("b", { enabled: false }))).toBe(false);
    expect(isUsableProvider(providerConfig("c", { setupState: "pending" }))).toBe(false);
    expect(isUsableProvider(providerConfig("d", { setupState: "unverified" }))).toBe(false);
  });
});

describe("placeholderProviderForInstance", () => {
  it("is an error after a failure and unknown otherwise", () => {
    const base: RefreshInstance = { instanceId: "x", generation: 1, phase: "queued", stale: false, rowIds: [] };

    expect(placeholderProviderForInstance({ ...base, outcome: "failed" }, providerConfig("x")).status).toBe("error");
    expect(placeholderProviderForInstance({ ...base, outcome: "internal-error" }, providerConfig("x")).status).toBe("error");
    expect(placeholderProviderForInstance({ ...base, outcome: "superseded" }, providerConfig("x")).status).toBe("unknown");
    expect(placeholderProviderForInstance(base, providerConfig("x", { name: "Named" }))).toMatchObject({
      name: "Named",
      status: "unknown",
      windows: [],
      updatedAt: null,
      error: null,
    });
  });
});

describe("testedProviderIsCurrent", () => {
  const tested: ProviderSnapshot = { ...provider("fixture-a", [window("weekly")]), updatedAt: "2026-11-30T10:00:09.000Z" };

  it("yields to a backend row that is at least as fresh as the test", () => {
    const view = failedStale as unknown as RefreshView;

    expect(testedProviderIsCurrent(tested, view)).toBe(true);
    expect(
      testedProviderIsCurrent(tested, {
        ...view,
        snapshot: { ...view.snapshot!, providers: view.snapshot!.providers.map((row) => (row.id === "fixture-a" ? { ...row, updatedAt: "2026-11-30T10:00:09.000Z" } : row)) },
      }),
    ).toBe(false);
  });

  it("drops the preview once the instance was superseded or a later attempt failed", () => {
    const view = generationChange as unknown as RefreshView;
    const superseded = { ...view, snapshot: null };
    expect(testedProviderIsCurrent(tested, superseded)).toBe(false);

    const laterFailure: RefreshInstance = {
      instanceId: "fixture-a",
      generation: 2,
      phase: "idle",
      outcome: "failed",
      lastAttemptAt: "2026-11-30T10:00:30.000Z",
      stale: false,
      rowIds: [],
    };
    expect(testedProviderIsCurrent(tested, { snapshot: null, instances: [laterFailure] })).toBe(false);
    // A queued or running refresh does not invalidate the preview.
    expect(testedProviderIsCurrent(tested, { snapshot: null, instances: [{ ...laterFailure, phase: "running", outcome: undefined }] })).toBe(true);
    expect(testedProviderIsCurrent(tested, null)).toBe(true);
  });

  it("merges the preview over the snapshot without touching the other rows", () => {
    const view = cFirst as unknown as RefreshView;
    const merged = mergeTestedProviderSnapshot(view.snapshot, tested);

    expect(merged?.providers.map((row) => row.id)).toEqual(["fixture-b", "fixture-c", "fixture-d", "fixture-a"]);
    expect(merged?.refreshedAt).toBe(tested.updatedAt);
    expect(mergeTestedProviderSnapshot(view.snapshot, null)).toBe(view.snapshot);
  });
});

describe("retainUnchangedProviders", () => {
  it("keeps the previous object for rows whose content did not change", () => {
    const before = failedStale as unknown as RefreshView;
    // A fresh IPC payload: same content for C and D, new numbers for B.
    const afterPayload = JSON.parse(JSON.stringify(cFirst)) as RefreshView;
    const next = projectOverviewRows(afterPayload.snapshot, null, afterPayload.instances);
    const previous = projectOverviewRows(before.snapshot, null, before.instances);

    const shared = retainUnchangedProviders(previous, next);

    expect(shared[2]).toBe(previous[2]); // fixture-c: 55 in both
    expect(shared[3]).toBe(previous[3]); // fixture-d: 45 in both
    expect(shared[1]).not.toBe(previous[1]); // fixture-b: 70 ok → 70 stale
    expect(shared[0]).not.toBe(previous[0]); // fixture-a: 75 ok → 80 running on cache
    expect(shared.map((row) => row.windows[0].usedPercent)).toEqual([80, 70, 55, 45]);
  });

  it("returns copies when nothing can be shared", () => {
    const rows = [provider("a", [])];

    expect(retainUnchangedProviders([], rows)).not.toBe(rows);
    expect(retainUnchangedProviders([], rows)).toEqual(rows);
    expect(retainUnchangedProviders(rows, [])).toEqual([]);
  });
});
