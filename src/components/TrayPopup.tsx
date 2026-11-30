import { memo, useCallback, useEffect, useMemo, useRef, useState, type MouseEvent } from "react";
import {
  dismissAppUpdateNotice,
  getAppUpdateStatus,
  getAppVersion,
  getConfig,
  getTrayPopupPresentationId,
  hideCurrentWindow,
  hideTrayPopup,
  listenForConfigSaved,
  listenForSnapshotUpdates,
  listenForAppUpdateStatus,
  listenForTrayPopupShown,
  resetTrayPopupSize,
  setTrayPopupAutoHeight,
  showApplicationUpdate,
  showMainWindow,
  startDraggingCurrentWindow,
  startResizingCurrentWindow
} from "../lib/api";
import type { AppUpdateInfo } from "../lib/api";
import {
  calculateProviderStatus,
  displayPercentForWindow,
  formatAmountDetail,
  formatDisplayValue,
  formatQuotaReset,
  formatQuotaResetTooltip,
  formatShortDateTime,
  windowStatus,
  type DisplayMode
} from "../lib/providerStatus";
import { isRefreshActive } from "../lib/refreshView";
import { refreshViewStore, useRefreshView, type RefreshViewStore } from "../lib/refreshViewStore";
import type { AppConfig, AppTheme, ProviderSnapshot, RefreshInstancePhase } from "../types";
import {
  captureTrayImageToClipboard,
  projectTrayEntries,
  stageTrayElementCapture,
  stageTrayGroupCapture,
  TRAY_PENDING_PLACEHOLDER,
  type StagedTrayCapture,
} from "../lib/traySnapshot";
import { useI18n } from "../i18n";
import type { I18nCatalog } from "../i18n/catalog";
import { ProgressBar } from "./ProgressBar";
import { AppUpdateNotice } from "./AppUpdateNotice";

const TRAY_POPUP_AUTO_MIN_HEIGHT = 300;
const TRAY_POPUP_AUTO_MAX_HEIGHT = 640;
// Re-measure the content after this debounce. A burst of progressive commits
// resolves into one measurement, and the native resize command is still only
// issued when the measured height actually changed.
const TRAY_POPUP_AUTO_HEIGHT_DEBOUNCE_MS = 60;
const TITLE_DRAG_START_DISTANCE = 4;

type ProviderIssue = {
  provider: ProviderSnapshot;
  status: ProviderSnapshot["status"];
};

type TitleDragStart = {
  x: number;
  y: number;
};

type CaptureFeedback = {
  target: string;
  status: "copied" | "failed";
};

const CAPTURE_FEEDBACK_DURATION_MS = 2600;

const issueStatusPriority: Record<ProviderSnapshot["status"], number> = {
  error: 0,
  stale: 1,
  warning: 2,
  unknown: 3,
  ok: 4
};

function windowProgressTone(
  providerStatus: ProviderSnapshot["status"],
  quotaStatus: ReturnType<typeof windowStatus>
): "normal" | "warning" | "error" {
  if (providerStatus === "error") {
    return "error";
  }

  if (providerStatus === "stale" || quotaStatus === "warning") {
    return "warning";
  }

  return "normal";
}

function orderedProviderIssues(
  providers: ProviderSnapshot[],
  lowQuotaWarningThreshold: number
): ProviderIssue[] {
  return providers
    .map((provider) => ({
      provider,
      status: calculateProviderStatus(provider, lowQuotaWarningThreshold)
    }))
    .filter((issue) => issue.status !== "ok")
    .sort((left, right) => issueStatusPriority[left.status] - issueStatusPriority[right.status]);
}

function numericCssValue(value: string): number {
  const parsed = Number.parseFloat(value);
  return Number.isFinite(parsed) ? parsed : 0;
}

function shouldAutoSizeTrayPopup(config: AppConfig | null): boolean {
  return config?.trayPopupSize == null;
}

function refreshHintFor(phase: RefreshInstancePhase, t: I18nCatalog): string | null {
  if (phase === "running") {
    return t.providerCard.refreshing;
  }

  if (phase === "queued") {
    return t.providerCard.queued;
  }

  return null;
}

// The popup webview is reused across presentations: WebView2 restores DOM focus
// to the element that held focus when the popup was hidden. If that element is
// an action button and keyboard focus mode is active (for example after hiding
// with Escape), the restored focus draws the default focus ring and lets Enter
// re-trigger the button. Every presentation must therefore start unfocused.
function blurStalePopupFocus() {
  const active = document.activeElement;
  if (active instanceof HTMLElement && active !== document.body) {
    active.blur();
  }
}

function CameraIcon() {
  return (
    <svg
      aria-hidden="true"
      fill="none"
      focusable="false"
      height="16"
      stroke="currentColor"
      strokeLinecap="round"
      strokeLinejoin="round"
      strokeWidth="1.7"
      viewBox="0 0 24 24"
      width="16"
    >
      <path d="M14.5 4h-5L8.5 6H4a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-4.5L14.5 4Z" />
      <circle cx="12" cy="13" r="3.5" />
    </svg>
  );
}

type TrayProviderGroupProps = {
  /** Identity is stable while the row content is unchanged, which is what lets this card skip re-rendering. */
  provider: ProviderSnapshot;
  /** Progress of the owning instance; `queued`/`running` draw the small refresh hint. */
  phase: RefreshInstancePhase;
  /** No accepted row yet: the card draws a local "—" placeholder instead of quota windows. */
  pending: boolean;
  displayMode: DisplayMode;
  lowQuotaWarningThreshold: number;
  showCopyButton: boolean;
  copyDisabled: boolean;
  copyBusy: boolean;
  onCopy: (providerId: string) => void;
  onRegister: (providerId: string, element: HTMLElement | null) => void;
  t: I18nCatalog;
};

/**
 * One Provider card. Every prop is compared by value (or keeps its identity
 * while nothing changed), so a commit that only touched another Provider
 * leaves this card untouched: no re-render, no DOM change, no layout jump.
 */
const TrayProviderGroup = memo(function TrayProviderGroup({
  provider,
  phase,
  pending,
  displayMode,
  lowQuotaWarningThreshold,
  showCopyButton,
  copyDisabled,
  copyBusy,
  onCopy,
  onRegister,
  t
}: TrayProviderGroupProps) {
  const articleRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    onRegister(provider.id, articleRef.current);
    return () => onRegister(provider.id, null);
  }, [provider.id, onRegister]);

  const providerStatus = calculateProviderStatus(provider, lowQuotaWarningThreshold);
  const refreshHint = refreshHintFor(phase, t);
  // A first fetch in flight is "unknown" by definition; the hint already says
  // so, so only a settled (failed) placeholder wears a status badge.
  const showStatus = providerStatus !== "ok" && !(pending && phase !== "idle");
  const errorDetail = provider.error?.trim() || null;
  const statusTitle = errorDetail
    ? provider.status === "stale"
      ? `${t.providerCard.showingCachedDataPrefix}${errorDetail}`
      : errorDetail
    : undefined;

  return (
    <article
      className="tray-popup__provider-group"
      data-refresh-phase={phase}
      data-testid={`tray-popup-provider-${provider.id}`}
      ref={articleRef}
    >
      <header className="tray-popup__provider-header">
        <strong>{provider.name}</strong>
        <div className="tray-popup__provider-actions">
          {showCopyButton ? (
            <button
              aria-label={t.tray.copyProvider(provider.name)}
              aria-busy={copyBusy}
              className="button-compact button-ghost tray-popup__copy-provider"
              type="button"
              disabled={copyDisabled}
              onClick={() => onCopy(provider.id)}
              data-testid={`tray-popup-copy-${provider.id}`}
              data-html2canvas-ignore
              title={t.tray.copyProvider(provider.name)}
            >
              <CameraIcon />
            </button>
          ) : null}
          {refreshHint ? (
            <span className="tray-popup__refresh-hint" title={refreshHint}>
              {refreshHint}
            </span>
          ) : null}
          {showStatus ? (
            <span className={`status status--${providerStatus}`} title={statusTitle}>
              {t.tray.status[providerStatus]}
            </span>
          ) : null}
        </div>
      </header>
      <div className="tray-popup__provider-windows">
        {provider.windows.length === 0 ? (
          <section
            className="tray-popup__window tray-popup__window--placeholder"
            data-testid={`tray-popup-window-${provider.id}-pending`}
          >
            <p className="tray-popup__placeholder">{TRAY_PENDING_PLACEHOLDER}</p>
          </section>
        ) : (
          provider.windows.map((window) => {
            const quotaStatus = windowStatus(window, lowQuotaWarningThreshold);
            const displayedPercent = displayPercentForWindow(window, displayMode);
            const remainingPercent =
              window.remainingPercent ??
              (window.usedPercent !== null && window.usedPercent !== undefined
                ? 100 - window.usedPercent
                : null);
            const now = new Date();
            const resetText = formatQuotaReset(window, now, t);
            const resetTooltip = formatQuotaResetTooltip(window, now);
            const amountDetail = formatAmountDetail(window);
            return (
              <section
                className="tray-popup__window"
                data-testid={`tray-popup-window-${provider.id}-${window.id}`}
                key={window.id}
                title={amountDetail ?? undefined}
              >
                <div className="tray-popup__window-title">
                  <strong>{window.label}</strong>
                  <span>{formatDisplayValue(window, displayMode, t)}</span>
                </div>
                <ProgressBar
                  percent={displayedPercent}
                  opacityPercent={remainingPercent}
                  label={`${provider.name} ${window.label} ${displayMode}`}
                  tone={windowProgressTone(providerStatus, quotaStatus)}
                />
                {resetText ? <p title={resetTooltip ?? undefined}>{resetText}</p> : null}
              </section>
            );
          })
        )}
      </div>
    </article>
  );
});

type TrayPopupProps = {
  onThemeChange?: (theme: AppTheme) => void;
  /** Shared RefreshView store of this webview; tests inject one backed by fake IPC. */
  refreshStore?: RefreshViewStore;
};

export function TrayPopup({
  onThemeChange = () => undefined,
  refreshStore = refreshViewStore
}: TrayPopupProps) {
  const { language, t } = useI18n();
  // Single authoritative source: the shared RefreshView. There is no local
  // snapshot state, nothing waits for a whole refresh round, and the hook's
  // `start()` owns the only `refresh-view-updated` listener of this popup.
  const view = useRefreshView(refreshStore);
  const popupRef = useRef<HTMLElement | null>(null);
  const headerRef = useRef<HTMLElement | null>(null);
  const contentInnerRef = useRef<HTMLDivElement | null>(null);
  const providerGroupsRef = useRef<HTMLElement | null>(null);
  const providerRefs = useRef(new Map<string, HTMLElement>());
  const captureInFlight = useRef<string | null>(null);
  const captureFeedbackTimer = useRef<number | null>(null);
  // Presentation ids that already requested a refresh round (one request per id).
  const lastRefreshedPresentationId = useRef(0);
  // Presentation ids already seen by either path, so show/focus of the same id never reads twice.
  const lastSeenPresentationId = useRef(0);
  const lastRequestedAutoHeight = useRef<number | null>(null);
  const scheduleAutoHeightRef = useRef<() => void>(() => undefined);
  const pendingTitleDrag = useRef<TitleDragStart | null>(null);
  const appUpdateStatusRevisionRef = useRef(0);
  // Rows of the last committed view, keyed by id: restores the identity of
  // unchanged rows so their memoized cards skip re-rendering.
  const rowIdentities = useRef<ReadonlyMap<string, ProviderSnapshot>>(new Map());
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [hasSessionManualSize, setHasSessionManualSize] = useState(false);
  const [appUpdateInfo, setAppUpdateInfo] = useState<AppUpdateInfo | null>(null);
  const [appUpdateNoticeSequence, setAppUpdateNoticeSequence] = useState(0);
  const [capturingTarget, setCapturingTarget] = useState<string | null>(null);
  const [captureFeedback, setCaptureFeedback] = useState<CaptureFeedback | null>(null);

  const revalidate = useCallback(() => {
    void refreshStore.revalidate();
  }, [refreshStore]);

  // Registers a ticket only: it joins the active round on the backend and
  // never blocks the popup. A rejection is the backend's error string and is
  // not worth disturbing the cached view for.
  const requestRefreshAll = useCallback(() => {
    void refreshStore.requestRefresh({ scope: "all" }).catch((error: unknown) => {
      console.debug("[tray] request_refresh rejected", error instanceof Error ? error.message : error);
    });
  }, [refreshStore]);

  const syncAppUpdateStatus = useCallback(async () => {
    const requestRevision = appUpdateStatusRevisionRef.current + 1;
    appUpdateStatusRevisionRef.current = requestRevision;
    try {
      const info = await getAppUpdateStatus();
      if (requestRevision === appUpdateStatusRevisionRef.current) {
        setAppUpdateInfo(info);
      }
    } catch {
      // A transient status read must not replace the last known update notice.
    }
  }, []);

  const refreshForPresentation = useCallback((presentationId: number) => {
    if (!Number.isFinite(presentationId) || presentationId <= lastRefreshedPresentationId.current) {
      return;
    }

    lastRefreshedPresentationId.current = presentationId;
    lastSeenPresentationId.current = Math.max(lastSeenPresentationId.current, presentationId);
    blurStalePopupFocus();
    void getConfig().then(setConfig).catch(() => undefined);
    void syncAppUpdateStatus();
    // Draw the cached view first, then ask the backend for a fresh round. Both
    // answer asynchronously; the popup is already visible with its cached data.
    revalidate();
    requestRefreshAll();
  }, [revalidate, requestRefreshAll, syncAppUpdateStatus]);

  const syncTrayPopupPresentation = useCallback(async () => {
    try {
      const presentationId = await getTrayPopupPresentationId();
      if (!Number.isFinite(presentationId) || presentationId <= lastSeenPresentationId.current) {
        return;
      }
      // Focus is only a best-effort fallback for a missed tray-popup-shown
      // event: read the authoritative view, never start a second round.
      lastSeenPresentationId.current = presentationId;
      revalidate();
    } catch {
      // Without a presentation id there is nothing to fall back to.
    }
  }, [revalidate]);

  useEffect(() => {
    let isMounted = true;

    async function initialize() {
      const loadedConfig = await getConfig();
      if (!isMounted) {
        return;
      }

      setConfig(loadedConfig);
    }

    void initialize();

    return () => {
      isMounted = false;
    };
  }, []);

  useEffect(() => {
    if (config) {
      onThemeChange(config.theme ?? "system");
    }
  }, [config, onThemeChange]);

  useEffect(() => () => {
    if (captureFeedbackTimer.current !== null) {
      window.clearTimeout(captureFeedbackTimer.current);
    }
  }, []);

  useEffect(() => {
    let isMounted = true;
    let unlisten: (() => void) | undefined;
    void syncAppUpdateStatus();
    void listenForAppUpdateStatus((status) => {
      if (!isMounted) {
        return;
      }
      appUpdateStatusRevisionRef.current += 1;
      setAppUpdateInfo(status.info);
      if (
        status.animate &&
        status.info.available &&
        !status.info.dismissed &&
        document.hasFocus()
      ) {
        setAppUpdateNoticeSequence((current) => current + 1);
      }
    }).then((cleanup) => {
      unlisten = cleanup;
    });

    return () => {
      isMounted = false;
      unlisten?.();
    };
  }, [syncAppUpdateStatus]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    void listenForTrayPopupShown(refreshForPresentation).then((cleanup) => {
      unlisten = cleanup;
    });

    return () => {
      unlisten?.();
    };
  }, [refreshForPresentation]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    // The legacy completion signal never carries UI state: it only asks the
    // shared store for one authoritative read.
    void listenForSnapshotUpdates(() => {
      void refreshStore.onLegacySignal();
    }).then((cleanup) => {
      unlisten = cleanup;
    });

    return () => {
      unlisten?.();
    };
  }, [refreshStore]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    void listenForConfigSaved((updatedConfig) => {
      // The backend re-projects the view with the saved ordering/labels right
      // away; read it instead of waiting for the next Provider refresh.
      setConfig(updatedConfig);
      revalidate();
    }).then((cleanup) => {
      unlisten = cleanup;
    });

    return () => {
      unlisten?.();
    };
  }, [revalidate]);

  useEffect(() => {
    function onFocus() {
      void syncTrayPopupPresentation();
      void syncAppUpdateStatus();
    }

    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [syncAppUpdateStatus, syncTrayPopupPresentation]);

  useEffect(() => {
    function onKeyDown(event: KeyboardEvent) {
      if (event.key === "Escape") {
        void hideTrayPopup().catch(() => hideCurrentWindow());
      }
    }

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  useEffect(() => {
    function onVisibilityChange() {
      // Hiding the window preserves DOM focus; clear it here so the next
      // presentation cannot restore focus onto a previously used button.
      if (document.visibilityState === "hidden") {
        blurStalePopupFocus();
      }
    }

    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => document.removeEventListener("visibilitychange", onVisibilityChange);
  }, []);

  const snapshot = view?.snapshot ?? null;
  const hasSnapshot = snapshot !== null;
  // Global refresh indicator: true while any round still has targets that did
  // not reach a terminal state. Derived from the view, never from a promise.
  const refreshActive = view !== null && isRefreshActive(view);

  const entries = useMemo(
    () => projectTrayEntries(view, config, rowIdentities.current),
    [view, config]
  );
  useEffect(() => {
    rowIdentities.current = new Map(entries.map((entry) => [entry.provider.id, entry.provider]));
  }, [entries]);

  const lowQuotaWarningThreshold = config?.lowQuotaWarningThreshold ?? 20;
  const displayMode = config?.displayMode ?? "remaining";
  const screenshotHiddenIds = useMemo(
    () =>
      new Set(
        (config?.providers ?? [])
          .filter((provider) => provider.showInScreenshot === false)
          .map((provider) => provider.id)
      ),
    [config]
  );
  const providersInScreenshot = useMemo(
    () =>
      entries
        .filter((entry) => entry.provider.windows.length > 0 && !screenshotHiddenIds.has(entry.provider.id))
        .map((entry) => entry.provider),
    [entries, screenshotHiddenIds]
  );
  // A placeholder in flight is not an issue; a placeholder that failed is.
  const providerIssues = useMemo(
    () =>
      orderedProviderIssues(
        entries
          .filter((entry) => !entry.pending || entry.provider.status === "error")
          .map((entry) => entry.provider),
        lowQuotaWarningThreshold
      ),
    [entries, lowQuotaWarningThreshold]
  );
  const primaryIssue = providerIssues[0] ?? null;
  const refreshedText = formatShortDateTime(snapshot?.refreshedAt);

  const autoSizeEnabled = !hasSessionManualSize && shouldAutoSizeTrayPopup(config);

  // The automatic height follows the measured content, never a snapshot or
  // state identity. The observer lives as long as the auto-size mode, and
  // every re-measure is debounced; the native resize command is only issued
  // when the measured height actually changed, so a pure value change (same
  // rows, same text lengths) never resizes the window.
  useEffect(() => {
    if (!autoSizeEnabled) {
      return;
    }

    let timer: number | null = null;
    let disposed = false;

    function measure() {
      timer = null;
      if (disposed) {
        return;
      }

      const popup = popupRef.current;
      const header = headerRef.current;
      const content = contentInnerRef.current;
      if (!popup || !header || !content) {
        return;
      }

      const popupStyle = window.getComputedStyle(popup);
      const verticalPadding =
        numericCssValue(popupStyle.paddingTop) + numericCssValue(popupStyle.paddingBottom);
      const rowGap = numericCssValue(popupStyle.rowGap || popupStyle.gap);
      const contentStyle = window.getComputedStyle(content);
      // The scroll container fills the remaining grid row, so its own box says
      // nothing about the content. The inner wrapper is sized by its children
      // and keeps its identity across renders, which makes it both the element
      // to measure and the element to observe.
      const contentHeight =
        content.getBoundingClientRect().height +
        numericCssValue(contentStyle.paddingTop) +
        numericCssValue(contentStyle.paddingBottom);
      const headerHeight = header.getBoundingClientRect().height;
      const desiredHeight = Math.ceil(verticalPadding + headerHeight + rowGap + contentHeight);
      const nextHeight = Math.max(
        TRAY_POPUP_AUTO_MIN_HEIGHT,
        Math.min(TRAY_POPUP_AUTO_MAX_HEIGHT, desiredHeight)
      );

      if (
        lastRequestedAutoHeight.current !== null &&
        Math.abs(lastRequestedAutoHeight.current - nextHeight) < 1
      ) {
        return;
      }

      lastRequestedAutoHeight.current = nextHeight;
      void setTrayPopupAutoHeight(nextHeight);
    }

    function scheduleAutoHeight() {
      if (disposed || timer !== null) {
        return;
      }
      timer = window.setTimeout(measure, TRAY_POPUP_AUTO_HEIGHT_DEBOUNCE_MS);
    }

    scheduleAutoHeightRef.current = scheduleAutoHeight;
    scheduleAutoHeight();
    const resizeObserver =
      typeof ResizeObserver === "undefined" ? null : new ResizeObserver(scheduleAutoHeight);
    if (resizeObserver) {
      if (headerRef.current) {
        resizeObserver.observe(headerRef.current);
      }
      // Do not observe the scroll container or the browser window: native size
      // changes alter their box size and would feed a user resize back into the
      // automatic-height command.
      if (contentInnerRef.current) {
        resizeObserver.observe(contentInnerRef.current);
      }
    }

    return () => {
      disposed = true;
      scheduleAutoHeightRef.current = () => undefined;
      if (timer !== null) {
        window.clearTimeout(timer);
      }
      resizeObserver?.disconnect();
    };
  }, [autoSizeEnabled]);

  // Content that can change the natural height (a committed group, a renamed
  // Provider, a language switch, the update notice) re-measures. ResizeObserver
  // covers environments that have it; this also keeps the measurement correct
  // while the popup window is hidden and the observer is paused.
  useEffect(() => {
    scheduleAutoHeightRef.current();
  }, [view, config, t, appUpdateInfo]);

  const registerProviderRef = useCallback((providerId: string, element: HTMLElement | null) => {
    if (element) {
      providerRefs.current.set(providerId, element);
    } else {
      providerRefs.current.delete(providerId);
    }
  }, []);

  function onTitleMouseDown(event: MouseEvent<HTMLElement>) {
    if (event.button !== 0) {
      return;
    }

    pendingTitleDrag.current = { x: event.clientX, y: event.clientY };
  }

  function onTitleMouseMove(event: MouseEvent<HTMLElement>) {
    const start = pendingTitleDrag.current;
    if (!start || (event.buttons & 1) === 0) {
      return;
    }

    const distance = Math.hypot(event.clientX - start.x, event.clientY - start.y);
    if (distance < TITLE_DRAG_START_DISTANCE) {
      return;
    }

    pendingTitleDrag.current = null;
    event.preventDefault();
    void startDraggingCurrentWindow();
  }

  function cancelPendingTitleDrag() {
    pendingTitleDrag.current = null;
  }

  function onTitleDoubleClick(event: MouseEvent<HTMLElement>) {
    if (event.button !== 0) {
      return;
    }

    event.preventDefault();
    cancelPendingTitleDrag();
    void resetTrayPopupSize()
      .then(async () => {
        lastRequestedAutoHeight.current = null;
        setHasSessionManualSize(false);
        setConfig(await getConfig());
      })
      .catch(() => undefined);
  }

  function onResizeHandleMouseDown(event: MouseEvent<HTMLButtonElement>) {
    if (event.button !== 0) {
      return;
    }

    event.preventDefault();
    event.stopPropagation();
    setHasSessionManualSize(true);
    void startResizingCurrentWindow();
  }

  async function openMainWindow() {
    try {
      await showMainWindow();
      await hideTrayPopup().catch(() => hideCurrentWindow());
    } catch {
      // Keep the popup open if the main window could not be shown.
    }
  }

  async function openApplicationUpdate() {
    try {
      await showApplicationUpdate();
      await hideTrayPopup().catch(() => hideCurrentWindow());
    } catch {
      // Keep the popup open if the main window could not be shown.
    }
  }

  function dismissApplicationUpdate() {
    void dismissAppUpdateNotice().then(setAppUpdateInfo).catch(() => undefined);
  }

  function showCaptureFeedback(feedback: CaptureFeedback) {
    setCaptureFeedback(feedback);
    if (captureFeedbackTimer.current !== null) {
      window.clearTimeout(captureFeedbackTimer.current);
    }
    captureFeedbackTimer.current = window.setTimeout(() => {
      captureFeedbackTimer.current = null;
      setCaptureFeedback(null);
    }, CAPTURE_FEEDBACK_DURATION_MS);
  }

  // Captures always use the values that are on screen right now: nothing here
  // waits for (or asks for) a refresh, so a screenshot mid-round shows the
  // current mix of fresh and cached numbers exactly as displayed.
  async function copyProviderCapture(targetKey: string) {
    if (captureInFlight.current) {
      return;
    }

    // Captures render an off-screen staged clone so excluded Providers are
    // absent from the image without layout gaps and the card shadows stay
    // inside the capture bounds.
    let staged: StagedTrayCapture | null = null;
    if (targetKey === "all") {
      const group = providerGroupsRef.current;
      const cards = providersInScreenshot
        .map((provider) => providerRefs.current.get(provider.id))
        .filter((element): element is HTMLElement => Boolean(element));
      if (!group || cards.length === 0) {
        return;
      }
      staged = stageTrayGroupCapture(
        cards,
        group.className,
        group.getBoundingClientRect().width
      );
    } else {
      if (screenshotHiddenIds.has(targetKey)) {
        return;
      }
      const target = providerRefs.current.get(targetKey);
      if (!target) {
        return;
      }
      staged = stageTrayElementCapture(target);
    }

    const capturedAt = new Date();
    captureInFlight.current = targetKey;
    setCapturingTarget(targetKey);
    setCaptureFeedback(null);
    try {
      const appVersion = await getAppVersion();
      await captureTrayImageToClipboard({
        target: staged.element,
        appVersion,
        capturedAt,
        capturedAtLabel: t.tray.capturedAt,
        language,
      });
      showCaptureFeedback({ target: targetKey, status: "copied" });
    } catch {
      showCaptureFeedback({ target: targetKey, status: "failed" });
    } finally {
      staged.dispose();
      captureInFlight.current = null;
      setCapturingTarget(null);
    }
  }

  // Stable callback for the memoized cards; it always reaches the latest
  // capture closure without making every card re-render on a view change.
  const copyProviderCaptureRef = useRef(copyProviderCapture);
  useEffect(() => {
    copyProviderCaptureRef.current = copyProviderCapture;
  });
  const onCopyProvider = useCallback((providerId: string) => {
    void copyProviderCaptureRef.current(providerId);
  }, []);

  return (
    <main
      aria-busy={refreshActive}
      className="tray-popup"
      data-refresh-active={refreshActive ? "true" : undefined}
      data-testid="tray-popup"
      ref={popupRef}
    >
      <header className="tray-popup__header" ref={headerRef}>
        <div
          className="tray-popup__titlebar"
          data-testid="tray-popup-titlebar"
          title={t.tray.resetSize}
          onMouseDown={onTitleMouseDown}
          onMouseMove={onTitleMouseMove}
          onMouseUp={cancelPendingTitleDrag}
          onMouseLeave={cancelPendingTitleDrag}
          onDoubleClick={onTitleDoubleClick}
        >
          <div className="tray-popup__top-row">
            <h1>QuotaBarWin</h1>
            <div
              className="tray-popup__actions"
              onMouseDown={(event) => event.stopPropagation()}
              onDoubleClick={(event) => event.stopPropagation()}
            >
              <button
                aria-label={t.tray.openMainWindow}
                className="button-compact button-secondary tray-popup__action-button"
                type="button"
                onClick={() => void openMainWindow()}
                data-testid="tray-popup-open-main"
                title={t.tray.openMainWindow}
              >
                {t.tray.openMainWindowShort}
              </button>
              <button
                aria-busy={refreshActive}
                aria-label={t.tray.refresh}
                className="button-compact button-secondary tray-popup__action-button"
                type="button"
                onClick={requestRefreshAll}
                data-testid="tray-popup-refresh"
                title={t.tray.refresh}
              >
                {refreshActive ? t.tray.refreshingShort : t.tray.refresh}
              </button>
              <button
                aria-label={t.tray.close}
                className="button-compact button-ghost tray-popup__action-button"
                type="button"
                onClick={() => void hideTrayPopup().catch(() => hideCurrentWindow())}
                data-testid="tray-popup-close"
                title={t.tray.close}
              >
                {t.tray.close}
              </button>
            </div>
          </div>
          <div className="tray-popup__meta-row">
            <p
              className={captureFeedback?.status === "failed"
                ? "tray-popup__meta-message--failed"
                : undefined}
              role={captureFeedback ? "status" : undefined}
            >
              {captureFeedback
                ? captureFeedback.status === "copied"
                  ? t.tray.copied
                  : t.tray.copyFailed
                : refreshedText
                  ? t.tray.lastRefreshedAt(refreshedText)
                  : t.tray.waitingForData}
            </p>
            <div
              className="tray-popup__meta-actions"
              onMouseDown={(event) => event.stopPropagation()}
              onDoubleClick={(event) => event.stopPropagation()}
            >
              <button
                aria-label={t.tray.copyAll}
                aria-busy={capturingTarget === "all"}
                className="button-compact button-ghost tray-popup__copy-all"
                type="button"
                disabled={capturingTarget !== null || providersInScreenshot.length === 0}
                onClick={() => void copyProviderCapture("all")}
                data-testid="tray-popup-copy-all"
                title={t.tray.copyAll}
              >
                <CameraIcon />
              </button>
              {primaryIssue ? (
                <span
                  className={`status status--${primaryIssue.status} tray-popup__title-status`}
                  title={providerIssues
                    .map((issue) => `${issue.provider.name}: ${t.tray.status[issue.status]}`)
                    .join("\n")}
                >
                  {t.tray.healthSummary(
                    primaryIssue.provider.name,
                    primaryIssue.status,
                    providerIssues.length - 1
                  )}
                </span>
              ) : null}
            </div>
          </div>
        </div>
        <AppUpdateNotice
          key={appUpdateNoticeSequence}
          animate={appUpdateNoticeSequence > 0}
          compact
          info={appUpdateInfo}
          onDismiss={dismissApplicationUpdate}
          onOpenUpdate={() => void openApplicationUpdate()}
        />
      </header>

      <div className="tray-popup__content">
        <div className="tray-popup__content-inner" ref={contentInnerRef}>
          {hasSnapshot && entries.length === 0 ? (
            <section className="tray-popup__empty">{t.tray.noProviders}</section>
          ) : null}

          {entries.length > 0 ? (
            <section
              className="tray-popup__provider-groups"
              aria-label={t.tray.quotaWindowsLabel}
              ref={providerGroupsRef}
            >
              {entries.map((entry) => (
                <TrayProviderGroup
                  key={entry.provider.id}
                  provider={entry.provider}
                  phase={entry.phase}
                  pending={entry.pending}
                  displayMode={displayMode}
                  lowQuotaWarningThreshold={lowQuotaWarningThreshold}
                  showCopyButton={
                    entry.provider.windows.length > 0 && !screenshotHiddenIds.has(entry.provider.id)
                  }
                  copyDisabled={capturingTarget !== null}
                  copyBusy={capturingTarget === entry.provider.id}
                  onCopy={onCopyProvider}
                  onRegister={registerProviderRef}
                  t={t}
                />
              ))}
            </section>
          ) : null}
        </div>
      </div>
      <button
        aria-label={t.tray.resize}
        className="tray-popup__resize-handle"
        data-testid="tray-popup-resize-handle"
        onMouseDown={onResizeHandleMouseDown}
        title={t.tray.resize}
        type="button"
      />
    </main>
  );
}
