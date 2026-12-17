import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { App, mergeProviderSetupSnapshot } from "./App";
import type {
  AppConfig,
  AppSnapshot,
  ManagedSecretsEncryptionStatus,
  ProviderSetupTestResult,
  ProviderSnapshot,
  RefreshRequestScope,
  RefreshView,
  RemoteProviderConfig,
} from "./types";
import type { AppUpdateInfo, UpdateInfo } from "./lib/api";
import { parseRefreshView } from "./lib/refreshView";
import { refreshViewStore } from "./lib/refreshViewStore";
import pendingFixture from "../fixtures/expected/refresh-view/01-pending.json";
import cFirstFixture from "../fixtures/expected/refresh-view/02-c-first.json";
import failedStaleFixture from "../fixtures/expected/refresh-view/03-failed-stale.json";
import staleRevisionFixture from "../fixtures/expected/refresh-view/04-stale-revision.json";
import generationChangeFixture from "../fixtures/expected/refresh-view/05-generation-change.json";

/**
 * Render probe for the memoized card: the wrapper is itself memoized with
 * the default comparison, so it counts exactly the renders that pass the real
 * card's memo (a fresh row object with unchanged content never gets here).
 */
const cardRenders = vi.hoisted(() => ({
  enabled: false,
  counts: {} as Record<string, number>,
}));

vi.mock("./components/ProviderCard", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./components/ProviderCard")>();
  const { memo, createElement } = await import("react");
  const CountingProviderCard = memo(function CountingProviderCard(
    props: React.ComponentProps<typeof actual.ProviderCard>
  ) {
    if (cardRenders.enabled) {
      cardRenders.counts[props.provider.id] = (cardRenders.counts[props.provider.id] ?? 0) + 1;
    }
    return createElement(actual.ProviderCard, props);
  });
  return { ...actual, ProviderCard: CountingProviderCard };
});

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


    devPreviewCloneSource: vi.fn(async () => ({ sourceDir: "C:\Release", fromPortableProcess: false })),
    devCloneReleaseConfig: vi.fn(async () => ({ sourceDir: "C:\Release", fromPortableProcess: false })),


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
    checkRemoteUpdates: vi.fn(async (): Promise<UpdateInfo[]> => []),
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

function loadFixture(input: unknown): RefreshView {
  const view = parseRefreshView(input);
  if (view === null) {
    throw new Error("fixture did not parse as a RefreshView");
  }
  return view;
}

const revision1 = loadFixture(pendingFixture);
const revision3 = loadFixture(cFirstFixture);
const revision5 = loadFixture(failedStaleFixture);
const revision2 = loadFixture(staleRevisionFixture);
const revision7 = loadFixture(generationChangeFixture);

/** A settled view for `snapshot`: every row idle, no round. */
function idleView(snapshot: AppSnapshot | null, overrides: Partial<RefreshView> = {}): RefreshView {
  return {
    schemaVersion: 1,
    sessionId: "test-session-0001",
    contextId: "testctx0000000001",
    revision: 1,
    configPresentationRevision: 1,
    snapshot,
    instances: (snapshot?.providers ?? []).map((provider) => ({
      instanceId: provider.id,
      generation: 1,
      phase: "idle" as const,
      stale: false,
      rowIds: [provider.id],
    })),
    rounds: [],
    ...overrides,
  };
}

function emptySnapshotRow(id: string, name: string, updatedAt = "2026-06-08T10:00:00+08:00"): ProviderSnapshot {
  return {
    id,
    name,
    status: "ok",
    source: "remote",
    updatedAt,
    error: null,
    diagnostics: null,
    metadata: null,
    windows: [],
  };
}

function singleProviderSnapshot(id: string, name: string, refreshedAt: string): AppSnapshot {
  return { schemaVersion: 1, refreshedAt, providers: [emptySnapshotRow(id, name, refreshedAt)] };
}

/** The default `mock-codex` row with one weekly window (`usedPercent` used). */
function codexSnapshot(usedPercent: number, updatedAt = "2026-06-08T10:00:00+08:00"): AppSnapshot {
  return {
    schemaVersion: 1,
    refreshedAt: updatedAt,
    providers: [
      {
        ...emptySnapshotRow("mock-codex", "Codex Mock", updatedAt),
        windows: [
          {
            id: "weekly",
            label: "Weekly",
            used: usedPercent,
            limit: 100,
            unit: "percent",
            usedPercent,
            remainingPercent: 100 - usedPercent,
            resetAt: null,
            confidence: "exact",
          },
        ],
      },
    ],
  };
}

const activeProviderRound = (refreshId: number, targetId: string): RefreshView["rounds"][number] => ({
  refreshId,
  scope: "provider",
  targetId,
  total: 1,
  terminal: 0,
  accepted: 0,
  failed: 0,
  superseded: 0,
  canceled: 0,
  startedAt: "2026-11-30T10:00:06.000Z",
});

async function emitView(view: RefreshView): Promise<void> {
  await act(async () => {
    mocks.refreshView.listener?.(view);
  });
}

beforeEach(() => {
  // Every mock returns to its default implementation (the hoisted fakes read
  // `refreshView.current`), so nothing set by a previous test leaks in.
  vi.resetAllMocks();
  mocks.listeners.refreshRequested = undefined;
  mocks.listeners.snapshotUpdated = undefined;
  mocks.listeners.appUpdateStatus = undefined;
  mocks.listeners.appUpdateNavigation = undefined;
  mocks.refreshView.current = idleView(codexSnapshot(28));
  mocks.refreshView.listener = undefined;
  mocks.refreshView.requests.length = 0;
  cardRenders.enabled = false;
  cardRenders.counts = {};
  refreshViewStore.dispose();
});

afterEach(() => {
  refreshViewStore.dispose();
});

test("refresh_button_requests_a_full_refresh_ticket_instead_of_a_legacy_refresh", async () => {
  render(<App />);

  expect(await screen.findByText("Codex Mock")).toBeInTheDocument();
  mocks.requestRefresh.mockClear();
  mocks.refreshView.requests.length = 0;

  fireEvent.click(screen.getByTestId("global-refresh"));
  await waitFor(() => expect(mocks.requestRefresh).toHaveBeenCalledTimes(1));
  expect(mocks.requestRefresh).toHaveBeenCalledWith({ scope: "all" });
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  expect(mocks.refreshProvider).not.toHaveBeenCalled();
  expect(mocks.getCachedSnapshot).not.toHaveBeenCalled();
});

test("main_app_opens_the_project_in_the_default_browser", async () => {
  render(<App />);

  expect(await screen.findByText("Codex Mock")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "GitHub" }));

  expect(mocks.openProjectGithub).toHaveBeenCalledTimes(1);
});

test("main_app_animates_and_dismisses_an_automatic_update_notice", async () => {
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  render(<App />);

  await waitFor(() => expect(mocks.listeners.appUpdateStatus).toBeDefined());
  await act(async () => {
    mocks.listeners.appUpdateStatus?.({
      animate: true,
      info: {
        configured: true,
        currentVersion: "1.0.0",
        available: true,
        version: "1.1.0",
        notesUrl: "https://example.com/releases/v1.1.0",
        downloaded: false,
        dismissed: false,
      },
    });
  });

  const notice = await screen.findByTestId("app-update-notice");
  expect(notice).toHaveClass("app-update-notice--enter");
  expect(screen.queryByRole("button", { name: "Dismiss update notice" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Later" }));
  await waitFor(() => expect(mocks.dismissAppUpdateNotice).toHaveBeenCalledTimes(1));
});

test("main_app_reloads_an_available_update_when_focus_recovers_a_missed_status_event", async () => {
  render(<App />);

  await waitFor(() => expect(mocks.getAppUpdateStatus).toHaveBeenCalled());
  mocks.getAppUpdateStatus.mockClear();
  mocks.getAppUpdateStatus.mockResolvedValueOnce({
    configured: true,
    currentVersion: "1.0.0",
    available: true,
    version: "1.1.0",
    notesUrl: "https://example.com/releases/v1.1.0",
    downloaded: false,
    checkedAt: null,
    error: null,
    dismissed: false,
  });

  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });

  expect(await screen.findByTestId("app-update-notice")).toHaveTextContent(
    "QuotaBarWin 1.1.0 is available.",
  );
});

test("manual application update check immediately updates the main notice", async () => {
  render(<App />);

  expect(await screen.findByText("Codex Mock")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  fireEvent.click(screen.getByTestId("settings-nav-app-update"));
  expect(await screen.findByTestId("app-update-section")).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Check for updates" }));

  expect(await screen.findByTestId("app-update-notice")).toHaveTextContent(
    "QuotaBarWin 1.1.0 is available.",
  );
});

test("main_app_update_navigation opens and focuses the application update settings", async () => {
  const scrollIntoView = vi.fn();
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", {
    configurable: true,
    value: scrollIntoView,
  });
  render(<App />);

  await waitFor(() => expect(mocks.listeners.appUpdateNavigation).toBeDefined());
  await act(async () => {
    mocks.listeners.appUpdateNavigation?.(1);
  });

  expect(await screen.findByTestId("settings-page")).toBeInTheDocument();
  expect(screen.getByTestId("app-update-section")).toBeInTheDocument();
  await waitFor(() => expect(scrollIntoView).toHaveBeenCalledWith({ behavior: "smooth", block: "start" }));
  delete (HTMLElement.prototype as { scrollIntoView?: unknown }).scrollIntoView;
});

test("main_app_recovers_a_tray_update_navigation_request_when_the_main_window_regains_focus", async () => {
  const scrollIntoView = vi.fn();
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", {
    configurable: true,
    value: scrollIntoView,
  });
  render(<App />);

  await waitFor(() => expect(mocks.listeners.appUpdateNavigation).toBeDefined());
  mocks.getApplicationUpdateNavigationRequest.mockClear();
  mocks.getApplicationUpdateNavigationRequest.mockResolvedValueOnce(1);
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });

  expect(await screen.findByTestId("settings-page")).toBeInTheDocument();
  await waitFor(() => expect(scrollIntoView).toHaveBeenCalledWith({ behavior: "smooth", block: "start" }));
  delete (HTMLElement.prototype as { scrollIntoView?: unknown }).scrollIntoView;
});

test("overview_and_settings_keep_independent_scroll_positions after application update navigation", async () => {
  const scrollIntoView = vi.fn();
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", {
    configurable: true,
    value: scrollIntoView,
  });
  render(<App />);

  await waitFor(() => expect(mocks.listeners.appUpdateNavigation).toBeDefined());
  const overviewScrollRegion = screen.getByTestId("overview-scroll-region");
  overviewScrollRegion.scrollTop = 286;
  fireEvent.scroll(overviewScrollRegion);
  await act(async () => {
    mocks.listeners.appUpdateNavigation?.(1);
  });
  expect(await screen.findByTestId("settings-page")).toBeInTheDocument();
  await waitFor(() => expect(scrollIntoView).toHaveBeenCalledTimes(1));
  const settingsScrollRegion = screen.getByTestId("settings-scroll-region");
  expect(settingsScrollRegion.scrollTop).toBe(0);
  settingsScrollRegion.scrollTop = 413;
  fireEvent.scroll(settingsScrollRegion);

  fireEvent.click(screen.getByRole("button", { name: "Overview" }));
  expect(await screen.findByTestId("overview-page")).toBeInTheDocument();
  expect(screen.getByTestId("overview-scroll-region").scrollTop).toBe(286);

  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  expect(await screen.findByTestId("settings-page")).toBeInTheDocument();
  expect(screen.getByTestId("settings-scroll-region").scrollTop).toBe(413);
  expect(scrollIntoView).toHaveBeenCalledTimes(1);

  delete (HTMLElement.prototype as { scrollIntoView?: unknown }).scrollIntoView;
});

test("main_app_registers_a_full_refresh_ticket_when_native_refresh_requested", async () => {
  render(<App />);

  expect(await screen.findByText("Codex Mock")).toBeInTheDocument();
  await waitFor(() => expect(mocks.listeners.refreshRequested).toBeDefined());
  mocks.requestRefresh.mockClear();

  await act(async () => {
    mocks.listeners.refreshRequested?.();
  });

  await waitFor(() => expect(mocks.requestRefresh).toHaveBeenCalledWith({ scope: "all" }));
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  // The request never gates the display: the cached row stays on screen.
  expect(screen.getByText("Codex Mock")).toBeInTheDocument();
});

test("main_app_keeps_the_cached_rows_while_a_requested_refresh_is_in_flight", async () => {
  let resolveRequest: ((view: RefreshView | null) => void) | undefined;
  mocks.requestRefresh.mockImplementationOnce(
    () =>
      new Promise<RefreshView | null>((resolve) => {
        resolveRequest = resolve;
      }),
  );
  render(<App />);

  expect(await screen.findByText("72% remaining")).toBeInTheDocument();

  fireEvent.click(screen.getByTestId("global-refresh"));
  fireEvent.click(screen.getByTestId("global-refresh"));

  // One pending request: a second click is coalesced, nothing is cleared.
  await waitFor(() => expect(mocks.requestRefresh).toHaveBeenCalledTimes(1));
  expect(screen.getByText("72% remaining")).toBeInTheDocument();
  expect(screen.queryByText(/Loading\.\.\./)).not.toBeInTheDocument();
  expect(screen.getByTestId("overview-page")).toBeInTheDocument();
  // Busy state comes from the view's rounds, never from the pending IPC.
  expect(screen.getByTestId("global-refresh")).toBeEnabled();

  await emitView(idleView(codexSnapshot(72, "2026-06-08T10:06:00+08:00"), { revision: 2 }));
  expect(await screen.findByText("28% remaining")).toBeInTheDocument();
  expect(screen.queryByText("72% remaining")).not.toBeInTheDocument();

  await act(async () => {
    resolveRequest?.(mocks.refreshView.current);
  });
  expect(screen.getByText("28% remaining")).toBeInTheDocument();
});

test("main_app_revalidates_the_authoritative_view_when_the_window_regains_focus", async () => {
  render(<App />);

  expect(await screen.findByText("72% remaining")).toBeInTheDocument();
  mocks.getRefreshView.mockClear();
  mocks.refreshView.current = idleView(codexSnapshot(72, "2026-06-08T10:05:00+08:00"), { revision: 2 });

  fireEvent.focus(window);

  expect(await screen.findByText("28% remaining")).toBeInTheDocument();
  expect(mocks.getRefreshView).toHaveBeenCalledTimes(1);
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  expect(mocks.getCachedSnapshot).not.toHaveBeenCalled();
});

test("main_app_rereads_the_view_when_returning_to_the_overview_and_ignores_an_older_revision", async () => {
  render(<App />);

  expect(await screen.findByText("72% remaining")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  expect(screen.getByTestId("settings-page")).toBeInTheDocument();

  mocks.getRefreshView.mockClear();
  // A late read that lost the race against the current revision: ignored.
  mocks.refreshView.current = idleView(codexSnapshot(72, "2026-06-08T10:05:00+08:00"), { revision: 1 });

  fireEvent.click(screen.getByRole("button", { name: "Overview" }));

  expect(await screen.findByTestId("overview-page")).toBeInTheDocument();
  await waitFor(() => expect(mocks.getRefreshView).toHaveBeenCalled());
  expect(screen.getByText("72% remaining")).toBeInTheDocument();
  expect(screen.queryByText("28% remaining")).not.toBeInTheDocument();
  expect(mocks.requestRefresh).not.toHaveBeenCalled();

  // The authoritative read only wins once it is actually newer.
  mocks.refreshView.current = idleView(codexSnapshot(72, "2026-06-08T10:05:00+08:00"), { revision: 2 });
  fireEvent.click(screen.getByRole("button", { name: "Overview" }));
  expect(await screen.findByText("28% remaining")).toBeInTheDocument();
});

test("main_app_requests_one_cold_start_refresh_when_no_data_was_ever_accepted", async () => {
  mocks.refreshView.current = idleView(null);
  render(<App />);

  expect(await screen.findByTestId("global-status-strip")).toHaveTextContent(/Loading\.\.\.|加载中\.\.\./);
  expect(screen.queryByText("No providers configured. Add a provider in Settings.")).not.toBeInTheDocument();
  await waitFor(() => expect(mocks.requestRefresh).toHaveBeenCalledTimes(1));
  expect(mocks.requestRefresh).toHaveBeenCalledWith({ scope: "all" });
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();

  await emitView(idleView(codexSnapshot(72, "2026-06-08T10:04:00+08:00"), { revision: 2 }));

  expect(await screen.findByText("28% remaining")).toBeInTheDocument();
  expect(screen.queryByText(/Loading\.\.\./)).not.toBeInTheDocument();
  // One ticket per session/context: the settled view does not trigger another.
  expect(mocks.requestRefresh).toHaveBeenCalledTimes(1);
});

test("main_app_renders_the_cached_view_before_the_first_refresh_event", async () => {
  mocks.refreshView.current = idleView(codexSnapshot(28, "2026-06-08T10:01:00+08:00"));

  render(<App />);

  expect(await screen.findByText("72% remaining")).toBeInTheDocument();
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();

  await waitFor(() => expect(mocks.refreshView.listener).toBeDefined());
  await emitView(idleView(codexSnapshot(72, "2026-06-08T10:02:00+08:00"), { revision: 2 }));

  expect(await screen.findByText("28% remaining")).toBeInTheDocument();
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
});

test("main_app_follows_refresh_view_events_without_js_interval", async () => {
  const setIntervalSpy = vi.spyOn(window, "setInterval");
  render(<App />);

  await waitFor(() => expect(mocks.refreshView.listener).toBeDefined());
  expect(await screen.findByText("72% remaining")).toBeInTheDocument();
  expect(
    setIntervalSpy.mock.calls.some(([, delay]) => delay === 300_000),
  ).toBe(false);

  await emitView(idleView(codexSnapshot(72, "2026-06-08T10:05:00+08:00"), { revision: 2 }));

  expect(await screen.findByText("28% remaining")).toBeInTheDocument();
  setIntervalSpy.mockRestore();
});

test("legacy_snapshot_refreshed_signal_only_revalidates_and_never_sets_the_payload", async () => {
  render(<App />);

  expect(await screen.findByText("Codex Mock")).toBeInTheDocument();
  await waitFor(() => expect(mocks.listeners.snapshotUpdated).toBeDefined());
  mocks.getRefreshView.mockClear();
  expect(mocks.getCachedSnapshot).not.toHaveBeenCalled();

  await act(async () => {
    mocks.listeners.snapshotUpdated?.(singleProviderSnapshot("legacy-payload", "Legacy Payload", "2026-06-08T10:09:00+08:00"));
  });

  // The legacy payload is dropped; one authoritative read picks up the view.
  expect(screen.queryByText("Legacy Payload")).not.toBeInTheDocument();
  await waitFor(() => expect(mocks.getRefreshView).toHaveBeenCalledTimes(1));
  expect(screen.getByText("Codex Mock")).toBeInTheDocument();
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
});

test("settings_replaces_provider_overview", async () => {
  render(<App />);

  await waitFor(() =>
    expect(
      screen.getByRole("heading", { name: "QuotaBarWin" }),
    ).toBeInTheDocument(),
  );
  await waitFor(() => expect(screen.getByText("v1.0.0")).toBeInTheDocument());
  expect(screen.getByTestId("global-status-strip")).toBeInTheDocument();
  expect(screen.getByLabelText("Providers")).toBeInTheDocument();
  expect(screen.getByText("v1.0.0")).toHaveAttribute("title", "Version 1.0.0(abc1234)");
  expect(screen.queryByText(/abc1234/)).not.toBeInTheDocument();

  expect(screen.getByRole("button", { name: "Overview" })).toHaveClass(
    "button-secondary",
  );
  expect(screen.getByRole("button", { name: "Settings" })).not.toHaveClass(
    "button-secondary",
  );

  fireEvent.click(screen.getByRole("button", { name: "Settings" }));

  expect(screen.getByLabelText("Settings")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Refresh" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Overview" })).not.toHaveClass(
    "button-secondary",
  );
  expect(screen.getByRole("button", { name: "Settings" })).toHaveClass(
    "button-secondary",
  );
  expect(screen.queryByTestId("overview-page")).not.toBeInTheDocument();
});

test("empty overview opens the provider catalog", async () => {
  mocks.getConfig.mockResolvedValue(emptyConfig());
  render(<App />);

  expect(await screen.findByTestId("provider-setup-empty-state")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));

  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
});

test("empty overview points at already installed providers", async () => {
  mocks.getConfig.mockResolvedValueOnce({
    schemaVersion: 28,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "en",
    remoteProviderRegistry: {
      registryUrl: null,
      providerProxyUrl: null,
      autoUpdate: true,
    },
    providers: [
      {
        ...buildRemoteProvider("remote-a", "Remote A"),
        enabled: false,
        setupState: "pending",
      },
    ],
  });

  render(<App />);

  expect(await screen.findByTestId("provider-setup-empty-state")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Configure Providers" }));

  expect(await screen.findByTestId("providers-settings-section")).toBeInTheDocument();
  expect(screen.queryByTestId("add-provider-page")).not.toBeInTheDocument();
});

test("settings button returns from the provider catalog to the main settings page", async () => {
  mocks.getConfig.mockResolvedValue(emptyConfig());
  render(<App />);

  fireEvent.click(await screen.findByRole("button", { name: "Add Provider" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Settings" }));

  await waitFor(() => expect(screen.queryByTestId("add-provider-page")).not.toBeInTheDocument());
  expect(screen.getByTestId("providers-settings-section")).toBeInTheDocument();
});

test("settings_provider_updates_report_partial_failures_and_retry_through_the_app", async () => {
  const config = buildTwoProviderConfig();
  const updateA = "https://example.test/remote-a/provider.json";
  const updateB = "https://example.test/remote-b/provider.json";
  mocks.getConfig.mockResolvedValue(config);
  mocks.refreshView.current = idleView(buildTwoProviderSnapshot());
  mocks.checkRemoteUpdates
    .mockResolvedValueOnce([
      {
        id: "remote-a",
        available: true,
        newChecksum: "sha256:new-a",
        updateManifestUrl: updateA,
        currentVersion: "1.0.0",
        newVersion: "1.1.0",
        checkedAt: "2026-06-18T09:00:00Z",
      },
      {
        id: "remote-b",
        available: false,
        newChecksum: null,
        updateManifestUrl: null,
        error: "Provider manifest could not be fetched",
      },
    ])
    .mockResolvedValueOnce([
      {
        id: "remote-a",
        available: false,
        newChecksum: null,
        updateManifestUrl: null,
        currentVersion: "1.0.0",
        newVersion: "1.0.0",
        checkedAt: "2026-06-18T09:05:00Z",
      },
      {
        id: "remote-b",
        available: true,
        newChecksum: "sha256:new-b",
        updateManifestUrl: updateB,
        currentVersion: "1.0.0",
        newVersion: "1.1.0",
        checkedAt: "2026-06-18T09:05:00Z",
      },
    ]);

  render(<App />);

  expect(await screen.findByText("Remote A")).toBeInTheDocument();
  fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));

  // The first-level entry checks the saved manifests with no add-page flag,
  // keeps the healthy account's update, and marks only the failed account.
  expect(
    await screen.findByText("1 update(s) available, 1 account check(s) failed"),
  ).toBeInTheDocument();
  expect(mocks.checkRemoteUpdates.mock.calls[0]).toEqual([]);
  expect(screen.getByTestId("apply-provider-update-remote-a")).toBeInTheDocument();
  expect(screen.queryByTestId("apply-provider-update-remote-b")).toBeNull();
  const failure = screen.getByTestId("provider-update-error-remote-b");
  expect(failure).toHaveTextContent("Failed to check updates");
  expect(failure).toHaveAttribute("title", "Provider manifest could not be fetched");

  // Applying the healthy account uses its checked manifest address.
  fireEvent.click(screen.getByTestId("apply-provider-update-remote-a"));
  await waitFor(() =>
    expect(mocks.applyRemoteUpdate).toHaveBeenCalledWith("remote-a", updateA),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  await waitFor(() =>
    expect(screen.queryByTestId("apply-provider-update-remote-a")).toBeNull(),
  );

  // The next check retries the failed account; its error clears and its update
  // becomes applicable with its own checked address.
  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));
  expect(await screen.findByText("1 update(s) available")).toBeInTheDocument();
  await waitFor(() =>
    expect(screen.queryByTestId("provider-update-error-remote-b")).toBeNull(),
  );
  expect(mocks.checkRemoteUpdates.mock.calls[1]).toEqual([]);
  expect(screen.getByTestId("apply-provider-update-remote-b")).toBeInTheDocument();
  fireEvent.click(screen.getByTestId("apply-provider-update-remote-b"));
  await waitFor(() =>
    expect(mocks.applyRemoteUpdate).toHaveBeenNthCalledWith(2, "remote-b", updateB),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  await waitFor(() =>
    expect(screen.queryByTestId("apply-provider-update-remote-b")).toBeNull(),
  );
});

test("provider setup test result fills an otherwise empty overview snapshot", () => {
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
    providers: [buildRemoteProvider("setup-provider", "Set up provider")],
  };

  const merged = mergeProviderSetupSnapshot(
    {
      schemaVersion: 1,
      refreshedAt: "2026-06-08T10:00:00+08:00",
      providers: [],
    },
    config,
    {
      id: "setup-provider",
      name: "Set up provider",
      status: "ok",
      source: "remote",
      updatedAt: "2026-06-08T10:01:00+08:00",
      error: null,
      diagnostics: null,
      metadata: null,
      windows: [],
    },
  );

  expect(merged?.providers).toHaveLength(1);
  expect(merged?.providers[0]).toMatchObject({
    id: "setup-provider",
    name: "Set up provider",
    status: "ok",
  });
});

test("provider setup completion previews the tested row without a frontend refresh", async () => {
  const pendingProvider = {
    ...buildRemoteProvider("remote-a", "Remote A"),
    enabled: false,
    setupState: "pending" as const,
  };
  const pendingConfig: AppConfig = {
    ...emptyConfig(),
    providers: [pendingProvider],
  };
  const readyConfig: AppConfig = {
    ...pendingConfig,
    providers: [{ ...pendingProvider, enabled: true, setupState: "ready" }],
  };
  const setupSnapshot: ProviderSnapshot = {
    ...emptySnapshotRow("remote-a", "Remote A", "2026-06-08T10:01:00+08:00"),
  };

  mocks.getConfig
    .mockResolvedValueOnce(pendingConfig)
    .mockResolvedValueOnce(pendingConfig)
    .mockResolvedValue(readyConfig);
  mocks.getProviderSetup.mockResolvedValue({
    providerId: "remote-a",
    providerType: "mock",
    displayName: "Remote A",
    setupState: "pending",
    fields: [],
    hasUnknownEnvVars: false,
    canAutoDetect: true,
  });
  mocks.testProviderSetup.mockResolvedValue({ success: true, provider: setupSnapshot });
  // The backend dropped/never had a row and queued the real refresh.
  mocks.refreshView.current = {
    ...idleView(null),
    instances: [{ instanceId: "remote-a", generation: 1, phase: "queued", stale: false, rowIds: [] }],
    rounds: [activeProviderRound(400, "remote-a")],
  };

  render(<App />);

  fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
  fireEvent.click(await screen.findByTestId("setup-provider-remote-a"));
  await screen.findByTestId("provider-setup-page");
  const readsBefore = mocks.getRefreshView.mock.calls.length;
  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));

  // Config change: the backend publishes the view; the UI only re-reads it.
  await waitFor(() => expect(mocks.getRefreshView.mock.calls.length).toBeGreaterThan(readsBefore));
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  expect(mocks.refreshProvider).not.toHaveBeenCalled();
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();

  fireEvent.click(screen.getByRole("button", { name: "Overview" }));
  expect(await screen.findByTestId("overview-page")).toBeInTheDocument();
  // The tested row is the client-only preview until the backend accepts data.
  expect(await screen.findByText("Remote A")).toBeInTheDocument();
  expect(screen.queryByTestId("quota-row-remote-a-pending")).not.toBeInTheDocument();
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
});

test("leaving_settings_requires_resolving_unsaved_changes", async () => {
  render(<App />);

  await screen.findByRole("button", { name: "Settings" });
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  fireEvent.click(screen.getByTestId("settings-nav-general"));
  fireEvent.change(screen.getByTestId("refresh-interval-input"), { target: { value: "120" } });
  fireEvent.click(screen.getByRole("button", { name: "Overview" }));

  expect(screen.getByRole("dialog", { name: "Unsaved changes" })).toBeInTheDocument();
  expect(screen.getByTestId("settings-page")).toBeInTheDocument();

  fireEvent.click(screen.getByTestId("cancel-unsaved-changes"));
  expect(screen.getByTestId("settings-page")).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Overview" }));
  fireEvent.click(screen.getByTestId("discard-unsaved-changes"));
  await waitFor(() => expect(screen.getByTestId("overview-page")).toBeInTheDocument());
});

test("switching_to_events_tab_from_dirty_settings_requires_resolving_changes", async () => {
  render(<App />);

  await screen.findByRole("button", { name: "Settings" });
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  fireEvent.click(screen.getByTestId("settings-nav-general"));
  fireEvent.change(screen.getByTestId("refresh-interval-input"), { target: { value: "120" } });
  fireEvent.click(screen.getByRole("button", { name: "Events" }));

  expect(screen.getByRole("dialog", { name: "Unsaved changes" })).toBeInTheDocument();
  expect(screen.getByTestId("settings-page")).toBeInTheDocument();

  fireEvent.click(screen.getByTestId("discard-unsaved-changes"));
  await waitFor(() => expect(screen.getByTestId("history-page")).toBeInTheDocument());
});

test("closing_window_with_unsaved_changes_uses_close_specific_dialog", async () => {
  render(<App />);

  await screen.findByRole("button", { name: "Settings" });
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  fireEvent.click(screen.getByTestId("settings-nav-general"));
  fireEvent.change(screen.getByTestId("refresh-interval-input"), { target: { value: "120" } });

  act(() => {
    mocks.listeners.windowCloseRequested?.();
  });

  expect(screen.getByRole("dialog", { name: "Unsaved changes" })).toBeInTheDocument();
  expect(screen.getByText(/hides to the system tray/i)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Save and close" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Discard and close" })).toBeInTheDocument();
  expect(mocks.hideMainWindow).not.toHaveBeenCalled();

  fireEvent.click(screen.getByTestId("discard-unsaved-changes"));
  await waitFor(() => expect(mocks.hideMainWindow).toHaveBeenCalled());
  expect(screen.queryByTestId("settings-page")).not.toBeInTheDocument();
});

test("saving_provider_reorder_projects_cached_snapshot_without_refreshing_data", async () => {
  const configWithTwoProviders = buildTwoProviderConfig();
  const cachedSnapshot = buildTwoProviderSnapshot();
  mocks.getConfig.mockResolvedValueOnce(configWithTwoProviders);
  mocks.refreshView.current = idleView(cachedSnapshot);

  render(<App />);

  expect(await screen.findByText("Remote A")).toBeInTheDocument();
  fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
  fireEvent.click(screen.getAllByRole("button", { name: "More" })[1]);
  fireEvent.click(screen.getByRole("button", { name: "Up" }));
  fireEvent.click(screen.getByTestId("save-settings-button"));

  await waitFor(() => expect(mocks.saveConfig).toHaveBeenCalledTimes(1));
  expect(screen.getByTestId("settings-page")).toBeInTheDocument();
  expect(screen.queryByTestId("overview-page")).not.toBeInTheDocument();
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  expect(mocks.refreshProvider).not.toHaveBeenCalled();

  fireEvent.click(screen.getByRole("button", { name: "Overview" }));
  await waitFor(() => expect(screen.getByTestId("overview-page")).toBeInTheDocument());
  expect(mocks.requestRefresh).not.toHaveBeenCalled();

  const overviewText = screen.getByLabelText("Providers").textContent ?? "";
  expect(overviewText.indexOf("Remote B")).toBeGreaterThanOrEqual(0);
  expect(overviewText.indexOf("Remote A")).toBeGreaterThanOrEqual(0);
  expect(overviewText.indexOf("Remote B")).toBeLessThan(overviewText.indexOf("Remote A"));
});

test("saving_window_reorder_projects_cached_snapshot_without_refreshing_data", async () => {
  const windowConfig = buildTwoProviderConfig();
  windowConfig.providers = [buildRemoteProvider("remote-a", "Remote A")];
  const cachedSnapshot: AppSnapshot = {
    schemaVersion: 1,
    refreshedAt: "2026-06-08T10:00:00+08:00",
    providers: [
      {
        ...emptySnapshotRow("remote-a", "Remote A"),
        windows: [
          {
            id: "daily",
            label: "Daily",
            used: 10,
            limit: 100,
            unit: "percent",
            usedPercent: 10,
            remainingPercent: 90,
            resetAt: null,
            resetText: "resets tomorrow",
            confidence: "exact",
          },
          {
            id: "weekly",
            label: "Weekly",
            used: 30,
            limit: 100,
            unit: "percent",
            usedPercent: 30,
            remainingPercent: 70,
            resetAt: null,
            resetText: "resets Friday",
            confidence: "exact",
          },
        ],
      },
    ],
  };
  mocks.getConfig.mockResolvedValueOnce(windowConfig);
  mocks.refreshView.current = idleView(cachedSnapshot);

  render(<App />);

  expect(await screen.findByText("Remote A")).toBeInTheDocument();
  fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
  fireEvent.click(screen.getByTestId("edit-provider-remote-a"));
  fireEvent.click(screen.getByRole("button", { name: "Move weekly up" }));
  fireEvent.click(screen.getByTestId("save-settings-button"));

  await waitFor(() => expect(mocks.saveConfig).toHaveBeenCalledTimes(1));
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  expect(mocks.refreshProvider).not.toHaveBeenCalled();

  fireEvent.click(screen.getByRole("button", { name: "Overview" }));
  await waitFor(() => expect(screen.getByTestId("overview-page")).toBeInTheDocument());

  const overviewText = screen.getByLabelText("Providers").textContent ?? "";
  expect(overviewText.indexOf("Weekly")).toBeGreaterThanOrEqual(0);
  expect(overviewText.indexOf("Daily")).toBeGreaterThanOrEqual(0);
  expect(overviewText.indexOf("Weekly")).toBeLessThan(overviewText.indexOf("Daily"));
});

function buildRemoteProvider(id: string, name: string): RemoteProviderConfig {
  return {
    id,
    name,
    enabled: true,
    kind: "remote",
    manifestUrl: `https://example.test/${id}/provider.json`,
    sourceUrl: `https://example.test/${id}/provider.cjs`,
    runtime: "node",
    autoUpdate: false,
    updateIntervalSeconds: 3600,
    timeoutSeconds: 30,
  };
}

function emptyConfig(): AppConfig {
  return {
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
    providers: [],
  };
}

function buildTwoProviderConfig(): AppConfig {
  return {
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
    providers: [
      buildRemoteProvider("remote-a", "Remote A"),
      buildRemoteProvider("remote-b", "Remote B"),
    ],
  };
}

function buildTwoProviderSnapshot(): AppSnapshot {
  return {
    schemaVersion: 1,
    refreshedAt: "2026-06-08T10:00:00+08:00",
    providers: [
      emptySnapshotRow("remote-a", "Remote A"),
      emptySnapshotRow("remote-b", "Remote B"),
    ],
  };
}

/** Four accounts of the same Provider type, in config order a/b/c/d ("used" display). */
function fixtureConfig(options: { disabled?: string[]; names?: Record<string, string> } = {}): AppConfig {
  const make = (id: string, name: string): RemoteProviderConfig => ({
    ...buildRemoteProvider(id, options.names?.[id] ?? name),
    // Same type for every account: one manifest, one runtime.
    manifestUrl: "https://example.test/shared/provider.json",
    sourceUrl: "https://example.test/shared/provider.cjs",
    enabled: !options.disabled?.includes(id),
  });
  return {
    ...emptyConfig(),
    displayMode: "used",
    providers: [
      make("fixture-a", "Fixture A"),
      make("fixture-b", "Fixture B"),
      make("fixture-c", "Fixture C"),
      make("fixture-d", "Fixture D"),
    ],
  };
}

test("saving_provider_env_var_change_revalidates_without_a_frontend_refresh", async () => {
  mocks.getConfig.mockResolvedValueOnce(buildTwoProviderConfig());
  mocks.refreshView.current = idleView(buildTwoProviderSnapshot());

  render(<App />);

  expect(await screen.findByText("Remote A")).toBeInTheDocument();
  fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
  fireEvent.click(screen.getByTestId("edit-provider-remote-a"));
  fireEvent.change(screen.getByLabelText("Environment variables"), {
    target: { value: "REMOTE_A_TOKEN=${secret:REMOTE_A_TOKEN}" },
  });
  const readsBefore = mocks.getRefreshView.mock.calls.length;
  fireEvent.click(screen.getByTestId("save-settings-button"));

  await waitFor(() => expect(mocks.saveConfig).toHaveBeenCalledTimes(1));
  // The backend's scheduler requests the data refresh; the UI only re-reads.
  await waitFor(() => expect(mocks.getRefreshView.mock.calls.length).toBeGreaterThan(readsBefore));
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  expect(mocks.refreshProvider).not.toHaveBeenCalled();
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
});

test("saving_network_proxy_change_revalidates_without_a_frontend_full_refresh", async () => {
  mocks.getConfig.mockResolvedValueOnce(buildTwoProviderConfig());
  mocks.refreshView.current = idleView(buildTwoProviderSnapshot());

  render(<App />);

  expect(await screen.findByText("Remote A")).toBeInTheDocument();
  fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
  fireEvent.click(screen.getByTestId("settings-nav-advanced"));
  fireEvent.change(screen.getByTestId("proxy-kind-select"), { target: { value: "custom" } });
  fireEvent.change(screen.getByTestId("proxy-url-input"), {
    target: { value: "http://127.0.0.1:7890" },
  });
  const readsBefore = mocks.getRefreshView.mock.calls.length;
  fireEvent.click(screen.getByTestId("save-settings-button"));

  await waitFor(() => expect(mocks.saveConfig).toHaveBeenCalledTimes(1));
  await waitFor(() => expect(mocks.getRefreshView.mock.calls.length).toBeGreaterThan(readsBefore));
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  expect(mocks.refreshProvider).not.toHaveBeenCalled();
});

// --- Progressive refresh on the main window (05-UI-CONTRACT) ---------------

test("fixture_sequence_01_02_03_progressively_updates_only_the_accepted_groups", async () => {
  mocks.getConfig.mockResolvedValue(fixtureConfig());
  mocks.refreshView.current = revision1;

  render(<App />);

  // 01: cached values are drawn immediately while every instance runs.
  expect(await screen.findByText("80% used")).toBeInTheDocument();
  expect(screen.getByText("70% used")).toBeInTheDocument();
  expect(screen.getByText("60% used")).toBeInTheDocument();
  expect(screen.getByText("50% used")).toBeInTheDocument();
  expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refreshing");
  expect(screen.getByTestId("global-refresh")).toHaveAttribute("aria-busy", "true");
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refreshing");
  expect(screen.queryByText(/Loading\.\.\./)).not.toBeInTheDocument();
  expect(screen.getAllByTestId(/^provider-card-fixture-/)).toHaveLength(4);

  // 02: C and D accepted; A and B keep their cached numbers; the round is on.
  await emitView(revision3);
  expect(screen.getByText("55% used")).toBeInTheDocument();
  expect(screen.getByText("45% used")).toBeInTheDocument();
  expect(screen.getByText("80% used")).toBeInTheDocument();
  expect(screen.getByText("70% used")).toBeInTheDocument();
  expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refreshing");
  expect(screen.getByTestId("provider-refresh-fixture-c")).toHaveTextContent("Refresh");
  expect(screen.getByTestId("provider-refresh-fixture-b")).toHaveTextContent("Refreshing");

  // 03: B failed with cache → stale style + redacted error, original value and
  // time; the round ended so the global indicator stops and the button resets.
  await emitView(revision5);
  expect(screen.getByText("75% used")).toBeInTheDocument();
  const staleCard = screen.getByTestId("provider-card-fixture-b");
  expect(staleCard).toHaveClass("provider-card--stale");
  expect(staleCard).toHaveTextContent("Showing cached data · Remote provider timed out after 30 seconds");
  expect(staleCard).toHaveTextContent("70% used");
  expect(screen.queryByText("Remote provider timed out after 30 seconds", { exact: true })).not.toBeInTheDocument();
  const globalRefresh = screen.getByTestId("global-refresh");
  expect(globalRefresh).toHaveTextContent("Refresh");
  expect(globalRefresh).not.toHaveAttribute("aria-busy");
  expect(globalRefresh).toBeEnabled();
  expect(screen.getByTestId("provider-refresh-fixture-b")).toHaveTextContent("Refresh");
  // The local failure stays visible after the round.
  expect(screen.getByTestId("global-status-strip")).toHaveTextContent("Fixture B data is stale");
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
});

test("same_type_accounts_refresh_independently_and_a_single_refresh_targets_only_its_instance", async () => {
  mocks.getConfig.mockResolvedValue(fixtureConfig({ disabled: ["fixture-c", "fixture-d"] }));
  // A is idle on cached data while B (same Provider type) is held in flight.
  const held = {
    ...revision1,
    instances: revision1.instances.map((instance) =>
      instance.instanceId === "fixture-a"
        ? { ...instance, phase: "idle" as const, flightId: undefined }
        : instance,
    ),
  };
  mocks.refreshView.current = held;
  cardRenders.enabled = true;

  render(<App />);

  expect(await screen.findByText("80% used")).toBeInTheDocument();
  expect(screen.getByTestId("provider-refresh-fixture-b")).toHaveTextContent("Refreshing");
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refresh");
  await waitFor(() => expect(mocks.refreshView.listener).toBeDefined());
  const rendersBefore = { ...cardRenders.counts };

  fireEvent.click(screen.getByTestId("provider-refresh-fixture-a"));

  await waitFor(() => expect(mocks.requestRefresh).toHaveBeenCalledTimes(1));
  expect(mocks.requestRefresh).toHaveBeenCalledWith({ scope: "provider", providerId: "fixture-a" });
  expect(mocks.refreshView.requests).toEqual([{ scope: "provider", providerId: "fixture-a" }]);
  expect(mocks.refreshProvider).not.toHaveBeenCalled();
  // B's row did not change and B did not re-render.
  expect(screen.getByText("70% used")).toBeInTheDocument();
  expect(cardRenders.counts["fixture-b"]).toBe(rendersBefore["fixture-b"]);

  // A runs on its cached value ...
  await emitView({
    ...held,
    revision: 2,
    instances: held.instances.map((instance) =>
      instance.instanceId === "fixture-a" ? { ...instance, phase: "running" } : instance,
    ),
    rounds: [{ refreshId: 200, scope: "provider", targetId: "fixture-a", total: 1, terminal: 0, accepted: 0, failed: 0, superseded: 0, canceled: 0, startedAt: "2026-11-30T10:00:06.000Z" }],
  });
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refreshing");
  expect(screen.getByTestId("provider-card-fixture-a")).toHaveAttribute("aria-busy", "true");
  expect(screen.getByText("80% used")).toBeInTheDocument();

  // ... then its group alone is accepted.
  const accepted: RefreshView = {
    ...held,
    revision: 4,
    snapshot: { ...held.snapshot!, providers: held.snapshot!.providers.map((row) => (row.id === "fixture-a" ? { ...row, updatedAt: "2026-11-30T10:00:07.000Z", windows: [{ ...row.windows[0], usedPercent: 75, remainingPercent: 25 }] } : row)) },
    instances: held.instances.map((instance) =>
      instance.instanceId === "fixture-a"
        ? { ...instance, phase: "idle", outcome: "accepted", lastAttemptAt: "2026-11-30T10:00:07.000Z", lastSuccessAt: "2026-11-30T10:00:07.000Z" }
        : instance,
    ),
    rounds: [],
  };
  await emitView(accepted);
  expect(screen.getByText("75% used")).toBeInTheDocument();
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refresh");
  expect(screen.getByText("70% used")).toBeInTheDocument();
  expect(screen.getByTestId("provider-refresh-fixture-b")).toHaveTextContent("Refreshing");
  expect(cardRenders.counts["fixture-b"]).toBe(rendersBefore["fixture-b"]);
  expect(cardRenders.counts["fixture-a"]).toBeGreaterThan(rendersBefore["fixture-a"]);
});

test("global_refresh_while_a_single_refresh_is_active_issues_one_join_and_keeps_the_list", async () => {
  mocks.getConfig.mockResolvedValue(fixtureConfig({ disabled: ["fixture-c", "fixture-d"] }));
  // A single-provider round for B is active (A already settled).
  const singleActive = {
    ...revision1,
    revision: 6,
    instances: revision1.instances.map((instance) =>
      instance.instanceId === "fixture-a" ? { ...instance, phase: "idle" as const } : instance,
    ),
    rounds: [activeProviderRound(201, "fixture-b")],
  };
  mocks.refreshView.current = singleActive;

  render(<App />);

  expect(await screen.findByText("80% used")).toBeInTheDocument();
  expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refreshing");
  expect(screen.getByTestId("global-refresh")).toBeEnabled();

  fireEvent.click(screen.getByTestId("global-refresh"));

  await waitFor(() => expect(mocks.requestRefresh).toHaveBeenCalledTimes(1));
  expect(mocks.requestRefresh).toHaveBeenCalledWith({ scope: "all" });
  // No list clearing, no overlay, no legacy refresh while the join is pending.
  expect(screen.getByText("80% used")).toBeInTheDocument();
  expect(screen.getByText("70% used")).toBeInTheDocument();
  expect(screen.getAllByTestId(/^provider-card-fixture-/)).toHaveLength(2);
  expect(screen.queryByText(/Loading\.\.\./)).not.toBeInTheDocument();
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  // Settings and the other single refresh stay usable.
  expect(screen.getByRole("button", { name: "Settings" })).toBeEnabled();
  expect(screen.getByTestId("provider-refresh-fixture-a")).toBeEnabled();
});

test("config_change_drops_the_old_account_row_and_a_late_older_envelope_resurrects_nothing", async () => {
  mocks.getConfig.mockResolvedValue(fixtureConfig());
  mocks.refreshView.current = revision5;

  render(<App />);

  expect(await screen.findByText("75% used")).toBeInTheDocument();
  expect(screen.getByRole("heading", { name: "Fixture B" })).toBeInTheDocument();

  // Rename B through the settings flow; the backend answers the re-read with
  // fixture 05 (A's credentials changed → generation 2, rows dropped, queued).
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  fireEvent.click(await screen.findByTestId("edit-provider-fixture-b"));
  fireEvent.change(screen.getByLabelText("Account name"), { target: { value: "Fixture B renamed" } });
  mocks.getRefreshView.mockResolvedValue(revision7);
  fireEvent.click(screen.getByTestId("save-settings-button"));

  await waitFor(() => expect(mocks.saveConfig).toHaveBeenCalledTimes(1));
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  mocks.getRefreshView.mockImplementation(async () => mocks.refreshView.current);
  mocks.refreshView.current = revision7;

  fireEvent.click(screen.getByRole("button", { name: "Overview" }));
  expect(await screen.findByTestId("overview-page")).toBeInTheDocument();

  // A's old numbers are gone; A is a queued placeholder, never the old account.
  expect(screen.queryByText("75% used")).not.toBeInTheDocument();
  expect(screen.queryByText("80% used")).not.toBeInTheDocument();
  const placeholderA = screen.getByTestId("provider-card-fixture-a");
  expect(placeholderA).toHaveTextContent("Fixture A");
  expect(within(placeholderA).getByTestId("quota-row-fixture-a-pending")).toHaveTextContent("—");
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Queued");
  // B shows the new name immediately, keeping its stale cached value.
  expect(screen.getByRole("heading", { name: "Fixture B renamed" })).toBeInTheDocument();
  expect(screen.queryByRole("heading", { name: "Fixture B" })).not.toBeInTheDocument();
  expect(screen.getByTestId("provider-card-fixture-b")).toHaveTextContent("70% used");
  expect(screen.getByText("55% used")).toBeInTheDocument();

  // A late envelope with an older revision must not bring A's row back.
  await waitFor(() => expect(mocks.refreshView.listener).toBeDefined());
  await emitView(revision2);
  expect(screen.queryByText("75% used")).not.toBeInTheDocument();
  expect(screen.queryByText("80% used")).not.toBeInTheDocument();
  expect(screen.getByTestId("quota-row-fixture-a-pending")).toBeInTheDocument();
  expect(screen.getByRole("heading", { name: "Fixture B renamed" })).toBeInTheDocument();
});

test("a_disabled_provider_row_is_never_resurrected_by_a_newer_envelope", async () => {
  mocks.getConfig.mockResolvedValue(fixtureConfig());
  mocks.refreshView.current = revision5;

  render(<App />);

  expect(await screen.findByText("75% used")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  const providerA = await screen.findByTestId("settings-provider-fixture-a");
  fireEvent.click(within(providerA).getAllByRole("checkbox")[0]);
  // Even a newer envelope that still carries A's row (or its instance) must
  // not bring the card back once the config says it is disabled.
  mocks.getRefreshView.mockResolvedValue({ ...revision7, revision: 99 });
  fireEvent.click(screen.getByTestId("save-settings-button"));

  await waitFor(() => expect(mocks.saveConfig).toHaveBeenCalledTimes(1));
  mocks.getRefreshView.mockImplementation(async () => mocks.refreshView.current);
  mocks.refreshView.current = { ...revision7, revision: 99 };

  fireEvent.click(screen.getByRole("button", { name: "Overview" }));
  expect(await screen.findByTestId("overview-page")).toBeInTheDocument();
  await waitFor(() => expect(mocks.refreshView.listener).toBeDefined());

  expect(screen.queryByTestId("provider-card-fixture-a")).not.toBeInTheDocument();
  expect(screen.queryByText("75% used")).not.toBeInTheDocument();
  expect(screen.getByRole("heading", { name: "Fixture B" })).toBeInTheDocument();
  expect(screen.getByText("55% used")).toBeInTheDocument();
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
});

test("cold_start_placeholder_then_failure_never_shows_zero_percent_or_a_permanent_spinner", async () => {
  mocks.getConfig.mockResolvedValue(fixtureConfig({ disabled: ["fixture-b", "fixture-c", "fixture-d"] }));
  mocks.refreshView.current = {
    ...idleView(null),
    instances: [{ instanceId: "fixture-a", generation: 1, phase: "queued", stale: false, rowIds: [] }],
    rounds: [{ refreshId: 300, scope: "all", total: 1, terminal: 0, accepted: 0, failed: 0, superseded: 0, canceled: 0, startedAt: "2026-11-30T10:00:06.000Z" }],
  };

  render(<App />);

  const card = await screen.findByTestId("provider-card-fixture-a");
  expect(card).toHaveTextContent("Fixture A");
  expect(within(card).getByTestId("quota-row-fixture-a-pending")).toHaveTextContent("—");
  expect(within(card).queryByRole("progressbar")).not.toBeInTheDocument();
  expect(card).not.toHaveTextContent("0%");
  expect(card).not.toHaveTextContent("100%");
  expect(card).not.toHaveTextContent("No quota windows reported yet.");
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Queued");
  expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refreshing");
  // No bootstrap request while a round is already active.
  expect(mocks.requestRefresh).not.toHaveBeenCalled();

  // The attempt failed without any cache: error, not an endless spinner.
  await emitView({
    ...idleView(null),
    revision: 2,
    instances: [{ instanceId: "fixture-a", generation: 1, phase: "idle", outcome: "failed", lastAttemptAt: "2026-11-30T10:00:09.000Z", stale: false, rowIds: [] }],
    rounds: [{ refreshId: 300, scope: "all", total: 1, terminal: 1, accepted: 0, failed: 1, superseded: 0, canceled: 0, startedAt: "2026-11-30T10:00:06.000Z", finishedAt: "2026-11-30T10:00:09.000Z" }],
  });
  await waitFor(() => expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refresh"));
  expect(screen.getByTestId("global-refresh")).not.toHaveAttribute("aria-busy");
  const failedCard = screen.getByTestId("provider-card-fixture-a");
  expect(failedCard).not.toHaveAttribute("aria-busy");
  expect(failedCard).toHaveClass("provider-card--error");
  expect(failedCard).toHaveTextContent("status error");
  expect(failedCard).toHaveTextContent("Fixture A refresh failed");
  expect(screen.getByTestId("provider-refresh-fixture-a")).toHaveTextContent("Refresh");
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
  expect(screen.getByTestId("global-status-strip")).toHaveTextContent("Fixture A refresh failed");
});

test("only_the_changed_card_rerenders_when_one_provider_commits", async () => {
  // A + B–Z: 26 accounts of one Provider type, in config order.
  const ids = ["fixture-a", ...Array.from({ length: 25 }, (_, index) => `fixture-${String.fromCharCode(98 + index)}`)];
  expect(ids).toHaveLength(26);
  expect(ids[25]).toBe("fixture-z");
  const wideConfig: AppConfig = {
    ...emptyConfig(),
    displayMode: "used",
    providers: ids.map((id) => ({
      ...buildRemoteProvider(id, id.toUpperCase()),
      manifestUrl: "https://example.test/shared/provider.json",
      sourceUrl: "https://example.test/shared/provider.cjs",
    })),
  };
  mocks.getConfig.mockResolvedValue(wideConfig);
  const windowFor = (usedPercent: number) => ({
    id: "weekly", label: "Weekly", used: null, limit: null, unit: "percent",
    usedPercent, remainingPercent: 100 - usedPercent, resetAt: "2026-12-07T00:00:00.000Z", confidence: "exact" as const,
  });
  const rowsFor = (aPercent: number): ProviderSnapshot[] =>
    ids.map((id, index) => ({
      ...emptySnapshotRow(id, id.toUpperCase(), "2026-11-30T09:50:00.000Z"),
      // B–Z sit between 60% and 69%: none collides with A's 80/75.
      windows: [windowFor(index === 0 ? aPercent : 60 + (index % 10))],
    }));
  const twentySix = (aPercent: number, revision: number): RefreshView => ({
    ...idleView({ schemaVersion: 1, refreshedAt: "2026-11-30T10:00:00.000Z", providers: rowsFor(aPercent) }, { revision }),
    rounds: [],
    instances: rowsFor(aPercent).map((row) => ({ instanceId: row.id, generation: 1, phase: "idle" as const, stale: false, rowIds: [row.id] })),
  });
  mocks.refreshView.current = twentySix(80, 1);
  cardRenders.enabled = true;

  render(<App />);

  expect(await screen.findByText("80% used")).toBeInTheDocument();
  await waitFor(() => expect(mocks.refreshView.listener).toBeDefined());
  const before = { ...cardRenders.counts };
  expect(Object.keys(before)).toHaveLength(26);

  // Only A's numbers change; B–Z arrive as fresh (deep-cloned) objects.
  await emitView(JSON.parse(JSON.stringify(twentySix(75, 2))) as RefreshView);
  expect(await screen.findByText("75% used")).toBeInTheDocument();
  expect(cardRenders.counts["fixture-a"]).toBe(before["fixture-a"] + 1);
  for (const id of ids.slice(1)) {
    expect(cardRenders.counts[id]).toBe(before[id]);
  }

  // A repeated view (newer revision, identical content) re-renders nothing.
  await emitView(JSON.parse(JSON.stringify(twentySix(75, 3))) as RefreshView);
  expect(cardRenders.counts).toEqual({ ...before, "fixture-a": before["fixture-a"] + 1 });
  // The same revision delivered again is idempotent.
  await emitView(JSON.parse(JSON.stringify(twentySix(75, 3))) as RefreshView);
  expect(cardRenders.counts).toEqual({ ...before, "fixture-a": before["fixture-a"] + 1 });
});

test("a_rejected_refresh_request_is_shown_in_the_notice_without_replacing_the_data", async () => {
  mocks.requestRefresh.mockRejectedValueOnce("Provider fixture-x was not found");

  render(<App />);

  expect(await screen.findByText("Codex Mock")).toBeInTheDocument();
  fireEvent.click(screen.getByTestId("global-refresh"));

  const notice = await screen.findByTestId("refresh-error-notice");
  expect(notice).toHaveTextContent("Refresh failed · Provider fixture-x was not found");
  expect(screen.getByText("Codex Mock")).toBeInTheDocument();
  expect(screen.getByTestId("provider-card-mock-codex")).toBeInTheDocument();
  expect(screen.queryByText(/Loading\.\.\./)).not.toBeInTheDocument();
  expect(screen.getByTestId("global-refresh")).toHaveTextContent("Refresh");
});

test("a_failed_view_read_keeps_the_last_snapshot_and_shows_a_degraded_status", async () => {
  render(<App />);

  expect(await screen.findByText("Codex Mock")).toBeInTheDocument();
  mocks.getRefreshView.mockRejectedValueOnce(new Error("get_refresh_view unavailable"));

  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });

  await waitFor(() => expect(screen.getByTestId("global-status-strip")).toHaveTextContent("Showing cached data · "));
  expect(screen.getByText("Codex Mock")).toBeInTheDocument();
  expect(screen.getByTestId("global-status-strip")).not.toHaveTextContent(/Loading\.\.\./);

  // The next successful read restores the live status.
  mocks.getRefreshView.mockImplementation(async () => mocks.refreshView.current);
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  await waitFor(() => expect(screen.getByTestId("global-status-strip")).not.toHaveTextContent("Showing cached data"));
  expect(screen.getByText("Codex Mock")).toBeInTheDocument();
});

test("a_degraded_subscription_without_any_view_shows_the_error_instead_of_loading_forever", async () => {
  mocks.refreshView.current = null;
  mocks.getRefreshView.mockRejectedValue(new Error("get_refresh_view unavailable"));

  render(<App />);

  const strip = await screen.findByTestId("global-status-strip");
  await waitFor(() => expect(strip).toHaveTextContent("Refresh failed · get_refresh_view unavailable"));
  expect(strip).not.toHaveTextContent(/Loading\.\.\./);
});

function buildSecretsUpgradeConfig(promptPending: boolean): AppConfig {
  return {
    schemaVersion: 22,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "en",
    secretsStorage: promptPending ? "plaintext" : "encrypted",
    secretsEncryptionPromptPending: promptPending,
    providers: [],
  };
}

test("secret encryption prompt migrates managed secrets after confirmation", async () => {
  let promptPending = true;
  mocks.getConfig.mockImplementation(async () => buildSecretsUpgradeConfig(promptPending));
  mocks.getManagedSecretsEncryptionStatus.mockImplementation(async () => ({
    storage: promptPending ? "plaintext" : "encrypted",
    promptPending,
    plaintextCount: promptPending ? 2 : 0,
    encryptedCount: promptPending ? 0 : 2,
  }));
  mocks.enableManagedSecretsEncryption.mockImplementation(async () => {
    promptPending = false;
    return 2;
  });

  render(<App />);

  expect(await screen.findByTestId("secret-encryption-prompt")).toBeInTheDocument();
  expect(screen.getByTestId("secret-encryption-prompt-body")).toHaveTextContent("2");

  await act(async () => {
    fireEvent.click(screen.getByTestId("secret-encryption-enable"));
  });

  await waitFor(() =>
    expect(screen.queryByTestId("secret-encryption-prompt")).not.toBeInTheDocument(),
  );
  expect(mocks.enableManagedSecretsEncryption).toHaveBeenCalledTimes(1);
  expect(mocks.dismissManagedSecretsEncryptionPrompt).not.toHaveBeenCalled();
});

test("secret encryption prompt can be deferred and does not reappear", async () => {
  let promptPending = true;
  mocks.getConfig.mockImplementation(async () => buildSecretsUpgradeConfig(promptPending));
  mocks.getManagedSecretsEncryptionStatus.mockImplementation(async () => ({
    storage: promptPending ? "plaintext" : "encrypted",
    promptPending,
    plaintextCount: 1,
    encryptedCount: 0,
  }));
  mocks.dismissManagedSecretsEncryptionPrompt.mockImplementation(async () => {
    promptPending = false;
  });

  render(<App />);

  expect(await screen.findByTestId("secret-encryption-prompt")).toBeInTheDocument();

  await act(async () => {
    fireEvent.click(screen.getByTestId("secret-encryption-dismiss"));
  });

  await waitFor(() =>
    expect(screen.queryByTestId("secret-encryption-prompt")).not.toBeInTheDocument(),
  );
  expect(mocks.dismissManagedSecretsEncryptionPrompt).toHaveBeenCalledTimes(1);
  expect(mocks.enableManagedSecretsEncryption).not.toHaveBeenCalled();
});

test("secret encryption prompt stays hidden without a pending decision", async () => {
  render(<App />);

  // The loading strip is a different element than the settled one: wait for
  // the settled content before asserting on the strip.
  expect(await screen.findByText(/1 providers active/)).toBeInTheDocument();
  expect(screen.getByTestId("global-status-strip")).toBeInTheDocument();
  expect(screen.queryByTestId("secret-encryption-prompt")).not.toBeInTheDocument();
  expect(mocks.getManagedSecretsEncryptionStatus).not.toHaveBeenCalled();
});
