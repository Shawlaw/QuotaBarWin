import { act, render, screen, within } from "@testing-library/react";
import type { RenderResult } from "@testing-library/react";
import type { ReactElement } from "react";
import { TrayPopup } from "../components/TrayPopup";
import { I18nProvider } from "../i18n";
import { isRefreshActive, parseRefreshView } from "./refreshView";
import { createRefreshViewStore } from "./refreshViewStore";
import type { RefreshViewStore } from "./refreshViewStore";
import type { AppUpdateInfo, UnlistenFn } from "./api";
import type { AppConfig, AppSnapshot, RefreshRequestScope, RefreshView } from "../types";
import manifestJson from "../../fixtures/expected/refresh-view/live/manifest.json";
import step01 from "../../fixtures/expected/refresh-view/live/01-running.json";
import step02 from "../../fixtures/expected/refresh-view/live/02-c-accepted.json";
import step03 from "../../fixtures/expected/refresh-view/live/03-d-accepted.json";
import step04 from "../../fixtures/expected/refresh-view/live/04-a-accepted.json";
import step05 from "../../fixtures/expected/refresh-view/live/05-b-failed-stale.json";
import step07 from "../../fixtures/expected/refresh-view/live/07-presentation-change.json";
import step08 from "../../fixtures/expected/refresh-view/live/08-second-finished.json";
import step09 from "../../fixtures/expected/refresh-view/live/09-generation-change.json";
import step10 from "../../fixtures/expected/refresh-view/live/10-requeued-behind-old-flight.json";
import step11 from "../../fixtures/expected/refresh-view/live/11-superseded-then-requeued.json";
import step12 from "../../fixtures/expected/refresh-view/live/12-gen2-running.json";
import step13 from "../../fixtures/expected/refresh-view/live/13-gen2-accepted.json";

/**
 * Live chain, part 1: the `RefreshView` envelopes recorded by the real Rust
 * pipeline (`src-tauri/src/refresh_live_chain.rs` →
 * `fixtures/expected/refresh-view/live/`) are replayed through the real
 * `createRefreshViewStore` reducer and rendered by the real `TrayPopup`.
 * Nothing here is hand-written except the expectations; see the README next to
 * the fixtures for the scenario.
 */

interface LiveRow {
  name: string;
  status: string;
  updatedAt: string | null;
  usedPercent: number | null;
  remainingPercent: number | null;
  error: string | null;
}

interface LiveInstance {
  generation: number;
  phase: RefreshView["instances"][number]["phase"];
  outcome?: RefreshView["instances"][number]["outcome"];
  stale?: boolean;
  lastError?: string;
  hasRow: boolean;
}

interface LiveManifestEntry {
  file: string;
  step: string;
  title: string;
  revision: number;
  sessionId: string;
  contextId: string;
  rounds: RefreshView["rounds"];
  assert: {
    active: boolean;
    refreshedAt: string;
    configPresentationRevision: number;
    rowOrder: string[];
    rows: Record<string, LiveRow>;
    instanceOrder: string[];
    instances: Record<string, LiveInstance>;
  };
}

const manifest = manifestJson as unknown as LiveManifestEntry[];
const envelopeFiles: Record<string, unknown> = {
  "01": step01,
  "02": step02,
  "03": step03,
  "04": step04,
  "05": step05,
  "07": step07,
  "08": step08,
  "09": step09,
  "10": step10,
  "11": step11,
  "12": step12,
  "13": step13,
};

function load(input: unknown): RefreshView {
  const view = parseRefreshView(input);
  if (view === null) {
    throw new Error("live envelope did not parse as a RefreshView");
  }
  return view;
}

interface LiveStep {
  entry: LiveManifestEntry;
  view: RefreshView;
}

const steps: LiveStep[] = manifest.map((entry) => ({
  entry,
  view: load(envelopeFiles[entry.step]),
}));
const step = (id: string): LiveStep => {
  const found = steps.find((candidate) => candidate.entry.step === id);
  if (!found) {
    throw new Error(`no live step ${id}`);
  }
  return found;
};

// The manifest is what the recorder derived from the very envelopes we load:
// if the two ever disagree, these tests would prove nothing.
test("live_manifest_matches_the_envelopes_it_describes", () => {
  expect(steps.map((candidate) => candidate.entry.step)).toEqual([
    "01", "02", "03", "04", "05", "07", "08", "09", "10", "11", "12", "13",
  ]);
  for (const { entry, view } of steps) {
    expect(view.revision).toBe(entry.revision);
    expect(view.sessionId).toBe(entry.sessionId);
    expect(view.contextId).toBe(entry.contextId);
    expect(view.rounds).toEqual(entry.rounds);
    expect(view.configPresentationRevision).toBe(entry.assert.configPresentationRevision);
    expect(view.snapshot?.refreshedAt).toBe(entry.assert.refreshedAt);
    expect(isRefreshActive(view)).toBe(entry.assert.active);
    expect(view.snapshot?.providers.map((row) => row.id)).toEqual(entry.assert.rowOrder);
    expect(view.instances.map((instance) => instance.instanceId)).toEqual(entry.assert.instanceOrder);
    for (const row of view.snapshot?.providers ?? []) {
      const expected = entry.assert.rows[row.id];
      expect(expected, `${entry.step}: row ${row.id}`).toBeDefined();
      expect(row.name).toBe(expected.name);
      expect(row.status).toBe(expected.status);
      expect(row.updatedAt).toBe(expected.updatedAt);
      expect(row.windows[0].usedPercent).toBe(expected.usedPercent);
      expect(row.windows[0].remainingPercent).toBe(expected.remainingPercent);
      expect(expected.remainingPercent).toBe(100 - (expected.usedPercent ?? NaN));
      expect(row.error ?? null).toBe(expected.error);
    }
    for (const instance of view.instances) {
      const expected = entry.assert.instances[instance.instanceId];
      expect(expected, `${entry.step}: instance ${instance.instanceId}`).toBeDefined();
      expect(instance.generation).toBe(expected.generation);
      expect(instance.phase).toBe(expected.phase);
      expect(instance.outcome).toBe(expected.outcome);
      expect(instance.stale).toBe(expected.stale ?? false);
      expect(instance.rowIds.length > 0).toBe(expected.hasRow);
    }
  }
  // Strictly increasing revisions, and not consecutive: the real store bumps
  // its revision for phase changes and config syncs that publish nothing.
  const revisions = steps.map((candidate) => candidate.view.revision);
  expect(revisions).toEqual([...revisions].sort((left, right) => left - right));
  expect(new Set(revisions).size).toBe(revisions.length);
  expect(revisions[4] - revisions[3]).toBe(2);
  expect(revisions[5] - revisions[4]).toBeGreaterThan(1);
});

// --- Store / reducer ---------------------------------------------------------

type Listener = (view: RefreshView) => void;

function createStoreHarness(initial: RefreshView) {
  const server = { view: initial as RefreshView | null };
  const listeners: Listener[] = [];
  const read = vi.fn<() => Promise<RefreshView | null>>(async () => server.view);
  const request = vi.fn<(scope: RefreshRequestScope) => Promise<RefreshView | null>>(
    async () => server.view,
  );
  const listen = vi.fn<(handler: Listener) => Promise<UnlistenFn>>(async (handler) => {
    listeners.push(handler);
    return () => {
      const index = listeners.indexOf(handler);
      if (index !== -1) {
        listeners.splice(index, 1);
      }
    };
  });
  const store = createRefreshViewStore({ read, request, listen });
  /**
   * Delivers a `refresh-view-updated` event. By default the backend serves the
   * same view to the next read (the normal case); `authoritative: false`
   * models an event that does not belong to what the backend currently
   * serves (a foreign session/context).
   */
  const emit = (view: RefreshView, options: { authoritative?: boolean } = {}) =>
    act(async () => {
      if (options.authoritative !== false) {
        server.view = view;
      }
      for (const handler of [...listeners]) {
        handler(view);
      }
    });
  return { store, read, request, listen, server, listeners, emit };
}

const rowOf = (view: RefreshView, id: string) =>
  view.snapshot?.providers.find((row) => row.id === id) ?? null;
const instanceOf = (view: RefreshView, id: string) =>
  view.instances.find((instance) => instance.instanceId === id) ?? null;
const usedPercent = (view: RefreshView, id: string) => rowOf(view, id)?.windows[0].usedPercent ?? null;
/** `usedPercent` of A, B, C, D in that fixed order. */
const values = (view: RefreshView) => ["fixture-a", "fixture-b", "fixture-c", "fixture-d"].map((id) => usedPercent(view, id));

test("live_store_reducer_applies_the_recorded_envelopes_monotonically", async () => {
  const harness = createStoreHarness(step("01").view);
  await harness.store.start();

  // Handshake: the listener is registered, then the authoritative read adopts
  // the running view (cached values, round open).
  expect(harness.store.getState().status).toBe("ready");
  expect(harness.store.getState().view).toBe(step("01").view);
  expect(harness.listen).toHaveBeenCalledTimes(1);
  expect(harness.read).toHaveBeenCalledTimes(1);

  // 02 → 03: C then D commit; A and B keep their cached values and the
  // round is not finished, so refreshedAt does not move.
  await harness.emit(step("02").view);
  expect(harness.store.getState().view).toBe(step("02").view);
  expect(values(step("02").view)).toEqual([80, 70, 55, 50]);
  await harness.emit(step("03").view);
  expect(harness.store.getState().view).toBe(step("03").view);
  expect(values(step("03").view)).toEqual([80, 70, 55, 45]);
  expect(step("03").view.snapshot?.refreshedAt).toBe("2026-11-30T10:00:00.000Z");
  expect(isRefreshActive(step("03").view)).toBe(true);

  // 04: A commits; B still runs.
  await harness.emit(step("04").view);
  expect(harness.store.getState().view).toBe(step("04").view);
  expect(usedPercent(step("04").view, "fixture-a")).toBe(75);
  expect(instanceOf(step("04").view, "fixture-b")?.phase).toBe("running");

  // 05: B fails with cache → stale row keeps the original updatedAt, the
  // instance is marked stale, and the round finishes in the same envelope.
  await harness.emit(step("05").view);
  expect(harness.store.getState().view).toBe(step("05").view);
  const staleB = rowOf(step("05").view, "fixture-b");
  expect(staleB?.status).toBe("stale");
  expect(staleB?.windows[0].usedPercent).toBe(70);
  expect(staleB?.updatedAt).toBe("2026-11-30T09:50:00.000Z");
  expect(staleB?.error).toBe("Remote provider exited with a non-zero status");
  expect(staleB?.diagnostics).toMatchObject({ exitCode: 2, timedOut: false, durationMs: 0, commandPath: "<NODE_EXE>", checkedAt: "<TS>" });
  expect(instanceOf(step("05").view, "fixture-b")).toMatchObject({ phase: "idle", outcome: "failed", stale: true, lastSuccessAt: "2026-11-30T09:50:00.000Z", lastAttemptAt: "2026-11-30T10:01:00.600Z" });
  expect(step("05").view.snapshot?.refreshedAt).toBe("2026-11-30T10:01:00.600Z");
  expect(isRefreshActive(step("05").view)).toBe(false);

  // 07: presentation-only change. B is renamed and the rows are re-projected
  // in the new order with every value kept; A is still running on generation 1.
  await harness.emit(step("07").view);
  expect(harness.store.getState().view).toBe(step("07").view);
  expect(step("07").view.snapshot?.providers.map((row) => row.id)).toEqual(["fixture-b", "fixture-a", "fixture-c", "fixture-d"]);
  expect(rowOf(step("07").view, "fixture-b")?.name).toBe("Fixture B renamed");
  expect(values(step("07").view)).toEqual([75, 70, 55, 45]);
  expect(instanceOf(step("07").view, "fixture-a")).toMatchObject({ phase: "running", generation: 1 });
  expect(step("07").view.configPresentationRevision).toBe(2);
  expect(step("07").view.snapshot?.refreshedAt).toBe("2026-11-30T10:01:00.600Z");

  // 08: A commits, round 2 finishes.
  await harness.emit(step("08").view);
  expect(harness.store.getState().view).toBe(step("08").view);
  expect(step("08").view.snapshot?.refreshedAt).toBe("2026-11-30T10:02:00.500Z");
  expect(isRefreshActive(step("08").view)).toBe(false);

  // 09: A's identity changed. Its rows are gone, the instance is generation 2
  // and idle (superseded) while its old worker still runs.
  await harness.emit(step("09").view);
  expect(harness.store.getState().view).toBe(step("09").view);
  expect(rowOf(step("09").view, "fixture-a")).toBeNull();
  // The real envelope omits `lastSuccessAt` and `flightId` entirely here.
  expect(instanceOf(step("09").view, "fixture-a")).toMatchObject({ generation: 2, phase: "idle", outcome: "superseded", rowIds: [] });
  expect(instanceOf(step("09").view, "fixture-a")?.lastSuccessAt).toBeUndefined();
  expect(instanceOf(step("09").view, "fixture-a")?.flightId).toBeUndefined();
  expect(instanceOf(step("09").view, "fixture-a")?.lastAttemptAt).toBe("2026-11-30T10:02:00.500Z");
  expect(isRefreshActive(step("09").view)).toBe(true);

  // 10 → 12: requeued behind the old flight, old flight superseded (round 3
  // finishes), then generation 2 runs. The old rows never come back.
  await harness.emit(step("10").view);
  expect(harness.store.getState().view).toBe(step("10").view);
  expect(instanceOf(step("10").view, "fixture-a")).toMatchObject({ generation: 2, phase: "queued", outcome: "superseded", rowIds: [] });
  expect(step("10").view.rounds.filter((round) => round.terminal < round.total).map((round) => round.refreshId)).toEqual([3, 4]);
  await harness.emit(step("11").view);
  expect(harness.store.getState().view).toBe(step("11").view);
  expect(step("11").view.rounds.find((round) => round.refreshId === 3)).toMatchObject({ terminal: 4, accepted: 3, superseded: 1, finishedAt: "2026-11-30T10:03:00.400Z" });
  expect(instanceOf(step("11").view, "fixture-a")?.phase).toBe("queued");
  expect(rowOf(step("11").view, "fixture-a")).toBeNull();
  await harness.emit(step("12").view);
  expect(harness.store.getState().view).toBe(step("12").view);
  expect(instanceOf(step("12").view, "fixture-a")).toMatchObject({ generation: 2, phase: "running", rowIds: [] });

  // 13: generation 2 accepted with the new account's value.
  await harness.emit(step("13").view);
  expect(harness.store.getState().view).toBe(step("13").view);
  expect(rowOf(step("13").view, "fixture-a")).toMatchObject({ status: "ok", updatedAt: "2026-11-30T10:03:00.600Z" });
  expect(usedPercent(step("13").view, "fixture-a")).toBe(40);
  expect(step("13").view.snapshot?.providers.map((row) => row.id)).toEqual(["fixture-b", "fixture-a", "fixture-c", "fixture-d"]);
  expect(isRefreshActive(step("13").view)).toBe(false);
  expect(harness.store.getState().status).toBe("ready");

  // Replaying an older envelope (04, when A still had 75 on generation 1)
  // changes nothing: not the view object, not A's rows, and no read is
  // triggered (it is the same session, merely late).
  const readsBefore = harness.read.mock.calls.length;
  await harness.emit(step("04").view, { authoritative: false });
  expect(harness.store.getState().view).toBe(step("13").view);
  expect(usedPercent(harness.store.getState().view!, "fixture-a")).toBe(40);
  expect(harness.read).toHaveBeenCalledTimes(readsBefore);
  // The same revision again is idempotent.
  await harness.emit(step("13").view);
  expect(harness.store.getState().view).toBe(step("13").view);

  // A foreign session (or context) is never adopted from an event, even with
  // a far higher revision: the view stays and the store asks for exactly one
  // authoritative read, which still answers with the current session.
  const readsBeforeForeign = harness.read.mock.calls.length;
  await harness.emit({ ...step("04").view, sessionId: "fixture-session-0002" }, { authoritative: false });
  expect(harness.store.getState().view).toBe(step("13").view);
  expect(harness.read).toHaveBeenCalledTimes(readsBeforeForeign + 1);
  await harness.emit({ ...step("13").view, contextId: "fixturectx00000002", revision: 999 }, { authoritative: false });
  expect(harness.store.getState().view).toBe(step("13").view);
  expect(harness.read).toHaveBeenCalledTimes(readsBeforeForeign + 2);
  expect(harness.store.getState().status).toBe("ready");
  expect(harness.request).not.toHaveBeenCalled();

  // A backend restart (new session) is adopted only through that read.
  const restarted = { ...step("13").view, sessionId: "fixture-session-0002", revision: 3 };
  harness.server.view = restarted;
  await harness.store.revalidate();
  expect(harness.store.getState().view).toBe(restarted);
  expect(harness.store.getState().status).toBe("ready");

  harness.store.dispose();
  expect(harness.listeners).toHaveLength(0);
});

// --- Tray popup --------------------------------------------------------------

const mocks = vi.hoisted(() => {
  const updateInfo = {
    configured: true,
    currentVersion: "1.0.0",
    available: false,
    version: null,
    notesUrl: null,
    downloaded: false,
  };
  const listeners: {
    configSaved?: (config: AppConfig) => void;
    trayShown?: (presentationId: number) => void;
    appUpdateStatus?: (status: { info: unknown; animate: boolean }) => void;
  } = {};
  return {
    listeners,
    dismissAppUpdateNotice: vi.fn(async () => updateInfo),
    getAppUpdateStatus: vi.fn<() => Promise<AppUpdateInfo>>(async () => updateInfo),
    getAppVersion: vi.fn(async () => "1.0.0(abc1234)"),
    getCachedSnapshot: vi.fn(async (): Promise<AppSnapshot | null> => null),
    getConfig: vi.fn<() => Promise<AppConfig>>(async () => {
      throw new Error("getConfig is configured per test");
    }),
    getRefreshView: vi.fn(async (): Promise<RefreshView | null> => null),
    getTrayPopupPresentationId: vi.fn(async () => 0),
    hideCurrentWindow: vi.fn(async () => undefined),
    hideTrayPopup: vi.fn(async () => undefined),
    listenForAppUpdateStatus: vi.fn(async (callback: (status: { info: unknown; animate: boolean }) => void) => {
      listeners.appUpdateStatus = callback;
      return () => undefined;
    }),
    listenForConfigSaved: vi.fn(async (callback: (config: AppConfig) => void) => {
      listeners.configSaved = callback;
      return () => undefined;
    }),
    listenForSnapshotUpdates: vi.fn(async () => () => undefined),
    listenForTrayPopupShown: vi.fn(async (callback: (presentationId: number) => void) => {
      listeners.trayShown = callback;
      return () => undefined;
    }),
    listenRefreshViewUpdated: vi.fn(async (): Promise<() => void> => () => undefined),
    refreshSnapshot: vi.fn(async (): Promise<AppSnapshot | null> => null),
    requestRefresh: vi.fn(async (): Promise<RefreshView | null> => null),
    resetTrayPopupSize: vi.fn(async () => undefined),
    setTrayPopupAutoHeight: vi.fn(async () => undefined),
    showApplicationUpdate: vi.fn(async () => undefined),
    showMainWindow: vi.fn(async () => undefined),
    startDraggingCurrentWindow: vi.fn(async () => undefined),
    startResizingCurrentWindow: vi.fn(async () => undefined),
  };
});

vi.mock("./api", () => mocks);

function remoteProvider(id: string, name: string): AppConfig["providers"][number] {
  return {
    id,
    name,
    enabled: true,
    kind: "remote",
    manifestUrl: `https://example.test/shared/provider.json`,
    sourceUrl: `https://example.test/shared/provider.cjs`,
    runtime: "node",
    autoUpdate: false,
    updateIntervalSeconds: 3600,
    timeoutSeconds: 30,
  };
}

/** The config as saved before round 1. */
function originalConfig(): AppConfig {
  return {
    schemaVersion: 29,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "en",
    remoteProviderRegistry: { registryUrl: null, providerProxyUrl: null, autoUpdate: true },
    providers: [
      remoteProvider("fixture-a", "Fixture A"),
      remoteProvider("fixture-b", "Fixture B"),
      remoteProvider("fixture-c", "Fixture C"),
      remoteProvider("fixture-d", "Fixture D"),
    ],
  };
}

/** The config as saved at step 07: B renamed and moved first (what `configSaved` delivers). */
function renamedConfig(): AppConfig {
  const config = originalConfig();
  return {
    ...config,
    providers: [
      remoteProvider("fixture-b", "Fixture B renamed"),
      remoteProvider("fixture-a", "Fixture A"),
      remoteProvider("fixture-c", "Fixture C"),
      remoteProvider("fixture-d", "Fixture D"),
    ],
  };
}

/** Cards the tray draws per step: rows in snapshot order, plus a placeholder for every row-less instance (any phase). */
const TRAY_CARD_ORDER: Record<string, string[]> = {
  "01": ["fixture-a", "fixture-b", "fixture-c", "fixture-d"],
  "02": ["fixture-a", "fixture-b", "fixture-c", "fixture-d"],
  "03": ["fixture-a", "fixture-b", "fixture-c", "fixture-d"],
  "04": ["fixture-a", "fixture-b", "fixture-c", "fixture-d"],
  "05": ["fixture-a", "fixture-b", "fixture-c", "fixture-d"],
  // Re-projected: B first, A still running on its row.
  "07": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  "08": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  // A's rows were dropped (identity change) while its old worker is still
  // running: the tray draws a "—" placeholder like the main window does.
  "09": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  // A is queued/running again: a "—" placeholder between B and C.
  "10": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  "11": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  "12": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  "13": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
};

function providerOrder(container: HTMLElement): string[] {
  return Array.from(container.querySelectorAll('[data-testid^="tray-popup-provider-"]')).map(
    (element) => element.getAttribute("data-testid")?.replace("tray-popup-provider-", "") ?? "",
  );
}

const card = (id: string) => screen.getByTestId(`tray-popup-provider-${id}`);
const metaText = () => screen.getByText(/Last refreshed at/).textContent;

const phaseHint: Record<RefreshView["instances"][number]["phase"], string> = {
  running: "Refreshing",
  queued: "Queued",
  idle: "",
};

/**
 * Every card shows exactly what the envelope says: names, remaining
 * percentages, phases, the placeholder rule and the global indicator.
 */
function expectTrayMatches({ entry }: LiveStep, container: HTMLElement) {
  const { assert } = entry;
  expect(screen.getByTestId("tray-popup").getAttribute("data-refresh-active") === "true").toBe(assert.active);
  const refreshButton = screen.getByTestId("tray-popup-refresh");
  expect(refreshButton).toHaveTextContent(assert.active ? "..." : "Refresh");
  expect(providerOrder(container)).toEqual(TRAY_CARD_ORDER[entry.step]);

  for (const [id, row] of Object.entries(assert.rows)) {
    const group = within(card(id));
    expect(group.getByText(row.name)).toBeInTheDocument();
    expect(group.getByText(`${row.remainingPercent}% remaining`)).toBeInTheDocument();
    expect(group.queryByText("—")).not.toBeInTheDocument();
    expect(card(id)).toHaveAttribute("data-refresh-phase", assert.instances[id].phase);
    const hint = phaseHint[assert.instances[id].phase];
    if (hint) {
      expect(group.getByText(hint)).toBeInTheDocument();
    }
    if (row.status === "stale") {
      const badge = group.getByText("Stale");
      expect(badge).toHaveClass("status--stale");
      expect(badge).toHaveAttribute("title", `Showing cached data · ${row.error}`);
      expect(screen.getByText(`${row.name} Stale`)).toHaveClass("tray-popup__title-status");
    }
  }
  for (const [id, instance] of Object.entries(assert.instances)) {
    if (instance.hasRow) {
      continue;
    }
    if (TRAY_CARD_ORDER[entry.step].includes(id)) {
      const group = within(card(id));
      expect(group.getByTestId(`tray-popup-window-${id}-pending`)).toHaveTextContent("—");
      expect(group.queryByRole("progressbar")).not.toBeInTheDocument();
      expect(card(id)).toHaveAttribute("data-refresh-phase", instance.phase);
      const hint = phaseHint[instance.phase];
      if (hint) {
        expect(group.getByText(hint)).toBeInTheDocument();
      }
    } else {
      expect(screen.queryByTestId(`tray-popup-provider-${id}`)).not.toBeInTheDocument();
    }
  }
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  expect(mocks.getRefreshView).not.toHaveBeenCalled();
}

function renderWithEnglish(ui: ReactElement) {
  return render(ui, { wrapper: ({ children }) => <I18nProvider language="en">{children}</I18nProvider> });
}

beforeEach(() => {
  vi.clearAllMocks();
  mocks.listeners.configSaved = undefined;
  mocks.listeners.trayShown = undefined;
  mocks.listeners.appUpdateStatus = undefined;
  mocks.getConfig.mockResolvedValue(originalConfig());
});

test("live_tray_popup_renders_the_recorded_envelopes_step_by_step", async () => {
  const harness = createStoreHarness(step("01").view);
  let result!: RenderResult;
  await act(async () => {
    result = renderWithEnglish(<TrayPopup refreshStore={harness.store} />);
  });
  const { container, unmount } = result;

  // 01: cached values are drawn in config order while every instance runs.
  expect(await screen.findByText("Fixture A")).toBeInTheDocument();
  expectTrayMatches(step("01"), container);
  expect(within(card("fixture-a")).getByText("20% remaining")).toBeInTheDocument();
  expect(within(card("fixture-b")).getByText("30% remaining")).toBeInTheDocument();
  expect(within(card("fixture-c")).getByText("40% remaining")).toBeInTheDocument();
  expect(within(card("fixture-d")).getByText("50% remaining")).toBeInTheDocument();
  expect(screen.getAllByText("Refreshing")).toHaveLength(4);
  const refreshedAt01 = metaText();
  expect(refreshedAt01).toBeTruthy();

  // 02: only C's value changes; A, B and D keep theirs; the round is open.
  await harness.emit(step("02").view);
  expectTrayMatches(step("02"), container);
  expect(within(card("fixture-c")).getByText("45% remaining")).toBeInTheDocument();
  expect(within(card("fixture-a")).getByText("20% remaining")).toBeInTheDocument();
  expect(within(card("fixture-b")).getByText("30% remaining")).toBeInTheDocument();
  expect(within(card("fixture-d")).getByText("50% remaining")).toBeInTheDocument();
  expect(screen.getAllByText("Refreshing")).toHaveLength(3);
  expect(metaText()).toBe(refreshedAt01);

  // 03: D changes; A and B still on their cached values.
  await harness.emit(step("03").view);
  expectTrayMatches(step("03"), container);
  expect(within(card("fixture-d")).getByText("55% remaining")).toBeInTheDocument();
  expect(within(card("fixture-a")).getByText("20% remaining")).toBeInTheDocument();
  expect(within(card("fixture-b")).getByText("30% remaining")).toBeInTheDocument();
  expect(within(card("fixture-c")).getByText("45% remaining")).toBeInTheDocument();
  expect(screen.getAllByText("Refreshing")).toHaveLength(2);

  // 04: A changes; only B is still running.
  await harness.emit(step("04").view);
  expectTrayMatches(step("04"), container);
  expect(within(card("fixture-a")).getByText("25% remaining")).toBeInTheDocument();
  expect(within(card("fixture-b")).getByText("30% remaining")).toBeInTheDocument();
  expect(screen.getAllByText("Refreshing")).toHaveLength(1);
  expect(screen.getByTestId("tray-popup")).toHaveAttribute("data-refresh-active", "true");
  expect(metaText()).toBe(refreshedAt01);

  // 05: B keeps 70 with the stale style and the redacted error; the round
  // finished in the same envelope, so the indicator is already off and the
  // "last refreshed" time moved.
  await harness.emit(step("05").view);
  expectTrayMatches(step("05"), container);
  expect(within(card("fixture-b")).getByText("30% remaining")).toBeInTheDocument();
  expect(within(card("fixture-b")).getByText("Stale")).toHaveClass("status--stale");
  expect(screen.queryByText("Refreshing")).not.toBeInTheDocument();
  expect(screen.getByTestId("tray-popup")).not.toHaveAttribute("data-refresh-active");
  expect(screen.getByTestId("tray-popup-refresh")).toHaveTextContent("Refresh");
  const refreshedAt05 = metaText();
  expect(refreshedAt05).not.toBe(refreshedAt01);

  // 07: the config save (rename + reorder) and the re-projected envelope.
  mocks.getConfig.mockResolvedValue(renamedConfig());
  harness.server.view = step("07").view;
  await act(async () => {
    mocks.listeners.configSaved?.(renamedConfig());
    for (const handler of [...harness.listeners]) {
      handler(step("07").view);
    }
  });
  expectTrayMatches(step("07"), container);
  expect(within(card("fixture-b")).getByText("Fixture B renamed")).toBeInTheDocument();
  expect(screen.queryByText("Fixture B")).not.toBeInTheDocument();
  expect(card("fixture-a")).toHaveAttribute("data-refresh-phase", "running");
  expect(screen.getByTestId("tray-popup")).toHaveAttribute("data-refresh-active", "true");
  expect(metaText()).toBe(refreshedAt05);

  // 08: A commits; round 2 ends.
  await harness.emit(step("08").view);
  expectTrayMatches(step("08"), container);
  expect(within(card("fixture-a")).getByText("25% remaining")).toBeInTheDocument();
  expect(screen.getByTestId("tray-popup")).not.toHaveAttribute("data-refresh-active");
  const refreshedAt08 = metaText();
  expect(refreshedAt08).not.toBe(refreshedAt05);

  // 09: A's identity changed: no row, idle → the tray draws a "—" placeholder
  // (like the main window) and never the old account's numbers, while round 3
  // is still open.
  await harness.emit(step("09").view);
  expectTrayMatches(step("09"), container);
  expect(card("fixture-a")).toHaveTextContent("—");
  expect(within(card("fixture-a")).queryByText("25% remaining")).not.toBeInTheDocument();
  expect(screen.getByTestId("tray-popup")).toHaveAttribute("data-refresh-active", "true");
  expect(metaText()).toBe(refreshedAt08);

  // 10 / 11: A is a "—" placeholder again (queued), never the old account's
  // numbers; the superseded old flight does not change that.
  await harness.emit(step("10").view);
  expectTrayMatches(step("10"), container);
  expect(card("fixture-a")).toHaveTextContent("—");
  expect(card("fixture-a")).toHaveTextContent("Queued");
  expect(within(card("fixture-a")).queryByText("25% remaining")).not.toBeInTheDocument();
  expect(screen.getAllByText("Queued")).toHaveLength(1);
  await harness.emit(step("11").view);
  expectTrayMatches(step("11"), container);
  expect(card("fixture-a")).toHaveTextContent("—");
  expect(screen.getByTestId("tray-popup")).toHaveAttribute("data-refresh-active", "true");
  const refreshedAt11 = metaText();
  expect(refreshedAt11).not.toBe(refreshedAt08);

  // 12: generation 2 runs.
  await harness.emit(step("12").view);
  expectTrayMatches(step("12"), container);
  expect(card("fixture-a")).toHaveTextContent("—");
  expect(card("fixture-a")).toHaveTextContent("Refreshing");

  // 13: generation 2 accepted: A shows the new account's value. `refreshedAt`
  // moved (10:03:00.400 → 10:03:00.600) but the "last refreshed" line prints
  // minutes only, so it reads the same as at 11.
  await harness.emit(step("13").view);
  expectTrayMatches(step("13"), container);
  expect(within(card("fixture-a")).getByText("60% remaining")).toBeInTheDocument();
  expect(within(card("fixture-a")).queryByText("—")).not.toBeInTheDocument();
  expect(screen.getByTestId("tray-popup")).not.toHaveAttribute("data-refresh-active");
  expect(metaText()).toBe(refreshedAt11);

  // A late older envelope must not bring the old A row back.
  await harness.emit(step("04").view, { authoritative: false });
  expect(within(card("fixture-a")).getByText("60% remaining")).toBeInTheDocument();
  expect(screen.getByTestId("tray-popup")).not.toHaveAttribute("data-refresh-active");
  // Nor may a foreign session's envelope, whatever its revision.
  await harness.emit({ ...step("01").view, sessionId: "fixture-session-0002", revision: 999 }, { authoritative: false });
  expect(within(card("fixture-a")).getByText("60% remaining")).toBeInTheDocument();
  expect(screen.getByTestId("tray-popup")).not.toHaveAttribute("data-refresh-active");

  // Nothing above went through a legacy whole-refresh path.
  expect(mocks.getCachedSnapshot).not.toHaveBeenCalled();
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  unmount();
  expect(harness.listeners).toHaveLength(0);
});
