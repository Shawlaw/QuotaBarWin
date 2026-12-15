import { useEffect, useMemo, useRef, useState } from "react";
import type {
  RemoteProviderCatalogEntry,
  RemoteProviderCatalogResult,
  RemoteProviderConfig,
  RemoteProviderRegistrySettings,
  RemoteProviderRegistrySource,
  RegistryMigrationResult
} from "../types";
import type { UpdateInfo } from "../lib/api";
import { mutationMessage } from "../lib/configMutation";
import { DEFAULT_REMOTE_PROVIDER_REGISTRY_URL } from "../lib/defaults";
import { useI18n } from "../i18n";

type RemoteProviderSettingsView = "add" | "sources";

type SourceCatalogEntry = RemoteProviderCatalogEntry & {
  sourceId: string;
  sourceName: string;
  sourceRegistryUrl: string;
  sourceCachedAt: string | null;
  sourceProxyUrl: string | null;
  sourceAutoUpdate: boolean;
};

type RemoteProviderSettingsProps = {
  view: RemoteProviderSettingsView;
  registrySettings: RemoteProviderRegistrySettings;
  installedProviders: RemoteProviderConfig[];
  updateInfo: Record<string, UpdateInfo>;
  managementMessage?: string | null;
  onRegistrySettingsChange: (settings: RemoteProviderRegistrySettings) => void;
  onPreviewRegistry: (
    url: string,
    proxyUrl: string | null,
    forceRefresh: boolean
  ) => Promise<RemoteProviderCatalogResult>;
  onInstallManifest: (
    url: string,
    checksum: string | null,
    proxyUrl: string | null,
    autoUpdate: boolean,
    registryUrl: string | null,
    catalogCachedAt: string | null
  ) => Promise<RemoteProviderConfig | null>;
  onConfigureProvider: (providerId: string) => void;
  onRemoveProvider: (providerId: string) => void;
  onApplyUpdate: (providerId: string) => void;
  onToggleProviderEnabled: (providerId: string, enabled: boolean) => void;
  onCheckUpdates: () => void;
  checkingUpdates: boolean;
  onMigrateSource: (
    url: string,
    proxyUrl: string | null
  ) => Promise<RegistryMigrationResult | null>;
  onOpenGuide: () => Promise<void>;
  onBackToSettings: () => void;
  onBackToAddProvider: () => void;
  onManageSources: () => void;
};

function normalizeSources(
  registrySettings: RemoteProviderRegistrySettings,
  projectMaintainedSourceName: string
): RemoteProviderRegistrySource[] {
  if (registrySettings.sources?.length) {
    return registrySettings.sources.map((source, index) => ({
      id: source.id || `source-${index + 1}`,
      name: source.name || `${projectMaintainedSourceName} ${index + 1}`,
      url: source.url ?? "",
      providerProxyUrl: source.providerProxyUrl ?? null,
      autoUpdate: source.autoUpdate ?? registrySettings.autoUpdate,
      enabled: source.enabled ?? true
    }));
  }

  return [
    {
      id: "official",
      name: projectMaintainedSourceName,
      url: registrySettings.registryUrl ?? DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      providerProxyUrl: registrySettings.providerProxyUrl ?? null,
      autoUpdate: registrySettings.autoUpdate,
      enabled: true
    }
  ];
}

function sourceProxy(source: RemoteProviderRegistrySource): string | null {
  return source.providerProxyUrl?.trim() || null;
}

function sourceAutoUpdate(source: RemoteProviderRegistrySource): boolean {
  return source.autoUpdate ?? true;
}

function sourceFingerprint(sources: RemoteProviderRegistrySource[]): string {
  return JSON.stringify(
    sources.map((source) => ({
      id: source.id,
      url: source.url,
      proxy: source.providerProxyUrl ?? null,
      enabled: source.enabled
    }))
  );
}

export function RemoteProviderSettings({
  view,
  registrySettings,
  installedProviders,
  updateInfo,
  managementMessage,
  onRegistrySettingsChange,
  onPreviewRegistry,
  onInstallManifest,
  onConfigureProvider,
  onRemoveProvider,
  onApplyUpdate,
  onToggleProviderEnabled,
  onCheckUpdates,
  checkingUpdates,
  onMigrateSource,
  onOpenGuide,
  onBackToSettings,
  onBackToAddProvider,
  onManageSources
}: RemoteProviderSettingsProps) {
  const { t } = useI18n();
  const sources = useMemo(
    () => normalizeSources(registrySettings, t.remoteProviders.projectMaintainedSource),
    [registrySettings, t.remoteProviders.projectMaintainedSource]
  );
  const enabledSources = sources.filter(
    (source) => source.enabled && source.url.trim()
  );
  const defaultInstallSource = enabledSources[0] ?? sources[0];
  const defaultInstallProxy = defaultInstallSource ? sourceProxy(defaultInstallSource) : null;
  const defaultInstallAutoUpdate = defaultInstallSource
    ? sourceAutoUpdate(defaultInstallSource)
    : true;
  const [catalog, setCatalog] = useState<SourceCatalogEntry[]>([]);
  const [catalogLoading, setCatalogLoading] = useState(false);
  const [catalogMessage, setCatalogMessage] = useState<string | null>(null);
  const [catalogCacheMessage, setCatalogCacheMessage] = useState<string | null>(null);
  const [installingKey, setInstallingKey] = useState<string | null>(null);
  const [manifestUrl, setManifestUrl] = useState("");
  const [manifestChecksum, setManifestChecksum] = useState("");
  const [directInstallLoading, setDirectInstallLoading] = useState(false);
  const [pendingMigration, setPendingMigration] = useState<RemoteProviderRegistrySource | null>(null);
  const [migratingSourceId, setMigratingSourceId] = useState<string | null>(null);
  const [installMessage, setInstallMessage] = useState<string | null>(null);
  const [accountError, setAccountError] = useState<{
    providerId: string;
    message: string;
  } | null>(null);
  const catalogRequestId = useRef(0);
  const catalogSourceFingerprint = sourceFingerprint(sources);
  const installBusy = installingKey !== null || directInstallLoading;

  function persistSources(nextSources: RemoteProviderRegistrySource[]) {
    const primary = nextSources[0];
    onRegistrySettingsChange({
      ...registrySettings,
      registryUrl: primary?.url ?? null,
      providerProxyUrl: primary?.providerProxyUrl ?? null,
      autoUpdate: primary?.autoUpdate ?? registrySettings.autoUpdate,
      sources: nextSources
    });
  }

  function updateSource(
    sourceId: string,
    patch: Partial<RemoteProviderRegistrySource>
  ) {
    persistSources(
      sources.map((source) =>
        source.id === sourceId ? { ...source, ...patch } : source
      )
    );
  }

  function addSource() {
    persistSources([
      ...sources,
      {
        id: `source-${Date.now().toString(36)}`,
        name: `${t.remoteProviders.customSource} ${sources.length + 1}`,
        url: "",
        providerProxyUrl: null,
        autoUpdate: registrySettings.autoUpdate,
        enabled: true
      }
    ]);
  }

  function removeSource(sourceId: string) {
    if (sources.length <= 1) {
      return;
    }
    persistSources(sources.filter((source) => source.id !== sourceId));
  }

  async function loadCatalog(forceRefresh = false) {
    const requestId = ++catalogRequestId.current;
    const isLatestRequest = () => requestId === catalogRequestId.current;

    if (enabledSources.length === 0) {
      if (isLatestRequest()) {
        setCatalog([]);
        setCatalogLoading(false);
        setCatalogCacheMessage(null);
        setCatalogMessage(t.remoteProviders.noCatalogProviders);
      }
      return;
    }

    setCatalogLoading(true);
    setCatalogMessage(null);
    setCatalogCacheMessage(null);
    try {
      const sourceResults = await Promise.all(
        enabledSources.map(async (source) => {
          try {
            const result = await onPreviewRegistry(
              source.url.trim(),
              sourceProxy(source),
              forceRefresh
            );
            return { source, result, error: null as string | null };
          } catch (error) {
            return {
              source,
              result: null as RemoteProviderCatalogResult | null,
              error:
                error instanceof Error
                  ? error.message
                  : t.remoteProviders.catalogLoadFailed
            };
          }
        })
      );

      if (!isLatestRequest()) {
        return;
      }

      const loadErrors = sourceResults
        .filter((result) => result.error)
        .map((result) =>
          t.remoteProviders.sourceLoadError(
            result.source.name || result.source.url,
            result.error ?? t.remoteProviders.catalogLoadFailed
          )
        );
      const refreshErrors = sourceResults
        .filter((result) => result.result?.refreshError)
        .map((result) =>
          t.remoteProviders.sourceCacheRefreshError(
            result.source.name || result.source.url,
            result.result?.refreshError ?? t.remoteProviders.catalogLoadFailed
          )
        );
      const cacheNotices = sourceResults
        .filter((result) => result.result?.fromCache)
        .map((result) => {
          const cachedAt = result.result?.cachedAt;
          const parsedDate = cachedAt ? new Date(cachedAt) : null;
          const formattedCachedAt = parsedDate
            ? Number.isNaN(parsedDate.getTime())
              ? cachedAt ?? ""
              : parsedDate.toLocaleString()
            : "";
          return t.remoteProviders.cachedCatalog(
            result.source.name || result.source.url,
            formattedCachedAt
          );
        });
      const loadedEntries: SourceCatalogEntry[] = sourceResults.flatMap(
        ({ source, result }) =>
          (result?.entries ?? []).map((entry) => ({
            ...entry,
            sourceId: source.id,
            sourceName: source.name || source.url,
            sourceRegistryUrl: source.url.trim(),
            sourceCachedAt: result?.cachedAt ?? null,
            sourceProxyUrl: sourceProxy(source),
            sourceAutoUpdate: sourceAutoUpdate(source)
          }))
      );
      const sourceNamesByProviderId = new Map<string, Set<string>>();
      for (const entry of loadedEntries) {
        const names = sourceNamesByProviderId.get(entry.id) ?? new Set<string>();
        names.add(entry.sourceName);
        sourceNamesByProviderId.set(entry.id, names);
      }
      const entriesWithConflicts = loadedEntries.map((entry) => {
        const sourceNames = Array.from(
          sourceNamesByProviderId.get(entry.id) ?? []
        );
        if (sourceNames.length <= 1) {
          return entry;
        }
        return {
          ...entry,
          error:
            entry.error ??
            t.remoteProviders.sourceConflict(entry.id, sourceNames.join(", "))
        };
      });

      setCatalog(entriesWithConflicts);
      setCatalogCacheMessage(cacheNotices.join(" · ") || null);
      setCatalogMessage(
        [
          ...loadErrors,
          ...refreshErrors,
          entriesWithConflicts.length === 0
            ? t.remoteProviders.noCatalogProviders
            : null
        ]
          .filter(Boolean)
          .join(" · ") || null
      );
    } finally {
      if (isLatestRequest()) {
        setCatalogLoading(false);
      }
    }
  }

  useEffect(() => {
    if (view === "add") {
      void loadCatalog();
      return () => {
        // Invalidate a request that outlives this view or source configuration.
        catalogRequestId.current += 1;
      };
    }
    catalogRequestId.current += 1;
    // Loading is intentionally tied to source fields, so returning from source
    // management reflects the latest draft without an extra click.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view, catalogSourceFingerprint]);

  // The registry preview's counts are from the time of that request. Use the
  // current config so the catalog updates when an instance is removed here.
  function countInstalledAccounts(entry: SourceCatalogEntry) {
    return installedProviders.filter(
      (provider) => provider.id === entry.id || provider.manifestUrl === entry.providerUrl
    ).length;
  }

  async function installFromCatalog(entry: SourceCatalogEntry, installedCount: number) {
    setInstallMessage(null);
    setAccountError(null);
    setInstallingKey(`${entry.sourceId}:${entry.id}`);
    try {
      const installed = await onInstallManifest(
        entry.providerUrl,
        entry.checksum ?? null,
        entry.sourceProxyUrl,
        entry.sourceAutoUpdate,
        entry.sourceRegistryUrl,
        entry.sourceCachedAt
      );
      if (!installed) {
        return;
      }
      setInstallMessage(
        installedCount > 0
          ? t.remoteProviders.accountAdded
          : t.remoteProviders.providerInstalled
      );
    } catch (error) {
      setInstallMessage(mutationMessage(error, t.remoteProviders.installProviderFailed));
    } finally {
      setInstallingKey(null);
    }
  }

  async function addAccountForInstalled(
    provider: RemoteProviderConfig,
    catalogEntry: SourceCatalogEntry | undefined
  ) {
    setInstallMessage(null);
    setAccountError(null);
    setInstallingKey(`installed:${provider.id}`);
    try {
      await onInstallManifest(
        provider.manifestUrl,
        catalogEntry?.checksum ?? null,
        catalogEntry ? catalogEntry.sourceProxyUrl : defaultInstallProxy,
        catalogEntry ? catalogEntry.sourceAutoUpdate : defaultInstallAutoUpdate,
        catalogEntry?.sourceRegistryUrl ?? null,
        catalogEntry?.sourceCachedAt ?? null
      );
    } catch (error) {
      setAccountError({
        providerId: provider.id,
        message: mutationMessage(error, t.remoteProviders.installProviderFailed)
      });
    } finally {
      setInstallingKey(null);
    }
  }

  async function installDirectManifest() {
    const trimmedUrl = manifestUrl.trim();
    if (!trimmedUrl) {
      return;
    }

    setInstallMessage(null);
    setAccountError(null);
    setDirectInstallLoading(true);
    try {
      const installed = await onInstallManifest(
        trimmedUrl,
        manifestChecksum.trim() || null,
        defaultInstallProxy,
        defaultInstallAutoUpdate,
        null,
        null
      );
      if (!installed) {
        return;
      }
      setManifestUrl("");
      setManifestChecksum("");
      setInstallMessage(t.remoteProviders.providerInstalled);
      await loadCatalog();
    } catch (error) {
      setInstallMessage(mutationMessage(error, t.remoteProviders.installProviderFailed));
    } finally {
      setDirectInstallLoading(false);
    }
  }

  async function migrateSource(source: RemoteProviderRegistrySource) {
    if (!source.url.trim()) {
      return;
    }

    setInstallMessage(null);
    setMigratingSourceId(source.id);
    try {
      const result = await onMigrateSource(source.url.trim(), sourceProxy(source));
      if (!result) {
        return;
      }
      setInstallMessage(
        t.remoteProviders.migrateSourceResult(
          result.migrated.length,
          result.skipped.length,
          result.failed.length
        )
      );
    } catch (error) {
      setInstallMessage(
        error instanceof Error ? error.message : t.remoteProviders.failedToMigrateSource
      );
    } finally {
      setMigratingSourceId(null);
    }
  }

  if (view === "sources") {
    return (
      <section
        className="provider-subpage"
        aria-label={t.remoteProviders.manageSourcesTitle}
        data-testid="provider-source-page"
      >
        <div className="settings-section-title provider-subpage__title">
          <h3>{t.remoteProviders.manageSourcesTitle}</h3>
          <div className="settings-section-actions">
            <button
              type="button"
              className="button-secondary"
              onClick={onBackToAddProvider}
            >
              {t.remoteProviders.backToAddProvider}
            </button>
            <button
              type="button"
              className="button-secondary"
              onClick={() => void onOpenGuide()}
              data-testid="open-remote-provider-guide"
            >
              {t.remoteProviders.openGuide}
            </button>
          </div>
        </div>

        <section className="remote-provider-source">
          <div className="settings-section-title">
            <h3>{t.remoteProviders.sourceSettings}</h3>
            <button
              type="button"
              className="button-secondary"
              onClick={addSource}
              data-testid="add-provider-source"
            >
              {t.remoteProviders.addSource}
            </button>
          </div>
          <div className="provider-source-list">
            {sources.map((source, index) => (
              <article className="remote-provider-item" key={source.id}>
                <div className="settings-grid provider-source-form">
                  <label>
                    {t.remoteProviders.sourceName}
                    <input
                      data-testid={`provider-source-name-${source.id}`}
                      type="text"
                      value={source.name}
                      onChange={(event) =>
                        updateSource(source.id, {
                          name: event.currentTarget.value
                        })
                      }
                    />
                  </label>
                  <label>
                    {t.remoteProviders.sourceUrl}
                    <input
                      data-testid={
                        index === 0
                          ? "remote-provider-url-input"
                          : `provider-source-url-${source.id}`
                      }
                      type="text"
                      value={source.url}
                      onChange={(event) =>
                        updateSource(source.id, {
                          url: event.currentTarget.value
                        })
                      }
                      placeholder={t.remoteProviders.registryUrlPlaceholder}
                    />
                  </label>
                  <label>
                    {t.remoteProviders.providerProxyUrl}
                    <input
                      data-testid={
                        index === 0
                          ? "remote-provider-proxy-url-input"
                          : `provider-source-proxy-${source.id}`
                      }
                      type="text"
                      value={source.providerProxyUrl ?? ""}
                      onChange={(event) =>
                        updateSource(source.id, {
                          providerProxyUrl: event.currentTarget.value
                        })
                      }
                      placeholder={t.remoteProviders.providerProxyPlaceholder}
                    />
                  </label>
                  <div className="provider-source-toggles">
                    <label className="checkbox-row settings-toggle-row">
                      <input
                        type="checkbox"
                        checked={source.enabled}
                        onChange={(event) =>
                          updateSource(source.id, {
                            enabled: event.currentTarget.checked
                          })
                        }
                      />
                      {t.remoteProviders.sourceEnabled}
                    </label>
                    <label className="checkbox-row settings-toggle-row">
                      <input
                        type="checkbox"
                        checked={sourceAutoUpdate(source)}
                        onChange={(event) =>
                          updateSource(source.id, {
                            autoUpdate: event.currentTarget.checked
                          })
                        }
                      />
                      {t.remoteProviders.autoUpdateWhenAvailable}
                    </label>
                  </div>
                </div>
                <div className="remote-provider-actions">
                  <button
                    type="button"
                    className="button-secondary button-compact"
                    disabled={!source.url.trim() || migratingSourceId === source.id}
                    onClick={() => setPendingMigration(source)}
                    data-testid={`migrate-provider-source-${source.id}`}
                  >
                    {migratingSourceId === source.id
                      ? t.remoteProviders.migratingSource
                      : t.remoteProviders.migrateSource}
                  </button>
                  <button
                    type="button"
                    className="button-danger button-compact"
                    onClick={() => removeSource(source.id)}
                    disabled={sources.length <= 1}
                  >
                    {t.remoteProviders.removeSource}
                  </button>
                </div>
              </article>
            ))}
          </div>
        </section>
        {installMessage ? <div className="settings-message">{installMessage}</div> : null}
      {pendingMigration ? (
        <div className="dialog-overlay" role="presentation">
          <section
            className="dialog"
            role="dialog"
            aria-modal="true"
            aria-labelledby="migrate-source-confirm-title"
          >
            <h3 id="migrate-source-confirm-title">{t.remoteProviders.migrateSourceConfirmTitle}</h3>
            <p>{t.remoteProviders.migrateSourceConfirm(pendingMigration.name || pendingMigration.url)}</p>
            <div className="dialog-actions">
              <button
                type="button"
                className="button-secondary"
                onClick={() => setPendingMigration(null)}
              >
                {t.settings.cancel}
              </button>
              <button
                type="button"
                className="button-primary"
                data-testid="confirm-migrate-source"
                onClick={() => {
                  const source = pendingMigration;
                  setPendingMigration(null);
                  if (source) {
                    void migrateSource(source);
                  }
                }}
              >
                {t.remoteProviders.migrateSource}
              </button>
            </div>
          </section>
        </div>
      ) : null}
      </section>
    );
  }

  return (
    <section
      className="provider-subpage"
      aria-label={t.remoteProviders.addTitle}
      data-testid="add-provider-page"
    >
      <div className="settings-section-title provider-subpage__title">
        <h3>{t.remoteProviders.addTitle}</h3>
        <div className="settings-section-actions">
          <button
            type="button"
            className="button-secondary"
            onClick={onBackToSettings}
          >
            {t.remoteProviders.backToSettings}
          </button>
          <button
            type="button"
            className="button-secondary"
            onClick={() => void onOpenGuide()}
            data-testid="open-remote-provider-guide"
          >
            {t.remoteProviders.openGuide}
          </button>
        </div>
      </div>

      <div className="settings-warning remote-provider-security-warning" role="note">
        <strong>{t.remoteProviders.securityNoticeLead}</strong>{" "}
        {t.remoteProviders.securityNoticeBody}
      </div>

      <section
        className="remote-provider-source"
        aria-labelledby="installed-providers-title"
        data-testid="installed-providers-section"
      >
        <div className="settings-section-title">
          <h3 id="installed-providers-title">{t.remoteProviders.installedProviders}</h3>
          <div className="settings-section-actions">
            <span>{t.remoteProviders.installedCount(installedProviders.length)}</span>
            {installedProviders.length > 0 ? (
              <button
                type="button"
                className="button-secondary button-compact"
                data-testid="installed-providers-check-updates"
                disabled={checkingUpdates}
                onClick={onCheckUpdates}
              >
                {checkingUpdates
                  ? t.remoteProviders.checkingUpdates
                  : t.remoteProviders.checkUpdates}
              </button>
            ) : null}
          </div>
        </div>
        {managementMessage ? (
          <div className="settings-message" role="status">{managementMessage}</div>
        ) : null}
        {installedProviders.length === 0 ? (
          <p className="settings-empty">{t.remoteProviders.noRemoteProvidersInstalled}</p>
        ) : (
          <ul className="remote-provider-list provider-catalog-list">
            {installedProviders.map((provider) => {
              const setupState = provider.setupState ?? "ready";
              const catalogEntry = catalog.find(
                (entry) => entry.providerUrl === provider.manifestUrl && !entry.error
              );
              const addingAccount = installingKey === `installed:${provider.id}`;
              const sourceLabel = catalogEntry
                ? t.remoteProviders.installedSourceCatalog
                : /^https?:\/\//.test(provider.manifestUrl.trim())
                  ? t.remoteProviders.installedSourceUrl
                  : t.remoteProviders.installedSourceLocal;

              return (
                <li
                  className="remote-provider-item"
                  key={provider.id}
                  data-testid={`installed-provider-${provider.id}`}
                >
                  <div className="remote-provider-summary remote-provider-summary--installed">
                    <div className="remote-provider-identity">
                      <strong title={provider.name}>{provider.name}</strong>
                      <span>{provider.id}</span>
                      <div className="remote-provider-badges">
                        {provider.version ? <span>{provider.version}</span> : null}
                        <span>{sourceLabel}</span>
                        <span>
                          {setupState === "pending"
                            ? t.providerSetup.statePending
                            : setupState === "unverified"
                              ? t.providerSetup.stateUnverified
                              : t.providerSetup.stateReady}
                        </span>
                      </div>
                    </div>
                    <label className="checkbox-row settings-toggle-row">
                      <input
                        type="checkbox"
                        data-testid={`installed-provider-enabled-${provider.id}`}
                        aria-label={`${t.remoteProviders.sourceEnabled} · ${provider.name}`}
                        checked={provider.enabled}
                        onChange={(event) =>
                          onToggleProviderEnabled(provider.id, event.currentTarget.checked)
                        }
                      />
                      {t.remoteProviders.sourceEnabled}
                    </label>
                  </div>
                  <div className="remote-provider-actions">
                    <button
                      type="button"
                      className="button-secondary button-compact"
                      data-testid={`installed-provider-setup-${provider.id}`}
                      onClick={() => onConfigureProvider(provider.id)}
                    >
                      {setupState === "pending"
                        ? t.providerSetup.completeSetup
                        : setupState === "unverified"
                          ? t.providerSetup.testConfiguration
                          : t.providerSetup.configure}
                    </button>
                    <button
                      type="button"
                      className="button-secondary button-compact"
                      data-testid={`installed-provider-add-account-${provider.id}`}
                      disabled={installBusy}
                      onClick={() => void addAccountForInstalled(provider, catalogEntry)}
                    >
                      {addingAccount
                        ? t.remoteProviders.addingAccount
                        : t.remoteProviders.addAccount}
                    </button>
                    {updateInfo[provider.id]?.available ? (
                      <button
                        type="button"
                        className="button-secondary button-compact"
                        data-testid={`installed-provider-apply-update-${provider.id}`}
                        onClick={() => onApplyUpdate(provider.id)}
                      >
                        {t.remoteProviders.applyUpdate}
                      </button>
                    ) : null}
                    <button
                      type="button"
                      className="button-secondary button-compact"
                      data-testid={`installed-provider-remove-${provider.id}`}
                      onClick={() => onRemoveProvider(provider.id)}
                    >
                      {t.settings.remove}
                    </button>
                  </div>
                  {accountError?.providerId === provider.id ? (
                    <div className="settings-message" role="alert">{accountError.message}</div>
                  ) : null}
                </li>
              );
            })}
          </ul>
        )}
      </section>

      <section className="remote-provider-source">
        <div className="settings-section-title">
          <h3>{t.remoteProviders.recommendedProviders}</h3>
          <div className="settings-section-actions">
            <button
              type="button"
              className="button-secondary"
              onClick={() => void loadCatalog(true)}
              disabled={catalogLoading}
            >
              {catalogLoading ? t.remoteProviders.loading : t.remoteProviders.refreshCatalog}
            </button>
            <button
              type="button"
              className="button-secondary"
              onClick={onManageSources}
            >
              {t.remoteProviders.manageSources}
            </button>
          </div>
        </div>

        <div className="source-summary">
          <span>{t.remoteProviders.sourceSummary}</span>
          <code title={enabledSources.map((source) => source.url).join("\n")}>
            {t.remoteProviders.enabledSourcesCount(enabledSources.length)}
            {enabledSources.length > 0
              ? ` · ${enabledSources.map((source) => source.name).join(", ")}`
              : ""}
          </code>
        </div>

        {catalogCacheMessage ? (
          <div className="source-cache-status" role="status">{catalogCacheMessage}</div>
        ) : null}
        {catalogMessage ? (
          <div className="settings-message">{catalogMessage}</div>
        ) : null}
        {catalogLoading ? <div className="settings-message" role="status">{t.remoteProviders.loading}</div> : null}
        {installMessage ? (
          <div className="settings-message">{installMessage}</div>
        ) : null}

        <ul className="remote-provider-list provider-catalog-list">
          {catalog.map((entry) => {
            const installedCount = countInstalledAccounts(entry);
            const isInstalled = installedCount > 0;
            const installKey = `${entry.sourceId}:${entry.id}`;
            const disabled = Boolean(entry.error) || installBusy;

            return (
              <li className="remote-provider-item" key={`${entry.sourceId}:${entry.providerUrl}`}>
                <div className="remote-provider-summary">
                  <div className="remote-provider-identity">
                    <strong>{entry.displayName}</strong>
                    <span>{entry.description ?? entry.id}</span>
                  </div>
                  <div className="remote-provider-badges">
                    <span>{entry.sourceName}</span>
                    {entry.version ? <span>{entry.version}</span> : null}
                    <span>
                      {isInstalled
                        ? t.remoteProviders.installedAccounts(installedCount)
                        : entry.id}
                    </span>
                  </div>
                  <button
                    type="button"
                    className="button-secondary button-compact"
                    disabled={disabled}
                    onClick={() => void installFromCatalog(entry, installedCount)}
                  >
                    {installingKey === installKey
                      ? isInstalled
                        ? t.remoteProviders.addingAccount
                        : t.remoteProviders.loading
                      : isInstalled
                        ? t.remoteProviders.addAccount
                        : t.remoteProviders.installProvider}
                  </button>
                </div>
                {entry.error ? (
                  <div className="field-error">{entry.error}</div>
                ) : null}
              </li>
            );
          })}
        </ul>
      </section>

      <section className="remote-provider-source">
        <div className="settings-section-title">
          <h3>{t.remoteProviders.customInstall}</h3>
        </div>
        <div className="settings-grid provider-manifest-form">
          <label>
            {t.remoteProviders.manifestInstallUrl}
            <input
              data-testid="remote-provider-manifest-url-input"
              type="text"
              value={manifestUrl}
              onChange={(event) => setManifestUrl(event.currentTarget.value)}
              placeholder={t.remoteProviders.manifestUrlPlaceholder}
            />
          </label>
          <label>
            {t.remoteProviders.manifestChecksum}
            <input
              data-testid="remote-provider-manifest-checksum-input"
              type="text"
              value={manifestChecksum}
              onChange={(event) => setManifestChecksum(event.currentTarget.value)}
              placeholder={t.remoteProviders.manifestChecksumPlaceholder}
            />
          </label>
          <button
            type="button"
            className="button-secondary"
            onClick={() => void installDirectManifest()}
            disabled={installBusy || !manifestUrl.trim()}
            data-testid="install-remote-provider-manifest"
          >
            {directInstallLoading
              ? t.remoteProviders.loading
              : t.remoteProviders.installFromManifest}
          </button>
        </div>
      </section>
    </section>
  );
}
