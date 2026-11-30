import { useI18n } from "../i18n";
import { visibleAppVersion } from "../lib/appVersion";

type HeaderProps = {
  activeView: "overview" | "settings" | "events";
  appVersion: string;
  /**
   * True while any refresh round is still running. The button keeps the
   * existing busy look, but stays enabled: a click while a round is active
   * joins it through the shared coordinator instead of starting a second run,
   * and never blocks the other header actions.
   */
  isRefreshing: boolean;
  onOpenOverview: () => void;
  onOpenEvents: () => void;
  onRefresh: () => void;
  onOpenSettings: () => void;
  onOpenGithub: () => void;
};

export function Header({
  activeView,
  appVersion,
  isRefreshing,
  onOpenOverview,
  onOpenEvents,
  onRefresh,
  onOpenSettings,
  onOpenGithub
}: HeaderProps) {
  const { t } = useI18n();
  const appVersionLabel = visibleAppVersion(appVersion);

  return (
    <header className="app-header">
      <div className="app-header__title">
        <h1>QuotaBarWin</h1>
        {appVersionLabel ? (
          <span className="app-header__app-version" title={t.app.versionTitle(appVersion)}>
            {appVersionLabel}
          </span>
        ) : null}
      </div>
      <div className="header-actions">
        <button
          type="button"
          data-testid="open-overview"
          className={activeView === "overview" ? "button-secondary" : undefined}
          onClick={onOpenOverview}
        >
          {t.header.overview}
        </button>
        <button
          type="button"
          data-testid="open-settings"
          className={activeView === "settings" ? "button-secondary" : undefined}
          onClick={onOpenSettings}
        >
          {t.header.settings}
        </button>
        <button
          type="button"
          data-testid="open-events"
          className={activeView === "events" ? "button-secondary" : undefined}
          onClick={onOpenEvents}
        >
          {t.header.events}
        </button>
        <button
          type="button"
          data-testid="global-refresh"
          className={`button-refresh${isRefreshing ? " button-refresh--busy" : ""}`}
          onClick={onRefresh}
          aria-busy={isRefreshing || undefined}
        >
          <span className="button-refresh__text">
            {isRefreshing ? t.header.refreshing : t.header.refresh}
          </span>
        </button>
        <button
          type="button"
          className="github-link"
          onClick={onOpenGithub}
        >
          GitHub
        </button>
      </div>
    </header>
  );
}
