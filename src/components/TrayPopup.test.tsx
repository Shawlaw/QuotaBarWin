import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import type { RenderResult } from "@testing-library/react";
import { TrayPopup } from "./TrayPopup";
import type {
  AppConfig,
  AppSnapshot,
  RefreshRequestScope,
  RefreshView,
} from "../types";
import type { AppUpdateInfo, UnlistenFn } from "../lib/api";
import { I18nProvider } from "../i18n";
import type { ComponentProps, ReactElement } from "react";
import { parseRefreshView } from "../lib/refreshView";
import { createRefreshViewStore } from "../lib/refreshViewStore";
import type { RefreshViewStore } from "../lib/refreshViewStore";
import pendingFixture from "../../fixtures/expected/refresh-view/01-pending.json";
import cFirstFixture from "../../fixtures/expected/refresh-view/02-c-first.json";
import failedStaleFixture from "../../fixtures/expected/refresh-view/03-failed-stale.json";
import generationChangeFixture from "../../fixtures/expected/refresh-view/05-generation-change.json";

const mocks = vi.hoisted(() => {
  const listeners: {
    snapshotUpdated?: (snapshot: AppSnapshot) => void;
    trayShown?: (presentationId: number) => void;
    appUpdateStatus?: (status: { info: unknown; animate: boolean }) => void;
    configSaved?: (config: AppConfig) => void;
  } = {};
  const state = { presentationId: 0 };
  const config: AppConfig = {
    schemaVersion: 17,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "system",
    remoteProviderRegistry: {
      registryUrl: null,
      providerProxyUrl: null,
      autoUpdate: true,
    },
    providers: [
      {
        id: "remote-kimi",
        name: "Kimi",
        enabled: true,
        kind: "remote",
        manifestUrl: "https://example.test/kimi/provider.json",
        sourceUrl: "https://example.test/kimi/provider.cjs",
        runtime: "node",
        autoUpdate: false,
        updateIntervalSeconds: 3600,
        timeoutSeconds: 30,
      },
    ],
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
        windows: [
          {
            id: "daily",
            label: "Daily",
            used: 72,
            limit: 100,
            unit: "percent",
            usedPercent: 72,
            remainingPercent: 28,
            resetAt: null,
            resetText: "resets tomorrow",
            confidence: "estimated",
          },
          {
            id: "weekly",
            label: "Weekly",
            used: 12,
            limit: 100,
            unit: "percent",
            usedPercent: 12,
            remainingPercent: 88,
            resetAt: null,
            resetText: "resets Friday",
            confidence: "estimated",
          },
          {
            id: "monthly",
            label: "Monthly",
            used: 51,
            limit: 100,
            unit: "percent",
            usedPercent: 51,
            remainingPercent: 49,
            resetAt: null,
            resetText: "resets month end",
            confidence: "estimated",
          },
          {
            id: "token",
            label: "Token pool",
            used: 5,
            limit: 100,
            unit: "percent",
            usedPercent: 5,
            remainingPercent: 95,
            resetAt: null,
            resetText: "resets soon",
            confidence: "estimated",
          },
          {
            id: "extra",
            label: "Extra window",
            used: 90,
            limit: 100,
            unit: "percent",
            usedPercent: 90,
            remainingPercent: 10,
            resetAt: null,
            resetText: "resets later",
            confidence: "estimated",
          },
        ],
      },
      {
        id: "remote-kimi",
        name: "Kimi",
        status: "ok",
        source: "remote",
        updatedAt: "2026-06-08T10:00:00+08:00",
        error: null,
        diagnostics: null,
        metadata: null,
        windows: [
          {
            id: "kimi-daily",
            label: "Kimi Daily",
            used: 40,
            limit: 100,
            unit: "percent",
            usedPercent: 40,
            remainingPercent: 60,
            resetAt: null,
            resetText: "resets tonight",
            confidence: "estimated",
          },
        ],
      },
    ],
  };

  return {
    captureTrayImageToClipboard: vi.fn(
      async (_options: {
        target: HTMLElement;
        appVersion: string;
        capturedAt: Date;
        capturedAtLabel: (time: string) => string;
        language: string;
      }) => undefined,
    ),
    dismissAppUpdateNotice: vi.fn(async () => ({
      configured: true, currentVersion: "1.0.0", available: false, version: null, notesUrl: null, downloaded: false,
    })),
    getAppUpdateStatus: vi.fn<() => Promise<AppUpdateInfo>>(async () => ({
      configured: true, currentVersion: "1.0.0", available: false, version: null, notesUrl: null, downloaded: false,
    })),
    getCachedSnapshot: vi.fn(async (): Promise<AppSnapshot | null> => null),
    getAppVersion: vi.fn(async () => "1.0.0(abc1234)"),
    getConfig: vi.fn(async () => config),
    getRefreshView: vi.fn(async (): Promise<RefreshView | null> => null),
    requestRefresh: vi.fn(async (_scope: RefreshRequestScope): Promise<RefreshView | null> => null),
    listenRefreshViewUpdated: vi.fn(async (): Promise<() => void> => () => undefined),
    getTrayPopupPresentationId: vi.fn(async () => state.presentationId),
    hideCurrentWindow: vi.fn(async () => undefined),
    hideTrayPopup: vi.fn(async () => undefined),
    listenForConfigSaved: vi.fn(async (callback: (config: AppConfig) => void) => {
      listeners.configSaved = callback;
      return () => undefined;
    }),
    listenForSnapshotUpdates: vi.fn(async (callback: (snapshot: AppSnapshot) => void) => {
      listeners.snapshotUpdated = callback;
      return () => undefined;
    }),
    listenForAppUpdateStatus: vi.fn(async (callback) => {
      listeners.appUpdateStatus = callback;
      return () => {
        if (listeners.appUpdateStatus === callback) {
          listeners.appUpdateStatus = undefined;
        }
      };
    }),
    listenForTrayPopupShown: vi.fn(async (callback: (presentationId: number) => void) => {
      listeners.trayShown = callback;
      return () => undefined;
    }),
    listeners,
    progressRenders: {} as Record<string, number>,
    resetTrayPopupSize: vi.fn(async () => undefined),
    refreshSnapshot: vi.fn(async () => snapshot),
    setTrayPopupAutoHeight: vi.fn(async () => undefined),
    showMainWindow: vi.fn(async () => undefined),
    showApplicationUpdate: vi.fn(async () => undefined),
    snapshot,
    state,
    startDraggingCurrentWindow: vi.fn(async () => undefined),
    startResizingCurrentWindow: vi.fn(async () => undefined),
  };
});

vi.mock("../lib/api", () => mocks);
// Only the clipboard step is mocked: captures go through the real off-screen
// staging helpers, so the tests can assert what the staged image contains.
vi.mock("../lib/traySnapshot", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../lib/traySnapshot")>()),
  captureTrayImageToClipboard: mocks.captureTrayImageToClipboard,
}));
// Render counter for the memoized Provider cards: every card owns exactly one
// ProgressBar per quota window, and an unmemoized wrapper around it re-renders
// whenever its card does (and only then).
vi.mock("./ProgressBar", async (importOriginal) => {
  const { createElement } = await import("react");
  const actual = await importOriginal<typeof import("./ProgressBar")>();
  return {
    ProgressBar: function CountingProgressBar(props: ComponentProps<typeof actual.ProgressBar>) {
      mocks.progressRenders[props.label] = (mocks.progressRenders[props.label] ?? 0) + 1;
      return createElement(actual.ProgressBar, props);
    },
  };
});

// --- Refresh view harness ----------------------------------------------------

type RefreshListener = (view: RefreshView) => void;

interface RefreshHarness {
  store: RefreshViewStore;
  read: ReturnType<typeof vi.fn<() => Promise<RefreshView | null>>>;
  request: ReturnType<typeof vi.fn<(scope: RefreshRequestScope) => Promise<RefreshView | null>>>;
  listen: ReturnType<typeof vi.fn<(handler: RefreshListener) => Promise<UnlistenFn>>>;
  /** What the backend currently answers to every read and ticket. */
  server: { view: RefreshView | null };
  listeners: RefreshListener[];
  /** Delivers a `refresh-view-updated` event (and moves the authoritative read). */
  emit(view: RefreshView): Promise<void>;
}

function createRefreshHarness(initial: RefreshView | null): RefreshHarness {
  const server = { view: initial };
  const listeners: RefreshListener[] = [];
  const read = vi.fn<() => Promise<RefreshView | null>>(async () => server.view);
  const request = vi.fn<(scope: RefreshRequestScope) => Promise<RefreshView | null>>(
    async () => server.view,
  );
  const listen = vi.fn<(handler: RefreshListener) => Promise<UnlistenFn>>(async (handler) => {
    listeners.push(handler);
    return () => {
      const index = listeners.indexOf(handler);
      if (index !== -1) {
        listeners.splice(index, 1);
      }
    };
  });
  const store = createRefreshViewStore({ read, request, listen });

  return {
    store,
    read,
    request,
    listen,
    server,
    listeners,
    emit: (view) =>
      act(async () => {
        server.view = view;
        for (const handler of [...listeners]) {
          handler(view);
        }
      }),
  };
}

function loadFixture(input: unknown): RefreshView {
  const view = parseRefreshView(input);
  if (view === null) {
    throw new Error("fixture did not parse as a RefreshView");
  }
  return view;
}

let adHocRevision = 0;

/** Wraps a legacy snapshot into a settled view (every instance idle, no round). */
function viewOf(snapshot: AppSnapshot | null, overrides: Partial<RefreshView> = {}): RefreshView {
  adHocRevision += 1;
  return {
    schemaVersion: 1,
    sessionId: "test-session-0001",
    contextId: "testctx000000001",
    revision: adHocRevision,
    configPresentationRevision: 1,
    snapshot,
    instances: (snapshot?.providers ?? []).map((provider) => ({
      instanceId: provider.id,
      generation: 1,
      phase: "idle",
      stale: false,
      rowIds: [provider.id],
    })),
    rounds: [],
    ...overrides,
  };
}

function remoteProvider(id: string, name: string, extra: Record<string, unknown> = {}): AppConfig["providers"][number] {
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
    ...extra,
  };
}

const fixtureConfig: AppConfig = {
  schemaVersion: 29,
  refreshIntervalSeconds: 300,
  displayMode: "remaining",
  lowQuotaWarningThreshold: 20,
  language: "system",
  providers: [
    remoteProvider("fixture-a", "Fixture A"),
    remoteProvider("fixture-b", "Fixture B"),
    remoteProvider("fixture-c", "Fixture C"),
    remoteProvider("fixture-d", "Fixture D"),
  ],
};

const pending = loadFixture(pendingFixture);
const cFirst = loadFixture(cFirstFixture);
const failedStale = loadFixture(failedStaleFixture);
const generationChange = loadFixture(generationChangeFixture);

const FIXTURE_ORDER = ["fixture-a", "fixture-b", "fixture-c", "fixture-d"];

/** Lets the debounced auto-height measurement (and any pending microtask) run. */
function settle() {
  return act(async () => {
    await new Promise((resolve) => window.setTimeout(resolve, 140));
  });
}

/** Drains pending microtasks only: no timer, no refresh round can run. */
function flushMicrotasks() {
  return act(async () => {
    for (let index = 0; index < 10; index += 1) {
      await Promise.resolve();
    }
  });
}

function providerOrder(container: HTMLElement): string[] {
  return Array.from(container.querySelectorAll('[data-testid^="tray-popup-provider-"]')).map(
    (element) => element.getAttribute("data-testid")?.replace("tray-popup-provider-", "") ?? "",
  );
}

function card(providerId: string): HTMLElement {
  return screen.getByTestId(`tray-popup-provider-${providerId}`);
}

beforeEach(() => {
  vi.clearAllMocks();
  mocks.listeners.snapshotUpdated = undefined;
  mocks.listeners.trayShown = undefined;
  mocks.listeners.appUpdateStatus = undefined;
  mocks.listeners.configSaved = undefined;
  mocks.state.presentationId = 0;
  for (const key of Object.keys(mocks.progressRenders)) {
    delete mocks.progressRenders[key];
  }
});

function renderWithEnglish(ui: ReactElement) {
  return render(ui, {
    wrapper: ({ children }) => (
      <I18nProvider language="en">{children}</I18nProvider>
    )
  });
}

/** Renders the popup on a fresh shared store backed by fake IPC. */
async function renderTray(harness: RefreshHarness): Promise<RenderResult> {
  let result!: RenderResult;
  // Mount effects (config, update status, the view handshake) settle inside
  // the act scope so later assertions see the committed popup.
  await act(async () => {
    result = renderWithEnglish(<TrayPopup refreshStore={harness.store} />);
  });
  return result;
}

test("tray_popup_draws_the_cached_view_and_requests_a_refresh_when_shown", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  // The cached view comes from the authoritative read, before any presentation.
  expect(await screen.findByText("Kimi Daily")).toBeInTheDocument();
  expect(mocks.getCachedSnapshot).not.toHaveBeenCalled();
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  expect(mocks.requestRefresh).not.toHaveBeenCalled();
  expect(harness.request).not.toHaveBeenCalled();
  expect(screen.getByTestId("tray-popup")).toBeInTheDocument();
  expect(screen.getByText(/Last refreshed at/)).toBeInTheDocument();
  expect(screen.getByText("28% remaining")).toBeInTheDocument();
  expect(screen.getByText("Codex Mock")).toBeInTheDocument();
  expect(screen.getByText("Extra window")).toBeInTheDocument();
  expect(screen.getByText("Kimi")).toBeInTheDocument();
  expect(screen.queryByText("v1.0.0")).not.toBeInTheDocument();
  expect(screen.queryByText(/abc1234/)).not.toBeInTheDocument();
  expect(screen.queryByLabelText("Provider status")).not.toBeInTheDocument();
  expect(mocks.getAppVersion).not.toHaveBeenCalled();

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  const readsBefore = harness.read.mock.calls.length;
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });

  // One presentation = one authoritative read + one ticket; the ticket only
  // registers, so the cached values stay on screen.
  await waitFor(() => expect(harness.request).toHaveBeenCalledTimes(1));
  expect(harness.request).toHaveBeenCalledWith({ scope: "all" });
  expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1);
  expect(screen.getByText("28% remaining")).toBeInTheDocument();

  await act(async () => {
    mocks.listeners.trayShown?.(2);
  });
  await waitFor(() => expect(harness.request).toHaveBeenCalledTimes(2));

  await act(async () => {
    mocks.listeners.trayShown?.(2);
  });
  await settle();
  expect(harness.request).toHaveBeenCalledTimes(2);
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  expect(mocks.getCachedSnapshot).not.toHaveBeenCalled();
});

test("tray_popup_copies_one_provider_or_all_providers_to_the_clipboard", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });
  await waitFor(() => expect(screen.getByText("Kimi Daily")).toBeInTheDocument());

  const providerButton = screen.getByTestId("tray-popup-copy-remote-kimi");
  expect(providerButton).toHaveAttribute("data-html2canvas-ignore");
  expect(providerButton.querySelector("svg")).toHaveAttribute("aria-hidden", "true");
  expect(screen.getByTestId("tray-popup-copy-all").nextElementSibling).toHaveClass(
    "tray-popup__title-status",
  );
  expect(screen.getByTestId("tray-popup-copy-mock-codex").nextElementSibling).toHaveClass(
    "status--warning",
  );
  fireEvent.click(providerButton);

  await waitFor(() => expect(mocks.captureTrayImageToClipboard).toHaveBeenCalledTimes(1));
  const singleCapture = mocks.captureTrayImageToClipboard.mock.calls[0][0];
  expect(singleCapture.appVersion).toBe("1.0.0(abc1234)");
  expect(singleCapture.capturedAt).toEqual(expect.any(Date));
  expect(singleCapture.capturedAtLabel).toEqual(expect.any(Function));
  expect(singleCapture.language).toBe("en");
  // The target is an off-screen stage holding a clone of the card, so the
  // card shadow fits inside the capture bounds.
  expect(singleCapture.target.className).toContain("tray-capture-stage");
  expect(
    singleCapture.target.querySelector('[data-testid="tray-popup-provider-remote-kimi"]')
  ).not.toBeNull();
  expect(await screen.findByRole("status")).toHaveTextContent("Image copied to clipboard.");
  expect(mocks.getAppVersion).toHaveBeenCalledTimes(1);
  // The stage is disposed once the capture settles.
  await waitFor(() => expect(singleCapture.target.parentNode).toBeNull());

  fireEvent.click(screen.getByTestId("tray-popup-copy-all"));

  await waitFor(() => expect(mocks.captureTrayImageToClipboard).toHaveBeenCalledTimes(2));
  const allCapture = mocks.captureTrayImageToClipboard.mock.calls[1][0];
  expect(allCapture.target.className).toContain("tray-capture-stage");
  expect(allCapture.target.querySelector(".tray-popup__provider-groups")).not.toBeNull();
  expect(
    allCapture.target.querySelector('[data-testid="tray-popup-provider-remote-kimi"]')
  ).not.toBeNull();
  expect(
    allCapture.target.querySelector('[data-testid="tray-popup-provider-mock-codex"]')
  ).not.toBeNull();
  await waitFor(() => expect(allCapture.target.parentNode).toBeNull());
});

test("tray_popup_excludes_providers_opted_out_of_screenshots", async () => {
  const excludedConfig: AppConfig = {
    schemaVersion: 17,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "system",
    remoteProviderRegistry: {
      registryUrl: null,
      providerProxyUrl: null,
      autoUpdate: true,
    },
    providers: [
      {
        id: "remote-kimi",
        name: "Kimi",
        enabled: true,
        kind: "remote",
        manifestUrl: "https://example.test/kimi/provider.json",
        sourceUrl: "https://example.test/kimi/provider.cjs",
        runtime: "node",
        autoUpdate: false,
        updateIntervalSeconds: 3600,
        timeoutSeconds: 30,
        showInScreenshot: false,
      },
    ],
  };
  mocks.getConfig
    .mockResolvedValueOnce(excludedConfig)
    .mockResolvedValueOnce(excludedConfig);

  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });

  await waitFor(() => expect(mocks.getConfig).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(screen.getByText("Kimi Daily")).toBeInTheDocument());

  // Still visible in the tray, but its own capture button is gone and the
  // copy-all image no longer contains its quota details.
  expect(screen.getByTestId("tray-popup-provider-remote-kimi")).toBeInTheDocument();
  expect(screen.queryByTestId("tray-popup-copy-remote-kimi")).not.toBeInTheDocument();
  const copyAll = screen.getByTestId("tray-popup-copy-all");
  expect(copyAll).toBeEnabled();

  fireEvent.click(copyAll);

  await waitFor(() => expect(mocks.captureTrayImageToClipboard).toHaveBeenCalledTimes(1));
  const allCapture = mocks.captureTrayImageToClipboard.mock.calls[0][0];
  expect(
    allCapture.target.querySelector('[data-testid="tray-popup-provider-mock-codex"]')
  ).not.toBeNull();
  expect(
    allCapture.target.querySelector('[data-testid="tray-popup-provider-remote-kimi"]')
  ).toBeNull();
});

test("tray_popup_reports_clipboard_capture_failures", async () => {
  mocks.captureTrayImageToClipboard.mockRejectedValueOnce(new Error("clipboard busy"));
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });
  await waitFor(() => expect(screen.getByText("Kimi Daily")).toBeInTheDocument());
  fireEvent.click(screen.getByTestId("tray-popup-copy-remote-kimi"));

  expect(await screen.findByRole("status")).toHaveTextContent(
    "Could not copy the image. Please try again.",
  );
  expect(screen.getByTestId("tray-popup-copy-remote-kimi")).toBeEnabled();
});

test("tray_popup_hides_providers_disabled_for_tray_display", async () => {
  const hiddenConfig: AppConfig = {
    schemaVersion: 17,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "system",
    remoteProviderRegistry: {
      registryUrl: null,
      providerProxyUrl: null,
      autoUpdate: true,
    },
    providers: [
      {
        id: "remote-kimi",
        name: "Kimi",
        enabled: true,
        kind: "remote",
        manifestUrl: "https://example.test/kimi/provider.json",
        sourceUrl: "https://example.test/kimi/provider.cjs",
        runtime: "node",
        autoUpdate: false,
        updateIntervalSeconds: 3600,
        timeoutSeconds: 30,
        showInTray: false,
      },
    ],
  };
  mocks.getConfig.mockResolvedValueOnce(hiddenConfig).mockResolvedValueOnce(hiddenConfig);

  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });

  await waitFor(() => expect(screen.getByText("Codex Mock")).toBeInTheDocument());
  expect(screen.queryByText("Kimi")).not.toBeInTheDocument();
  expect(screen.queryByText("Kimi Daily")).not.toBeInTheDocument();
});

test("tray_popup_reloads_tray_visibility_when_presented", async () => {
  const enabledConfig: AppConfig = {
    schemaVersion: 17,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "system",
    remoteProviderRegistry: {
      registryUrl: null,
      providerProxyUrl: null,
      autoUpdate: true,
    },
    providers: [
      {
        id: "remote-kimi",
        name: "Kimi",
        enabled: true,
        kind: "remote",
        manifestUrl: "https://example.test/kimi/provider.json",
        sourceUrl: "https://example.test/kimi/provider.cjs",
        runtime: "node",
        autoUpdate: false,
        updateIntervalSeconds: 3600,
        timeoutSeconds: 30,
        showInTray: true,
      },
    ],
  };
  const hiddenConfig: AppConfig = {
    ...enabledConfig,
    providers: enabledConfig.providers.map((provider) => ({ ...provider, showInTray: false })),
  };
  mocks.getConfig.mockResolvedValueOnce(enabledConfig).mockResolvedValueOnce(hiddenConfig);

  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.getConfig).toHaveBeenCalledTimes(1));
  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });

  await waitFor(() => expect(mocks.getConfig).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(screen.queryByText("Kimi Daily")).not.toBeInTheDocument());
  expect(screen.queryByText("Kimi")).not.toBeInTheDocument();
  expect(screen.getByText("Codex Mock")).toBeInTheDocument();
});

test("tray_popup_shows_the_global_refresh_indicator_from_the_active_round", async () => {
  const idle = viewOf(mocks.snapshot);
  const round = {
    refreshId: 1,
    scope: "all" as const,
    total: 1,
    terminal: 0,
    accepted: 0,
    failed: 0,
    superseded: 0,
    canceled: 0,
    startedAt: "2026-06-08T10:01:00+08:00",
  };
  const active: RefreshView = {
    ...idle,
    revision: idle.revision + 1,
    instances: idle.instances.map((instance) => ({ ...instance, phase: "running" as const })),
    rounds: [round],
  };
  const harness = createRefreshHarness(idle);
  await renderTray(harness);

  await screen.findByText("Kimi Daily");
  const openButton = screen.getByTestId("tray-popup-open-main");
  const refreshButton = screen.getByTestId("tray-popup-refresh");
  const closeButton = screen.getByTestId("tray-popup-close");

  expect(openButton).toHaveClass("tray-popup__action-button");
  expect(refreshButton).toHaveClass("tray-popup__action-button");
  expect(closeButton).toHaveClass("tray-popup__action-button");
  expect(openButton).toHaveAttribute("title", "Open main window");
  expect(refreshButton).toHaveAttribute("title", "Refresh");
  expect(refreshButton).toHaveAttribute("aria-label", "Refresh");
  expect(refreshButton).toHaveTextContent("Refresh");
  expect(closeButton).toHaveAttribute("title", "Close");
  expect(closeButton).toHaveAttribute("aria-label", "Close");
  expect(screen.getByTestId("tray-popup")).toHaveAttribute("aria-busy", "false");

  // The backend answers the ticket with the round it just started.
  harness.server.view = active;
  fireEvent.click(refreshButton);

  await waitFor(() => expect(harness.request).toHaveBeenCalledWith({ scope: "all" }));
  await waitFor(() => expect(refreshButton).toHaveTextContent("..."));
  expect(refreshButton).toHaveClass("tray-popup__action-button");
  expect(refreshButton).toHaveAttribute("aria-label", "Refresh");
  expect(screen.getByTestId("tray-popup")).toHaveAttribute("aria-busy", "true");
  // The cached values stay on screen while the round runs.
  expect(screen.getByText("28% remaining")).toBeInTheDocument();

  // Round finished: the indicator ends, the button reads "Refresh" again and
  // the Provider keeps its (re-)accepted values.
  await harness.emit({
    ...active,
    revision: active.revision + 1,
    instances: active.instances.map((instance) => ({ ...instance, phase: "idle" as const, outcome: "accepted" as const })),
    rounds: [{ ...round, terminal: 1, accepted: 1, finishedAt: "2026-06-08T10:01:03+08:00" }],
  });
  await waitFor(() => expect(refreshButton).toHaveTextContent("Refresh"));
  expect(refreshButton).toBeEnabled();
  expect(screen.getByTestId("tray-popup")).toHaveAttribute("aria-busy", "false");
});

test("tray_popup_shows_cached_data_while_the_refresh_ticket_is_still_pending", async () => {
  const cachedSnapshot: AppSnapshot = {
    schemaVersion: 1,
    refreshedAt: "2026-06-08T10:05:00+08:00",
    providers: [
      {
        id: "cached-popup",
        name: "Cached Popup",
        status: "ok",
        source: "mock",
        updatedAt: "2026-06-08T10:05:00+08:00",
        error: null,
        diagnostics: null,
        metadata: null,
        windows: [
          {
            id: "cached-window",
            label: "Cached Window",
            used: 10,
            limit: 100,
            unit: "percent",
            usedPercent: 10,
            remainingPercent: 90,
            resetAt: null,
            resetText: "cached reset",
            confidence: "estimated",
          },
        ],
      },
    ],
  };
  const cached = viewOf(cachedSnapshot);
  const harness = createRefreshHarness(cached);
  let resolveTicket: ((view: RefreshView | null) => void) | undefined;
  harness.request.mockImplementationOnce(
    () =>
      new Promise<RefreshView | null>((resolve) => {
        resolveTicket = resolve;
      }),
  );
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });

  // The ticket is still pending: the cached values are already on screen and
  // the show was never delayed by the request.
  await waitFor(() => expect(harness.request).toHaveBeenCalledTimes(1));
  expect(screen.getByText("Cached Popup")).toBeInTheDocument();
  expect(screen.getByText("Cached Window")).toBeInTheDocument();
  expect(screen.getByText("90% remaining")).toBeInTheDocument();
  expect(screen.getByText("cached reset")).toBeInTheDocument();

  await act(async () => {
    resolveTicket?.(cached);
  });
  expect(screen.getByText("Cached Window")).toBeInTheDocument();
});

test("tray_popup_does_not_show_no_providers_before_first_snapshot", async () => {
  const harness = createRefreshHarness(null);
  await renderTray(harness);

  expect(await screen.findByText("Waiting for data")).toBeInTheDocument();
  expect(screen.queryByText("No providers configured.")).not.toBeInTheDocument();
  expect(harness.request).not.toHaveBeenCalled();
});

test("tray_popup_legacy_snapshot_refreshed_only_revalidates_the_shared_view", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await screen.findByText("Kimi Daily");
  await waitFor(() => expect(mocks.listeners.snapshotUpdated).toBeDefined());
  const readsBefore = harness.read.mock.calls.length;

  await act(async () => {
    mocks.listeners.snapshotUpdated?.({
      schemaVersion: 1,
      refreshedAt: "2026-06-08T10:05:00+08:00",
      providers: [
        {
          id: "native-popup",
          name: "Native Popup",
          status: "ok",
          source: "mock",
          updatedAt: "2026-06-08T10:05:00+08:00",
          error: null,
          diagnostics: null,
          metadata: null,
          windows: [
            {
              id: "native-window",
              label: "Native Window",
              used: 20,
              limit: 100,
              unit: "percent",
              usedPercent: 20,
              remainingPercent: 80,
              resetAt: null,
              resetText: "native reset",
              confidence: "estimated",
            },
          ],
        },
      ],
    });
  });

  // Exactly one authoritative read, no ticket, and never the legacy payload.
  await waitFor(() => expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1));
  expect(harness.request).not.toHaveBeenCalled();
  expect(screen.queryByText("Native Popup")).not.toBeInTheDocument();
  expect(screen.getByText("Codex Mock")).toBeInTheDocument();
});

test("tray_popup_uses_window_focus_to_revalidate_a_missed_presentation", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  const readsBefore = harness.read.mock.calls.length;
  // The webview was not ready for this presentation's `tray-popup-shown`
  // event: focus is the fallback and runs the whole presentation, i.e. one
  // authoritative read plus exactly one refresh ticket.
  mocks.state.presentationId = 1;
  fireEvent.focus(window);

  await waitFor(() => expect(harness.request).toHaveBeenCalledTimes(1));
  expect(harness.request).toHaveBeenCalledWith({ scope: "all" });
  await waitFor(() => expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1));

  // The same id on focus again neither reads nor requests again.
  fireEvent.focus(window);
  await settle();
  expect(harness.request).toHaveBeenCalledTimes(1);
  expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1);

  // The delayed event for that id arrives: nothing more is requested.
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });
  await settle();
  expect(harness.request).toHaveBeenCalledTimes(1);
  expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1);

  await act(async () => {
    mocks.listeners.trayShown?.(2);
  });
  await waitFor(() => expect(harness.request).toHaveBeenCalledTimes(2));
});

test("tray_popup_requests_exactly_one_refresh_per_presentation", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());

  // Shown first: a duplicate event and the focus of the same id do nothing.
  await act(async () => {
    mocks.listeners.trayShown?.(7);
  });
  await act(async () => {
    mocks.listeners.trayShown?.(7);
  });
  await waitFor(() => expect(harness.request).toHaveBeenCalledTimes(1));
  await settle();
  expect(harness.request.mock.calls.map((call) => call[0])).toEqual([{ scope: "all" }]);
  const readsAfterShown = harness.read.mock.calls.length;
  mocks.state.presentationId = 7;
  fireEvent.focus(window);
  await settle();
  expect(harness.request).toHaveBeenCalledTimes(1);
  expect(harness.read).toHaveBeenCalledTimes(readsAfterShown);

  // Focus first (the event was missed): the later event for the same id does
  // nothing, so the count stays one per id regardless of the order.
  mocks.state.presentationId = 8;
  fireEvent.focus(window);
  await waitFor(() => expect(harness.request).toHaveBeenCalledTimes(2));
  await settle();
  const readsAfterFocus = harness.read.mock.calls.length;
  await act(async () => {
    mocks.listeners.trayShown?.(8);
  });
  await settle();
  expect(harness.request).toHaveBeenCalledTimes(2);
  expect(harness.read).toHaveBeenCalledTimes(readsAfterFocus);

  // The next presentation requests again.
  await act(async () => {
    mocks.listeners.trayShown?.(9);
  });
  await waitFor(() => expect(harness.request).toHaveBeenCalledTimes(3));
});

test("tray_popup_rapid_presentations_never_block_and_stay_bounded", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  // Every ticket stays pending: nothing may wait on it.
  harness.request.mockImplementation(() => new Promise<RefreshView | null>(() => undefined));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  await screen.findByText("Kimi Daily");
  const readsBefore = harness.read.mock.calls.length;

  for (let presentationId = 1; presentationId <= 10; presentationId += 1) {
    await act(async () => {
      mocks.listeners.trayShown?.(presentationId);
    });
  }

  // The popup kept rendering and its actions stayed usable throughout.
  expect(screen.getByText("28% remaining")).toBeInTheDocument();
  expect(screen.getByTestId("tray-popup-copy-all")).toBeEnabled();
  expect(screen.getByTestId("tray-popup-refresh")).toBeEnabled();
  expect(harness.request).toHaveBeenCalledTimes(10);
  expect(harness.request.mock.calls.every((call) => call[0].scope === "all")).toBe(true);
  // One handshake read plus one revalidate per presentation, nothing more.
  expect(harness.read.mock.calls.length).toBeLessThanOrEqual(readsBefore + 10);

  await act(async () => {
    mocks.listeners.trayShown?.(10);
  });
  await settle();
  expect(harness.request).toHaveBeenCalledTimes(10);
  expect(harness.read.mock.calls.length).toBeLessThanOrEqual(readsBefore + 10);
});

test("tray_popup_ignores_a_rejected_refresh_ticket", async () => {
  const debug = vi.spyOn(console, "debug").mockImplementation(() => undefined);
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  harness.request.mockRejectedValueOnce(new Error("Refresh coordinator is shutting down"));
  await renderTray(harness);

  await screen.findByText("Kimi Daily");
  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });

  await waitFor(() => expect(harness.request).toHaveBeenCalledTimes(1));
  await settle();
  expect(debug).toHaveBeenCalledWith(
    "[tray] request_refresh rejected",
    "Refresh coordinator is shutting down",
  );
  expect(screen.getByText("28% remaining")).toBeInTheDocument();
  expect(screen.getByTestId("tray-popup-refresh")).toHaveTextContent("Refresh");
  debug.mockRestore();
});

test("tray_popup_presentation_clears_focus_restored_onto_action_buttons", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  const close = screen.getByTestId("tray-popup-close");
  close.focus();
  expect(document.activeElement).toBe(close);

  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });

  expect(document.activeElement).toBe(document.body);
});

test("tray_popup_keeps_button_focus_within_the_same_presentation", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });

  const refresh = screen.getByTestId("tray-popup-refresh");
  refresh.focus();

  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });

  expect(document.activeElement).toBe(refresh);
});

test("tray_popup_clears_button_focus_when_hidden", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  const close = screen.getByTestId("tray-popup-close");
  close.focus();
  expect(document.activeElement).toBe(close);

  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    get: () => "hidden",
  });
  try {
    fireEvent(document, new Event("visibilitychange"));
  } finally {
    delete (document as Partial<Document> & { visibilityState?: string }).visibilityState;
  }

  expect(document.activeElement).toBe(document.body);
});

test("tray_popup_groups_windows_by_provider_and_reset_stays_secondary", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  expect(await screen.findByText("Codex Mock")).toBeInTheDocument();
  expect(screen.getByText("Daily")).toBeInTheDocument();
  expect(screen.getByText("resets tomorrow")).toBeInTheDocument();
  expect(
    screen.queryByText("Codex Mock - resets tomorrow"),
  ).not.toBeInTheDocument();
});

test("tray_popup_exposes_amount_detail_on_hover", async () => {
  const harness = createRefreshHarness(
    viewOf({
      schemaVersion: 1,
      refreshedAt: "2026-06-08T10:00:00+08:00",
      providers: [
        {
          id: "time-flies",
          name: "Time Flies",
          status: "ok",
          source: "remote",
          updatedAt: "2026-06-08T10:00:00+08:00",
          error: null,
          diagnostics: null,
          metadata: null,
          windows: [
            {
              id: "today",
              label: "Today remaining",
              remaining: 148,
              used: 1292,
              limit: 1440,
              unit: "minutes",
              usedPercent: 89.72,
              remainingPercent: 10.28,
              resetAt: null,
              resetText: "resets tonight",
              confidence: "exact",
            },
          ],
        },
      ],
    }),
  );
  await renderTray(harness);

  expect(await screen.findByTestId("tray-popup-window-time-flies-today")).toHaveAttribute(
    "title",
    "Remaining 148 minutes / 1440 minutes"
  );
  expect(screen.getByText("resets tonight")).toBeInTheDocument();
});

test("tray_popup_shows_full_date_when_hovering_a_weekday_reset", async () => {
  const resetAt = new Date(Date.now() + 2 * 24 * 60 * 60 * 1000).toISOString();
  const resetDate = new Date(resetAt);
  const shortLabel = resetDate.toLocaleString(undefined, {
    weekday: "short",
    hour: "2-digit",
    minute: "2-digit"
  });
  const fullLabel = resetDate.toLocaleString(undefined, {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit"
  });
  const harness = createRefreshHarness(
    viewOf({
      schemaVersion: 1,
      refreshedAt: "2026-06-08T10:00:00+08:00",
      providers: [
        {
          id: "remote-weekly",
          name: "Weekly Provider",
          status: "ok",
          source: "remote",
          updatedAt: "2026-06-08T10:00:00+08:00",
          error: null,
          diagnostics: null,
          metadata: null,
          windows: [
            {
              id: "weekly",
              label: "Weekly",
              used: 20,
              limit: 100,
              unit: "percent",
              usedPercent: 20,
              remainingPercent: 80,
              resetAt,
              resetText: null,
              confidence: "exact",
            },
          ],
        },
      ],
    }),
  );
  await renderTray(harness);

  expect(await screen.findByText(`resets ${shortLabel}`)).toHaveAttribute("title", fullLabel);
});

test("tray_popup_colors_each_window_by_its_own_warning_status", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await screen.findByText("Codex Mock");
  const normalFill = screen.getByRole("progressbar", {
    name: "Codex Mock Daily remaining",
  }).firstElementChild;
  const warningFill = screen.getByRole("progressbar", {
    name: "Codex Mock Extra window remaining",
  }).firstElementChild;

  expect(screen.getByText("Codex Mock Low")).toBeInTheDocument();
  expect(normalFill).toHaveClass("progress-fill--normal");
  expect(warningFill).toHaveClass("progress-fill--warning");
});

test("tray_popup_hides_popup_on_escape_and_close_button", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  fireEvent.keyDown(window, { key: "Escape" });
  fireEvent.click(screen.getByRole("button", { name: "Close" }));

  await waitFor(() => expect(mocks.hideTrayPopup).toHaveBeenCalledTimes(2));
  expect(mocks.hideCurrentWindow).not.toHaveBeenCalled();
});

test("tray_popup_opens_main_window_and_hides_popup", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  fireEvent.click(screen.getByRole("button", { name: "Open main window" }));

  await waitFor(() => expect(mocks.showMainWindow).toHaveBeenCalledTimes(1));
  expect(mocks.hideTrayPopup).toHaveBeenCalledTimes(1);
  expect(mocks.hideCurrentWindow).not.toHaveBeenCalled();
});

test("tray_popup_offers_a_closable_application_update_notice", async () => {
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.appUpdateStatus).toBeDefined());
  await act(async () => {
    mocks.listeners.appUpdateStatus?.({
      animate: true,
      info: {
        configured: true,
        currentVersion: "1.0.0",
        available: true,
        version: "1.1.0",
        notesUrl: null,
        downloaded: false,
        dismissed: false,
      },
    });
  });

  expect(await screen.findByTestId("tray-app-update-notice")).toHaveClass(
    "app-update-notice--enter",
  );
  expect(screen.queryByRole("button", { name: "Dismiss update notice" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Later" }));
  await waitFor(() => expect(mocks.dismissAppUpdateNotice).toHaveBeenCalledTimes(1));
  expect(mocks.hideTrayPopup).not.toHaveBeenCalled();
});

test("tray_popup_reloads_an_available_update_each_time_it_is_presented", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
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
    mocks.listeners.trayShown?.(1);
  });

  expect(await screen.findByTestId("tray-app-update-notice")).toHaveTextContent(
    "QuotaBarWin 1.1.0 is available.",
  );
});

test("tray_popup_follows_main_snapshot_provider_order_for_quota_windows", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  const { container } = await renderTray(harness);

  await waitFor(() => expect(screen.getByText("Codex Mock")).toBeInTheDocument());
  const popupText = container.textContent ?? "";

  expect(popupText.indexOf("Kimi")).toBeGreaterThanOrEqual(0);
  expect(popupText.indexOf("Codex Mock")).toBeGreaterThanOrEqual(0);
  expect(popupText.indexOf("Codex Mock")).toBeLessThan(popupText.indexOf("Kimi"));
});

test("tray_popup_applies_config_saved_order_without_waiting_for_refresh", async () => {
  const initial = viewOf(mocks.snapshot);
  const harness = createRefreshHarness(initial);
  const { container } = await renderTray(harness);

  await waitFor(() => expect(mocks.listeners.configSaved).toBeDefined());
  await waitFor(() => expect(mocks.listeners.trayShown).toBeDefined());
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });
  await waitFor(() =>
    expect(screen.getByTestId("tray-popup-provider-mock-codex")).toBeInTheDocument(),
  );
  const readsBefore = harness.read.mock.calls.length;
  const requestsBefore = harness.request.mock.calls.length;
  // The backend re-projects the saved ordering into the authoritative view.
  const current = harness.server.view as RefreshView;
  const reordered: RefreshView = {
    ...current,
    revision: current.revision + 1,
    snapshot: current.snapshot
      ? { ...current.snapshot, providers: [...current.snapshot.providers].reverse() }
      : null,
  };
  harness.server.view = reordered;
  const updatedConfig: AppConfig = {
    schemaVersion: 29,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "system",
    remoteProviderRegistry: {
      registryUrl: null,
      providerProxyUrl: null,
      autoUpdate: true,
    },
    providers: [],
  };

  await act(async () => {
    mocks.listeners.configSaved?.(updatedConfig);
  });
  await waitFor(() => expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1));

  await waitFor(() => {
    expect(providerOrder(container)).toEqual(["remote-kimi", "mock-codex"]);
  });
  // Applying presentation state must not trigger another Provider run.
  expect(harness.request).toHaveBeenCalledTimes(requestsBefore);
});

test("tray_popup_shows_unhealthy_provider_in_title", async () => {
  const harness = createRefreshHarness(
    viewOf({
      schemaVersion: 1,
      refreshedAt: "2026-06-08T10:00:00+08:00",
      providers: [
        {
          id: "remote-kimi",
          name: "Kimi",
          status: "error",
          source: "remote",
          updatedAt: null,
          error: "Refresh failed",
          diagnostics: null,
          metadata: null,
          windows: [],
        },
        {
          id: "mock-codex",
          name: "Codex Mock",
          status: "ok",
          source: "mock",
          updatedAt: "2026-06-08T10:00:00+08:00",
          error: null,
          diagnostics: null,
          metadata: null,
          windows: [
            {
              id: "daily",
              label: "Daily",
              used: 72,
              limit: 100,
              unit: "percent",
              usedPercent: 72,
              remainingPercent: 28,
              resetAt: null,
              resetText: "resets tomorrow",
              confidence: "estimated",
            },
          ],
        },
      ],
    }),
  );
  await renderTray(harness);

  expect(await screen.findByText("Kimi Error")).toBeInTheDocument();
  // Without an accepted row the instance draws a local placeholder with its
  // redacted error reachable from the badge, not a 0% bar.
  const kimiCard = screen.getByTestId("tray-popup-provider-remote-kimi");
  expect(kimiCard).toHaveTextContent("—");
  expect(within(kimiCard).getByTitle("Refresh failed")).toHaveClass("status--error");
  expect(within(kimiCard).queryByRole("progressbar")).toBeNull();
  expect(screen.queryByLabelText("Provider status")).not.toBeInTheDocument();
});

test("tray_popup_starts_native_dragging_from_titlebar", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);
  const titlebar = screen.getByTestId("tray-popup-titlebar");

  fireEvent.mouseDown(titlebar, { button: 2 });
  expect(mocks.startDraggingCurrentWindow).not.toHaveBeenCalled();

  fireEvent.mouseDown(titlebar, { button: 0, clientX: 20, clientY: 20 });
  fireEvent.mouseMove(titlebar, { buttons: 1, clientX: 22, clientY: 22 });
  expect(mocks.startDraggingCurrentWindow).not.toHaveBeenCalled();

  fireEvent.mouseMove(titlebar, { buttons: 1, clientX: 25, clientY: 24 });

  await waitFor(() =>
    expect(mocks.startDraggingCurrentWindow).toHaveBeenCalledTimes(1),
  );
});

test("tray_popup_resets_size_from_titlebar_double_click", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);
  const titlebar = screen.getByTestId("tray-popup-titlebar");

  fireEvent.mouseDown(titlebar, { button: 0, clientX: 20, clientY: 20, detail: 1 });
  fireEvent.mouseUp(titlebar, { button: 0, clientX: 20, clientY: 20, detail: 1 });
  fireEvent.mouseDown(titlebar, { button: 0, clientX: 20, clientY: 20, detail: 2 });
  fireEvent.mouseUp(titlebar, { button: 0, clientX: 20, clientY: 20, detail: 2 });
  fireEvent.doubleClick(titlebar, { button: 0, clientX: 20, clientY: 20, detail: 2 });

  await waitFor(() =>
    expect(mocks.resetTrayPopupSize).toHaveBeenCalledTimes(1),
  );
  expect(mocks.startDraggingCurrentWindow).not.toHaveBeenCalled();
});

/** Replaces layout measurement with deterministic heights for auto-height tests. */
function mockLayoutHeights(heightOf: (element: HTMLElement) => number) {
  const originalGetBoundingClientRect = HTMLElement.prototype.getBoundingClientRect;
  HTMLElement.prototype.getBoundingClientRect = function () {
    const height = heightOf(this);
    return {
      x: 0,
      y: 0,
      width: 0,
      height,
      top: 0,
      right: 0,
      bottom: height,
      left: 0,
      toJSON: () => ({}),
    };
  };
  return () => {
    HTMLElement.prototype.getBoundingClientRect = originalGetBoundingClientRect;
  };
}

test("tray_popup_requests_auto_height_without_manual_size", async () => {
  const scrollHeightDescriptor = Object.getOwnPropertyDescriptor(
    HTMLElement.prototype,
    "scrollHeight",
  );
  // The stretched scroll container reports a large scrollHeight; the natural
  // content wrapper is what must drive the automatic height.
  Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
    configurable: true,
    get() {
      return (this as HTMLElement).classList.contains("tray-popup__content") ? 500 : 0;
    },
  });
  const restoreLayout = mockLayoutHeights((element) => {
    if (element.classList.contains("tray-popup__header")) {
      return 48;
    }
    return element.classList.contains("tray-popup__content-inner") ? 180 : 0;
  });

  try {
    const harness = createRefreshHarness(viewOf(mocks.snapshot));
    await renderTray(harness);

    await waitFor(() =>
      expect(mocks.setTrayPopupAutoHeight).toHaveBeenCalledWith(300),
    );
    await settle();
    expect(mocks.setTrayPopupAutoHeight).toHaveBeenCalledTimes(1);
  } finally {
    if (scrollHeightDescriptor) {
      Object.defineProperty(HTMLElement.prototype, "scrollHeight", scrollHeightDescriptor);
    } else {
      delete (HTMLElement.prototype as { scrollHeight?: number }).scrollHeight;
    }
    restoreLayout();
  }
});

test("tray_popup_uses_natural_content_height_instead_of_the_stretched_scroll_area", async () => {
  const scrollHeightDescriptor = Object.getOwnPropertyDescriptor(
    HTMLElement.prototype,
    "scrollHeight",
  );
  Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
    configurable: true,
    get() {
      return (this as HTMLElement).classList.contains("tray-popup__content") ? 500 : 0;
    },
  });
  let contentHeight = 0;
  const restoreLayout = mockLayoutHeights((element) => {
    if (element.classList.contains("tray-popup__header")) {
      return 48;
    }
    return element.classList.contains("tray-popup__content-inner") ? contentHeight : 0;
  });

  try {
    const harness = createRefreshHarness(null);
    await renderTray(harness);
    await waitFor(() => expect(mocks.setTrayPopupAutoHeight).toHaveBeenCalledWith(300));

    // A single quota window arrives: the natural content (180px + 48px header)
    // stays below the minimum, so the popup shrinks to 300 even though the
    // scroll container reports a stretched 500px.
    contentHeight = 180;
    await harness.emit(viewOf(mocks.snapshot));
    await settle();
    expect(mocks.setTrayPopupAutoHeight).toHaveBeenLastCalledWith(300);
    expect(mocks.setTrayPopupAutoHeight).toHaveBeenCalledTimes(1);
  } finally {
    if (scrollHeightDescriptor) {
      Object.defineProperty(HTMLElement.prototype, "scrollHeight", scrollHeightDescriptor);
    } else {
      delete (HTMLElement.prototype as { scrollHeight?: number }).scrollHeight;
    }
    restoreLayout();
  }
});

test("tray_popup_skips_auto_height_with_manual_size", async () => {
  mocks.getConfig.mockResolvedValueOnce({
    schemaVersion: 17,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "system",
    trayPopupSize: {
      width: 440,
      height: 610,
    },
    remoteProviderRegistry: {
      registryUrl: null,
      providerProxyUrl: null,
      autoUpdate: true,
    },
    providers: [],
  });

  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  await waitFor(() => expect(mocks.getConfig).toHaveBeenCalled());
  await settle();

  expect(mocks.setTrayPopupAutoHeight).not.toHaveBeenCalled();
});

test("tray_popup_starts_native_resizing_from_handle", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  await renderTray(harness);

  fireEvent.mouseDown(screen.getByTestId("tray-popup-resize-handle"), { button: 2 });
  expect(mocks.startResizingCurrentWindow).not.toHaveBeenCalled();

  fireEvent.mouseDown(screen.getByTestId("tray-popup-resize-handle"), { button: 0 });

  await waitFor(() =>
    expect(mocks.startResizingCurrentWindow).toHaveBeenCalledTimes(1),
  );
});

// --- Progressive refresh (RefreshViewV1) --------------------------------------

function progressRenderCounts(): number[] {
  return ["A", "B", "C", "D"].map(
    (suffix) => mocks.progressRenders[`Fixture ${suffix} Weekly remaining`] ?? 0,
  );
}

test("tray_popup_renders_progressive_commits_without_reordering_or_waiting", async () => {
  mocks.getConfig.mockResolvedValueOnce(fixtureConfig);
  const harness = createRefreshHarness(pending);
  const { container } = await renderTray(harness);
  const refreshButton = screen.getByTestId("tray-popup-refresh");
  const metaText = () => screen.getByText(/Last refreshed at/).textContent;

  // 01 (cached, round started): every value is drawn immediately in config
  // order, nothing is hidden, and the global indicator is on.
  expect(await screen.findByText("Fixture A")).toBeInTheDocument();
  expect(providerOrder(container)).toEqual(FIXTURE_ORDER);
  expect(within(card("fixture-a")).getByText("20% remaining")).toBeInTheDocument();
  expect(within(card("fixture-b")).getByText("30% remaining")).toBeInTheDocument();
  expect(within(card("fixture-c")).getByText("40% remaining")).toBeInTheDocument();
  expect(within(card("fixture-d")).getByText("50% remaining")).toBeInTheDocument();
  expect(refreshButton).toHaveTextContent("...");
  expect(screen.getByTestId("tray-popup")).toHaveAttribute("data-refresh-active", "true");
  expect(screen.getAllByText("Refreshing")).toHaveLength(4);
  expect(screen.queryByText("0%")).not.toBeInTheDocument();
  const refreshedBefore = metaText();
  expect(refreshedBefore).toBeTruthy();

  // 02: C and D committed while A and B still run. Only C/D change; the
  // order, A/B values and the global indicator do not.
  await harness.emit(cFirst);
  expect(within(card("fixture-c")).getByText("45% remaining")).toBeInTheDocument();
  expect(within(card("fixture-d")).getByText("55% remaining")).toBeInTheDocument();
  expect(within(card("fixture-a")).getByText("20% remaining")).toBeInTheDocument();
  expect(within(card("fixture-b")).getByText("30% remaining")).toBeInTheDocument();
  expect(providerOrder(container)).toEqual(FIXTURE_ORDER);
  expect(refreshButton).toHaveTextContent("...");
  expect(screen.getAllByText("Refreshing")).toHaveLength(2);
  expect(card("fixture-a")).toHaveAttribute("data-refresh-phase", "running");
  expect(card("fixture-c")).toHaveAttribute("data-refresh-phase", "idle");
  // The round is not finished: the "last refreshed" time does not move yet.
  expect(metaText()).toBe(refreshedBefore);

  // 03: A accepted, B failed with cache. B keeps its values with the stale
  // style and the redacted error reachable, the round ends, the indicator
  // stops and `refreshedAt` moves.
  const finished: RefreshView = {
    ...failedStale,
    snapshot: { ...failedStale.snapshot!, refreshedAt: "2026-11-30T10:05:04.000Z" },
  };
  await harness.emit(finished);
  expect(within(card("fixture-a")).getByText("25% remaining")).toBeInTheDocument();
  expect(within(card("fixture-b")).getByText("30% remaining")).toBeInTheDocument();
  expect(within(card("fixture-c")).getByText("45% remaining")).toBeInTheDocument();
  expect(within(card("fixture-d")).getByText("55% remaining")).toBeInTheDocument();
  expect(providerOrder(container)).toEqual(FIXTURE_ORDER);
  const staleBadge = within(card("fixture-b")).getByText("Stale");
  expect(staleBadge).toHaveClass("status--stale");
  expect(staleBadge).toHaveAttribute(
    "title",
    "Showing cached data · Remote provider timed out after 30 seconds",
  );
  expect(screen.getByText("Fixture B Stale")).toHaveClass("tray-popup__title-status");
  expect(refreshButton).toHaveTextContent("Refresh");
  expect(refreshButton).toBeEnabled();
  expect(screen.getByTestId("tray-popup")).not.toHaveAttribute("data-refresh-active");
  expect(screen.queryByText("Refreshing")).not.toBeInTheDocument();
  expect(metaText()).not.toBe(refreshedBefore);

  // No legacy whole-refresh path was involved anywhere above.
  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  expect(mocks.getCachedSnapshot).not.toHaveBeenCalled();
  expect(harness.request).not.toHaveBeenCalled();
});

test("tray_popup_capture_uses_the_current_values_without_awaiting_a_refresh", async () => {
  mocks.getConfig.mockResolvedValueOnce(fixtureConfig);
  // 02 is on screen: C and D are fresh, A and B are still mid-round.
  const harness = createRefreshHarness(cFirst);
  await renderTray(harness);
  await screen.findByText("Fixture A");
  const readsBefore = harness.read.mock.calls.length;

  fireEvent.click(screen.getByTestId("tray-popup-copy-fixture-c"));
  // Only the microtasks of the click handler run: no timer, no refresh.
  await flushMicrotasks();
  expect(mocks.captureTrayImageToClipboard).toHaveBeenCalledTimes(1);
  const singleTarget = mocks.captureTrayImageToClipboard.mock.calls[0][0].target as HTMLElement;
  expect(singleTarget.textContent).toContain("45% remaining");
  expect(harness.request).not.toHaveBeenCalled();
  expect(harness.read).toHaveBeenCalledTimes(readsBefore);
  await waitFor(() => expect(screen.getByTestId("tray-popup-copy-fixture-c")).toBeEnabled());

  fireEvent.click(screen.getByTestId("tray-popup-copy-all"));
  await flushMicrotasks();
  expect(mocks.captureTrayImageToClipboard).toHaveBeenCalledTimes(2);
  const allTarget = mocks.captureTrayImageToClipboard.mock.calls[1][0].target as HTMLElement;
  expect(allTarget.querySelectorAll(".tray-popup__provider-group")).toHaveLength(4);
  // The stage is disposed once the clipboard step settles, so the clones are
  // read by content: C fresh (45%), B still the cached value (30%).
  const clonedCard = (providerId: string) =>
    allTarget.querySelector(`[data-testid="tray-popup-provider-${providerId}"]`)?.textContent ?? "";
  expect(clonedCard("fixture-c")).toContain("45% remaining");
  expect(clonedCard("fixture-b")).toContain("30% remaining");

  expect(mocks.refreshSnapshot).not.toHaveBeenCalled();
  expect(mocks.getCachedSnapshot).not.toHaveBeenCalled();
  expect(harness.request).not.toHaveBeenCalled();
  expect(harness.read).toHaveBeenCalledTimes(readsBefore);
});

test("tray_popup_draws_a_placeholder_for_a_first_fetch_instead_of_zero_percent", async () => {
  mocks.getConfig.mockResolvedValueOnce(fixtureConfig);
  const round = {
    refreshId: 9,
    scope: "all" as const,
    total: 2,
    terminal: 0,
    accepted: 0,
    failed: 0,
    superseded: 0,
    canceled: 0,
    startedAt: "2026-11-30T12:00:00.000Z",
  };
  const firstFetch: RefreshView = {
    schemaVersion: 1,
    sessionId: "test-session-0001",
    contextId: "testctx000000001",
    revision: 1,
    configPresentationRevision: 1,
    snapshot: null,
    instances: [
      { instanceId: "fixture-a", generation: 1, phase: "queued", stale: false, rowIds: [] },
      { instanceId: "fixture-b", generation: 1, phase: "running", flightId: 21, stale: false, rowIds: [] },
    ],
    rounds: [round],
  };
  const harness = createRefreshHarness(firstFetch);
  const { container } = await renderTray(harness);

  // No cache + running: a local "—" per instance, never 0% or a full bar.
  expect(await screen.findByTestId("tray-popup-provider-fixture-a")).toHaveTextContent("—");
  expect(card("fixture-b")).toHaveTextContent("—");
  expect(card("fixture-a")).toHaveTextContent("Queued");
  expect(card("fixture-b")).toHaveTextContent("Refreshing");
  expect(screen.queryByText(/^0%/)).not.toBeInTheDocument();
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
  expect(screen.getByText("Waiting for data")).toBeInTheDocument();
  expect(screen.getByTestId("tray-popup-refresh")).toHaveTextContent("...");
  // Nothing to capture yet.
  expect(screen.getByTestId("tray-popup-copy-all")).toBeDisabled();
  expect(screen.queryByTestId("tray-popup-copy-fixture-a")).not.toBeInTheDocument();

  // B's group is accepted: only B gets numbers, A stays a placeholder.
  const bRow = cFirst.snapshot!.providers[1];
  await harness.emit({
    ...firstFetch,
    revision: 2,
    snapshot: { schemaVersion: 1, refreshedAt: "2026-11-30T12:00:02.000Z", providers: [bRow] },
    instances: [
      firstFetch.instances[0],
      { instanceId: "fixture-b", generation: 1, phase: "idle", flightId: 21, outcome: "accepted", stale: false, rowIds: ["fixture-b"] },
    ],
    rounds: [{ ...round, terminal: 1, accepted: 1 }],
  });
  expect(within(card("fixture-b")).getByText("30% remaining")).toBeInTheDocument();
  expect(card("fixture-a")).toHaveTextContent("—");
  expect(providerOrder(container)).toEqual(["fixture-a", "fixture-b"]);
  expect(screen.queryByText(/^0%/)).not.toBeInTheDocument();
});

test("tray_popup_shows_an_error_instead_of_permanent_loading_when_a_first_fetch_fails", async () => {
  mocks.getConfig.mockResolvedValueOnce(fixtureConfig);
  const round = {
    refreshId: 9,
    scope: "all" as const,
    total: 1,
    terminal: 1,
    accepted: 0,
    failed: 1,
    superseded: 0,
    canceled: 0,
    startedAt: "2026-11-30T12:00:00.000Z",
    finishedAt: "2026-11-30T12:00:05.000Z",
  };
  const failedFirstFetch: RefreshView = {
    schemaVersion: 1,
    sessionId: "test-session-0001",
    contextId: "testctx000000001",
    revision: 3,
    configPresentationRevision: 1,
    snapshot: null,
    instances: [
      { instanceId: "fixture-a", generation: 1, phase: "idle", flightId: 31, lastAttemptAt: "2026-11-30T12:00:05.000Z", outcome: "failed", stale: false, rowIds: [] },
    ],
    rounds: [round],
  };
  const harness = createRefreshHarness(failedFirstFetch);
  await renderTray(harness);

  // No cache + failed: error/unknown, no spinner, no 0%, not loading forever.
  expect(await screen.findByTestId("tray-popup-provider-fixture-a")).toHaveTextContent("—");
  expect(within(card("fixture-a")).getByText("Error")).toHaveClass("status--error");
  expect(within(card("fixture-a")).queryByText("Refreshing")).not.toBeInTheDocument();
  expect(within(card("fixture-a")).queryByText("Queued")).not.toBeInTheDocument();
  expect(screen.getByTestId("tray-popup-refresh")).toHaveTextContent("Refresh");
  expect(screen.getByTestId("tray-popup")).toHaveAttribute("aria-busy", "false");
  expect(screen.getByText("Fixture A Error")).toHaveClass("tray-popup__title-status");
  expect(screen.queryByText(/^0%/)).not.toBeInTheDocument();
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
});

test("tray_popup_only_renders_the_cards_whose_provider_committed", async () => {
  mocks.getConfig.mockResolvedValueOnce(fixtureConfig);
  const harness = createRefreshHarness(pending);
  await renderTray(harness);

  expect(await screen.findByText("Fixture A")).toBeInTheDocument();
  await settle();
  const baseline = progressRenderCounts();
  expect(baseline.every((count) => count >= 1)).toBe(true);

  // 01 -> 02: only C and D committed, so only their cards re-render.
  await harness.emit(cFirst);
  await settle();
  const afterCFirst = progressRenderCounts();
  expect(afterCFirst[2]).toBe(baseline[2] + 1);
  expect(afterCFirst[3]).toBe(baseline[3] + 1);
  expect(afterCFirst[0]).toBe(baseline[0]);
  expect(afterCFirst[1]).toBe(baseline[1]);

  // 02 -> 03: only A and B changed; C and D stay untouched.
  await harness.emit(failedStale);
  await settle();
  const afterFailedStale = progressRenderCounts();
  expect(afterFailedStale[0]).toBe(afterCFirst[0] + 1);
  expect(afterFailedStale[1]).toBe(afterCFirst[1] + 1);
  expect(afterFailedStale[2]).toBe(afterCFirst[2]);
  expect(afterFailedStale[3]).toBe(afterCFirst[3]);
});

test("tray_popup_resizes_only_when_the_measured_content_height_changes", async () => {
  mocks.getConfig.mockResolvedValueOnce(fixtureConfig);
  const restoreLayout = mockLayoutHeights((element) => {
    if (element.classList.contains("tray-popup__header")) {
      return 48;
    }
    // Four quota bars are tall enough to exceed the minimum height.
    return element.classList.contains("tray-popup__content-inner")
      ? element.querySelectorAll('[role="progressbar"]').length * 100
      : 0;
  });

  try {
    const harness = createRefreshHarness(pending);
    await renderTray(harness);

    await waitFor(() => expect(mocks.setTrayPopupAutoHeight).toHaveBeenCalledWith(448));
    expect(mocks.setTrayPopupAutoHeight).toHaveBeenCalledTimes(1);

    // Pure value changes (01 -> 02 -> 03): same cards, same text lengths.
    await harness.emit(cFirst);
    await settle();
    await harness.emit(failedStale);
    await settle();
    expect(mocks.setTrayPopupAutoHeight).toHaveBeenCalledTimes(1);

    // 05: A's rows are dropped for the new generation, so its card collapses
    // to a placeholder and the content really shrinks: exactly one resize.
    await harness.emit(generationChange);
    await waitFor(() =>
      expect(mocks.setTrayPopupAutoHeight).toHaveBeenLastCalledWith(348),
    );
    await settle();
    expect(mocks.setTrayPopupAutoHeight).toHaveBeenCalledTimes(2);

    // A's new generation is accepted: the card grows back, one more resize.
    const newA = cFirst.snapshot!.providers[0];
    await harness.emit({
      ...generationChange,
      revision: 8,
      snapshot: { ...generationChange.snapshot!, providers: [newA, ...generationChange.snapshot!.providers] },
      instances: generationChange.instances.map((instance) =>
        instance.instanceId === "fixture-a"
          ? { ...instance, phase: "idle", outcome: "accepted", rowIds: ["fixture-a"] }
          : instance,
      ),
      rounds: generationChange.rounds.map((refreshRound) => ({ ...refreshRound, terminal: 1, accepted: 1 })),
    });
    await waitFor(() =>
      expect(mocks.setTrayPopupAutoHeight).toHaveBeenLastCalledWith(448),
    );
    await settle();
    expect(mocks.setTrayPopupAutoHeight).toHaveBeenCalledTimes(3);
  } finally {
    restoreLayout();
  }
});

test("tray_popup_releases_the_refresh_view_listener_on_unmount", async () => {
  const harness = createRefreshHarness(viewOf(mocks.snapshot));
  const { unmount } = await renderTray(harness);

  await waitFor(() => expect(harness.listeners).toHaveLength(1));
  expect(harness.listen).toHaveBeenCalledTimes(1);

  // Presentations, focus and legacy signals never register a second listener.
  await act(async () => {
    mocks.listeners.trayShown?.(1);
  });
  mocks.state.presentationId = 2;
  fireEvent.focus(window);
  await act(async () => {
    mocks.listeners.snapshotUpdated?.(mocks.snapshot);
  });
  await settle();
  expect(harness.listen).toHaveBeenCalledTimes(1);
  expect(harness.listeners).toHaveLength(1);

  unmount();
  expect(harness.listeners).toHaveLength(0);
});
