import { act, render, screen, waitFor, within } from "@testing-library/react";
import { App } from "./App";
import type {
  AppConfig,
  AppSnapshot,
  ManagedSecretsEncryptionStatus,
  ProviderSetupTestResult,
  RefreshRequestScope,
  RefreshView,
} from "./types";
import type { AppUpdateInfo } from "./lib/api";
import { parseRefreshView } from "./lib/refreshView";
import { refreshViewStore } from "./lib/refreshViewStore";
import manifestJson from "../fixtures/expected/refresh-view/live/manifest.json";
import step01 from "../fixtures/expected/refresh-view/live/01-running.json";
import step02 from "../fixtures/expected/refresh-view/live/02-c-accepted.json";
import step03 from "../fixtures/expected/refresh-view/live/03-d-accepted.json";
import step04 from "../fixtures/expected/refresh-view/live/04-a-accepted.json";
import step05 from "../fixtures/expected/refresh-view/live/05-b-failed-stale.json";
import step07 from "../fixtures/expected/refresh-view/live/07-presentation-change.json";
import step08 from "../fixtures/expected/refresh-view/live/08-second-finished.json";
import step09 from "../fixtures/expected/refresh-view/live/09-generation-change.json";
import step10 from "../fixtures/expected/refresh-view/live/10-requeued-behind-old-flight.json";
import step11 from "../fixtures/expected/refresh-view/live/11-superseded-then-requeued.json";
import step12 from "../fixtures/expected/refresh-view/live/12-gen2-running.json";
import step13 from "../fixtures/expected/refresh-view/live/13-gen2-accepted.json";

/**
 * Live chain, part 2: the `RefreshView` envelopes recorded by the real Rust
 * pipeline (`fixtures/expected/refresh-view/live/`, see its README) drive the
 * main window through the shared store and its `refresh-view-updated` listener
 * fake, exactly like `App.test.tsx` drives hand-written fixtures. Together
 * with `src/lib/refreshView.live.test.tsx` (tray popup) this proves both
 * windows render the same values for the same recorded revision.
 */

interface LiveRow {
  name: string;
  status: string;
  usedPercent: number;
  error: string | null;
}

interface LiveInstance {
  phase: RefreshView["instances"][number]["phase"];
  generation: number;
  hasRow: boolean;
}

interface LiveManifestEntry {
  step: string;
  revision: number;
  assert: {
    active: boolean;
    rowOrder: string[];
    rows: Record<string, LiveRow>;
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

function loadLive(input: unknown): RefreshView {
  const view = parseRefreshView(input);
  if (view === null) {
    throw new Error("live envelope did not parse as a RefreshView");
  }
  return view;
}

const liveSteps = new Map(
  manifest.map((entry) => [entry.step, { entry, view: loadLive(envelopeFiles[entry.step]) }] as const),
);

function step(id: string): { entry: LiveManifestEntry; view: RefreshView } {
  const found = liveSteps.get(id);
  if (!found) {
    throw new Error(`no live step ${id}`);
  }
  return found;
}

const mocks = vi.hoisted(() => {
  const codexProvider = {
    id: "mock-codex",
    name: "Codex Mock",
    enabled: true,
    kind: "remote" as const,
    manifestUrl: "https://example.test/mock/provider.json",
    sourceUrl: "https://example.test/mock/provider.cjs",
    runtime: "node",
    autoUpdate: false,
    updateIntervalSeconds: 3600,
    timeoutSeconds: 30,
  };

  const config: AppConfig = {
    schemaVersion: 17,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "en",
    remoteProviderRegistry: {
      registryUrl: null,
      providerProxyUrl: null,
      autoUpdate: true,
    },
    providers: [codexProvider],
  };

  const snapshot: AppSnapshot = {
    schemaVersion: 1,
    refreshedAt: "2026-06-08T10:00:00+08:00",
    providers: [
      {
        id: "mock-codex",
        name: "Codex Mock",
        status: "ok",
        source: "mock",
        updatedAt: "2026-06-08T10:00:00+08:00",
        error: null,
        diagnostics: null,
        metadata: null,
        windows: [],
      },
    ],
  };

  const configStorageInfo = {
    mode: "app-data",
    configPath:
      "C:\\Users\\tester\\AppData\\Roaming\\QuotaBarWin\\config.quotaBarWin.json",
    configDir: "C:\\Users\\tester\\AppData\\Roaming\\QuotaBarWin",
    appDataConfigPath:
      "C:\\Users\\tester\\AppData\\Roaming\\QuotaBarWin\\config.quotaBarWin.json",
    portableConfigPath: "C:\\Tools\\QuotaBarWin\\config.quotaBarWin.json",
    portableMarkerPath: "C:\\Tools\\QuotaBarWin\\quotabarwin.portable",
  };
  const listeners: {
    refreshRequested?: () => void;
    snapshotUpdated?: (snapshot: AppSnapshot) => void;
    appUpdateStatus?: (status: { info: unknown; animate: boolean }) => void;
    appUpdateNavigation?: (requestId: number) => void;
    windowCloseRequested?: () => void;
  } = {};

  // Fake `refresh-view-updated` / `get_refresh_view` / `request_refresh` IPC.
  const refreshView: {
    current: RefreshView | null;
    listener?: (view: RefreshView) => void;
    requests: RefreshRequestScope[];
  } = { current: null, listener: undefined, requests: [] };

  return {
    listeners,
    refreshView,
    dismissAppUpdateNotice: vi.fn(async () => ({
      configured: true, currentVersion: "1.0.0", available: false, version: null, notesUrl: null, downloaded: false,
    })),
    getCachedSnapshot: vi.fn(async (): Promise<AppSnapshot | null> => null),
    getApplicationUpdateNavigationRequest: vi.fn(async () => 0),
    getAppUpdateStatus: vi.fn<() => Promise<AppUpdateInfo>>(async () => ({
      configured: true, currentVersion: "1.0.0", available: false, version: null, notesUrl: null, downloaded: false,
    })),
    getAppVersion: vi.fn(async () => "1.0.0(abc1234)"),

    fetchAppUpdateNotes: vi.fn(async () => "## [1.0.4]\n\n- Mocked in-app release notes.\n"),

    getIsDevBuild: vi.fn(async () => false),


    devPreviewCloneSource: vi.fn(async () => ({ sourceDir: "C:\\Release", fromPortableProcess: false })),
    devCloneReleaseConfig: vi.fn(async () => ({ sourceDir: "C:\\Release", fromPortableProcess: false })),


    devRestartApp: vi.fn(async () => undefined),
    getConfig: vi.fn(async () => config),
    getConfigStorageInfo: vi.fn(async () => configStorageInfo),
    getLocalApiAccessToken: vi.fn(async () => ({ token: "x".repeat(32) })),
    getLocalApiStatus: vi.fn(() => new Promise<never>(() => undefined)),
    getManagedSecretsEncryptionStatus: vi.fn(
      async (): Promise<ManagedSecretsEncryptionStatus> => ({
        storage: "encrypted",
        promptPending: false,
        plaintextCount: 0,
        encryptedCount: 0,
      }),
    ),
    enableManagedSecretsEncryption: vi.fn(async () => 0),
    disableManagedSecretsEncryption: vi.fn(async () => 0),
    dismissManagedSecretsEncryptionPrompt: vi.fn(async () => undefined),
    getNetworkProxy: vi.fn(async () => null),
    getQuotaEventHistory: vi.fn(async () => []),
    clearQuotaEventHistory: vi.fn(async () => undefined),
    listenForMainWindowCloseRequests: vi.fn(async (callback: () => void) => {
      listeners.windowCloseRequested = callback;
      return () => {
        if (listeners.windowCloseRequested === callback) {
          listeners.windowCloseRequested = undefined;
        }
      };
    }),
    hideMainWindow: vi.fn(async () => undefined),
    getProviderPresets: vi.fn(async () => []),
    getTrayPopupPresentationId: vi.fn(async () => 0),
    listLocalApiNetworkInterfaces: vi.fn(() => new Promise<never>(() => undefined)),
    listenForRefreshRequests: vi.fn(async (callback) => {
      listeners.refreshRequested = callback;
      return () => {
        if (listeners.refreshRequested === callback) {
          listeners.refreshRequested = undefined;
        }
      };
    }),
    listenForAppUpdateStatus: vi.fn(async (callback) => {
      listeners.appUpdateStatus = callback;
      return () => {
        if (listeners.appUpdateStatus === callback) {
          listeners.appUpdateStatus = undefined;
        }
      };
    }),
    listenForApplicationUpdateRequests: vi.fn(async (callback) => {
      listeners.appUpdateNavigation = callback;
      return () => {
        if (listeners.appUpdateNavigation === callback) {
          listeners.appUpdateNavigation = undefined;
        }
      };
    }),
    listenForSnapshotUpdates: vi.fn(async (callback) => {
      listeners.snapshotUpdated = callback;
      return () => {
        if (listeners.snapshotUpdated === callback) {
          listeners.snapshotUpdated = undefined;
        }
      };
    }),
    listenRefreshViewUpdated: vi.fn(async (callback: (view: RefreshView) => void) => {
      refreshView.listener = callback;
      return () => {
        if (refreshView.listener === callback) {
          refreshView.listener = undefined;
        }
      };
    }),
    listenForTrayPopupShown: vi.fn(async () => () => undefined),
    listenForSingleInstance: vi.fn(async () => () => undefined),
    hideCurrentWindow: vi.fn(async () => undefined),
    openConfigFolder: vi.fn(async () => undefined),
    openProjectGithub: vi.fn(async () => undefined),
    openRemoteProviderGuide: vi.fn(async () => undefined),
    installRemoteProviderRegistry: vi.fn(async () => {
      throw new Error(
        "Install remote provider registry not available in browser preview",
      );
    }),
    installRemoteProviderManifest: vi.fn(async () => {
      throw new Error(
        "Install remote provider manifest not available in browser preview",
      );
    }),
    getInstalledRemoteProviderManifest: vi.fn(async () => ({
      schemaVersion: 1,
      id: "mock",
      displayName: "Mock",
      runtime: "node",
      entry: "provider.cjs",
      requiredEnvVars: [],
      output: "provider-snapshot-v1",
      parameters: [],
    })),
    getProviderSetup: vi.fn(async (providerId: string) => ({
      providerId,
      providerType: "mock",
      displayName: "Mock",
      setupState: "pending",
      fields: [],
      hasUnknownEnvVars: false,
      canAutoDetect: true,
    })),
    previewRemoteProviderRegistry: vi.fn(async () => ({
      entries: [],
      fromCache: false,
      cachedAt: null,
      refreshError: null,
    })),
    removeRemoteProvider: vi.fn(async () => undefined),
    refreshRemoteProvider: vi.fn(async () => ({
      id: "",
      available: false,
      newChecksum: null,
    })),
    checkRemoteUpdates: vi.fn(async () => []),
    checkAppUpdate: vi.fn(async () => ({
      configured: true,
      currentVersion: "1.0.0",
      available: true,
      version: "1.1.0",
      notesUrl: "https://example.com/releases/v1.1.0",
      downloaded: false,
      checkedAt: "2026-08-24T11:30:00+08:00",
      error: null,
      dismissed: false,
    })),
    applyRemoteUpdate: vi.fn(async () => undefined),
    refreshProvider: vi.fn(async () => snapshot),
    refreshSnapshot: vi.fn(async () => snapshot),
    getRefreshView: vi.fn(async (): Promise<RefreshView | null> => refreshView.current),
    requestRefresh: vi.fn(async (scope: RefreshRequestScope): Promise<RefreshView | null> => {
      refreshView.requests.push(scope);
      return refreshView.current;
    }),
    resetConfig: vi.fn(async () => config),
    saveProviderSetup: vi.fn(async () => undefined),
    saveConfig: vi.fn(async (_base: unknown, next: unknown) => ({ config: next, warnings: [] })),
    setNetworkProxy: vi.fn(async () => undefined),
    setLocalApiAccessToken: vi.fn(async () => ({ token: "x".repeat(32) })),
    setPortableMode: vi.fn(async () => configStorageInfo),
    testProviderSetup: vi.fn<() => Promise<ProviderSetupTestResult>>(async () => ({
      success: true,
      provider: null,
    })),
  };
});

vi.mock("./lib/api", () => mocks);

async function emitView(view: RefreshView): Promise<void> {
  await act(async () => {
    mocks.refreshView.listener?.(view);
  });
}

function buildRemoteProvider(id: string, name: string): AppConfig["providers"][number] {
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

/** Four accounts of one Provider type in the order saved before round 1 ("used" display, like `App.test.tsx`). */
function liveConfig(): AppConfig {
  return {
    schemaVersion: 29,
    refreshIntervalSeconds: 300,
    displayMode: "used",
    lowQuotaWarningThreshold: 20,
    language: "en",
    remoteProviderRegistry: { registryUrl: null, providerProxyUrl: null, autoUpdate: true },
    providers: [
      buildRemoteProvider("fixture-a", "Fixture A"),
      buildRemoteProvider("fixture-b", "Fixture B"),
      buildRemoteProvider("fixture-c", "Fixture C"),
      buildRemoteProvider("fixture-d", "Fixture D"),
    ],
  };
}

/** The config as saved at step 07 (B renamed and moved first), adopted by a main window that starts after that save. */
function renamedConfig(): AppConfig {
  return {
    ...liveConfig(),
    providers: [
      buildRemoteProvider("fixture-b", "Fixture B renamed"),
      buildRemoteProvider("fixture-a", "Fixture A"),
      buildRemoteProvider("fixture-c", "Fixture C"),
      buildRemoteProvider("fixture-d", "Fixture D"),
    ],
  };
}

/** Cards of the overview per step: the main window draws a card for every enabled instance, row or placeholder, in config order. */
const CARD_ORDER: Record<string, string[]> = {
  "01": ["fixture-a", "fixture-b", "fixture-c", "fixture-d"],
  "02": ["fixture-a", "fixture-b", "fixture-c", "fixture-d"],
  "03": ["fixture-a", "fixture-b", "fixture-c", "fixture-d"],
  "04": ["fixture-a", "fixture-b", "fixture-c", "fixture-d"],
  "05": ["fixture-a", "fixture-b", "fixture-c", "fixture-d"],
  "07": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  "08": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  "09": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  "10": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  "11": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  "12": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
  "13": ["fixture-b", "fixture-a", "fixture-c", "fixture-d"],
};

function cardOrder(): string[] {
  return screen
    .getAllByTestId(/^provider-card-fixture-/)
    .map((element) => element.getAttribute("data-testid")?.replace("provider-card-", "") ?? "");
}

const card = (id: string) => screen.getByTestId(`provider-card-${id}`);
const phaseLabel = (phase: RefreshView["instances"][number]["phase"]) =>
  phase === "running" ? "Refreshing" : phase === "queued" ? "Queued" : "Refresh";

/** Every card shows exactly what the envelope says; the global button follows the rounds. */
function expectOverviewMatches(id: string) {
  const { entry, view } = step(id);
  const { assert } = entry;
  expect(view.revision).toBe(entry.revision);
  const globalRefresh = screen.getByTestId("global-refresh");
  expect(globalRefresh).toHaveTextContent(assert.active ? "Refreshing" : "Refresh");
  expect(globalRefresh.hasAttribute("aria-busy")).toBe(assert.active);
  expect(cardOrder()).toEqual(CARD_ORDER[id]);

  for (const [rowId, row] of Object.entries(assert.rows)) {
    const group = within(card(rowId));
    expect(group.getByText(`${row.usedPercent}% used`)).toBeInTheDocument();
    expect(group.getByRole("heading", { name: row.name })).toBeInTheDocument();
    expect(group.queryByTestId(`quota-row-${rowId}-pending`)).not.toBeInTheDocument();
    expect(screen.getByTestId(`provider-refresh-${rowId}`)).toHaveTextContent(phaseLabel(assert.instances[rowId].phase));
    if (row.status === "stale") {
      expect(card(rowId)).toHaveClass("provider-card--stale");
      expect(card(rowId)).toHaveTextContent(`Showing cached data · ${row.error}`);
    }
  }
  for (const [instanceId, instance] of Object.entries(assert.instances)) {
    if (instance.hasRow) {
      continue;
    }
    // Unlike the tray, the main window keeps a card for a row-less instance
    // even while it is idle (its old worker still runs): a "—" placeholder,
    // never the old account's numbers and never 0%.
    const group = within(card(instanceId));
    expect(group.getByTestId(`quota-row-${instanceId}-pending`)).toHaveTextContent("—");
    expect(group.queryByRole("progressbar")).not.toBeInTheDocument();
    expect(card(instanceId)).not.toHaveTextContent(/\d+% used/);
    expect(screen.getByTestId(`provider-refresh-${instanceId}`)).toHaveTextContent(phaseLabel(instance.phase));
  }
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  expect(mocks.refreshProvider).not.toHaveBeenCalled();
  expect(mocks.getCachedSnapshot).not.toHaveBeenCalled();
}

beforeEach(() => {
  vi.resetAllMocks();
  mocks.listeners.refreshRequested = undefined;
  mocks.listeners.snapshotUpdated = undefined;
  mocks.listeners.appUpdateStatus = undefined;
  mocks.listeners.appUpdateNavigation = undefined;
  mocks.refreshView.current = null;
  mocks.refreshView.listener = undefined;
  mocks.refreshView.requests.length = 0;
  refreshViewStore.dispose();
});

afterEach(() => {
  refreshViewStore.dispose();
});

test("live_main_window_follows_the_recorded_envelopes_round_1", async () => {
  mocks.getConfig.mockResolvedValue(liveConfig());
  mocks.refreshView.current = step("01").view;

  render(<App />);

  // 01: the cached values on four cards while every instance runs.
  expect(await screen.findByText("80% used")).toBeInTheDocument();
  expectOverviewMatches("01");
  for (const text of ["70% used", "60% used", "50% used"]) {
    expect(screen.getByText(text)).toBeInTheDocument();
  }
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refreshing");
  await waitFor(() => expect(mocks.refreshView.listener).toBeDefined());

  // 02 → 04: each accepted group replaces only its own numbers.
  await emitView(step("02").view);
  expectOverviewMatches("02");
  expect(screen.getByText("55% used")).toBeInTheDocument();
  expect(screen.getByText("80% used")).toBeInTheDocument();
  expect(screen.getByText("70% used")).toBeInTheDocument();
  expect(screen.getByTestId("provider-refresh-fixture-c")).toHaveTextContent("Refresh");
  expect(screen.getByTestId("provider-refresh-fixture-b")).toHaveTextContent("Refreshing");

  await emitView(step("03").view);
  expectOverviewMatches("03");
  expect(screen.getByText("45% used")).toBeInTheDocument();
  expect(screen.getByText("80% used")).toBeInTheDocument();

  await emitView(step("04").view);
  expectOverviewMatches("04");
  expect(screen.getByText("75% used")).toBeInTheDocument();
  expect(screen.queryByText("80% used")).not.toBeInTheDocument();
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refresh");
  expect(screen.getByTestId("provider-refresh-fixture-b")).toHaveTextContent("Refreshing");

  // 05: B failed with cache → stale card with the redacted error and the
  // original value; the round ended in the same envelope.
  await emitView(step("05").view);
  expectOverviewMatches("05");
  const staleCard = screen.getByTestId("provider-card-fixture-b");
  expect(staleCard).toHaveClass("provider-card--stale");
  expect(staleCard).toHaveTextContent("Showing cached data · Remote provider exited with a non-zero status");
  expect(staleCard).toHaveTextContent("70% used");
  expect(screen.queryByText("Remote provider exited with a non-zero status", { exact: true })).not.toBeInTheDocument();
  const globalRefresh = screen.getByTestId("global-refresh");
  expect(globalRefresh).toHaveTextContent("Refresh");
  expect(globalRefresh).not.toHaveAttribute("aria-busy");
  expect(screen.getByTestId("global-status-strip")).toHaveTextContent("Fixture B data is stale");

  // A late older envelope never rolls the numbers back.
  await emitView(step("02").view);
  expect(screen.getByText("75% used")).toBeInTheDocument();
  expect(screen.getByTestId("global-status-strip")).toHaveTextContent("Fixture B data is stale");
});

test("live_main_window_follows_the_recorded_envelopes_rounds_2_and_3", async () => {
  // The main window starts after the step-07 config save, so it holds the
  // renamed, reordered config and first reads the 07 envelope.
  mocks.getConfig.mockResolvedValue(renamedConfig());
  mocks.refreshView.current = step("07").view;

  render(<App />);

  // 07: B renamed and first, A still running on its cached row, round 2 open.
  expect(await screen.findByRole("heading", { name: "Fixture B renamed" })).toBeInTheDocument();
  expectOverviewMatches("07");
  expect(screen.queryByRole("heading", { name: "Fixture B" })).not.toBeInTheDocument();
  expect(screen.getByText("75% used")).toBeInTheDocument();
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refreshing");
  await waitFor(() => expect(mocks.refreshView.listener).toBeDefined());

  // 08: A commits, round 2 finishes.
  await emitView(step("08").view);
  expectOverviewMatches("08");
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refresh");
  expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refresh");

  // 09: A's identity changed → generation 2 without rows. The main window
  // keeps A's card as a "—" placeholder (idle) while round 3 is still open.
  await emitView(step("09").view);
  expectOverviewMatches("09");
  expect(screen.queryByText("75% used")).not.toBeInTheDocument();
  expect(screen.getByTestId("quota-row-fixture-a-pending")).toHaveTextContent("—");
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refresh");
  expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refreshing");
  expect(screen.getByRole("heading", { name: "Fixture B renamed" })).toBeInTheDocument();

  // 10 → 12: queued behind the old flight, superseded (round 3 finishes),
  // then generation 2 running. The old row never comes back.
  await emitView(step("10").view);
  expectOverviewMatches("10");
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Queued");
  expect(screen.getByTestId("provider-refresh-fixture-b")).toHaveTextContent("Refresh");
  await emitView(step("11").view);
  expectOverviewMatches("11");
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Queued");
  expect(screen.queryByText("75% used")).not.toBeInTheDocument();
  await emitView(step("12").view);
  expectOverviewMatches("12");
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refreshing");
  expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refreshing");

  // A late older envelope (04: generation 1 of A had 75) and even a foreign
  // session's copy of it must not resurrect the dropped row.
  await emitView(step("04").view);
  expect(screen.queryByText("75% used")).not.toBeInTheDocument();
  expect(screen.getByTestId("quota-row-fixture-a-pending")).toHaveTextContent("—");
  await emitView({ ...step("04").view, sessionId: "fixture-session-0002", revision: 999 });
  expect(screen.queryByText("75% used")).not.toBeInTheDocument();
  expect(screen.getByTestId("quota-row-fixture-a-pending")).toHaveTextContent("—");

  // 13: generation 2 accepted with the new account's value; round 4 finishes.
  await emitView(step("13").view);
  expectOverviewMatches("13");
  expect(screen.getByText("40% used")).toBeInTheDocument();
  expect(screen.queryByTestId("quota-row-fixture-a-pending")).not.toBeInTheDocument();
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refresh");
  expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refresh");
  expect(screen.getByTestId("global-refresh")).not.toHaveAttribute("aria-busy");
  expect(screen.getByRole("heading", { name: "Fixture B renamed" })).toBeInTheDocument();
  expect(screen.getByText("55% used")).toBeInTheDocument();
  expect(screen.getByText("45% used")).toBeInTheDocument();

  // Once more after the final state: nothing older can replace it.
  await emitView(step("09").view);
  expect(screen.getByText("40% used")).toBeInTheDocument();
  expect(screen.queryByTestId("quota-row-fixture-a-pending")).not.toBeInTheDocument();
  expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refresh");
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
});
