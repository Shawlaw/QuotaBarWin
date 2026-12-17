import type {
  ProviderInstallSource,
  RegistryMigrationTarget,
  RemoteProviderCatalogEntry,
  RemoteProviderCatalogResult,
  RemoteProviderConfig,
  RemoteProviderManifest,
  RemoteProviderRegistrySettings,
} from "../types";
import type { UpdateInfo } from "./api";
import { DEFAULT_REMOTE_PROVIDER_REGISTRY_URL } from "./defaults";

export type NormalizedRegistrySource = {
  id: string;
  name: string;
  url: string;
  providerProxyUrl: string | null;
  autoUpdate: boolean;
  enabled: boolean;
};

export type ProviderSourceStatus =
  | "ok"
  | "cache"
  | "error"
  | "disabled"
  | "unconfigured"
  | "idle";

export type ProviderSourceLoad = {
  result?: RemoteProviderCatalogResult | null;
  error?: string | null;
};

/** Catalog entry annotated with the registry source that served it. */
export type SourceCatalogEntry = RemoteProviderCatalogEntry & {
  sourceId: string;
  sourceName: string;
  sourceRegistryUrl: string;
  sourceCachedAt: string | null;
  sourceProxyUrl: string | null;
  sourceAutoUpdate: boolean;
};

export type ProviderSourceView = NormalizedRegistrySource & {
  status: ProviderSourceStatus;
  /** True only when the latest load was a successful network fetch. */
  fresh: boolean;
  cachedAt: string | null;
  refreshError: string | null;
  error: string | null;
  entries: SourceCatalogEntry[];
};

export type CatalogSourceOption = {
  sourceId: string;
  sourceName: string;
  registryUrl: string;
  proxyUrl: string | null;
  autoUpdate: boolean;
  cachedAt: string | null;
  checksum: string | null;
  error: string | null;
};

/**
 * One installable Provider manifest. Catalog entries are deduplicated by
 * manifest URL: the same id at another URL (even from another source) is a
 * different offering, while the same manifest URL offered by several sources
 * stays one group with all of its install origins.
 */
export type CatalogProviderGroup = {
  key: string;
  manifestUrl: string;
  id: string;
  displayName: string;
  version: string | null;
  description: string | null;
  sources: CatalogSourceOption[];
  preferredSource: CatalogSourceOption | null;
  /** Set only when every source offering this manifest reports an entry error. */
  error: string | null;
  accountCount: number;
  updateAccountIds: string[];
  updateCount: number;
  upToDate: boolean;
};

export type AccountOriginState =
  | "registry"
  | "registryDisabled"
  | "registryInferred"
  | "registryAddressChanged"
  | "registryDeleted"
  | "local"
  | "custom"
  | "unconfirmed";

export type InstalledSourceKind =
  | "registry"
  | "addressChanged"
  | "deleted"
  | "local"
  | "custom"
  | "unconfirmed";

export type AccountOrigin = {
  providerId: string;
  provider: RemoteProviderConfig;
  manifestUrl: string;
  /** Manifest id from the saved origin, the installed manifest, or an exact URL match. */
  manifestId: string;
  installSource: ProviderInstallSource | null;
  state: AccountOriginState;
  /** Configured source this account is linked to (or inferred for). */
  sourceId: string | null;
  sourceName: string | null;
  sourceUrl: string | null;
  /** Source whose id still matches, but at a different URL (address change only). */
  changedSourceId: string | null;
  groupKey: string;
};

export type AccountCatalogObservation =
  | { status: "present"; entry: SourceCatalogEntry }
  | { status: "delisted" }
  | { status: "addressChanged"; entry: SourceCatalogEntry; manifestUrl: string }
  | { status: "ambiguous"; entries: SourceCatalogEntry[] }
  | {
      status: "unknown";
      reason: "not-linked" | "source-not-fresh" | "source-disabled" | "no-manifest-id";
    };

export type InstalledProviderGroup = {
  key: string;
  manifestUrl: string;
  displayName: string;
  sourceId: string | null;
  sourceName: string | null;
  sourceUrl: string | null;
  sourceKind: InstalledSourceKind;
  sourceState: AccountOriginState;
  accounts: AccountOrigin[];
  firstAccountId: string;
  accountCount: number;
  versions: string[];
  updatableIds: string[];
  updateErrorIds: string[];
  upToDate: boolean;
};

export type SourceManifestAccountGroup = {
  manifestUrl: string;
  manifestIds: string[];
  accountIds: string[];
};

export type SourceAccountCount = {
  sourceId: string;
  /** Accounts explicitly linked by exact registry URL (or id when no URL is saved). */
  linkedAccountIds: string[];
  /** Legacy accounts that a unique exact manifest URL match attributes to this source. */
  inferredAccountIds: string[];
  accountIds: string[];
  accountCount: number;
  manifests: SourceManifestAccountGroup[];
  manifestCount: number;
};

export type MigrationTarget = {
  sourceId: string;
  sourceName: string;
  registryUrl: string;
  proxyUrl: string | null;
  autoUpdate: boolean;
  manifestUrl: string;
  checksum: string;
  version: string | null;
  permissions: string[];
  accountTargets: RegistryMigrationTarget[];
};

export type ProviderCatalogView = {
  sources: ProviderSourceView[];
  entries: SourceCatalogEntry[];
  groups: CatalogProviderGroup[];
  accountOrigins: AccountOrigin[];
  installedGroups: InstalledProviderGroup[];
  observations: Record<string, AccountCatalogObservation>;
};

export type InstalledManifestHints = Record<
  string,
  (Pick<RemoteProviderManifest, "displayName"> & { id?: string | null }) | null
>;

export type ProviderCatalogInput = {
  sources: NormalizedRegistrySource[];
  loads?: Partial<Record<string, ProviderSourceLoad>>;
  providers: RemoteProviderConfig[];
  updateInfo?: Record<string, UpdateInfo>;
  installedManifests?: InstalledManifestHints;
};

function trimmed(value: string | null | undefined): string | null {
  if (typeof value !== "string") {
    return null;
  }
  const result = value.trim();
  return result ? result : null;
}

function activeSourceFilter(sourceFilter: string | null | undefined): string | null {
  const value = trimmed(sourceFilter);
  return value && value !== "all" ? value : null;
}

/** A display label for a registry URL that drops userinfo, query, and hash. */
function safeRegistryUrlLabel(url: string): string {
  const withoutFragment = url.trim().split(/[?#]/, 1)[0];
  try {
    const parsed = new URL(withoutFragment);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") {
      const path = parsed.pathname === "/" ? "" : parsed.pathname;
      return `${parsed.origin}${path}`;
    }
    if (parsed.protocol === "file:") {
      return `${parsed.protocol}//${parsed.pathname}`;
    }
    return withoutFragment.replace(
      /^([a-z][a-z0-9+.-]*:\/\/)[^/@]+@/i,
      "$1"
    );
  } catch {
    return withoutFragment.replace(
      /^([a-z][a-z0-9+.-]*:\/\/)[^/@]+@/i,
      "$1"
    );
  }
}

/**
 * Normalizes the persisted registry settings into the source list the UI uses.
 * An explicitly empty source list stays empty: only a legacy configuration
 * without `sources` and with a non-empty `registryUrl` becomes a single
 * official source. The default official URL is never filled in here.
 *
 * Only the built-in default registry URL may carry the official source name.
 * Other blank names use `customSourceName` when supplied, otherwise the URL
 * without credentials, query, or hash.
 */
export function normalizeProviderSources(
  registrySettings: RemoteProviderRegistrySettings,
  officialSourceName: string,
  customSourceName?: string | null
): NormalizedRegistrySource[] {
  const customLabel = trimmed(customSourceName);
  const blankName = (url: string, index: number, fallbackId: string): string => {
    if (url && url === DEFAULT_REMOTE_PROVIDER_REGISTRY_URL) {
      return `${officialSourceName} ${index + 1}`;
    }
    if (customLabel) {
      return `${customLabel} ${index + 1}`;
    }
    return url ? safeRegistryUrlLabel(url) : fallbackId;
  };
  if (Array.isArray(registrySettings.sources)) {
    const usedIds = new Set<string>();
    return registrySettings.sources.map((source, index) => {
      const baseId = trimmed(source.id) ?? `source-${index + 1}`;
      let id = baseId;
      let suffix = 2;
      while (usedIds.has(id)) {
        id = `${baseId}-${suffix}`;
        suffix += 1;
      }
      usedIds.add(id);
      const url = (source.url ?? "").trim();
      return {
        id,
        name: trimmed(source.name) ?? blankName(url, index, id),
        url,
        providerProxyUrl: trimmed(source.providerProxyUrl),
        autoUpdate: source.autoUpdate ?? registrySettings.autoUpdate ?? true,
        enabled: source.enabled ?? true,
      };
    });
  }

  const legacyUrl = trimmed(registrySettings.registryUrl);
  if (!legacyUrl) {
    return [];
  }
  const legacyName =
    legacyUrl === DEFAULT_REMOTE_PROVIDER_REGISTRY_URL
      ? officialSourceName
      : customLabel ?? safeRegistryUrlLabel(legacyUrl);
  return [
    {
      id: "official",
      name: legacyName,
      url: legacyUrl,
      providerProxyUrl: trimmed(registrySettings.providerProxyUrl),
      autoUpdate: registrySettings.autoUpdate ?? true,
      enabled: true,
    },
  ];
}

/**
 * Deterministic next unused `source-N` id. Pass every id that is still
 * referenced (configured sources plus saved account origins) so adding a
 * source never reuses an id a historical account points at.
 */
export function nextRegistrySourceId(existingIds: Iterable<string>): string {
  const used = new Set(existingIds);
  let index = 1;
  while (used.has(`source-${index}`)) {
    index += 1;
  }
  return `source-${index}`;
}

/** Another configured source already uses the same trimmed registry URL. */
export function findSourceUrlConflict(
  sources: NormalizedRegistrySource[],
  draft: { id?: string | null; url: string }
): NormalizedRegistrySource | null {
  const url = (draft.url ?? "").trim();
  if (!url) {
    return null;
  }
  const draftId = trimmed(draft.id);
  return (
    sources.find(
      (source) => source.url.trim() === url && !(draftId && source.id === draftId)
    ) ?? null
  );
}

/** Another configured source already uses the same trimmed display name. */
export function findSourceNameConflict(
  sources: NormalizedRegistrySource[],
  draft: { id?: string | null; name: string }
): NormalizedRegistrySource | null {
  const name = (draft.name ?? "").trim().toLowerCase();
  if (!name) {
    return null;
  }
  const draftId = trimmed(draft.id);
  return (
    sources.find(
      (source) =>
        source.name.trim().toLowerCase() === name && !(draftId && source.id === draftId)
    ) ?? null
  );
}

/**
 * Builds the per-source view. `fresh` is true only when the latest load was a
 * successful network fetch; a cached result or a failed refresh never is.
 * Failed refreshes keep any cached entries so offline installs still work.
 */
export function buildSourceViews(
  sources: NormalizedRegistrySource[],
  loads: Partial<Record<string, ProviderSourceLoad>> = {}
): ProviderSourceView[] {
  return sources.map((source) => {
    const base: ProviderSourceView = {
      ...source,
      status: source.enabled ? "idle" : "disabled",
      fresh: false,
      cachedAt: null,
      refreshError: null,
      error: null,
      entries: [],
    };
    if (!source.enabled) {
      return base;
    }
    if (!source.url.trim()) {
      return { ...base, status: "unconfigured" };
    }
    const load = loads[source.id];
    if (!load) {
      return base;
    }
    const loadError = trimmed(load.error);
    const result = load.result;
    if (!result) {
      return loadError ? { ...base, status: "error", error: loadError } : base;
    }
    const cachedAt = result.cachedAt ?? null;
    const refreshError = trimmed(result.refreshError);
    const entries: SourceCatalogEntry[] = (result.entries ?? []).map((entry) => ({
      ...entry,
      sourceId: source.id,
      sourceName: source.name || source.url,
      sourceRegistryUrl: source.url,
      sourceCachedAt: cachedAt,
      sourceProxyUrl: source.providerProxyUrl,
      sourceAutoUpdate: source.autoUpdate,
    }));
    const error = loadError ?? refreshError;
    if (error) {
      return {
        ...base,
        status: "error",
        cachedAt,
        refreshError,
        error,
        entries,
      };
    }
    if (result.fromCache) {
      return { ...base, status: "cache", cachedAt, entries };
    }
    return { ...base, status: "ok", fresh: true, cachedAt, entries };
  });
}

export function isUpdateAvailable(update: UpdateInfo | null | undefined): boolean {
  return Boolean(update?.available) && !trimmed(update?.error);
}

export function isUpdateCheckSuccessful(update: UpdateInfo | null | undefined): boolean {
  return Boolean(update?.checkedAt) && !trimmed(update?.error);
}

/**
 * Aggregates catalog entries into manifest groups. Entries with the same
 * manifest URL are one group regardless of source; entries with the same id
 * but different URLs stay separate groups. Account and update fields are
 * attached from the current config, keyed by exact manifest URL.
 */
export function buildCatalogGroups(
  entries: SourceCatalogEntry[],
  providers: RemoteProviderConfig[] = [],
  updateInfo: Record<string, UpdateInfo> = {}
): CatalogProviderGroup[] {
  type DraftOption = CatalogSourceOption & { entry: SourceCatalogEntry };
  type DraftGroup = {
    key: string;
    manifestUrl: string;
    options: DraftOption[];
  };
  const drafts = new Map<string, DraftGroup>();
  for (const entry of entries) {
    const manifestUrl = (entry.providerUrl ?? "").trim();
    if (!manifestUrl) {
      continue;
    }
    let draft = drafts.get(manifestUrl);
    if (!draft) {
      draft = { key: manifestUrl, manifestUrl, options: [] };
      drafts.set(manifestUrl, draft);
    }
    if (draft.options.some((option) => option.sourceId === entry.sourceId)) {
      continue;
    }
    draft.options.push({
      sourceId: entry.sourceId,
      sourceName: entry.sourceName,
      registryUrl: entry.sourceRegistryUrl,
      proxyUrl: entry.sourceProxyUrl,
      autoUpdate: entry.sourceAutoUpdate,
      cachedAt: entry.sourceCachedAt,
      checksum: trimmed(entry.checksum),
      error: trimmed(entry.error),
      entry,
    });
  }

  return Array.from(drafts.values()).map((draft) => {
    const options: CatalogSourceOption[] = draft.options.map(
      ({ entry: _entry, ...option }) => option
    );
    const preferredIndex = draft.options.findIndex((option) => !option.error);
    const preferredSource = preferredIndex >= 0 ? options[preferredIndex] : null;
    const representative = draft.options[preferredIndex >= 0 ? preferredIndex : 0];
    const entry = representative.entry;
    const accounts = providers.filter(
      (provider) => (provider.manifestUrl ?? "").trim() === draft.manifestUrl
    );
    const accountIds = accounts.map((provider) => provider.id);
    const updateAccountIds: string[] = [];
    let checkedCount = 0;
    for (const accountId of accountIds) {
      const update = updateInfo[accountId];
      if (isUpdateAvailable(update)) {
        updateAccountIds.push(accountId);
      }
      if (isUpdateCheckSuccessful(update)) {
        checkedCount += 1;
      }
    }
    return {
      key: draft.key,
      manifestUrl: draft.manifestUrl,
      id: entry.id,
      displayName: entry.displayName || entry.id,
      version: entry.version ?? null,
      description: entry.description ?? null,
      sources: options,
      preferredSource,
      error:
        options.length > 0 && options.every((option) => option.error)
          ? options[0].error
          : null,
      accountCount: accountIds.length,
      updateAccountIds,
      updateCount: updateAccountIds.length,
      upToDate:
        accountIds.length > 0 &&
        updateAccountIds.length === 0 &&
        checkedCount === accountIds.length,
    };
  });
}

function resolveAccountOriginFromContext(
  provider: RemoteProviderConfig,
  sources: NormalizedRegistrySource[],
  entries: SourceCatalogEntry[],
  installedManifests?: InstalledManifestHints
): AccountOrigin {
  const manifestUrl = (provider.manifestUrl ?? "").trim();
  const saved = provider.installSource ?? null;
  const manifestHint = installedManifests?.[provider.id];
  const catalogManifestId =
    (manifestUrl &&
      entries.find((entry) => (entry.providerUrl ?? "").trim() === manifestUrl)?.id) ||
    null;
  const manifestId =
    trimmed(saved?.manifestId) ??
    trimmed(manifestHint?.id) ??
    catalogManifestId ??
    "";
  const base = {
    providerId: provider.id,
    provider,
    manifestUrl,
    manifestId,
    installSource: saved,
    sourceId: null as string | null,
    sourceName: null as string | null,
    sourceUrl: null as string | null,
    changedSourceId: null as string | null,
  };

  const inferFromCatalog = (): AccountOrigin => {
    const matchedSourceIds = new Set<string>();
    if (manifestUrl) {
      for (const entry of entries) {
        if ((entry.providerUrl ?? "").trim() !== manifestUrl) {
          continue;
        }
        if (!sources.some((source) => source.id === entry.sourceId)) {
          continue;
        }
        matchedSourceIds.add(entry.sourceId);
      }
    }
    const candidateSourceIds = sources
      .filter((source) => matchedSourceIds.has(source.id))
      .map((source) => source.id);
    if (candidateSourceIds.length === 1) {
      const source = sources.find((item) => item.id === candidateSourceIds[0])!;
      return {
        ...base,
        state: "registryInferred",
        sourceId: source.id,
        sourceName: source.name,
        sourceUrl: source.url,
        groupKey: `registry:${source.id}:${manifestUrl}`,
      };
    }
    return {
      ...base,
      state: "unconfirmed",
      groupKey: `unconfirmed:${manifestUrl}`,
    };
  };

  if (saved?.type === "local") {
    return { ...base, state: "local", groupKey: `local:${manifestUrl}` };
  }
  if (saved?.type === "url") {
    return { ...base, state: "custom", groupKey: `custom:${manifestUrl}` };
  }
  if (saved?.type !== "registry") {
    return inferFromCatalog();
  }

  const savedUrl = trimmed(saved.registryUrl);
  const savedId = trimmed(saved.registryId);
  const savedName = trimmed(saved.registryName);

  if (savedUrl) {
    // The registry URL is authoritative; the id is only a label.
    const exact = sources.find((source) => source.url === savedUrl);
    if (exact) {
      return {
        ...base,
        state: exact.enabled ? "registry" : "registryDisabled",
        sourceId: exact.id,
        sourceName: exact.name,
        sourceUrl: exact.url,
        groupKey: `registry:${exact.id}:${manifestUrl}`,
      };
    }
    // Same id at another URL means the source address changed. Never rebind
    // the account automatically; only expose the new source for migration.
    const sameId = savedId ? sources.find((source) => source.id === savedId) : undefined;
    if (sameId) {
      return {
        ...base,
        state: "registryAddressChanged",
        sourceName: savedName ?? sameId.name,
        sourceUrl: savedUrl,
        changedSourceId: sameId.id,
        groupKey: `changed:${sameId.id}:${savedUrl}:${manifestUrl}`,
      };
    }
    return {
      ...base,
      state: "registryDeleted",
      sourceName: savedName,
      sourceUrl: savedUrl,
      groupKey: `deleted:${savedUrl}:${manifestUrl}`,
    };
  }

  // Without a saved URL, an id can only flag that the source with that id now
  // lives at an unverified address; it never rebinds the account.
  if (savedId) {
    const byId = sources.find((source) => source.id === savedId);
    if (byId) {
      return {
        ...base,
        state: "registryAddressChanged",
        sourceName: savedName ?? byId.name,
        changedSourceId: byId.id,
        groupKey: `changed:${byId.id}:${manifestUrl}`,
      };
    }
    return {
      ...base,
      state: "registryDeleted",
      sourceName: savedName,
      groupKey: `deleted:${savedId}:${manifestUrl}`,
    };
  }
  return inferFromCatalog();
}

/**
 * Resolves one account's source attribution. Saved local/custom origins are
 * kept as-is. A saved registry origin binds only by exact registry URL; the
 * registry id merely flags an address change when no URL was saved. Legacy
 * accounts with no saved origin are inferred only when exactly one configured
 * source's loaded catalog lists the same manifest URL; otherwise they stay
 * unconfirmed.
 */
export function resolveAccountOrigin(
  provider: RemoteProviderConfig,
  sources: NormalizedRegistrySource[],
  entries: SourceCatalogEntry[] = [],
  installedManifests?: InstalledManifestHints
): AccountOrigin {
  return resolveAccountOriginFromContext(provider, sources, entries, installedManifests);
}

export function resolveAccountOrigins(
  providers: RemoteProviderConfig[],
  sources: NormalizedRegistrySource[],
  entries: SourceCatalogEntry[] = [],
  installedManifests?: InstalledManifestHints
): AccountOrigin[] {
  return providers.map((provider) =>
    resolveAccountOriginFromContext(provider, sources, entries, installedManifests)
  );
}

/**
 * Two accounts from the same inferred source share the registry bucket so a
 * legacy account joins its explicitly linked peers. Otherwise each state keeps
 * its own bucket (changed/deleted/local/custom/unconfirmed).
 */
export function groupAccountOrigins(
  origins: AccountOrigin[],
  installedManifests: InstalledManifestHints = {},
  updateInfo: Record<string, UpdateInfo> = {},
  catalogGroups: CatalogProviderGroup[] = []
): InstalledProviderGroup[] {
  const grouped = new Map<string, AccountOrigin[]>();
  for (const origin of origins) {
    const list = grouped.get(origin.groupKey);
    if (list) {
      list.push(origin);
    } else {
      grouped.set(origin.groupKey, [origin]);
    }
  }
  const catalogDisplayName = new Map<string, string>();
  for (const group of catalogGroups) {
    if (!catalogDisplayName.has(group.manifestUrl)) {
      catalogDisplayName.set(group.manifestUrl, group.displayName);
    }
  }

  return Array.from(grouped.entries()).map(([key, accounts]) => {
    const first = accounts[0];
    const sourceState: AccountOriginState =
      accounts.find((account) => account.state === "registry")?.state ??
      accounts.find((account) => account.state === "registryDisabled")?.state ??
      accounts.find((account) => account.state === "registryInferred")?.state ??
      first.state;
    const sourceKind: InstalledSourceKind =
      sourceState === "registry" ||
      sourceState === "registryDisabled" ||
      sourceState === "registryInferred"
        ? "registry"
        : sourceState === "registryAddressChanged"
          ? "addressChanged"
          : sourceState === "registryDeleted"
            ? "deleted"
            : sourceState === "custom"
              ? "custom"
              : sourceState === "local"
                ? "local"
                : "unconfirmed";
    const sourceOwner = accounts.find((account) => account.sourceId !== null);
    const named = accounts.find(
      (account) => account.sourceName !== null || account.sourceUrl !== null
    );
    const hints = accounts
      .map((account) => trimmed(installedManifests[account.providerId]?.displayName))
      .filter((name): name is string => Boolean(name));
    // Never fall back to the account name: renaming one account must not
    // rename a provider card. Prefer the installed manifest, then the catalog
    // entry for the same manifest URL, then the known manifest id, then the
    // account id.
    const knownManifestId = accounts
      .map((account) => trimmed(account.manifestId))
      .find((id): id is string => Boolean(id));
    const displayName =
      hints[0] ??
      catalogDisplayName.get(first.manifestUrl) ??
      knownManifestId ??
      first.providerId;

    const versions: string[] = [];
    const updatableIds: string[] = [];
    let checkedCount = 0;
    const updateErrorIds: string[] = [];
    for (const account of accounts) {
      const version = trimmed(account.provider.version);
      if (version && !versions.includes(version)) {
        versions.push(version);
      }
      const update = updateInfo[account.providerId];
      if (isUpdateAvailable(update)) {
        updatableIds.push(account.providerId);
      }
      if (isUpdateCheckSuccessful(update)) {
        checkedCount += 1;
      } else if (trimmed(update?.error)) {
        updateErrorIds.push(account.providerId);
      }
    }

    return {
      key,
      manifestUrl: first.manifestUrl,
      displayName,
      sourceId: sourceOwner?.sourceId ?? null,
      sourceName: sourceOwner?.sourceName ?? named?.sourceName ?? null,
      sourceUrl: sourceOwner?.sourceUrl ?? named?.sourceUrl ?? null,
      sourceKind,
      sourceState,
      accounts,
      firstAccountId: first.providerId,
      accountCount: accounts.length,
      versions,
      updatableIds,
      updateErrorIds,
      upToDate:
        accounts.length > 0 &&
        updatableIds.length === 0 &&
        checkedCount === accounts.length,
    };
  });
}

function summarizeSourceAccounts(
  origins: AccountOrigin[],
  sources: NormalizedRegistrySource[]
): Record<string, SourceAccountCount> {
  const summary: Record<string, SourceAccountCount> = {};
  for (const source of sources) {
    summary[source.id] = {
      sourceId: source.id,
      linkedAccountIds: [],
      inferredAccountIds: [],
      accountIds: [],
      accountCount: 0,
      manifests: [],
      manifestCount: 0,
    };
  }
  for (const origin of origins) {
    if (
      !origin.sourceId ||
      (origin.state !== "registry" &&
        origin.state !== "registryDisabled" &&
        origin.state !== "registryInferred")
    ) {
      continue;
    }
    const target = summary[origin.sourceId];
    if (!target) {
      continue;
    }
    if (origin.state === "registryInferred") {
      target.inferredAccountIds.push(origin.providerId);
    } else {
      target.linkedAccountIds.push(origin.providerId);
    }
    target.accountIds.push(origin.providerId);
    let manifest = target.manifests.find(
      (item) => item.manifestUrl === origin.manifestUrl
    );
    if (!manifest) {
      manifest = {
        manifestUrl: origin.manifestUrl,
        manifestIds: [],
        accountIds: [],
      };
      target.manifests.push(manifest);
    }
    manifest.accountIds.push(origin.providerId);
    if (origin.manifestId && !manifest.manifestIds.includes(origin.manifestId)) {
      manifest.manifestIds.push(origin.manifestId);
    }
  }
  for (const target of Object.values(summary)) {
    target.accountCount = target.accountIds.length;
    target.manifestCount = target.manifests.length;
  }
  return summary;
}

/**
 * Source account counts and manifest breakdown. Only explicit links and
 * unique-URL inferred accounts belong to a source; address-changed, deleted,
 * unconfirmed, custom, and local accounts belong to none.
 */
export function countSourceAccounts(
  sources: NormalizedRegistrySource[],
  providers: RemoteProviderConfig[],
  entries: SourceCatalogEntry[] = []
): Record<string, SourceAccountCount> {
  return summarizeSourceAccounts(
    resolveAccountOrigins(providers, sources, entries),
    sources
  );
}

/**
 * Observes an installed account against its source's latest catalog. Only a
 * fresh network success (`source.fresh`) may assert presence, delisting, or an
 * address change; cached or failed loads always yield `unknown`.
 */
export function observeAccountInCatalog(
  origin: AccountOrigin,
  sourceViews: ProviderSourceView[]
): AccountCatalogObservation {
  if (origin.state === "registryDisabled") {
    return { status: "unknown", reason: "source-disabled" };
  }
  if (origin.state !== "registry" && origin.state !== "registryInferred") {
    return { status: "unknown", reason: "not-linked" };
  }
  if (!origin.sourceId) {
    return { status: "unknown", reason: "not-linked" };
  }
  const view = sourceViews.find((item) => item.id === origin.sourceId);
  if (!view) {
    return { status: "unknown", reason: "not-linked" };
  }
  if (!view.enabled) {
    return { status: "unknown", reason: "source-disabled" };
  }
  if (!view.fresh) {
    return { status: "unknown", reason: "source-not-fresh" };
  }

  if (origin.manifestUrl) {
    const urlMatches = view.entries.filter(
      (entry) => (entry.providerUrl ?? "").trim() === origin.manifestUrl
    );
    if (urlMatches.length > 0) {
      return { status: "present", entry: urlMatches[0] };
    }
  }
  if (!origin.manifestId) {
    return { status: "unknown", reason: "no-manifest-id" };
  }
  const idMatches = view.entries.filter((entry) => entry.id === origin.manifestId);
  if (idMatches.length === 0) {
    return { status: "delisted" };
  }
  if (idMatches.length === 1) {
    return {
      status: "addressChanged",
      entry: idMatches[0],
      manifestUrl: (idMatches[0].providerUrl ?? "").trim(),
    };
  }
  return { status: "ambiguous", entries: idMatches };
}

/**
 * Finds sources an installed account group can migrate to. A target entry
 * must have a non-empty checksum and no entry error, belong to an enabled
 * source whose latest load is usable, carry the same manifest id, and not be
 * the account's current source. A changed/deleted/unconfirmed source link has
 * no current source, so the same-id source at a new address is offered here
 * instead of being silently rebound.
 */
export function findMigrationTargets(
  group: InstalledProviderGroup,
  entries: SourceCatalogEntry[],
  sources: NormalizedRegistrySource[],
  sourceViews: ProviderSourceView[] = []
): MigrationTarget[] {
  const viewsById = new Map(sourceViews.map((view) => [view.id, view]));
  const sourceById = new Map(sources.map((source) => [source.id, source]));
  const usableSource = (sourceId: string): NormalizedRegistrySource | null => {
    const source = sourceById.get(sourceId);
    if (!source || !source.enabled || !source.url.trim()) {
      return null;
    }
    const view = viewsById.get(sourceId);
    if (
      view &&
      (view.status === "error" ||
        view.status === "disabled" ||
        view.status === "unconfigured" ||
        view.status === "idle")
    ) {
      return null;
    }
    return source;
  };
  const matchers: { origin: AccountOrigin; manifestId: string }[] = [];
  for (const origin of group.accounts) {
    const manifestId = trimmed(origin.manifestId);
    if (manifestId) {
      matchers.push({ origin, manifestId });
    }
  }
  if (matchers.length === 0) {
    return [];
  }

  type DraftTarget = {
    source: NormalizedRegistrySource;
    entry: SourceCatalogEntry;
    checksum: string;
    manifestUrl: string;
    accountTargets: RegistryMigrationTarget[];
    accountIds: Set<string>;
  };
  const drafts = new Map<string, DraftTarget>();
  for (const entry of entries) {
    const source = usableSource(entry.sourceId);
    if (!source) {
      continue;
    }
    if (trimmed(entry.error)) {
      continue;
    }
    const checksum = trimmed(entry.checksum);
    if (!checksum) {
      continue;
    }
    const manifestUrl = (entry.providerUrl ?? "").trim();
    if (!manifestUrl) {
      continue;
    }
    for (const matcher of matchers) {
      if (matcher.manifestId !== entry.id) {
        continue;
      }
      if (
        matcher.origin.sourceId === source.id &&
        matcher.origin.manifestUrl === manifestUrl
      ) {
        continue;
      }
      const key = `${source.id}\u0000${manifestUrl}`;
      let draft = drafts.get(key);
      if (!draft) {
        draft = {
          source,
          entry,
          checksum,
          manifestUrl,
          accountTargets: [],
          accountIds: new Set(),
        };
        drafts.set(key, draft);
      }
      if (draft.accountIds.has(matcher.origin.providerId)) {
        continue;
      }
      draft.accountIds.add(matcher.origin.providerId);
      draft.accountTargets.push({
        id: matcher.origin.providerId,
        fromManifestUrl: matcher.origin.manifestUrl,
        manifestUrl,
        checksum,
      });
    }
  }
  return Array.from(drafts.values()).map((draft) => ({
    sourceId: draft.source.id,
    sourceName: draft.source.name,
    registryUrl: draft.source.url,
    proxyUrl: draft.source.providerProxyUrl,
    autoUpdate: draft.source.autoUpdate,
    manifestUrl: draft.manifestUrl,
    checksum: draft.checksum,
    version: draft.entry.version ?? null,
    permissions: draft.entry.permissions ?? [],
    accountTargets: draft.accountTargets,
  }));
}

/**
 * Builds the complete add-page view model in one call: per-source states,
 * deduplicated catalog groups, installed account groups, and fresh-catalog
 * observations. Migration targets and source counts stay separate helpers.
 */
export function buildProviderCatalog(input: ProviderCatalogInput): ProviderCatalogView {
  const loads = input.loads ?? {};
  const updateInfo = input.updateInfo ?? {};
  const installedManifests = input.installedManifests ?? {};
  const sources = buildSourceViews(input.sources, loads);
  const entries = sources.flatMap((view) => view.entries);
  const accountOrigins = resolveAccountOrigins(
    input.providers,
    input.sources,
    entries,
    installedManifests
  );
  const groups = buildCatalogGroups(entries, input.providers, updateInfo);
  const installedGroups = groupAccountOrigins(
    accountOrigins,
    installedManifests,
    updateInfo,
    groups
  );
  const observations: Record<string, AccountCatalogObservation> = {};
  for (const origin of accountOrigins) {
    observations[origin.providerId] = observeAccountInCatalog(origin, sources);
  }
  return {
    sources,
    entries,
    groups,
    accountOrigins,
    installedGroups,
    observations,
  };
}

export function filterCatalogGroups(
  groups: CatalogProviderGroup[],
  query = "",
  sourceFilter: string | null = null
): CatalogProviderGroup[] {
  const needle = (query ?? "").trim().toLowerCase();
  const sourceId = activeSourceFilter(sourceFilter);
  return groups.filter((group) => {
    if (sourceId && !group.sources.some((option) => option.sourceId === sourceId)) {
      return false;
    }
    if (!needle) {
      return true;
    }
    const haystack = [
      group.id,
      group.displayName,
      group.description ?? "",
      group.manifestUrl,
      group.version ?? "",
      ...group.sources.map((option) => `${option.sourceName} ${option.registryUrl}`),
    ];
    return haystack.some((text) => text.toLowerCase().includes(needle));
  });
}
