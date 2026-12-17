import { useEffect, useMemo, useRef, useState } from "react";
import type { I18nCatalog } from "../i18n";
import type {
  ProviderInstallSource,
  RegistryMigrationResult,
  RegistryMigrationTarget,
  RemoteProviderCatalogResult,
  RemoteProviderConfig,
  RemoteProviderManifest,
  RemoteProviderRegistrySettings,
  RemoteProviderRegistrySource
} from "../types";
import type { UpdateInfo } from "../lib/api";
import {
  buildCatalogGroups,
  buildProviderCatalog,
  filterCatalogGroups,
  findMigrationTargets,
  normalizeProviderSources,
  type AccountOrigin,
  type CatalogProviderGroup,
  type CatalogSourceOption,
  type InstalledProviderGroup,
  type MigrationTarget,
  type NormalizedRegistrySource,
  type ProviderSourceLoad
} from "../lib/providerCatalog";
import { mutationMessage } from "../lib/configMutation";
import { useI18n } from "../i18n";
import {
  providerCatalogCopy,
  type ProviderCatalogCopy
} from "../i18n/providerCatalog";
import { RegistrySourceManager } from "./RegistrySourceManager";

type RemoteProviderSettingsView = "add" | "sources";

type SourceLoadState = {
  /** Registry URL this load belongs to; results never leak across a URL edit. */
  registryUrl: string;
  result: RemoteProviderCatalogResult | null;
  error: string | null;
  loading: boolean;
  loaded: boolean;
};

type SourceBadgeStatus = "ok" | "cache" | "stale" | "error" | "disabled" | "loading";

type SourceNotice = {
  kind: "error" | "warning" | "info";
  text: string;
};

type SourceSection = {
  source: NormalizedRegistrySource;
  entries: AssignedCatalogGroup[];
  offeredCount: number;
  loading: boolean;
  badge: SourceBadgeStatus;
  notice: SourceNotice | null;
  allInstalled: boolean;
  viewStatus: ProviderCatalogStatus;
};

type ProviderCatalogStatus = "ok" | "cache" | "error" | "disabled" | "unconfigured" | "idle";

type AssignedCatalogGroup = {
  group: CatalogProviderGroup;
  installOption: CatalogSourceOption | null;
  ownerSourceId: string;
  visibleOptions: CatalogSourceOption[];
};

type GroupSourceIssue = {
  label: string;
  hint: string;
  error: string | null;
};

type RelinkDialog = {
  group: InstalledProviderGroup;
  candidates: MigrationTarget[];
};

type RemoteProviderSettingsProps = {
  view: RemoteProviderSettingsView;
  registrySettings: RemoteProviderRegistrySettings;
  installedProviders: RemoteProviderConfig[];
  installedManifests: Record<string, RemoteProviderManifest | null>;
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
  onApplyUpdates: (providerIds: string[]) => void;
  onCheckUpdates: (refreshCatalog: () => Promise<void>) => void;
  checkingUpdates: boolean;
  onMigrateSource: (
    url: string,
    proxyUrl: string | null,
    targets: RegistryMigrationTarget[]
  ) => Promise<RegistryMigrationResult | null>;
  onOpenGuide: () => Promise<void>;
  onBackToSettings: () => void;
  onBackToAddProvider: () => void;
  onManageSources: () => void;
};

function errorMessage(error: unknown, fallback: string): string {
  if (error instanceof Error && error.message.trim()) {
    return error.message;
  }
  if (typeof error === "string" && error.trim()) {
    return error;
  }
  return fallback;
}

function manifestKey(manifestUrl: string): string {
  return (manifestUrl ?? "").trim();
}

function isHttpUrl(manifestUrl: string): boolean {
  return /^https?:\/\//i.test(manifestKey(manifestUrl));
}

function formatCachedAt(cachedAt: string | null): string {
  if (!cachedAt) {
    return "";
  }
  const parsed = new Date(cachedAt);
  if (Number.isNaN(parsed.getTime())) {
    return cachedAt;
  }
  return parsed.toLocaleString();
}

function sourceFingerprint(sources: NormalizedRegistrySource[]): string {
  return JSON.stringify(
    sources.map((source) => ({
      id: source.id,
      url: source.url,
      proxy: source.providerProxyUrl,
      enabled: source.enabled
    }))
  );
}

function nextSourceToken(tokens: Map<string, number>, sourceId: string): number {
  const token = (tokens.get(sourceId) ?? 0) + 1;
  tokens.set(sourceId, token);
  return token;
}

function migrationTargetKey(target: Pick<MigrationTarget, "sourceId" | "manifestUrl">): string {
  return `${target.sourceId}|${target.manifestUrl}`;
}

function resolveSourceForInstall(
  installSource: ProviderInstallSource | null,
  sources: NormalizedRegistrySource[]
): NormalizedRegistrySource | undefined {
  if (!installSource || installSource.type !== "registry") {
    return undefined;
  }
  // The saved registry URL is authoritative. A matching id at another URL is a
  // changed source address and must never be silently rebound to these
  // accounts. An id without a saved URL cannot bind an install either.
  const registryUrl = installSource.registryUrl?.trim() || "";
  if (!registryUrl) {
    return undefined;
  }
  return sources.find((source) => source.url === registryUrl);
}

function setupSummaryFor(group: InstalledProviderGroup, t: I18nCatalog): string {
  const stateLabel = (state: string) =>
    state === "pending"
      ? t.providerSetup.statePending
      : state === "unverified"
        ? t.providerSetup.stateUnverified
        : t.providerSetup.stateReady;
  const states: Array<"pending" | "unverified" | "ready"> = [
    "pending",
    "unverified",
    "ready"
  ];
  const counts = new Map<string, number>();
  for (const account of group.accounts) {
    const state = account.provider.setupState ?? "ready";
    counts.set(state, (counts.get(state) ?? 0) + 1);
  }
  const present = states.filter((state) => counts.has(state));
  return present.length === 1
    ? stateLabel(present[0])
    : present.map((state) => `${stateLabel(state)} ${counts.get(state)}`).join(" · ");
}

function sourceNameForGroup(
  group: InstalledProviderGroup,
  t: I18nCatalog,
  copy: ProviderCatalogCopy
): string {
  if (group.sourceName) {
    return group.sourceName;
  }
  if (group.sourceUrl && group.sourceKind !== "custom" && group.sourceKind !== "local" && group.sourceKind !== "unconfirmed") {
    return group.sourceUrl;
  }
  if (group.sourceKind === "local") {
    return t.remoteProviders.installedSourceLocal;
  }
  if (group.sourceKind === "custom") {
    return t.remoteProviders.installedSourceUrl;
  }
  if (group.sourceKind === "unconfirmed") {
    return isHttpUrl(group.manifestUrl)
      ? t.remoteProviders.installedSourceUrl
      : t.remoteProviders.installedSourceLocal;
  }
  if (group.sourceKind === "deleted") {
    return copy.sourceMissing;
  }
  return group.sourceUrl || copy.sourceMissing;
}

type LocalInstalledDetails = {
  /** Accounts whose locally installed manifest is not loaded yet. */
  missingManifestIds: string[];
  permissionsUnion: string[];
  permissionsDiffer: boolean;
  permissionsKnown: boolean;
  versionLabel: string | null;
};

/**
 * The "current" side of the re-link dialog describes what each account is
 * actually installed with on this machine. Never use the remote catalog here:
 * it may already describe a newer manifest or another source, which would
 * misrepresent the permissions the installed scripts were granted.
 */
function localInstalledDetails(
  group: InstalledProviderGroup,
  installedManifests: Record<string, RemoteProviderManifest | null>
): LocalInstalledDetails {
  const missingManifestIds: string[] = [];
  const permissionSets: string[][] = [];
  const versions: string[] = [];

  for (const account of group.accounts) {
    const manifest = installedManifests[account.providerId] ?? null;
    const version =
      manifest?.version?.trim() || account.provider.version?.trim() || "";
    if (version && !versions.includes(version)) {
      versions.push(version);
    }
    if (!manifest) {
      missingManifestIds.push(account.providerId);
      continue;
    }
    permissionSets.push(Array.from(new Set(manifest.permissions ?? [])));
  }

  const permissionsUnion: string[] = [];
  for (const permissions of permissionSets) {
    for (const permission of permissions) {
      if (!permissionsUnion.includes(permission)) {
        permissionsUnion.push(permission);
      }
    }
  }
  const signatures = new Set(
    permissionSets.map((permissions) => [...permissions].sort().join("\u0000"))
  );
  const hasMissing = missingManifestIds.length > 0;
  return {
    missingManifestIds,
    permissionsUnion,
    permissionsDiffer:
      !hasMissing && permissionSets.length > 1 && signatures.size > 1,
    permissionsKnown: !hasMissing,
    versionLabel:
      versions.length > 0 ? versions.join(" · ") : group.versions.join(" · ") || null
  };
}

export function RemoteProviderSettings({
  view,
  registrySettings,
  installedProviders,
  installedManifests,
  updateInfo,
  managementMessage,
  onRegistrySettingsChange,
  onPreviewRegistry,
  onInstallManifest,
  onApplyUpdates,
  onCheckUpdates,
  checkingUpdates,
  onMigrateSource,
  onOpenGuide,
  onBackToSettings,
  onBackToAddProvider,
  onManageSources
}: RemoteProviderSettingsProps) {
  const { t, language } = useI18n();
  const copy = providerCatalogCopy(language);

  const sources = useMemo(
    () =>
      normalizeProviderSources(
        registrySettings,
        t.remoteProviders.projectMaintainedSource,
        t.remoteProviders.customSource
      ),
    [
      registrySettings,
      t.remoteProviders.projectMaintainedSource,
      t.remoteProviders.customSource
    ]
  );
  const enabledSources = sources.filter((source) => source.enabled && source.url);
  const defaultInstallSource = enabledSources[0] ?? sources[0];
  const defaultInstallAutoUpdate = defaultInstallSource?.autoUpdate ?? true;

  const [sourceLoads, setSourceLoads] = useState<Record<string, SourceLoadState>>({});
  const [installingKey, setInstallingKey] = useState<string | null>(null);
  const [manifestUrl, setManifestUrl] = useState("");
  const [manifestChecksum, setManifestChecksum] = useState("");
  const [directInstallLoading, setDirectInstallLoading] = useState(false);
  const [installMessage, setInstallMessage] = useState<string | null>(null);
  const [installedNotice, setInstalledNotice] = useState<string | null>(null);
  const [accountError, setAccountError] = useState<{
    groupKey: string;
    message: string;
  } | null>(null);
  const [searchQuery, setSearchQuery] = useState("");
  const [sourceFilter, setSourceFilter] = useState("all");
  const [collapsedSources, setCollapsedSources] = useState<Record<string, boolean>>({});
  const [pendingUpdateIds, setPendingUpdateIds] = useState<string[] | null>(null);
  const [relinkGroupKey, setRelinkGroupKey] = useState<string | null>(null);
  const [relinkTargetKey, setRelinkTargetKey] = useState<string | null>(null);
  const [relinking, setRelinking] = useState(false);

  const catalogEpochRef = useRef(0);
  const sourceRequestTokens = useRef(new Map<string, number>());
  const catalogSourceFingerprint = sourceFingerprint(sources);
  const installBusy = installingKey !== null || directInstallLoading;
  const hasAccounts = installedProviders.length > 0;

  function persistSources(nextSources: RemoteProviderRegistrySource[]) {
    const primary = nextSources[0];
    onRegistrySettingsChange({
      ...registrySettings,
      registryUrl: primary?.url || null,
      providerProxyUrl: primary?.providerProxyUrl ?? null,
      autoUpdate: primary?.autoUpdate ?? registrySettings.autoUpdate,
      sources: nextSources
    });
  }

  function isSourceLoading(
    source: NormalizedRegistrySource,
    state: SourceLoadState | undefined
  ): boolean {
    if (!source.enabled || !source.url) {
      return false;
    }
    if (!state || state.registryUrl !== source.url) {
      return true;
    }
    return state.loading || (!state.loaded && !state.result && !state.error);
  }

  const catalogLoading = enabledSources.some((source) =>
    isSourceLoading(source, sourceLoads[source.id])
  );

  const catalogLoads = useMemo(() => {
    const loads: Record<string, ProviderSourceLoad> = {};
    for (const source of sources) {
      const state = sourceLoads[source.id];
      if (!state || state.registryUrl !== source.url) {
        // A previous load for another URL (even under the same source id) must
        // never be shown or reported as the new source's catalog.
        continue;
      }
      loads[source.id] = { result: state.result, error: state.error };
    }
    return loads;
  }, [sources, sourceLoads]);

  const catalogView = useMemo(
    () =>
      buildProviderCatalog({
        sources,
        loads: catalogLoads,
        providers: installedProviders,
        updateInfo,
        installedManifests
      }),
    [
      sources,
      catalogLoads,
      installedProviders,
      updateInfo,
      installedManifests
    ]
  );

  const sourceViewById = useMemo(
    () => new Map(catalogView.sources.map((source) => [source.id, source])),
    [catalogView.sources]
  );
  const originByProviderId = useMemo(
    () => new Map(catalogView.accountOrigins.map((origin) => [origin.providerId, origin])),
    [catalogView.accountOrigins]
  );

  useEffect(() => {
    if (view === "add") {
      const epoch = ++catalogEpochRef.current;
      void loadCatalog(false, epoch);
      return () => {
        catalogEpochRef.current += 1;
      };
    }
    catalogEpochRef.current += 1;
    return () => {
      catalogEpochRef.current += 1;
    };
    // Loading is tied to source fields, so returning from source management
    // reflects the latest draft without an extra click.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view, catalogSourceFingerprint]);

  async function loadCatalog(
    force = false,
    epoch = catalogEpochRef.current
  ): Promise<void> {
    const currentSources = sources;

    setSourceLoads((previous) => {
      const next: Record<string, SourceLoadState> = {};
      for (const source of currentSources) {
        const prior = previous[source.id];
        const fetchable = source.enabled && Boolean(source.url);
        const sameUrl = fetchable && prior?.registryUrl === source.url;
        next[source.id] = {
          registryUrl: source.url,
          result: sameUrl ? prior?.result ?? null : null,
          error: null,
          loading: false,
          loaded: false
        };
      }
      return next;
    });

    // Reuse the single-source refresh (token + epoch guarded) for every source.
    // Each source publishes its own result as soon as it resolves, so one slow
    // source never delays showing the others.
    await Promise.all(
      currentSources.map((source) => refreshSource(source, force, epoch))
    );
  }

  async function refreshSource(
    source: NormalizedRegistrySource,
    force = true,
    epoch = catalogEpochRef.current
  ): Promise<void> {
    if (epoch !== catalogEpochRef.current || !source.enabled || !source.url) {
      return;
    }
    const token = nextSourceToken(sourceRequestTokens.current, source.id);

    setSourceLoads((previous) => {
      const current = previous[source.id];
      const sameUrl = current?.registryUrl === source.url;
      return {
        ...previous,
        [source.id]: {
          registryUrl: source.url,
          result: sameUrl ? current?.result ?? null : null,
          error: null,
          loading: true,
          loaded: sameUrl ? current?.loaded ?? false : false
        }
      };
    });

    try {
      const result = await onPreviewRegistry(
        source.url,
        source.providerProxyUrl,
        force
      );
      if (
        epoch !== catalogEpochRef.current ||
        sourceRequestTokens.current.get(source.id) !== token
      ) {
        return;
      }
      setSourceLoads((previous) => {
        const current = previous[source.id];
        if (!current || current.registryUrl !== source.url) {
          return previous;
        }
        return {
          ...previous,
          [source.id]: {
            registryUrl: source.url,
            result,
            error: null,
            loading: false,
            loaded: true
          }
        };
      });
    } catch (error) {
      if (
        epoch !== catalogEpochRef.current ||
        sourceRequestTokens.current.get(source.id) !== token
      ) {
        return;
      }
      const message = errorMessage(error, t.remoteProviders.catalogLoadFailed);
      setSourceLoads((previous) => {
        const current = previous[source.id];
        if (!current || current.registryUrl !== source.url) {
          return previous;
        }
        return {
          ...previous,
          [source.id]: {
            registryUrl: source.url,
            result: current.result,
            error: message,
            loading: false,
            loaded: true
          }
        };
      });
    }
  }

  function restoreCatalogSource(source: NormalizedRegistrySource) {
    if (!source.url) {
      return;
    }
    persistSources(
      sources.map((item) =>
        item.id === source.id ? { ...item, enabled: true } : item
      )
    );
    setInstalledNotice(null);
    setInstallMessage(copy.restoredSourceMessage(source.name || source.url));
  }

  function restoreInfoForGroup(
    group: InstalledProviderGroup
  ): { id: string | null; name: string; url: string } | null {
    if (group.sourceState === "registryDisabled") {
      const matched = sources.find((source) => source.id === group.sourceId);
      const url = matched?.url || group.sourceUrl || "";
      if (!url) {
        return null;
      }
      return {
        id: matched?.id ?? group.sourceId ?? null,
        name: matched?.name || group.sourceName || url,
        url
      };
    }
    if (group.sourceKind !== "deleted") {
      return null;
    }
    const saved = group.accounts[0]?.installSource;
    if (!saved || saved.type !== "registry") {
      return null;
    }
    const url = saved.registryUrl?.trim() || "";
    if (!url) {
      return null;
    }
    return {
      id: saved.registryId?.trim() || null,
      name: saved.registryName?.trim() || url,
      url
    };
  }

  function restoreGroupSource(group: InstalledProviderGroup) {
    const restore = restoreInfoForGroup(group);
    if (!restore) {
      return;
    }
    const restoredUrl = restore.url.trim();
    const existing = sources.find(
      (source) =>
        (restore.id && source.id === restore.id) ||
        source.url === restoredUrl
    );
    let next: NormalizedRegistrySource[];
    if (existing) {
      next = sources.map((source) =>
        source.id === existing.id
          ? { ...source, enabled: true, url: source.url || restoredUrl }
          : source
      );
    } else {
      const baseId = restore.id || "restored-source";
      let id = baseId;
      let suffix = 2;
      while (sources.some((source) => source.id === id)) {
        id = `${baseId}-${suffix++}`;
      }
      next = [
        ...sources,
        {
          id,
          name: restore.name || restoredUrl,
          url: restoredUrl,
          providerProxyUrl: null,
          autoUpdate: registrySettings.autoUpdate,
          enabled: true
        }
      ];
    }
    persistSources(next);
    setInstallMessage(null);
    setAccountError(null);
    setInstalledNotice(copy.restoredSourceMessage(restore.name || restoredUrl));
  }

  async function installFromCatalog(
    group: CatalogProviderGroup,
    option: CatalogSourceOption
  ) {
    setInstallMessage(null);
    setInstalledNotice(null);
    setAccountError(null);
    const key = `catalog:${option.sourceId}:${group.manifestUrl}`;
    setInstallingKey(key);
    try {
      const installed = await onInstallManifest(
        group.manifestUrl,
        option.checksum ?? null,
        option.proxyUrl,
        option.autoUpdate,
        option.registryUrl,
        option.cachedAt
      );
      if (!installed) {
        return;
      }
      setInstallMessage(
        group.accountCount > 0
          ? t.remoteProviders.accountAdded
          : t.remoteProviders.providerInstalled
      );
    } catch (error) {
      setInstallMessage(
        mutationMessage(error, t.remoteProviders.installProviderFailed)
      );
    } finally {
      setInstallingKey(null);
    }
  }

  async function addAccountForInstalled(group: InstalledProviderGroup) {
    setInstallMessage(null);
    setInstalledNotice(null);
    setAccountError(null);
    setInstallingKey(`installed:${group.key}`);
    try {
      const firstOrigin = group.accounts[0];
      const first = firstOrigin?.provider;
      if (!first || !firstOrigin) {
        return;
      }
      const installSource = first.installSource ?? null;
      let checksum: string | null = null;
      let proxy: string | null = null;
      let autoUpdate: boolean = first.autoUpdate;
      let resolvedRegistryUrl: string | null = null;
      let cachedAt: string | null = null;

      if (installSource?.type === "registry") {
        // Keep the saved registry URL even when its source is gone or moved:
        // only an exact URL match may contribute a same-source snapshot,
        // proxy, or auto-update preference. Never re-pair by id alone.
        resolvedRegistryUrl = installSource.registryUrl?.trim() || null;
        const matchedSource = resolveSourceForInstall(installSource, sources);
        const snapshotEntry = matchedSource
          ? catalogView.entries.find(
              (entry) =>
                !entry.error &&
                manifestKey(entry.providerUrl) === group.manifestUrl &&
                (entry.sourceId === matchedSource.id ||
                  entry.sourceRegistryUrl === matchedSource.url)
            )
          : undefined;
        autoUpdate =
          snapshotEntry?.sourceAutoUpdate ??
          matchedSource?.autoUpdate ??
          first.autoUpdate;
        if (snapshotEntry) {
          checksum = snapshotEntry.checksum?.trim() || null;
          proxy = snapshotEntry.sourceProxyUrl;
          // The same-source snapshot is verified: reuse its cache timestamp so
          // adding an account can work offline. Without it, let the backend use
          // the network via a null token.
          cachedAt = snapshotEntry.sourceCachedAt ?? null;
        } else {
          proxy = matchedSource?.providerProxyUrl ?? null;
        }
      } else if (installSource?.type === "local" || installSource?.type === "url") {
        // Explicit local paths and custom URLs stay direct installs: no
        // registry URL, no catalog snapshot, and no unrelated source proxy.
        checksum = null;
        proxy = null;
        autoUpdate = first.autoUpdate;
      } else {
        // Legacy accounts installed before origins were persisted. Only the
        // catalog's unique URL-based inference may bind them to a source; an
        // unconfirmed account must not borrow the first matching entry.
        const inferredSource =
          firstOrigin.state === "registryInferred" && firstOrigin.sourceId
            ? sources.find((source) => source.id === firstOrigin.sourceId)
            : undefined;
        if (inferredSource) {
          const snapshotEntry = catalogView.entries.find(
            (entry) =>
              !entry.error &&
              manifestKey(entry.providerUrl) === group.manifestUrl &&
              (entry.sourceId === inferredSource.id ||
                entry.sourceRegistryUrl === inferredSource.url)
          );
          resolvedRegistryUrl = inferredSource.url;
          if (snapshotEntry) {
            checksum = snapshotEntry.checksum?.trim() || null;
            proxy = snapshotEntry.sourceProxyUrl;
            autoUpdate = snapshotEntry.sourceAutoUpdate;
            cachedAt = snapshotEntry.sourceCachedAt ?? null;
          } else {
            proxy = inferredSource.providerProxyUrl;
            autoUpdate = inferredSource.autoUpdate;
          }
        } else {
          checksum = null;
          proxy = null;
          autoUpdate = first.autoUpdate;
        }
      }

      const installed = await onInstallManifest(
        group.manifestUrl,
        checksum,
        proxy,
        autoUpdate,
        resolvedRegistryUrl,
        cachedAt
      );
      if (!installed) {
        return;
      }
      setInstalledNotice(t.remoteProviders.accountAdded);
    } catch (error) {
      setAccountError({
        groupKey: group.key,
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
    setInstalledNotice(null);
    setAccountError(null);
    setDirectInstallLoading(true);
    try {
      const installed = await onInstallManifest(
        trimmedUrl,
        manifestChecksum.trim() || null,
        null,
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
      setInstallMessage(
        mutationMessage(error, t.remoteProviders.installProviderFailed)
      );
    } finally {
      setDirectInstallLoading(false);
    }
  }

  function openRelinkDialog(group: InstalledProviderGroup) {
    const candidates = findMigrationTargets(
      group,
      catalogView.entries,
      sources,
      catalogView.sources
    );
    setRelinkGroupKey(group.key);
    setRelinkTargetKey(candidates.length > 0 ? migrationTargetKey(candidates[0]) : null);
  }

  async function confirmRelink(target: MigrationTarget, group: InstalledProviderGroup) {
    if (relinking) {
      return;
    }
    setRelinkGroupKey(null);
    setRelinkTargetKey(null);
    setRelinking(true);
    setInstalledNotice(null);
    setInstallMessage(null);
    try {
      const result = await onMigrateSource(
        target.registryUrl,
        target.proxyUrl,
        target.accountTargets
      );
      if (!result) {
        return;
      }
      const failed = result.failed.map((failure) => {
        const account = group.accounts.find(
          (item) => item.providerId === failure.id
        );
        return copy.relinkFailed(
          account
            ? `${t.providerSetup.accountName} · ${account.provider.name}`
            : failure.id,
          failure.error
        );
      });
      setInstalledNotice(
        [
          copy.relinkResult(
            result.migrated.length,
            result.skipped.length,
            result.failed.length
          ),
          ...failed
        ].join(" · ")
      );
    } catch (error) {
      setInstalledNotice(
        error instanceof Error
          ? error.message
          : t.remoteProviders.failedToMigrateSource
      );
    } finally {
      setRelinking(false);
    }
  }

  if (view === "sources") {
    return (
      <section
        className="provider-subpage"
        aria-label={t.remoteProviders.manageSourcesTitle}
        data-testid="provider-source-page"
      >
        <RegistrySourceManager
          // Keep the raw draft while editing: normalized sources trim values,
          // which would make trailing spaces impossible to type in a name or
          // local registry path. Legacy configs without `sources` still fall
          // back to the normalized single-source view.
          sources={registrySettings.sources ?? sources}
          installedProviders={installedProviders}
          installedManifests={installedManifests}
          // Source management has no catalog fetch of its own. Reuse the
          // entries already loaded on the Add page so a legacy account whose
          // unique source was inferred is counted in the removal impact list
          // without writing anything to the account.
          catalogEntries={catalogView.entries}
          onSourcesChange={persistSources}
          onTestSource={async (source) => {
            const url = source.url.trim();
            if (!url) {
              return { ok: false, message: copy.sourceUrlEmpty };
            }
            try {
              const result = await onPreviewRegistry(
                url,
                source.providerProxyUrl ?? null,
                true
              );
              if (result.refreshError) {
                return { ok: false, message: result.refreshError };
              }
              return { ok: true, entryCount: result.entries.length };
            } catch (error) {
              return {
                ok: false,
                message: errorMessage(error, t.remoteProviders.catalogLoadFailed)
              };
            }
          }}
          onOpenGuide={onOpenGuide}
          onBackToAddProvider={onBackToAddProvider}
          busy={installBusy}
        />
      </section>
    );
  }

  const activeSourceFilter =
    sourceFilter === "all" || sources.some((source) => source.id === sourceFilter)
      ? sourceFilter
      : "all";
  const filterSourceId = activeSourceFilter === "all" ? null : activeSourceFilter;
  const searchActive = searchQuery.trim().length > 0;
  // Two registries may cache different versions of the same manifest URL.
  // Show the exact snapshot used by the install button when a source is selected.
  const displayedGroups = filterSourceId
    ? buildCatalogGroups(
        catalogView.entries.filter((entry) => entry.sourceId === filterSourceId),
        installedProviders,
        updateInfo
      )
    : catalogView.groups;
  const filteredGroups = filterCatalogGroups(displayedGroups, searchQuery);

  const assignedGroups: AssignedCatalogGroup[] = filteredGroups.map((group) => {
    return {
      group,
      installOption: group.preferredSource,
      ownerSourceId: group.preferredSource?.sourceId ?? group.sources[0]?.sourceId ?? "",
      visibleOptions: group.sources
    };
  });
  const assignedBySource = new Map<string, AssignedCatalogGroup[]>();
  for (const assigned of assignedGroups) {
    const list = assignedBySource.get(assigned.ownerSourceId);
    if (list) {
      list.push(assigned);
    } else {
      assignedBySource.set(assigned.ownerSourceId, [assigned]);
    }
  }

  const visibleSources = filterSourceId
    ? sources.filter((source) => source.id === filterSourceId)
    : sources;

  const sourceSections: SourceSection[] = visibleSources.map((source) => {
    const view = sourceViewById.get(source.id);
    const state = sourceLoads[source.id];
    const loading = isSourceLoading(source, state);
    const viewStatus: ProviderCatalogStatus = view?.status ?? "idle";
    const entries = assignedBySource.get(source.id) ?? [];
    let badge: SourceBadgeStatus;
    if (!source.enabled) {
      badge = "disabled";
    } else if (viewStatus === "unconfigured") {
      badge = "error";
    } else if (viewStatus === "idle") {
      badge = "loading";
    } else if (viewStatus === "error") {
      badge = (view?.entries.length ?? 0) > 0 ? "stale" : "error";
    } else {
      badge = viewStatus;
    }

    let notice: SourceNotice | null = null;
    if (!source.enabled) {
      notice = null;
    } else if (viewStatus === "unconfigured") {
      notice = { kind: "error", text: copy.sourceUrlEmpty };
    } else if (viewStatus === "error") {
      const message =
        view?.error ||
        view?.refreshError ||
        t.remoteProviders.catalogLoadFailed;
      notice =
        (view?.entries.length ?? 0) > 0
          ? {
              kind: "warning",
              text: t.remoteProviders.sourceCacheRefreshError(
                source.name || source.url,
                message
              )
            }
          : {
              kind: "error",
              text: t.remoteProviders.sourceLoadError(
                source.name || source.url,
                message
              )
            };
    } else if (viewStatus === "cache") {
      notice = {
        kind: "info",
        text: t.remoteProviders.cachedCatalog(
          source.name || source.url,
          formatCachedAt(view?.cachedAt ?? null)
        )
      };
    }

    const offered = filteredGroups.filter((group) =>
      group.sources.some((option) => option.sourceId === source.id)
    );
    return {
      source,
      entries,
      offeredCount: offered.length,
      loading,
      badge,
      notice,
      allInstalled: offered.length > 0 && offered.every((group) => group.accountCount > 0),
      viewStatus
    };
  });

  const shownSections = searchActive
    ? sourceSections.filter(
        (section) =>
          section.offeredCount > 0 ||
          section.loading ||
          section.badge === "error" ||
          section.badge === "stale" ||
          section.badge === "disabled" ||
          section.viewStatus === "unconfigured"
      )
    : sourceSections;
  const noMatches = searchActive && filteredGroups.length === 0;
  const filterActive = searchActive || activeSourceFilter !== "all";

  function sourceStatusLabel(status: SourceBadgeStatus): string {
    switch (status) {
      case "ok":
        return copy.sourceStatusOk;
      case "cache":
        return copy.sourceStatusCache;
      case "stale":
        return copy.sourceStatusStale;
      case "error":
        return copy.sourceStatusError;
      case "disabled":
        return copy.sourceStatusDisabled;
      case "loading":
        return t.remoteProviders.loading;
      default:
        return copy.sourceStatusOk;
    }
  }

  const pendingUpdateOrigins: AccountOrigin[] =
    pendingUpdateIds === null
      ? []
      : pendingUpdateIds
          .map((providerId) => originByProviderId.get(providerId))
          .filter((origin): origin is AccountOrigin => Boolean(origin));
  const showApplyDialog =
    pendingUpdateIds !== null && pendingUpdateOrigins.length > 0;

  const relinkGroup = relinkGroupKey
    ? catalogView.installedGroups.find((group) => group.key === relinkGroupKey)
    : undefined;
  const relinkDialog: RelinkDialog | null = relinkGroup
    ? {
        group: relinkGroup,
        candidates: findMigrationTargets(
          relinkGroup,
          catalogView.entries,
          sources,
          catalogView.sources
        )
      }
    : null;
  const selectedRelinkTarget = relinkDialog
    ? relinkDialog.candidates.find(
        (target) => migrationTargetKey(target) === relinkTargetKey
      ) ??
      relinkDialog.candidates[0] ??
      null
    : null;
  const relinkLocalDetails = relinkDialog
    ? localInstalledDetails(relinkDialog.group, installedManifests)
    : null;

  function confirmPendingUpdates() {
    if (pendingUpdateOrigins.length === 0) {
      return;
    }
    const ids = pendingUpdateOrigins.map((origin) => origin.providerId);
    setPendingUpdateIds(null);
    onApplyUpdates(ids);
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
            data-testid={hasAccounts ? "installed-providers-check-updates" : undefined}
            disabled={checkingUpdates || installBusy || (!hasAccounts && catalogLoading)}
            onClick={() => {
              // A manual refresh can supersede the initial cache read. Only the
              // latest catalog request may publish its result.
              if (hasAccounts) {
                onCheckUpdates(() => loadCatalog(true));
              } else {
                void loadCatalog(true);
              }
            }}
          >
            {hasAccounts
              ? checkingUpdates
                ? t.remoteProviders.checkingUpdates
                : t.remoteProviders.refreshAndCheck
              : catalogLoading
                ? t.remoteProviders.loading
                : t.remoteProviders.refreshCatalog}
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
          <span>{t.remoteProviders.installedCount(installedProviders.length)}</span>
        </div>
        {managementMessage ? (
          <div className="settings-message" role="status">{managementMessage}</div>
        ) : null}
        {installedNotice ? (
          <div className="settings-message" role="status" data-testid="installed-provider-notice">
            {installedNotice}
          </div>
        ) : null}
        {installedProviders.length === 0 ? (
          <p className="settings-empty">{t.remoteProviders.noRemoteProvidersInstalled}</p>
        ) : (
          <ul className="remote-provider-list provider-catalog-list">
            {catalogView.installedGroups.map((group) => {
              const firstOrigin = group.accounts[0];
              const firstProvider = firstOrigin?.provider;
              const manifest = installedManifests[group.firstAccountId] ?? null;
              const manifestId = firstOrigin?.manifestId || group.firstAccountId;
              const sourceName = sourceNameForGroup(group, t, copy);
              const restore = restoreInfoForGroup(group);
              const sourceView = group.sourceId
                ? sourceViewById.get(group.sourceId)
                : undefined;

              let sourceIssue: GroupSourceIssue | null = null;
              if (group.sourceKind === "deleted" || group.sourceState === "registryDeleted") {
                sourceIssue = {
                  label: copy.sourceMissing,
                  hint: copy.installedSourceRemovedHint,
                  error: null
                };
              } else if (group.sourceState === "registryDisabled") {
                sourceIssue = {
                  label: copy.sourceDisabled,
                  hint: copy.installedSourceDisabledHint,
                  error: null
                };
              } else if (group.sourceKind === "addressChanged") {
                sourceIssue = {
                  label: copy.sourceAddressChanged,
                  hint: copy.installedSourceChangedHint,
                  error: null
                };
              } else if (
                group.sourceKind === "registry" &&
                (group.sourceState === "registry" || group.sourceState === "registryInferred") &&
                sourceView &&
                (sourceView.status === "error" || sourceView.status === "unconfigured")
              ) {
                sourceIssue = {
                  label: copy.sourceUnavailable,
                  hint: copy.installedSourceUnavailableHint,
                  error:
                    sourceView.error ||
                    sourceView.refreshError ||
                    (sourceView.status === "unconfigured" ? copy.sourceUrlEmpty : null)
                };
              } else if (group.sourceKind === "unconfirmed") {
                sourceIssue = {
                  label: copy.sourceUnconfirmed,
                  hint: copy.installedUnconfirmedHint,
                  error: null
                };
              }

              let listingIssue: GroupSourceIssue | null = null;
              if (!sourceIssue) {
                const observations = group.accounts.map(
                  (account) => catalogView.observations[account.providerId]
                );
                if (observations.some((item) => item?.status === "addressChanged")) {
                  listingIssue = {
                    label: copy.sourceListingAddressChanged,
                    hint: copy.installedAddressChangedHint,
                    error: null
                  };
                } else if (observations.some((item) => item?.status === "delisted")) {
                  listingIssue = {
                    label: copy.sourceListingDelisted,
                    hint: copy.installedDelistedHint,
                    error: null
                  };
                } else if (observations.some((item) => item?.status === "ambiguous")) {
                  listingIssue = {
                    label: copy.sourceListingAmbiguous,
                    hint: copy.installedAmbiguousHint,
                    error: null
                  };
                }
              }

              const migrationCandidates = findMigrationTargets(
                group,
                catalogView.entries,
                sources,
                catalogView.sources
              );
              const showRelink =
                migrationCandidates.length > 0 ||
                sourceIssue !== null ||
                listingIssue !== null;
              const pendingCount = group.updatableIds.length;
              const pendingNewVersions = Array.from(
                new Set(
                  group.updatableIds
                    .map((providerId) => updateInfo[providerId]?.newVersion?.trim())
                    .filter(
                      (version): version is string =>
                        Boolean(version) && !group.versions.includes(version as string)
                    )
                )
              );
              const addingAccount = installingKey === `installed:${group.key}`;

              return (
                <li
                  className="remote-provider-item remote-provider-installed-group"
                  key={group.key}
                  data-testid={`installed-provider-${group.firstAccountId}`}
                >
                  <div className="remote-provider-summary remote-provider-summary--installed">
                    <div className="remote-provider-identity">
                      <strong title={group.displayName}>{group.displayName}</strong>
                      {manifestId !== group.displayName ? (
                        <span>{manifestId}</span>
                      ) : null}
                      <div className="remote-provider-badges">
                        <span>{sourceName}</span>
                        <span>{t.remoteProviders.installedAccounts(group.accountCount)}</span>
                        {group.versions.length > 0 ? (
                          <span>{group.versions.join(" · ")}</span>
                        ) : null}
                        {sourceIssue || listingIssue ? null : (
                          <span>{setupSummaryFor(group, t)}</span>
                        )}
                        {pendingCount > 0 ? (
                          <span className="remote-provider-update">
                            {t.remoteProviders.updateAvailable}
                            {pendingNewVersions.length > 0
                              ? ` · ${pendingNewVersions.join(" / ")}`
                              : ""}
                          </span>
                        ) : null}
                      </div>
                    </div>
                  </div>

                  {sourceIssue ? (
                    <div
                      className="settings-warning provider-installed-source-warning"
                      role="status"
                      data-testid={`installed-provider-source-warning-${group.firstAccountId}`}
                      data-source-issue={group.sourceKind}
                    >
                      <strong>{sourceIssue.label}</strong> {sourceIssue.hint}
                      {sourceIssue.error ? (
                        <div className="field-error">{sourceIssue.error}</div>
                      ) : null}
                    </div>
                  ) : null}
                  {listingIssue ? (
                    <div
                      className="settings-warning provider-installed-source-warning"
                      role="status"
                      data-testid={`installed-provider-listing-warning-${group.firstAccountId}`}
                    >
                      <strong>{listingIssue.label}</strong> {listingIssue.hint}
                    </div>
                  ) : null}

                  {group.updateErrorIds.map((providerId) => {
                    const origin = originByProviderId.get(providerId);
                    const message = updateInfo[providerId]?.error?.trim();
                    return (
                      <div
                        className="field-error"
                        role="alert"
                        key={providerId}
                        data-testid={`installed-provider-update-error-${providerId}`}
                      >
                        {copy.updateCheckFailedFor(
                          `${t.providerSetup.accountName} · ${origin?.provider.name ?? providerId}`,
                          message || copy.updateCheckFailedGeneric
                        )}
                      </div>
                    );
                  })}
                  {accountError?.groupKey === group.key ? (
                    <div
                      className="settings-message"
                      role="alert"
                      data-testid={`installed-provider-add-account-error-${group.firstAccountId}`}
                    >
                      {accountError.message}
                    </div>
                  ) : null}

                  <div className="remote-provider-actions">
                    {restore ? (
                      <button
                        type="button"
                        className="button-secondary button-compact"
                        data-testid={`installed-provider-restore-source-${group.firstAccountId}`}
                        disabled={installBusy || checkingUpdates || relinking}
                        onClick={() => restoreGroupSource(group)}
                      >
                        {copy.restoreSource}
                      </button>
                    ) : null}
                    {showRelink ? (
                      <button
                        type="button"
                        className="button-secondary button-compact"
                        data-testid={`installed-provider-migrate-${group.firstAccountId}`}
                        disabled={installBusy || checkingUpdates || relinking}
                        onClick={() => openRelinkDialog(group)}
                      >
                        {copy.relinkSource}
                      </button>
                    ) : null}
                    <button
                      type="button"
                      className="button-secondary button-compact"
                      data-testid={`installed-provider-add-account-${group.firstAccountId}`}
                      disabled={installBusy || checkingUpdates || relinking}
                      onClick={() => void addAccountForInstalled(group)}
                    >
                      {addingAccount
                        ? t.remoteProviders.addingAccount
                        : t.remoteProviders.addAccount}
                    </button>
                    {pendingCount > 0 ? (
                      <button
                        type="button"
                        className="button-secondary button-compact"
                        data-testid={`installed-provider-apply-update-${group.firstAccountId}`}
                        disabled={installBusy || checkingUpdates || relinking}
                        onClick={() => setPendingUpdateIds([...group.updatableIds])}
                      >
                        {copy.updateProvider(pendingCount)}
                      </button>
                    ) : null}
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </section>

      <section
        className="remote-provider-source"
        aria-labelledby="recommended-providers-title"
      >
        <div className="settings-section-title">
          <h3 id="recommended-providers-title">{t.remoteProviders.recommendedProviders}</h3>
          <div className="settings-section-actions">
            <button
              type="button"
              className="button-secondary"
              onClick={onManageSources}
            >
              {t.remoteProviders.manageSources}
            </button>
          </div>
        </div>

        {sources.length === 0 ? (
          <p className="settings-empty" data-testid="provider-catalog-no-sources">
            {copy.noSources}
          </p>
        ) : (
          <>
            <div className="provider-catalog-toolbar">
              <input
                type="search"
                data-testid="provider-catalog-search"
                aria-label={copy.searchPlaceholder}
                placeholder={copy.searchPlaceholder}
                value={searchQuery}
                onChange={(event) => setSearchQuery(event.currentTarget.value)}
              />
              <label className="provider-catalog-toolbar__filter">
                <span>{copy.sourceFilterLabel}</span>
                <select
                  data-testid="provider-catalog-source-filter"
                  aria-label={copy.sourceFilterLabel}
                  value={activeSourceFilter}
                  onChange={(event) => setSourceFilter(event.currentTarget.value)}
                >
                  <option value="all">{copy.allSources}</option>
                  {sources.map((source) => (
                    <option key={source.id} value={source.id}>
                      {source.name || source.url || source.id}
                    </option>
                  ))}
                </select>
              </label>
              {filterActive ? (
                <button
                  type="button"
                  className="button-secondary button-compact"
                  data-testid="clear-provider-catalog-filters"
                  onClick={() => {
                    setSearchQuery("");
                    setSourceFilter("all");
                  }}
                >
                  {copy.clearFilters}
                </button>
              ) : (
                <span aria-hidden="true" />
              )}
            </div>

            {installMessage ? (
              <div className="settings-message" role="status">{installMessage}</div>
            ) : null}
            {noMatches ? (
              <div className="settings-empty" role="status" data-testid="provider-catalog-empty">
                {copy.noMatchingProviders}
              </div>
            ) : null}

            <div className="provider-catalog-sources">
              {shownSections.map((section) => {
                const { source, entries, offeredCount, loading, badge, notice } = section;
                const collapsed = collapsedSources[source.id] ?? false;
                const showEmpty =
                  offeredCount === 0 &&
                  !loading &&
                  source.enabled &&
                  Boolean(source.url) &&
                  badge !== "error" &&
                  badge !== "stale" &&
                  badge !== "disabled" &&
                  section.viewStatus !== "unconfigured";

                return (
                  <section
                    className="provider-catalog-source"
                    key={source.id}
                    data-testid={`provider-source-group-${source.id}`}
                  >
                    <div className="provider-catalog-source__header">
                      <button
                        type="button"
                        className="provider-catalog-source__toggle"
                        data-testid={`provider-source-toggle-${source.id}`}
                        aria-expanded={!collapsed}
                        aria-label={
                          collapsed
                            ? copy.expandSource(source.name || source.url || source.id)
                            : copy.collapseSource(source.name || source.url || source.id)
                        }
                        onClick={() =>
                          setCollapsedSources((previous) => ({
                            ...previous,
                            [source.id]: !collapsed
                          }))
                        }
                      >
                        <span className="provider-catalog-source__chevron" aria-hidden="true">
                          {collapsed ? "▸" : "▾"}
                        </span>
                        <span>{source.name || source.url || source.id}</span>
                      </button>
                      <div className="remote-provider-badges">
                        <span>{sourceStatusLabel(badge)}</span>
                        <span>{copy.sourceProvidersCount(offeredCount)}</span>
                        {section.allInstalled ? <span>{copy.allInstalled}</span> : null}
                      </div>
                      <div className="provider-catalog-source__actions">
                        {!source.enabled && source.url ? (
                          <button
                            type="button"
                            className="button-secondary button-compact"
                            data-testid={`restore-provider-source-${source.id}`}
                            disabled={installBusy || checkingUpdates}
                            onClick={() => restoreCatalogSource(source)}
                          >
                            {copy.restoreSource}
                          </button>
                        ) : null}
                        {source.enabled && source.url ? (
                          <button
                            type="button"
                            className="button-secondary button-compact"
                            data-testid={`refresh-provider-source-${source.id}`}
                            disabled={loading || installBusy || checkingUpdates}
                            onClick={() => void refreshSource(source)}
                          >
                            {loading ? copy.refreshingSource : copy.refreshSource}
                          </button>
                        ) : null}
                      </div>
                    </div>

                    {collapsed ? null : (
                      <div className="provider-catalog-source__body">
                        {!source.enabled ? (
                          <div className="source-cache-status">
                            {copy.sourceDisabledHint}
                          </div>
                        ) : null}
                        {notice ? (
                          <div
                            className={
                              notice.kind === "error"
                                ? "field-error"
                                : notice.kind === "warning"
                                  ? "source-cache-status provider-catalog-notice--warning"
                                  : "source-cache-status"
                            }
                            role={notice.kind === "error" ? "alert" : "status"}
                            data-testid={`provider-source-notice-${source.id}`}
                          >
                            {notice.text}
                          </div>
                        ) : null}

                        {offeredCount > entries.length ? (
                          <button
                            type="button"
                            className="button-secondary button-compact"
                            data-testid={`show-shared-providers-${source.id}`}
                            onClick={() => setSourceFilter(source.id)}
                          >
                            {copy.showSharedProviders(offeredCount - entries.length)}
                          </button>
                        ) : null}
                        {entries.length > 0 ? (
                          <ul className="remote-provider-list provider-catalog-list">
                            {entries.map(({ group, installOption, ownerSourceId, visibleOptions }) => {
                              const installing = Boolean(
                                installOption &&
                                  installingKey ===
                                    `catalog:${installOption.sourceId}:${group.manifestUrl}`
                              );
                              const disabled =
                                installBusy ||
                                checkingUpdates ||
                                !installOption ||
                                Boolean(installOption.error) ||
                                Boolean(group.error);
                              const showError = group.error;

                              return (
                                <li
                                  className="remote-provider-item"
                                  key={`${ownerSourceId}:${group.key}`}
                                  data-testid={`provider-catalog-entry-${ownerSourceId}-${group.id}`}
                                >
                                  <div className="remote-provider-summary">
                                    <div className="remote-provider-identity">
                                      <strong>{group.displayName}</strong>
                                      <span>{group.description ?? group.id}</span>
                                      {group.updateCount > 0 ? (
                                        <button
                                          type="button"
                                          className="button-secondary button-compact remote-provider-update"
                                          data-testid={`catalog-updates-${ownerSourceId}-${group.id}`}
                                          disabled={installBusy || checkingUpdates}
                                          onClick={() =>
                                            setPendingUpdateIds([...group.updateAccountIds])
                                          }
                                        >
                                          {t.remoteProviders.accountsWithUpdates(group.updateCount)} ↑
                                        </button>
                                      ) : group.upToDate ? (
                                        <span>{t.remoteProviders.upToDate}</span>
                                      ) : null}
                                    </div>
                                    <div className="remote-provider-badges">
                                      {visibleOptions.map((option) => (
                                        <span key={option.sourceId}>{option.sourceName}</span>
                                      ))}
                                      {group.version ? <span>{group.version}</span> : null}
                                      <span>
                                        {group.accountCount > 0
                                          ? t.remoteProviders.installedAccounts(group.accountCount)
                                          : group.id}
                                      </span>
                                    </div>
                                    <button
                                      type="button"
                                      className="button-secondary button-compact"
                                      data-testid={`install-provider-${ownerSourceId}-${group.id}`}
                                      disabled={disabled}
                                      onClick={() => {
                                        if (installOption) {
                                          void installFromCatalog(group, installOption);
                                        }
                                      }}
                                    >
                                      {installing
                                        ? group.accountCount > 0
                                          ? t.remoteProviders.addingAccount
                                          : t.remoteProviders.loading
                                        : group.accountCount > 0
                                          ? t.remoteProviders.addAccount
                                          : t.remoteProviders.installProvider}
                                    </button>
                                  </div>
                                  {showError ? (
                                    <div className="field-error">{showError}</div>
                                  ) : null}
                                </li>
                              );
                            })}
                          </ul>
                        ) : null}

                        {showEmpty ? (
                          <p className="settings-empty">
                            {t.remoteProviders.noCatalogProviders}
                          </p>
                        ) : null}
                      </div>
                    )}
                  </section>
                );
              })}
            </div>
          </>
        )}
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
            disabled={installBusy || checkingUpdates || !manifestUrl.trim()}
            data-testid="install-remote-provider-manifest"
          >
            {directInstallLoading
              ? t.remoteProviders.loading
              : t.remoteProviders.installFromManifest}
          </button>
        </div>
      </section>

      {showApplyDialog ? (
        <div className="dialog-overlay" role="presentation">
          <section
            className="dialog"
            role="dialog"
            aria-modal="true"
            aria-labelledby="apply-updates-dialog-title"
            data-testid="apply-updates-dialog"
          >
            <h3 id="apply-updates-dialog-title">{copy.applyUpdatesConfirmTitle}</h3>
            <p>{copy.applyUpdatesConfirmBody(pendingUpdateOrigins.length)}</p>
            <ul className="provider-confirm-accounts">
              {pendingUpdateOrigins.map((origin) => (
                <li key={origin.providerId}>
                  {t.providerSetup.accountName} · {origin.provider.name}
                </li>
              ))}
            </ul>
            <div className="dialog-actions">
              <button
                type="button"
                className="button-secondary"
                data-testid="cancel-apply-updates"
                onClick={() => setPendingUpdateIds(null)}
              >
                {t.settings.cancel}
              </button>
              <button
                type="button"
                className="button-primary"
                data-testid="confirm-apply-updates"
                onClick={confirmPendingUpdates}
              >
                {copy.confirmApplyUpdates(pendingUpdateOrigins.length)}
              </button>
            </div>
          </section>
        </div>
      ) : null}

      {relinkDialog ? (
        <div className="dialog-overlay" role="presentation">
          <section
            className="dialog provider-relink-dialog"
            role="dialog"
            aria-modal="true"
            aria-labelledby="relink-source-dialog-title"
            data-testid="relink-source-dialog"
          >
            <h3 id="relink-source-dialog-title">{copy.relinkDialogTitle}</h3>
            <p>{copy.relinkDialogDescription(relinkDialog.group.accountCount)}</p>
            {relinkDialog.candidates.length > 0 ? (
              <label className="provider-relink-target">
                {copy.relinkTargetLabel}
                <select
                  data-testid="relink-target-select"
                  value={selectedRelinkTarget ? migrationTargetKey(selectedRelinkTarget) : ""}
                  onChange={(event) => setRelinkTargetKey(event.currentTarget.value)}
                >
                  {relinkDialog.candidates.map((target) => (
                    <option key={migrationTargetKey(target)} value={migrationTargetKey(target)}>
                      {target.sourceName}
                      {target.version ? ` · ${target.version}` : ""}
                    </option>
                  ))}
                </select>
              </label>
            ) : (
              <div className="settings-message">{copy.relinkNoTargets}</div>
            )}

            <div className="provider-relink-compare">
              <section className="provider-relink-side">
                <h4>{copy.relinkCurrentSource}</h4>
                <dl>
                  <div>
                    <dt>{copy.sourceLabel}</dt>
                    <dd>{sourceNameForGroup(relinkDialog.group, t, copy)}</dd>
                  </div>
                  <div>
                    <dt>{copy.relinkSourceAddress}</dt>
                    <dd>
                      <code
                        className="remote-provider-url"
                        data-testid="relink-current-source-url"
                      >
                        {relinkDialog.group.sourceUrl || copy.relinkNoAddress}
                      </code>
                    </dd>
                  </div>
                  <div>
                    <dt>{copy.relinkManifestAddress}</dt>
                    <dd>
                      <code
                        className="remote-provider-url"
                        data-testid="relink-current-manifest-url"
                      >
                        {relinkDialog.group.manifestUrl}
                      </code>
                    </dd>
                  </div>
                  <div>
                    <dt>{copy.relinkVersion}</dt>
                    <dd>
                      {relinkLocalDetails?.versionLabel ??
                        t.remoteProviders.unknownVersion}
                    </dd>
                  </div>
                  <div>
                    <dt>{copy.relinkPermissions}</dt>
                    <dd data-testid="relink-current-permissions">
                      {!relinkLocalDetails?.permissionsKnown
                        ? "—"
                        : relinkLocalDetails.permissionsUnion.length > 0
                          ? relinkLocalDetails.permissionsUnion.join(", ")
                          : copy.relinkNoPermissions}
                    </dd>
                  </div>
                </dl>
                {relinkLocalDetails?.permissionsDiffer ? (
                  <p className="settings-hint" data-testid="relink-permissions-union-note">
                    {copy.relinkPermissionsUnionNote}
                  </p>
                ) : null}
              </section>
              <section className="provider-relink-side">
                <h4>{copy.relinkNewSource}</h4>
                {selectedRelinkTarget ? (
                  <dl>
                    <div>
                      <dt>{copy.sourceLabel}</dt>
                      <dd>{selectedRelinkTarget.sourceName}</dd>
                    </div>
                    <div>
                      <dt>{copy.relinkSourceAddress}</dt>
                      <dd>
                        <code className="remote-provider-url">
                          <span data-testid="relink-new-source-url">
                            {selectedRelinkTarget.registryUrl}
                          </span>
                        </code>
                      </dd>
                    </div>
                    <div>
                      <dt>{copy.relinkManifestAddress}</dt>
                      <dd>
                        <code
                          className="remote-provider-url"
                          data-testid="relink-new-manifest-url"
                        >
                          {selectedRelinkTarget.manifestUrl}
                        </code>
                      </dd>
                    </div>
                    <div>
                      <dt>{copy.relinkVersion}</dt>
                      <dd>
                        {selectedRelinkTarget.version ??
                          t.remoteProviders.unknownVersion}
                      </dd>
                    </div>
                    <div>
                      <dt>{copy.relinkPermissions}</dt>
                      <dd>
                        {selectedRelinkTarget.permissions.length > 0
                          ? selectedRelinkTarget.permissions.join(", ")
                          : copy.relinkNoPermissions}
                      </dd>
                    </div>
                  </dl>
                ) : null}
              </section>
            </div>

            {relinkLocalDetails && !relinkLocalDetails.permissionsKnown ? (
              <div
                className="field-error provider-relink-permissions-missing"
                role="alert"
                data-testid="relink-permissions-missing"
              >
                {copy.relinkPermissionsMissing}
              </div>
            ) : null}

            <div className="provider-relink-accounts">
              <h4>{copy.relinkAffectedAccounts}</h4>
              <ul>
                {relinkDialog.group.accounts.map((origin) => (
                  <li key={origin.providerId}>
                    {t.providerSetup.accountName} · {origin.provider.name}
                  </li>
                ))}
              </ul>
            </div>

            <div className="settings-warning provider-relink-warning">
              {copy.relinkCredentialWarning}
            </div>

            <div className="dialog-actions">
              <button
                type="button"
                className="button-secondary"
                data-testid="cancel-relink-source"
                onClick={() => {
                  setRelinkGroupKey(null);
                  setRelinkTargetKey(null);
                }}
              >
                {t.settings.cancel}
              </button>
              <button
                type="button"
                className="button-primary"
                data-testid="confirm-relink-source"
                disabled={
                  !selectedRelinkTarget ||
                  !relinkLocalDetails?.permissionsKnown ||
                  relinking ||
                  checkingUpdates ||
                  installBusy
                }
                onClick={() => {
                  if (selectedRelinkTarget && relinkLocalDetails?.permissionsKnown) {
                    void confirmRelink(selectedRelinkTarget, relinkDialog.group);
                  }
                }}
              >
                {relinking ? copy.relinkMigrating : copy.relinkConfirm}
              </button>
            </div>
          </section>
        </div>
      ) : null}
    </section>
  );
}
