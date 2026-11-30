import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Header } from "./components/Header";
import { GlobalStatusStrip } from "./components/GlobalStatusStrip";
import { HistoryPanel } from "./components/HistoryPanel";
import { ProviderCard } from "./components/ProviderCard";
import { SettingsPanel } from "./components/SettingsPanel";
import { TrayPopup } from "./components/TrayPopup";
import { AppUpdateNotice } from "./components/AppUpdateNotice";
import { SecretEncryptionPrompt } from "./components/SecretEncryptionPrompt";
import {
  clearQuotaEventHistory,
  dismissAppUpdateNotice,
  dismissManagedSecretsEncryptionPrompt,
  enableManagedSecretsEncryption,
  getApplicationUpdateNavigationRequest,
  getAppUpdateStatus,
  getAppVersion,
  getIsDevBuild,
  getConfig,
  getConfigStorageInfo,
  getManagedSecretsEncryptionStatus,
  getQuotaEventHistory,
  hideMainWindow,
  listenForRefreshRequests,
  listenForAppUpdateStatus,
  listenForApplicationUpdateRequests,
  listenForMainWindowCloseRequests,
  listenForSingleInstance,
  listenForSnapshotUpdates,
  openConfigFolder,
  openProjectGithub,
  openRemoteProviderGuide,
  resetConfig,
  saveConfig,
  setPortableMode
} from "./lib/api";
import { I18nProvider, useI18n } from "./i18n";
import { applyAppTheme } from "./lib/theme";
import {
  createMutationGuard,
  runConfigMutation,
  type MutationResult,
} from "./lib/configMutation";
import {
  isUsableProvider,
  mergeTestedProviderSnapshot,
  projectOverviewRows,
  projectSnapshotForConfig,
  retainUnchangedProviders,
  testedProviderIsCurrent,
} from "./lib/snapshotProjection";
import { instancePhase, isRefreshActive } from "./lib/refreshView";
import { refreshViewStore, useRefreshView, useRefreshViewState } from "./lib/refreshViewStore";
import type {
  AppConfig,
  AppSnapshot,
  AppTheme,
  ConfigStorageInfo,
  ManagedSecretsEncryptionStatus,
  ProviderSnapshot,
  ProviderSetupTestResult,
  QuotaEvent,
  RefreshInstance,
  RefreshRequestScope
} from "./types";
import type { AppUpdateInfo, AppUpdateStatusEvent } from "./lib/api";

const NO_INSTANCES: readonly RefreshInstance[] = [];
/** How long a rejected refresh request stays visible in the notice banner. */
const REFRESH_ERROR_NOTICE_MS = 6000;

function isTrayView(): boolean {
  return new URLSearchParams(window.location.search).get("view") === "tray";
}

function isSameAvailableAppUpdate(
  previous: AppUpdateInfo | null,
  next: AppUpdateInfo
): boolean {
  return (
    previous?.available === next.available &&
    previous?.version === next.version &&
    previous?.dismissed === next.dismissed
  );
}

function describeError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Overview projection used by the provider setup flow: the "Save and test"
 * result is client-only preview data layered over the backend snapshot, then
 * projected through the committed config.
 */
export function mergeProviderSetupSnapshot(
  snapshot: AppSnapshot | null,
  config: AppConfig,
  testedProvider: ProviderSnapshot | null | undefined
): AppSnapshot | null {
  return projectSnapshotForConfig(mergeTestedProviderSnapshot(snapshot, testedProvider), config);
}

export function App() {
  const [frontendLanguage, setFrontendLanguage] = useState<AppConfig["language"]>("zh-CN");
  const [theme, setTheme] = useState<AppTheme>("system");
  const trayView = isTrayView();

  useEffect(() => {
    const mediaQuery = window.matchMedia?.("(prefers-color-scheme: dark)");
    const syncTheme = () => applyAppTheme(theme);
    syncTheme();

    if (theme !== "system" || !mediaQuery) {
      return;
    }

    mediaQuery.addEventListener("change", syncTheme);
    return () => mediaQuery.removeEventListener("change", syncTheme);
  }, [theme]);

  useEffect(() => {
    if (!trayView) {
      return;
    }

    let isMounted = true;
    void getConfig().then((config) => {
      if (isMounted) {
        setFrontendLanguage(config.language);
        setTheme(config.theme ?? "system");
      }
    });

    return () => {
      isMounted = false;
    };
  }, [trayView]);

  return (
    <I18nProvider language={frontendLanguage}>
      {trayView ? (
        <TrayPopup onThemeChange={setTheme} />
      ) : (
        <MainApp onLanguageChange={setFrontendLanguage} onThemeChange={setTheme} />
      )}
    </I18nProvider>
  );
}

type MainAppProps = {
  onLanguageChange: (language: AppConfig["language"]) => void;
  onThemeChange: (theme: AppTheme) => void;
};

function MainApp({ onLanguageChange, onThemeChange }: MainAppProps) {
  const { t } = useI18n();
  // Single authoritative source (docs/refresh-pipeline.md §8): the shared
  // store owns the `refresh-view-updated` listener and the revision-aware
  // reducer. Nothing below replaces the snapshot directly; legacy commands and
  // events only trigger an authoritative re-read.
  const view = useRefreshView();
  const { status: refreshStatus, lastError: refreshLastError } = useRefreshViewState();
  const snapshot = view?.snapshot ?? null;
  const persistedConfigRef = useRef<AppConfig | null>(null);
  // The committed (non-draft) config drives the overview projection, so a
  // settings draft never reshapes the cached rows behind the settings page.
  const [committedConfig, setCommittedConfig] = useState<AppConfig | null>(null);
  const mutationGuardRef = useRef(createMutationGuard());
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [configReloadRequired, setConfigReloadRequired] = useState(false);
  // Synchronous mirror of `configReloadRequired`: the mutation wrapper must
  // reject blocked mutations before any IPC, which a React state read from a
  // closure cannot guarantee.
  const configReloadRequiredRef = useRef(false);

  function applyConfigReloadRequired(required: boolean) {
    configReloadRequiredRef.current = required;
    setConfigReloadRequired(required);
  }
  const [configStorageInfo, setConfigStorageInfo] = useState<ConfigStorageInfo | null>(null);
  const [appVersion, setAppVersion] = useState<string>("unknown");
  const [singleInstanceNotice, setSingleInstanceNotice] = useState<string | null>(null);
  // A rejected `request_refresh` (for example an unknown provider id) is
  // shown in the transient banner; the data on screen is never replaced.
  const [refreshErrorNotice, setRefreshErrorNotice] = useState<string | null>(null);
  // Client-only "Save and test" preview row; see `testedProviderIsCurrent`.
  const [testedProvider, setTestedProvider] = useState<ProviderSnapshot | null>(null);
  // Bumped whenever the persisted config changes outside the settings draft
  // (reset, secret migration) so SettingsPanel rebases its dirty baseline.
  const [persistedConfigEpoch, setPersistedConfigEpoch] = useState(0);
  const [isDevBuild, setIsDevBuild] = useState(false);
  const [isSaving, setIsSaving] = useState(false);
  const [isConfigStorageBusy, setIsConfigStorageBusy] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [eventsViewOpen, setEventsViewOpen] = useState(false);
  const [quotaEvents, setQuotaEvents] = useState<QuotaEvent[] | null>(null);
  const [quotaEventsLoadFailed, setQuotaEventsLoadFailed] = useState(false);
  const [eventsRefreshToken, setEventsRefreshToken] = useState(0);
  // Where the UI should land after the settings panel finishes closing. The
  // settings page may resolve unsaved changes before honoring a view switch.
  const pendingViewAfterSettingsClose = useRef<"events" | "hide-window" | null>(null);
  const [initialProviderSettingsView, setInitialProviderSettingsView] = useState<"main" | "add">("main");
  const [settingsCloseRequest, setSettingsCloseRequest] = useState(0);
  const [settingsCloseRequestReason, setSettingsCloseRequestReason] =
    useState<"navigate" | "hide-window">("navigate");
  const [settingsHomeRequest, setSettingsHomeRequest] = useState(0);
  const [appUpdateInfo, setAppUpdateInfo] = useState<AppUpdateInfo | null>(null);
  const [appUpdateNoticeSequence, setAppUpdateNoticeSequence] = useState(0);
  const [appUpdateFocusRequest, setAppUpdateFocusRequest] = useState(0);
  const [secretPromptStatus, setSecretPromptStatus] =
    useState<ManagedSecretsEncryptionStatus | null>(null);
  const [secretPromptBusy, setSecretPromptBusy] = useState(false);
  const [secretPromptError, setSecretPromptError] = useState(false);
  const appUpdateStatusRevisionRef = useRef(0);
  const appUpdateInfoRef = useRef<AppUpdateInfo | null>(null);
  const handledAppUpdateNavigationRequestRef = useRef(0);
  const settingsOpenRef = useRef(false);
  const configRef = useRef<AppConfig | null>(null);
  const overviewScrollRegionRef = useRef<HTMLDivElement>(null);
  const settingsScrollRegionRef = useRef<HTMLDivElement>(null);
  const historyScrollRegionRef = useRef<HTMLDivElement>(null);
  const overviewScrollTopRef = useRef(0);
  const settingsScrollTopRef = useRef(0);
  const historyScrollTopRef = useRef(0);
  /** Coalesces refresh clicks while the same request is still in flight. */
  const pendingRefreshRequests = useRef(new Set<string>());
  /** session/context that already received its one cold-start request. */
  const coldStartRequestFor = useRef<string | null>(null);
  const isShowingSettings = settingsOpen && config !== null;
  const isShowingEvents = eventsViewOpen && !isShowingSettings;

  useLayoutEffect(() => {
    const scrollRegion = isShowingSettings
      ? settingsScrollRegionRef.current
      : isShowingEvents
        ? historyScrollRegionRef.current
        : overviewScrollRegionRef.current;
    const scrollTop = isShowingSettings
      ? settingsScrollTopRef.current
      : isShowingEvents
        ? historyScrollTopRef.current
        : overviewScrollTopRef.current;
    if (scrollRegion) {
      scrollRegion.scrollTop = scrollTop;
    }
  }, [isShowingEvents, isShowingSettings]);

  const loadQuotaEvents = useCallback(async () => {
    try {
      const events = await getQuotaEventHistory();
      setQuotaEvents(events);
      setQuotaEventsLoadFailed(false);
    } catch {
      setQuotaEventsLoadFailed(true);
    }
  }, []);

  const refreshedAt = snapshot?.refreshedAt ?? null;

  useEffect(() => {
    // Events are recorded when a group is accepted and `refreshedAt` moves
    // when a ticket's targets are all terminal, so the history follows round
    // boundaries while the events page is on screen. Opening the page (or its
    // own refresh button) always re-reads; the overview never polls history.
    if (!isShowingEvents) {
      return;
    }
    void loadQuotaEvents();
  }, [isShowingEvents, loadQuotaEvents, eventsRefreshToken, refreshedAt]);

  /**
   * Overview rows in config order with structural sharing: a row whose content
   * did not change keeps its object across envelopes, so its memoized card
   * does not re-render when another instance commits.
   */
  const overviewRowsRef = useRef<ProviderSnapshot[]>([]);
  const overview = useMemo(() => {
    const tested =
      testedProvider && testedProviderIsCurrent(testedProvider, view) ? testedProvider : null;
    const next = projectOverviewRows(
      snapshot,
      committedConfig,
      view?.instances ?? NO_INSTANCES,
      tested
    );
    const rows = retainUnchangedProviders(overviewRowsRef.current, next);
    overviewRowsRef.current = rows;
    const liveIds = new Set(snapshot?.providers.map((provider) => provider.id));
    if (tested) {
      liveIds.add(tested.id);
    }
    const placeholders = new Set<string>();
    for (const row of rows) {
      if (!liveIds.has(row.id)) {
        placeholders.add(row.id);
      }
    }
    return { rows, placeholders };
  }, [snapshot, committedConfig, view, testedProvider]);
  const providers = overview.rows;

  useEffect(() => {
    if (testedProvider && !testedProviderIsCurrent(testedProvider, view)) {
      setTestedProvider(null);
    }
  }, [testedProvider, view]);

  const showRefreshError = useCallback((error: unknown) => {
    setRefreshErrorNotice(describeError(error));
  }, []);

  /** Registers one ticket; never awaits a round and never gates rendering. */
  const sendRefreshRequest = useCallback(
    (scope: RefreshRequestScope, key: string) => {
      if (pendingRefreshRequests.current.has(key)) {
        return;
      }
      pendingRefreshRequests.current.add(key);
      refreshViewStore
        .requestRefresh(scope)
        .catch(showRefreshError)
        .finally(() => {
          pendingRefreshRequests.current.delete(key);
        });
    },
    [showRefreshError]
  );

  // The global button joins an active full round on the backend instead of
  // starting a second run; clicks are coalesced while the request is pending.
  const requestAllRefresh = useCallback(
    () => sendRefreshRequest({ scope: "all" }, "all"),
    [sendRefreshRequest]
  );

  // Stable for every card: the provider id travels with the click, so the
  // memoized cards never receive a fresh callback.
  const requestProviderRefresh = useCallback(
    (providerId: string) => sendRefreshRequest({ scope: "provider", providerId }, `provider:${providerId}`),
    [sendRefreshRequest]
  );

  useEffect(() => {
    if (!refreshErrorNotice) {
      return;
    }
    const timer = window.setTimeout(() => setRefreshErrorNotice(null), REFRESH_ERROR_NOTICE_MS);
    return () => window.clearTimeout(timer);
  }, [refreshErrorNotice]);

  useEffect(() => {
    // Cold start without any accepted data: the backend scheduler owns the
    // refresh, this only makes sure one ticket exists for the current
    // session/context (it joins an active round instead of duplicating it).
    if (!view || !committedConfig || view.snapshot !== null || isRefreshActive(view)) {
      return;
    }
    if (!committedConfig.providers.some(isUsableProvider)) {
      return;
    }
    const identity = `${view.sessionId}|${view.contextId}`;
    if (coldStartRequestFor.current === identity) {
      return;
    }
    coldStartRequestFor.current = identity;
    requestAllRefresh();
  }, [view, committedConfig, requestAllRefresh]);

  const syncAppUpdateStatus = useCallback(async () => {
    const requestRevision = appUpdateStatusRevisionRef.current + 1;
    appUpdateStatusRevisionRef.current = requestRevision;
    try {
      const info = await getAppUpdateStatus();
      if (requestRevision === appUpdateStatusRevisionRef.current) {
        appUpdateInfoRef.current = info;
        setAppUpdateInfo(info);
      }
    } catch {
      // A transient status read must not replace the last known update notice.
    }
  }, []);

  const applyAppUpdateStatus = useCallback((status: AppUpdateStatusEvent) => {
    const isDuplicateAvailableUpdate = isSameAvailableAppUpdate(
      appUpdateInfoRef.current,
      status.info
    );
    appUpdateStatusRevisionRef.current += 1;
    appUpdateInfoRef.current = status.info;
    setAppUpdateInfo(status.info);
    if (
      status.animate &&
      status.info.available &&
      !status.info.dismissed &&
      !isDuplicateAvailableUpdate &&
      document.hasFocus()
    ) {
      setAppUpdateNoticeSequence((current) => current + 1);
    }
  }, []);

  function adoptPersistedConfig(next: AppConfig) {
    persistedConfigRef.current = next;
    setCommittedConfig(next);
  }

  useEffect(() => {
    let isMounted = true;

    async function initialize() {
      try {
        const [loadedConfig, loadedVersion, loadedDevBuild, loadedStorageInfo] = await Promise.all([
          getConfig(),
          getAppVersion(),
          getIsDevBuild(),
          getConfigStorageInfo()
        ]);
        if (!isMounted) {
          return;
        }
        onLanguageChange(loadedConfig.language);
        adoptPersistedConfig(loadedConfig);
        setConfig(loadedConfig);
        setConfigStorageInfo(loadedStorageInfo);
        setAppVersion(loadedVersion);
        setIsDevBuild(loadedDevBuild);
      } catch {
        // The refresh view still keeps the overview usable without a config.
      }
    }

    void initialize();

    return () => {
      isMounted = false;
    };
  }, [onLanguageChange]);

  useEffect(() => {
    if (config) {
      onLanguageChange(config.language);
      onThemeChange(config.theme ?? "system");
    }
  }, [config, onLanguageChange, onThemeChange]);

  const secretsPromptPending = config?.secretsEncryptionPromptPending === true;
  useEffect(() => {
    if (!secretsPromptPending) {
      setSecretPromptStatus(null);
      setSecretPromptError(false);
      return;
    }
    let isMounted = true;
    getManagedSecretsEncryptionStatus()
      .then((status) => {
        if (isMounted && status.promptPending) {
          setSecretPromptStatus(status);
        }
      })
      .catch(() => undefined);
    return () => {
      isMounted = false;
    };
  }, [secretsPromptPending]);

  useEffect(() => {
    // The background scheduler owns network refreshes even while the main
    // window is hidden. When this window becomes active again, read the
    // authoritative view so the overview immediately reflects its latest
    // accepted groups; the store ignores an older revision.
    const syncOnFocus = () => {
      void refreshViewStore.revalidate();
      void syncAppUpdateStatus();
    };
    window.addEventListener("focus", syncOnFocus);
    return () => window.removeEventListener("focus", syncOnFocus);
  }, [syncAppUpdateStatus]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    // "Open main window" from the tray: register a full refresh ticket. It
    // joins an active round on the backend and never blocks the display.
    void listenForRefreshRequests(() => requestAllRefresh()).then((cleanup) => {
      unlisten = cleanup;
    });

    return () => {
      unlisten?.();
    };
  }, [requestAllRefresh]);

  useEffect(() => {
    let isMounted = true;
    let unlisten: (() => void) | undefined;
    const handleRequest = (requestId: number) => {
      if (!isMounted || requestId <= handledAppUpdateNavigationRequestRef.current) {
        return;
      }
      handledAppUpdateNavigationRequestRef.current = requestId;
      openApplicationUpdate();
    };
    void getApplicationUpdateNavigationRequest().then(handleRequest).catch(() => undefined);
    void listenForApplicationUpdateRequests(handleRequest).then((cleanup) => {
      unlisten = cleanup;
    });
    // The tray command records its request before it focuses this window. Reading that durable
    // request on focus makes the tray route work even if Tauri delivers the transient event
    // while this renderer is resuming from a hidden state.
    const recoverRequestOnFocus = () => {
      void getApplicationUpdateNavigationRequest().then(handleRequest).catch(() => undefined);
    };
    window.addEventListener("focus", recoverRequestOnFocus);

    return () => {
      isMounted = false;
      unlisten?.();
      window.removeEventListener("focus", recoverRequestOnFocus);
    };
  }, []);

  useEffect(() => {
    configRef.current = config;
  }, [config]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    // Legacy completion signal (background scheduler, Local API): its payload
    // is never set directly; one authoritative read picks up the new revision.
    void listenForSnapshotUpdates(() => void refreshViewStore.onLegacySignal()).then((cleanup) => {
      unlisten = cleanup;
    });

    return () => {
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    void listenForMainWindowCloseRequests(() => {
      if (settingsOpenRef.current && configRef.current !== null) {
        // Route through the settings panel so unsaved changes get resolved
        // before the window hides.
        pendingViewAfterSettingsClose.current = "hide-window";
        setSettingsCloseRequestReason("hide-window");
        setSettingsCloseRequest((current) => current + 1);
      } else {
        void hideMainWindow();
      }
    }).then((cleanup) => {
      unlisten = cleanup;
    });

    return () => {
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    let isMounted = true;
    let unlisten: (() => void) | undefined;
    void syncAppUpdateStatus();
    void listenForAppUpdateStatus((status) => {
      if (!isMounted) {
        return;
      }
      applyAppUpdateStatus(status);
    }).then((cleanup) => {
      unlisten = cleanup;
    });

    return () => {
      isMounted = false;
      unlisten?.();
    };
  }, [applyAppUpdateStatus, syncAppUpdateStatus]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    void listenForSingleInstance((message) => {
      setSingleInstanceNotice(message);
      window.setTimeout(() => {
        setSingleInstanceNotice((current) => (current === message ? null : current));
      }, 4000);
    }).then((cleanup) => {
      unlisten = cleanup;
    });

    return () => {
      unlisten?.();
    };
  }, []);

  function synchronizePersistedConfig(
    updatedConfig: AppConfig,
    testResult?: ProviderSetupTestResult
  ) {
    adoptPersistedConfig(updatedConfig);
    setConfig(updatedConfig);
    setPersistedConfigEpoch((epoch) => epoch + 1);
    // The "Save and test" row is the only client-only data left here.
    setTestedProvider(testResult?.provider ?? null);
    // The backend publishes a new view on config change and its scheduler
    // requests the refresh; the UI only re-reads the authoritative view.
    void refreshViewStore.revalidate();
  }

  function commitConfigState(next: AppConfig) {
    adoptPersistedConfig(next);
    setConfig(next);
    setTestedProvider(null);
    void refreshViewStore.revalidate();
  }

  async function reloadConfigFromDisk(): Promise<AppConfig> {
    // Shares the mutation guard so a reload can never interleave with an
    // in-flight mutation and commit an older snapshot over its result.
    const guard = mutationGuardRef.current;
    if (!guard.tryAcquire()) {
      throw new Error(t.settings.mutationInFlight);
    }
    try {
      const reloaded = await getConfig();
      applyConfigReloadRequired(false);
      commitConfigState(reloaded);
      return reloaded;
    } finally {
      guard.release();
    }
  }

  /** Shared single-flight mutation entry used by settings and provider setup. */
  async function mutateConfig<T>(
    operation: () => Promise<{ config: AppConfig; result: T; warnings?: string[] }>,
  ): Promise<MutationResult<T>> {
    return runConfigMutation(
      operation,
      {
        commitConfig: commitConfigState,
        reloadConfig: getConfig,
        setReloadRequired: applyConfigReloadRequired,
        isReloadRequired: () => configReloadRequiredRef.current,
        messages: {
          busy: t.settings.mutationInFlight,
          reloadRequired: t.settings.reloadRequired,
        },
      },
      mutationGuardRef.current,
    );
  }

  async function persistConfig(): Promise<AppConfig> {
    if (!config) {
      throw new Error("Configuration is not loaded");
    }

    setIsSaving(true);
    try {
      const base = persistedConfigRef.current;
      const result = await mutateConfig(async () => {
        const outcome = await saveConfig(base, config);
        return {
          config: outcome.config,
          result: outcome.config,
          warnings: outcome.warnings,
        };
      });

      if (result.status === "success") {
        applyConfigReloadRequired(false);
        setConfigStorageInfo(await getConfigStorageInfo());
        return result.result;
      }

      if (result.status === "recovered") {
        // The draft was replaced by the reloaded config; surface this as a
        // distinct outcome so the settings page never reports "saved".
        applyConfigReloadRequired(false);
        const error = new Error(result.message);
        Object.assign(error, { kind: "recovered" });
        throw error;
      }

      const error = new Error(result.message);
      Object.assign(error, {
        kind: result.status,
        fields: "fields" in result ? result.fields : undefined,
      });
      throw error;
    } finally {
      setIsSaving(false);
    }
  }

  async function togglePortableMode(enabled: boolean) {
    if (!config) {
      return;
    }

    setIsConfigStorageBusy(true);
    try {
      await saveConfig(persistedConfigRef.current, config);
      const storageInfo = await setPortableMode(enabled);
      setConfigStorageInfo(storageInfo);
      const updatedConfig = await getConfig();
      adoptPersistedConfig(updatedConfig);
      setConfig(updatedConfig);
      // Portable mode switches the config context: only an authoritative
      // read may adopt the other context's view.
      await refreshViewStore.revalidate();
    } finally {
      setIsConfigStorageBusy(false);
    }
  }

  async function restoreDefaultConfig() {
    setIsConfigStorageBusy(true);
    try {
      const defaultConfig = await resetConfig();
      adoptPersistedConfig(defaultConfig);
      setConfig(defaultConfig);
      setPersistedConfigEpoch((epoch) => epoch + 1);
      setConfigStorageInfo(await getConfigStorageInfo());
      await refreshViewStore.revalidate();
    } finally {
      setIsConfigStorageBusy(false);
    }
  }

  const hasInstalledProviders = (config?.providers.length ?? 0) > 0;
  const isRefreshing = view !== null && isRefreshActive(view);
  const hasUsableProviders =
    config !== null &&
    config.providers.some(
      (provider) => provider.enabled && provider.setupState !== "pending" && provider.setupState !== "unverified"
    );
  // Configured providers exist but no group was accepted yet and no instance
  // is even queued: the backend's initial round is still on its way.
  const awaitingFirstData =
    view !== null && snapshot === null && providers.length === 0 && hasUsableProviders;

  function rememberActiveScrollPosition() {
    if (settingsOpenRef.current) {
      if (settingsScrollRegionRef.current) {
        settingsScrollTopRef.current = settingsScrollRegionRef.current.scrollTop;
      }
    } else if (eventsViewOpen && historyScrollRegionRef.current) {
      historyScrollTopRef.current = historyScrollRegionRef.current.scrollTop;
    } else if (overviewScrollRegionRef.current) {
      overviewScrollTopRef.current = overviewScrollRegionRef.current.scrollTop;
    }
  }

  function openEvents() {
    rememberActiveScrollPosition();
    pendingViewAfterSettingsClose.current = "events";
    if (settingsOpenRef.current && configRef.current !== null) {
      // Route through the settings panel so unsaved changes get resolved.
      setSettingsCloseRequestReason("navigate");
      setSettingsCloseRequest((current) => current + 1);
    } else {
      setSettingsOpen(false);
      settingsOpenRef.current = false;
      setEventsViewOpen(true);
      setEventsRefreshToken((current) => current + 1);
    }
  }

  function openSettings(initialView: "main" | "add") {
    rememberActiveScrollPosition();
    pendingViewAfterSettingsClose.current = null;
    setEventsViewOpen(false);
    settingsOpenRef.current = true;
    setInitialProviderSettingsView(initialView);
    setSettingsOpen(true);
  }

  function closeSettings() {
    rememberActiveScrollPosition();
    settingsOpenRef.current = false;
    setSettingsOpen(false);
    const pendingView = pendingViewAfterSettingsClose.current;
    pendingViewAfterSettingsClose.current = null;
    if (pendingView === "events") {
      setEventsViewOpen(true);
      setEventsRefreshToken((current) => current + 1);
    } else if (pendingView === "hide-window") {
      void hideMainWindow();
    }
  }

  function openApplicationUpdate() {
    openSettings("main");
    setSettingsHomeRequest((current) => current + 1);
    setAppUpdateFocusRequest((current) => current + 1);
  }

  function dismissApplicationUpdate() {
    void dismissAppUpdateNotice()
      .then((info) => applyAppUpdateStatus({ info, animate: false }))
      .catch(() => undefined);
  }

  async function reloadConfigAfterSecretEncryptionChange() {
    const updated = await getConfig();
    adoptPersistedConfig(updated);
    setConfig(updated);
  }

  async function handleSecretEncryptionPrompt(action: () => Promise<unknown>) {
    setSecretPromptBusy(true);
    setSecretPromptError(false);
    try {
      await action();
      await reloadConfigAfterSecretEncryptionChange();
      setSecretPromptStatus(null);
    } catch {
      setSecretPromptError(true);
    } finally {
      setSecretPromptBusy(false);
    }
  }

  return (
    <main className="app-shell">
      {singleInstanceNotice ? (
        <div className="single-instance-notice" role="status" data-testid="single-instance-notice">
          {singleInstanceNotice}
        </div>
      ) : null}
      {refreshErrorNotice ? (
        <div
          className="single-instance-notice single-instance-notice--error"
          role="alert"
          data-testid="refresh-error-notice"
        >
          {t.providerCard.refreshFailedPrefix}
          {refreshErrorNotice}
        </div>
      ) : null}
      <Header
        activeView={isShowingEvents ? "events" : settingsOpen ? "settings" : "overview"}
        appVersion={appVersion}
        isRefreshing={isRefreshing}
        onOpenOverview={() => {
          // Returning to the overview is instant: the store already holds the
          // latest view, and one authoritative read catches up anything missed
          // while another page was shown (an older revision is ignored).
          void refreshViewStore.revalidate();
          setEventsViewOpen(false);
          pendingViewAfterSettingsClose.current = null;
          if (settingsOpen) {
            setSettingsCloseRequestReason("navigate");
            setSettingsCloseRequest((current) => current + 1);
          }
        }}
        onOpenEvents={openEvents}
        onOpenSettings={() => {
          if (settingsOpen) {
            setSettingsHomeRequest((current) => current + 1);
          } else {
            openSettings("main");
          }
        }}
        onRefresh={requestAllRefresh}
        onOpenGithub={() => void openProjectGithub()}
      />
      <AppUpdateNotice
        key={appUpdateNoticeSequence}
        animate={appUpdateNoticeSequence > 0}
        info={appUpdateInfo}
        onDismiss={dismissApplicationUpdate}
        onOpenUpdate={openApplicationUpdate}
      />
      <SecretEncryptionPrompt
        status={secretPromptStatus}
        busy={secretPromptBusy}
        error={secretPromptError}
        onEnable={() =>
          void handleSecretEncryptionPrompt(() => enableManagedSecretsEncryption())
        }
        onDismiss={() =>
          void handleSecretEncryptionPrompt(() => dismissManagedSecretsEncryptionPrompt())
        }
      />
      {isShowingSettings ? (
        <div
          className="app-view-scroll-region"
          data-testid="settings-scroll-region"
          ref={settingsScrollRegionRef}
          onScroll={(event) => {
            settingsScrollTopRef.current = event.currentTarget.scrollTop;
          }}
        >
          <SettingsPanel
            appVersion={appVersion}
            isDevBuild={isDevBuild}
            persistedConfigEpoch={persistedConfigEpoch}
            config={config}
            configStorageInfo={configStorageInfo}
            isConfigStorageBusy={isConfigStorageBusy}
            isSaving={isSaving}
            reloadRequired={configReloadRequired}
            snapshotProviders={providers}
            onChange={setConfig}
            onOpenConfigFolder={openConfigFolder}
            onResetConfig={restoreDefaultConfig}
            onSave={persistConfig}
            onReload={reloadConfigFromDisk}
            onSetupMutation={mutateConfig}
            onSetPortableMode={(enabled) => void togglePortableMode(enabled)}
            onPersistedConfigChanged={synchronizePersistedConfig}
            onRequestClose={closeSettings}
            closeRequest={settingsCloseRequest}
            closeRequestReason={settingsCloseRequestReason}
            settingsHomeRequest={settingsHomeRequest}
            appUpdateFocusRequest={appUpdateFocusRequest}
            onAppUpdateFocusHandled={() => setAppUpdateFocusRequest(0)}
            onAppUpdateStatusChange={(info) =>
              applyAppUpdateStatus({ info, animate: true })
            }
            initialProviderSettingsView={initialProviderSettingsView}
          />
        </div>
      ) : isShowingEvents ? (
        <div
          className="app-view-scroll-region"
          data-testid="events-scroll-region"
          ref={historyScrollRegionRef}
          onScroll={(event) => {
            historyScrollTopRef.current = event.currentTarget.scrollTop;
          }}
        >
          <HistoryPanel
            events={quotaEvents}
            loadFailed={quotaEventsLoadFailed}
            onRefresh={() => setEventsRefreshToken((current) => current + 1)}
            onClear={() => {
              void clearQuotaEventHistory()
                .then(() => loadQuotaEvents())
                .catch(() => setQuotaEventsLoadFailed(true));
            }}
          />
        </div>
      ) : (
        <div
          className="app-view-scroll-region"
          data-testid="overview-scroll-region"
          ref={overviewScrollRegionRef}
          onScroll={(event) => {
            overviewScrollTopRef.current = event.currentTarget.scrollTop;
          }}
        >
          <section className="overview-page" aria-label={t.app.overviewLabel} data-testid="overview-page">
            {awaitingFirstData ? (
              <section className="global-status" data-testid="global-status-strip">
                {t.settings.loading}
              </section>
            ) : view === null ? (
              refreshStatus === "degraded" ? (
                // No view was ever read and the subscription is degraded: say
                // so instead of showing "Loading" forever.
                <section
                  className="global-status global-status--error"
                  data-testid="global-status-strip"
                  data-degraded="true"
                >
                  {t.providerCard.refreshFailedPrefix}
                  {refreshLastError}
                </section>
              ) : (
                <section className="global-status" data-testid="global-status-strip">
                  {t.settings.loading}
                </section>
              )
            ) : (
              <GlobalStatusStrip
                providers={providers}
                refreshedAt={snapshot?.refreshedAt}
                refreshIntervalSeconds={config?.refreshIntervalSeconds}
                lowQuotaWarningThreshold={config?.lowQuotaWarningThreshold}
                degraded={refreshStatus === "degraded"}
              />
            )}
            <section className="provider-list" aria-label={t.app.providersLabel}>
              {config && !hasUsableProviders ? (
                <section className="settings-empty provider-setup-empty" data-testid="provider-setup-empty-state">
                  <h2>
                    {hasInstalledProviders
                      ? t.providerSetup.installedProvidersTitle
                      : t.providerSetup.noUsableProvidersTitle}
                  </h2>
                  <p>
                    {hasInstalledProviders
                      ? t.providerSetup.installedProvidersBody
                      : t.providerSetup.noUsableProvidersBody}
                  </p>
                  <div className="settings-actions">
                    <button
                      type="button"
                      className="button-primary"
                      onClick={() => openSettings(hasInstalledProviders ? "main" : "add")}
                    >
                      {hasInstalledProviders
                        ? t.providerSetup.configureProviders
                        : t.providerSetup.addProvider}
                    </button>
                    <button
                      type="button"
                      className="button-secondary"
                      onClick={() => void openRemoteProviderGuide()}
                    >
                      {t.providerSetup.openGuide}
                    </button>
                  </div>
                </section>
              ) : null}
              {providers.map((provider) => (
                <ProviderCard
                  key={provider.id}
                  provider={provider}
                  displayMode={config?.displayMode ?? "remaining"}
                  lowQuotaWarningThreshold={config?.lowQuotaWarningThreshold}
                  phase={view ? instancePhase(view, provider.id) : "idle"}
                  placeholder={overview.placeholders.has(provider.id)}
                  onRefresh={requestProviderRefresh}
                />
              ))}
            </section>
          </section>
        </div>
      )}
    </main>
  );
}
