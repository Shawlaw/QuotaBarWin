import { memo, useState } from "react";
import type {
  ProviderDiagnostics,
  ProviderSnapshot,
  QuotaWindow,
  RefreshInstancePhase
} from "../types";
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
import { useI18n } from "../i18n";
import { ProgressBar } from "./ProgressBar";

type ProviderCardProps = {
  provider: ProviderSnapshot;
  displayMode?: DisplayMode;
  lowQuotaWarningThreshold?: number;
  /**
   * Phase of the provider's refresh instance in the authoritative view. Every
   * prop is a primitive (or the structurally shared `provider` row) so the
   * memoized card only re-renders when its own data or phase changed.
   */
  phase?: RefreshInstancePhase;
  /** The backend holds no accepted row for this instance: show "—" placeholders. */
  placeholder?: boolean;
  onRefresh?: (providerId: string) => void;
};

const MAX_COLLAPSED_WINDOWS = 4;

/** Placeholder shown for a window while the instance has no accepted data. */
const PENDING_VALUE = "—";

export const ProviderCard = memo(function ProviderCard({
  provider,
  displayMode = "remaining",
  lowQuotaWarningThreshold = 20,
  phase = "idle",
  placeholder = false,
  onRefresh
}: ProviderCardProps) {
  const { t } = useI18n();
  const [statusOpen, setStatusOpen] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const refreshedAt = provider.updatedAt ?? provider.diagnostics?.checkedAt ?? null;
  const effectiveStatus = calculateProviderStatus(provider, lowQuotaWarningThreshold);
  const statusLabel = t.providerCard.statusLabel(effectiveStatus);
  // A placeholder has no diagnostics to show, so its status is not a toggle.
  const canOpenStatus =
    !placeholder &&
    (effectiveStatus === "warning" || effectiveStatus === "error" || effectiveStatus === "stale");
  const hiddenWindowCount = Math.max(0, provider.windows.length - MAX_COLLAPSED_WINDOWS);
  const visibleWindows = expanded
    ? provider.windows
    : provider.windows.slice(0, MAX_COLLAPSED_WINDOWS);
  // Cached values stay visible while the instance is queued or running; the
  // refresh button is the only hint, so no card grows for a transient status.
  const isBusy = phase === "queued" || phase === "running";
  const phaseLabel = phase === "queued" ? t.providerCard.queued : t.providerCard.refreshing;
  // An instance without a row cannot report an error message: the failure is
  // known only from its outcome.
  const missingDataError = placeholder && effectiveStatus === "error";

  return (
    <article
      className={`provider-card provider-card--${effectiveStatus}${isBusy ? " provider-card--refreshing" : ""}${placeholder ? " provider-card--placeholder" : ""}`}
      data-testid={`provider-card-${provider.id}`}
      aria-busy={isBusy || undefined}
    >
      <div className="provider-card__header">
        <div>
          <h2>{provider.name}</h2>
          <p>
            {refreshedAt
              ? t.providerCard.lastUpdated(
                  formatShortDateTime(refreshedAt) ?? t.globalStatus.recently
                )
              : t.providerCard.providerSource(provider.source)}
          </p>
        </div>
        <div className="provider-card__badges">
          {canOpenStatus ? (
            <button
              type="button"
              className={`status status--${effectiveStatus} status-button`}
              onClick={() => setStatusOpen((current) => !current)}
              data-testid={`provider-status-${provider.id}`}
            >
              {statusLabel}
            </button>
          ) : (
            <span className={`status status--${effectiveStatus}`} data-testid={`provider-status-${provider.id}`}>
              {statusLabel}
            </span>
          )}
          {onRefresh ? (
            <button
              type="button"
              className="button-secondary button-compact provider-card__refresh"
              onClick={() => onRefresh(provider.id)}
              aria-busy={isBusy || undefined}
              title={isBusy ? phaseLabel : undefined}
              data-testid={`provider-refresh-${provider.id}`}
            >
              {phase === "queued" ? t.providerCard.queued : phase === "running" ? t.providerCard.refreshing : t.providerCard.refresh}
            </button>
          ) : null}
        </div>
      </div>
      {missingDataError ? (
        <p className="provider-error">{t.globalStatus.refreshFailed(provider.name)}</p>
      ) : provider.error ? (
        <p className="provider-error">
          {effectiveStatus === "stale"
            ? t.providerCard.showingCachedDataPrefix
            : t.providerCard.refreshFailedPrefix}
          {provider.error}
        </p>
      ) : null}
      {statusOpen ? <StatusDetails error={provider.error} diagnostics={provider.diagnostics} /> : null}
      <div className="window-list">
        {placeholder ? (
          <PendingQuotaWindow providerId={provider.id} phase={phase} hint={isBusy ? phaseLabel : null} />
        ) : visibleWindows.length > 0 ? (
          visibleWindows.map((window) => (
            <QuotaWindowRow
              key={window.id}
              providerId={provider.id}
              providerName={provider.name}
              window={window}
              displayMode={displayMode}
              lowQuotaWarningThreshold={lowQuotaWarningThreshold}
            />
          ))
        ) : (
          <p className="provider-empty">{t.providerCard.noQuotaWindows}</p>
        )}
      </div>
      {hiddenWindowCount > 0 ? (
        <button
          type="button"
          className="button-ghost quota-more-button"
          onClick={() => setExpanded((current) => !current)}
        >
          {expanded ? t.providerCard.showLess : t.providerCard.moreQuotaWindows(hiddenWindowCount)}
        </button>
      ) : null}
    </article>
  );
});

/**
 * Local placeholder for an instance without accepted data: unknown values
 * ("—"), no progress bar and no percentage, with the same lines as a real
 * window so the card keeps its height when the data arrives.
 */
function PendingQuotaWindow({
  providerId,
  phase,
  hint
}: {
  providerId: string;
  phase: RefreshInstancePhase;
  hint: string | null;
}) {
  return (
    <section
      className="quota-window quota-window--unknown quota-window--pending"
      data-testid={`quota-row-${providerId}-pending`}
      data-phase={phase}
    >
      <div className="quota-window__meta">
        <strong>{PENDING_VALUE}</strong>
        <span>{PENDING_VALUE}</span>
      </div>
      <div className="quota-window__details">{hint ?? PENDING_VALUE}</div>
      <div className="progress-block quota-window__placeholder-track" aria-hidden="true" />
    </section>
  );
}

function QuotaWindowRow({
  providerId,
  providerName,
  window,
  displayMode,
  lowQuotaWarningThreshold
}: {
  providerId: string;
  providerName: string;
  window: QuotaWindow;
  displayMode: DisplayMode;
  lowQuotaWarningThreshold: number;
}) {
  const { t } = useI18n();
  const displayedPercent = displayPercentForWindow(window, displayMode);
  const amountDetail = formatAmountDetail(window);
  const opacityPercent =
    window.remainingPercent !== null && window.remainingPercent !== undefined
      ? window.remainingPercent
      : window.usedPercent !== null && window.usedPercent !== undefined
        ? 100 - window.usedPercent
        : null;
  const status = windowStatus(window, lowQuotaWarningThreshold);
  const now = new Date();
  const resetText = formatQuotaReset(window, now, t);
  const resetTooltip = formatQuotaResetTooltip(window, now);

  return (
    <section
      className={`quota-window quota-window--${status}`}
      data-testid={`quota-row-${providerId}-${window.id}`}
      title={amountDetail ?? undefined}
    >
      <div className="quota-window__meta">
        <strong>{window.label}</strong>
        <span className={status === "warning" ? "quota-window__warning" : undefined}>
          {formatDisplayValue(window, displayMode, t)}
        </span>
      </div>
      {resetText ? (
        <div className="quota-window__details" title={resetTooltip ?? undefined}>{resetText}</div>
      ) : amountDetail ? null : (
        <div className="quota-window__details">{t.providerCard.noResetTime}</div>
      )}
      {displayedPercent !== null ? (
        <ProgressBar
          percent={displayedPercent}
          opacityPercent={opacityPercent}
          label={`${providerName} ${window.label} ${displayMode}`}
          tone={status === "warning" ? "warning" : "normal"}
        />
      ) : (
        <div className="quota-window__no-progress">{t.providerCard.progressUnavailable}</div>
      )}
    </section>
  );
}

function StatusDetails({
  error,
  diagnostics
}: {
  error?: string | null;
  diagnostics?: ProviderDiagnostics | null;
}) {
  const { t } = useI18n();
  const messages = diagnostics?.messages ?? [];

  return (
    <div className="status-details" role="status">
      {error ? <p>{error}</p> : null}
      {messages.length > 0 ? (
        <ul>
          {messages.map((message) => (
            <li key={message}>{message}</li>
          ))}
        </ul>
      ) : null}
      {diagnostics ? (
        <dl>
          {diagnostics.exitCode !== null && diagnostics.exitCode !== undefined ? (
            <>
              <dt>{t.providerCard.exitCode}</dt>
              <dd>{diagnostics.exitCode}</dd>
            </>
          ) : null}
          {diagnostics.durationMs !== null && diagnostics.durationMs !== undefined ? (
            <>
              <dt>{t.providerCard.duration}</dt>
              <dd>{diagnostics.durationMs}ms</dd>
            </>
          ) : null}
          {diagnostics.stderr ? (
            <>
              <dt>stderr</dt>
              <dd>{diagnostics.stderr}</dd>
            </>
          ) : null}
        </dl>
      ) : null}
    </div>
  );
}
