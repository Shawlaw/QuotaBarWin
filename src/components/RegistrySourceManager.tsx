import { useEffect, useId, useMemo, useRef, useState } from "react";
import type {
  RemoteProviderConfig,
  RemoteProviderManifest,
  RemoteProviderRegistrySource
} from "../types";
import { DEFAULT_REMOTE_PROVIDER_REGISTRY_URL } from "../lib/defaults";
import {
  findSourceNameConflict,
  findSourceUrlConflict,
  nextRegistrySourceId,
  resolveAccountOrigins,
  type NormalizedRegistrySource,
  type SourceCatalogEntry
} from "../lib/providerCatalog";
import { useI18n } from "../i18n";
import "./RegistrySourceManager.css";

/** Result of one connection test. `message` is an optional detail/override and
 *  `entryCount` is how many Providers the source currently advertises. */
export type RegistrySourceTestResult = {
  ok: boolean;
  message?: string | null;
  entryCount?: number | null;
};

export type RegistrySourceManagerProps = {
  /** Normalized draft sources. An empty array is valid and never backfilled
   *  with a default source. */
  sources: RemoteProviderRegistrySource[];
  /** Installed accounts (read-only; source management never changes them). */
  installedProviders: RemoteProviderConfig[];
  installedManifests?: Record<string, Pick<RemoteProviderManifest, "displayName"> | null>;
  /** Loaded catalog entries; lets legacy accounts without a saved origin be
   *  attributed to the one source whose catalog lists their exact manifest URL. */
  catalogEntries?: SourceCatalogEntry[];
  /** Writes the next draft list back to the caller's unsaved draft. */
  onSourcesChange: (nextSources: RemoteProviderRegistrySource[]) => void;
  onTestSource: (source: RemoteProviderRegistrySource) => Promise<RegistrySourceTestResult>;
  onOpenGuide?: () => void | Promise<void>;
  onBackToAddProvider?: () => void;
  /** Blocks source edits while a catalog/install operation is in flight. */
  busy?: boolean;
};

type SourceField = "name" | "url" | "providerProxyUrl";
type SourceFieldDrafts = Partial<Record<SourceField, string>>;
type ManifestHints = Record<string, Pick<RemoteProviderManifest, "displayName"> | null>;
type RemovedSourceEntry = { source: RemoteProviderRegistrySource; index: number };
type AffectedProviderGroup = {
  key: string;
  manifestId: string;
  manifestUrl: string;
  displayName: string;
  accounts: RemoteProviderConfig[];
};
type SourceAssociation = {
  groups: AffectedProviderGroup[];
  providerCount: number;
  accountCount: number;
  mismatchCount: number;
};

type Copy = {
  sourcePageNote: string;
  associatedLabel: string;
  providerCount: (count: number) => string;
  accountCount: (count: number) => string;
  addressMismatch: (count: number) => string;
  nameRequired: string;
  nameDuplicate: (name: string) => string;
  urlDuplicate: (url: string) => string;
  urlBlankHint: string;
  testConnection: string;
  testing: string;
  testSuccess: string;
  testSuccessCount: (count: number) => string;
  testFailed: string;
  testFailedWith: (detail: string) => string;
  emptyTitle: string;
  emptyBody: string;
  restoreDefaultSource: string;
  removeTitle: (name: string) => string;
  removeIntro: (providers: number, accounts: number) => string;
  lastSourceNote: string;
  affectedHeading: string;
  noAffectedAccounts: string;
  acknowledgeRemoval: string;
  removedTitle: string;
  removedHint: string;
  restore: string;
  restoreNameConflict: (name: string) => string;
  restoreUrlConflict: (url: string) => string;
  restoreIdConflict: string;
};

/** New copy for this page is kept locally (bilingual) so the shared i18n
 *  catalog stays untouched; legacy labels still come from `t.remoteProviders`. */
function getCopy(zh: boolean): Copy {
  return {
    sourcePageNote: zh
      ? "移除来源只会将其从列表中删除；已安装账号保持不变，不会被自动迁移或删除。"
      : "Removing a source only removes it from the list. Installed accounts stay as they are and are never migrated or deleted automatically.",
    associatedLabel: zh ? "关联" : "Linked",
    providerCount: (n) => (zh ? `${n} 个提供方` : `${n} provider${n === 1 ? "" : "s"}`),
    accountCount: (n) => (zh ? `${n} 个账号` : `${n} account${n === 1 ? "" : "s"}`),
    addressMismatch: (n) =>
      zh
        ? `${n} 个账号仍指向其他地址，未关联到此来源。`
        : `${n} account${n === 1 ? " still references" : "s still reference"} a different address and ${n === 1 ? "is" : "are"} not linked.`,
    nameRequired: zh ? "来源名称不能为空。" : "Source name is required.",
    nameDuplicate: (name) =>
      zh
        ? `已存在名为“${name}”的来源，来源名称不能重复。`
        : `A source named “${name}” already exists. Source names must be unique.`,
    urlDuplicate: (url) =>
      zh ? `另一个来源已使用相同地址：${url}` : `Another source already uses this address: ${url}`,
    urlBlankHint: zh
      ? "填写 Registry URL 或本地路径后即可测试连接。"
      : "Enter a registry URL or local path to test this source.",
    testConnection: zh ? "测试连接" : "Test connection",
    testing: zh ? "正在测试..." : "Testing...",
    testSuccess: zh ? "连接成功。" : "Connection successful.",
    testSuccessCount: (n) =>
      zh ? `连接成功：发现 ${n} 个提供方。` : `Connection successful: ${n} provider${n === 1 ? "" : "s"} available.`,
    testFailed: zh ? "连接失败。" : "Connection failed.",
    testFailedWith: (detail) => (zh ? `连接失败：${detail}` : `Connection failed: ${detail}`),
    emptyTitle: zh ? "尚未配置来源" : "No sources configured",
    emptyBody: zh
      ? "添加一个来源以浏览注册表中的提供方，或恢复默认来源。已安装账号不会改变。"
      : "Add a source to browse Providers from a registry, or restore the default source. Installed accounts are not changed.",
    restoreDefaultSource: zh ? "恢复默认来源" : "Restore default source",
    removeTitle: (name) => (zh ? `移除来源“${name}”？` : `Remove source “${name}”?`),
    removeIntro: (providers, accounts) =>
      zh
        ? `此来源关联了 ${providers} 个提供方、${accounts} 个账号。移除来源不会删除、停用或移动任何账号，也不会自动迁移账号。`
        : `This source is linked to ${providers} provider${providers === 1 ? "" : "s"} and ${accounts} account${accounts === 1 ? "" : "s"}. Removing the source does not delete, disable, or move any account, and accounts are not migrated automatically.`,
    lastSourceNote: zh
      ? "这是最后一个来源。移除后来源列表将为空，你仍可添加或恢复来源。"
      : "This is the last source. After removal the source list will be empty; you can still add or restore a source.",
    affectedHeading: zh ? "受影响账号" : "Affected accounts",
    noAffectedAccounts: zh
      ? "没有已安装账号关联到此来源。移除来源不会改变任何账号。"
      : "No installed accounts are linked to this source. Removing it does not change any account.",
    acknowledgeRemoval: zh
      ? "我了解已安装账号不会被自动删除或迁移。"
      : "I understand that installed accounts will not be deleted or migrated automatically.",
    removedTitle: zh ? "已移除的来源" : "Removed sources",
    removedHint: zh
      ? "恢复已移除的来源会沿用原 ID 重新加入，已安装账号不会改变。"
      : "Restoring a removed source re-adds it with its original ID. Installed accounts are not changed.",
    restore: zh ? "恢复" : "Restore",
    restoreNameConflict: (name) =>
      zh
        ? `无法恢复：已存在名为“${name}”的来源。`
        : `Cannot restore: a source named “${name}” already exists.`,
    restoreUrlConflict: (url) =>
      zh
        ? `无法恢复：已有来源使用相同地址 ${url}。`
        : `Cannot restore: another source already uses ${url}`,
    restoreIdConflict: zh ? "无法恢复：该来源 ID 已被占用。" : "Cannot restore: this source ID is already in use."
  };
}

const EMPTY_MANIFESTS: ManifestHints = {};
const EMPTY_CATALOG_ENTRIES: SourceCatalogEntry[] = [];

function omitKey<T>(record: Record<string, T>, key: string): Record<string, T> {
  if (!(key in record)) return record;
  const next = { ...record };
  delete next[key];
  return next;
}

function normalizeSourceName(value: string | null | undefined): string {
  return (value ?? "").trim().toLowerCase();
}

/** Stable, unique, non-empty IDs before any edit/delete/restore uses them
 *  (the caller normally normalizes already; this is a defensive fallback). */
function resolveRegistrySourceIds(
  sources: RemoteProviderRegistrySource[]
): RemoteProviderRegistrySource[] {
  const used = new Set<string>();
  return sources.map((source, index) => {
    const base = (typeof source.id === "string" ? source.id.trim() : "") || `source-${index + 1}`;
    let id = base;
    for (let suffix = 2; used.has(id); suffix += 1) id = `${base}-${suffix}`;
    used.add(id);
    return id === source.id ? source : { ...source, id };
  });
}

function uniqueCustomSourceName(
  sources: RemoteProviderRegistrySource[],
  removedSources: RemovedSourceEntry[],
  base: string
): string {
  const names = new Set(
    [...sources, ...removedSources.map((entry) => entry.source)].map((source) =>
      normalizeSourceName(source.name)
    )
  );
  let ordinal = sources.length + 1;
  let candidate = `${base} ${ordinal}`;
  while (names.has(normalizeSourceName(candidate))) {
    candidate = `${base} ${(ordinal += 1)}`;
  }
  return candidate;
}

function normalizeSourceForCatalog(source: RemoteProviderRegistrySource): NormalizedRegistrySource {
  return {
    id: source.id,
    name: (source.name ?? "").trim() || source.id,
    url: (source.url ?? "").trim(),
    providerProxyUrl: (source.providerProxyUrl ?? "").trim() || null,
    autoUpdate: source.autoUpdate ?? true,
    enabled: source.enabled ?? true
  };
}

/** IDs not to reuse when creating a source: active and restorable-removed IDs,
 *  plus IDs still referenced by installed account origins. */
function collectReservedSourceIds(
  sources: RemoteProviderRegistrySource[],
  removedSources: RemovedSourceEntry[],
  accounts: RemoteProviderConfig[]
): Set<string> {
  const ids = new Set<string>(sources.map((source) => source.id));
  for (const entry of removedSources) ids.add(entry.source.id);
  for (const account of accounts) {
    const registryId = account.installSource?.registryId?.trim();
    if (registryId) ids.add(registryId);
  }
  return ids;
}

/** Linked (or uniquely catalog-inferred) accounts grouped by Provider for the
 *  source cards and the removal impact list. Attribution is delegated to
 *  providerCatalog so URL priority, address-change handling and same-address
 *  dedupe stay identical to the Add Provider page. */
function computeAssociations(
  sources: NormalizedRegistrySource[],
  accounts: RemoteProviderConfig[],
  manifests: ManifestHints,
  catalogEntries: SourceCatalogEntry[]
): Record<string, SourceAssociation> {
  const origins = resolveAccountOrigins(accounts, sources, catalogEntries, manifests);
  const result: Record<string, SourceAssociation> = {};
  for (const source of sources) {
    const linked = origins.filter(
      (origin) =>
        origin.sourceId === source.id &&
        (origin.state === "registry" ||
          origin.state === "registryDisabled" ||
          origin.state === "registryInferred")
    );
    const groups: AffectedProviderGroup[] = [];
    const byManifest = new Map<string, AffectedProviderGroup>();
    for (const origin of linked) {
      const account = origin.provider;
      const key = origin.manifestUrl || origin.manifestId || origin.providerId;
      const hint = manifests[account.id]?.displayName?.trim();
      let group = byManifest.get(key);
      if (!group) {
        const manifestId = origin.manifestId || origin.providerId;
        group = {
          key,
          manifestId,
          manifestUrl: origin.manifestUrl,
          displayName: hint || manifestId,
          accounts: []
        };
        byManifest.set(key, group);
        groups.push(group);
      } else if (hint && group.displayName === group.manifestId) {
        group.displayName = hint;
      }
      group.accounts.push(account);
    }
    result[source.id] = {
      groups,
      providerCount: groups.length,
      accountCount: linked.length,
      mismatchCount: origins.filter(
        (origin) =>
          origin.state === "registryAddressChanged" && origin.changedSourceId === source.id
      ).length
    };
  }
  return result;
}

function withSourceField(
  source: RemoteProviderRegistrySource,
  field: SourceField,
  value: string
): RemoteProviderRegistrySource {
  if (field === "name") return { ...source, name: value };
  if (field === "url") return { ...source, url: value };
  return { ...source, providerProxyUrl: value };
}

function sourceLabel(source: RemoteProviderRegistrySource): string {
  return (source.name ?? "").trim() || (source.url ?? "").trim() || source.id;
}

export function RegistrySourceManager({
  sources,
  installedProviders,
  installedManifests = EMPTY_MANIFESTS,
  catalogEntries = EMPTY_CATALOG_ENTRIES,
  onSourcesChange,
  onTestSource,
  onOpenGuide,
  onBackToAddProvider,
  busy = false
}: RegistrySourceManagerProps) {
  const { language, t } = useI18n();
  const copy = getCopy(language !== "en");
  const resolvedSources = useMemo(() => resolveRegistrySourceIds(sources), [sources]);
  const normalizedSources = useMemo(
    () => resolvedSources.map(normalizeSourceForCatalog),
    [resolvedSources]
  );
  const idPrefix = useId().replace(/[^a-zA-Z0-9_-]/g, "");

  const [fieldDrafts, setFieldDrafts] = useState<Record<string, SourceFieldDrafts>>({});
  const [testingIds, setTestingIds] = useState<Record<string, boolean>>({});
  const [testFeedback, setTestFeedback] = useState<Record<string, { ok: boolean; message: string }>>({});
  const [pendingRemovalId, setPendingRemovalId] = useState<string | null>(null);
  const [removalAcknowledged, setRemovalAcknowledged] = useState(false);
  const [removedSources, setRemovedSources] = useState<RemovedSourceEntry[]>([]);
  const [restoreErrors, setRestoreErrors] = useState<Record<string, string>>({});
  const testRunSequence = useRef<Record<string, number>>({});
  const previousConnections = useRef<Record<string, string> | null>(null);

  const associations = useMemo(
    () =>
      computeAssociations(
        normalizedSources,
        installedProviders,
        installedManifests,
        catalogEntries
      ),
    [normalizedSources, installedProviders, installedManifests, catalogEntries]
  );
  const pendingRemovalSource = pendingRemovalId
    ? resolvedSources.find((source) => source.id === pendingRemovalId) ?? null
    : null;
  const pendingAssociation = pendingRemovalSource ? associations[pendingRemovalSource.id] : null;

  /** Drop visible/in-flight connection feedback for a source. */
  function clearSourceTestFeedback(sourceId: string) {
    testRunSequence.current[sourceId] = (testRunSequence.current[sourceId] ?? 0) + 1;
    setTestingIds((current) => omitKey(current, sourceId));
    setTestFeedback((current) => omitKey(current, sourceId));
  }

  // Feedback describes one address; URL/proxy edits and external source changes
  // discard it (and any stale in-flight response).
  useEffect(() => {
    const current: Record<string, string> = {};
    for (const source of resolvedSources) {
      current[source.id] = `${source.url ?? ""}\u0000${source.providerProxyUrl ?? ""}`;
    }
    const previous = previousConnections.current;
    if (previous) {
      for (const [sourceId, fingerprint] of Object.entries(previous)) {
        if (current[sourceId] !== fingerprint) clearSourceTestFeedback(sourceId);
      }
    }
    previousConnections.current = current;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [resolvedSources]);

  function nameError(sourceId: string, rawName: string): string | null {
    const trimmed = rawName.trim();
    if (!trimmed) return copy.nameRequired;
    return findSourceNameConflict(normalizedSources, { id: sourceId, name: rawName })
      ? copy.nameDuplicate(trimmed)
      : null;
  }

  function urlError(sourceId: string, rawUrl: string): string | null {
    const trimmed = rawUrl.trim();
    return trimmed && findSourceUrlConflict(normalizedSources, { id: sourceId, url: rawUrl })
      ? copy.urlDuplicate(trimmed)
      : null;
  }

  function addSource() {
    if (busy) return;
    onSourcesChange([
      ...resolvedSources,
      {
        // Legacy autoUpdate is kept for compatibility; no auto-upgrade path
        // exists and the page deliberately exposes no toggle for it.
        id: nextRegistrySourceId(
          collectReservedSourceIds(resolvedSources, removedSources, installedProviders)
        ),
        name: uniqueCustomSourceName(resolvedSources, removedSources, t.remoteProviders.customSource),
        url: "",
        providerProxyUrl: null,
        autoUpdate: resolvedSources[0]?.autoUpdate ?? true,
        enabled: true
      }
    ]);
  }

  function changeField(source: RemoteProviderRegistrySource, field: SourceField, value: string) {
    if (busy) return;
    const error =
      field === "name" ? nameError(source.id, value) : field === "url" ? urlError(source.id, value) : null;
    if (error) {
      // Keep invalid text locally so it can be fixed; never write it to the draft.
      setFieldDrafts((current) => ({
        ...current,
        [source.id]: { ...current[source.id], [field]: value }
      }));
      return;
    }
    if (field !== "name") clearSourceTestFeedback(source.id);
    setFieldDrafts((current) => {
      const entry = current[source.id];
      if (!entry || entry[field] === undefined) return current;
      const updated = { ...entry };
      delete updated[field];
      const next = { ...current };
      if (Object.keys(updated).length === 0) delete next[source.id];
      else next[source.id] = updated;
      return next;
    });
    onSourcesChange(
      resolvedSources.map((candidate) =>
        candidate.id === source.id ? withSourceField(candidate, field, value) : candidate
      )
    );
  }

  function setSourceEnabled(sourceId: string, enabled: boolean) {
    if (busy) return;
    onSourcesChange(
      resolvedSources.map((source) => (source.id === sourceId ? { ...source, enabled } : source))
    );
  }

  async function testSource(source: RemoteProviderRegistrySource) {
    const sourceId = source.id;
    if (busy || !(source.url ?? "").trim()) return;
    const runId = (testRunSequence.current[sourceId] ?? 0) + 1;
    testRunSequence.current[sourceId] = runId;
    const isStale = () => testRunSequence.current[sourceId] !== runId;
    setTestingIds((current) => ({ ...current, [sourceId]: true }));
    setTestFeedback((current) => omitKey(current, sourceId));
    try {
      const result = await onTestSource(source);
      if (isStale()) return;
      const ok = Boolean(result?.ok);
      const detail = typeof result?.message === "string" ? result.message.trim() : "";
      const count = result?.entryCount;
      const message = ok
        ? detail ||
          (typeof count === "number" && Number.isFinite(count)
            ? copy.testSuccessCount(Math.max(0, Math.trunc(count)))
            : copy.testSuccess)
        : detail
          ? copy.testFailedWith(detail)
          : copy.testFailed;
      setTestFeedback((current) => ({ ...current, [sourceId]: { ok, message } }));
    } catch (error) {
      if (isStale()) return;
      const detail =
        error instanceof Error ? error.message.trim() : typeof error === "string" ? error.trim() : "";
      setTestFeedback((current) => ({
        ...current,
        [sourceId]: { ok: false, message: detail ? copy.testFailedWith(detail) : copy.testFailed }
      }));
    } finally {
      if (!isStale()) setTestingIds((current) => omitKey(current, sourceId));
    }
  }

  function openRemoveDialog(sourceId: string) {
    if (busy) return;
    setPendingRemovalId(sourceId);
    setRemovalAcknowledged(false);
  }

  function closeRemoveDialog() {
    setPendingRemovalId(null);
    setRemovalAcknowledged(false);
  }

  function confirmRemoveSource() {
    if (!pendingRemovalSource || !removalAcknowledged || busy) return;
    const sourceId = pendingRemovalSource.id;
    const index = resolvedSources.findIndex((source) => source.id === sourceId);
    if (index < 0) {
      closeRemoveDialog();
      return;
    }
    clearSourceTestFeedback(sourceId);
    setFieldDrafts((current) => omitKey(current, sourceId));
    setRestoreErrors((current) => omitKey(current, sourceId));
    setRemovedSources((current) => [
      ...current.filter((entry) => entry.source.id !== sourceId),
      { source: pendingRemovalSource, index }
    ]);
    onSourcesChange(resolvedSources.filter((source) => source.id !== sourceId));
    closeRemoveDialog();
  }

  function restoreRemovedSource(entry: RemovedSourceEntry) {
    if (busy) return;
    const { source } = entry;
    const error = resolvedSources.some((active) => active.id === source.id)
      ? copy.restoreIdConflict
      : findSourceNameConflict(normalizedSources, { id: source.id, name: source.name ?? "" })
        ? copy.restoreNameConflict((source.name ?? "").trim())
        : findSourceUrlConflict(normalizedSources, { id: source.id, url: source.url ?? "" })
          ? copy.restoreUrlConflict((source.url ?? "").trim())
          : null;
    if (error) {
      setRestoreErrors((current) => ({ ...current, [source.id]: error }));
      return;
    }
    const position = Math.max(0, Math.min(entry.index, resolvedSources.length));
    setRemovedSources((current) => current.filter((item) => item.source.id !== source.id));
    setRestoreErrors((current) => omitKey(current, source.id));
    onSourcesChange([...resolvedSources.slice(0, position), source, ...resolvedSources.slice(position)]);
  }

  function restoreDefaultSource() {
    if (busy) return;
    const defaultUrl = DEFAULT_REMOTE_PROVIDER_REGISTRY_URL;
    const defaultName = t.remoteProviders.projectMaintainedSource;
    const removedMatch =
      removedSources.find(
        (entry) =>
          (entry.source.url ?? "").trim() === defaultUrl &&
          normalizeSourceName(entry.source.name) === normalizeSourceName(defaultName)
      ) ?? removedSources.find((entry) => (entry.source.url ?? "").trim() === defaultUrl);
    if (removedMatch) {
      const { source } = removedMatch;
      setRemovedSources((current) => current.filter((item) => item.source.id !== source.id));
      setRestoreErrors((current) => omitKey(current, source.id));
      const position = Math.min(removedMatch.index, resolvedSources.length);
      onSourcesChange([...resolvedSources.slice(0, position), source, ...resolvedSources.slice(position)]);
      return;
    }
    const reserved = collectReservedSourceIds(resolvedSources, removedSources, installedProviders);
    onSourcesChange([
      ...resolvedSources,
      {
        id: reserved.has("official") ? nextRegistrySourceId(reserved) : "official",
        name: defaultName,
        url: defaultUrl,
        providerProxyUrl: null,
        autoUpdate:
          resolvedSources[0]?.autoUpdate ??
          removedSources[removedSources.length - 1]?.source.autoUpdate ??
          true,
        enabled: true
      }
    ]);
  }

  const modalTitleId = pendingRemovalSource
    ? `remove-source-dialog-title-${pendingRemovalSource.id}`
    : undefined;

  return (
    <>
      <div className="settings-section-title provider-subpage__title">
        <h3>{t.remoteProviders.manageSourcesTitle}</h3>
        <div className="settings-section-actions">
          {onBackToAddProvider ? (
            <button type="button" className="button-secondary" onClick={onBackToAddProvider} data-testid="back-to-add-provider">
              {t.remoteProviders.backToAddProvider}
            </button>
          ) : null}
          {onOpenGuide ? (
            <button type="button" className="button-secondary" onClick={() => void onOpenGuide()} data-testid="open-remote-provider-guide">
              {t.remoteProviders.openGuide}
            </button>
          ) : null}
        </div>
      </div>

      <section className="remote-provider-source" aria-labelledby="provider-source-settings-title">
        <div className="settings-section-title">
          <h3 id="provider-source-settings-title">{t.remoteProviders.sourceSettings}</h3>
          <button type="button" className="button-secondary" onClick={addSource} disabled={busy} data-testid="add-provider-source">
            {t.remoteProviders.addSource}
          </button>
        </div>
        <p className="registry-source-manager__note">{copy.sourcePageNote}</p>

        {resolvedSources.length === 0 ? (
          <div className="registry-source-empty" role="status" data-testid="provider-source-empty">
            <strong>{copy.emptyTitle}</strong>
            <p>{copy.emptyBody}</p>
            <button type="button" className="button-secondary" onClick={restoreDefaultSource} disabled={busy} data-testid="restore-default-provider-source">
              {copy.restoreDefaultSource}
            </button>
          </div>
        ) : (
          <div className="provider-source-list">
            {resolvedSources.map((source, index) => {
              const association = associations[source.id];
              const draft = fieldDrafts[source.id];
              const effectiveName = draft?.name ?? source.name ?? "";
              const effectiveUrl = draft?.url ?? source.url ?? "";
              const effectiveProxyUrl = draft?.providerProxyUrl ?? source.providerProxyUrl ?? "";
              const nameIssue = nameError(source.id, effectiveName);
              const urlIssue = urlError(source.id, effectiveUrl);
              const hasPendingDraft = Boolean(draft && Object.keys(draft).length > 0);
              const testing = Boolean(testingIds[source.id]);
              const feedback = testFeedback[source.id];
              const nameErrorId = `${idPrefix}-source-name-error-${index}`;
              const urlErrorId = `${idPrefix}-source-url-error-${index}`;
              return (
                <article className="remote-provider-item registry-source-card" key={source.id} data-testid={`registry-source-item-${source.id}`}>
                  <div className="registry-source-card__identity">
                    <strong>{sourceLabel(source)}</strong>
                    <span title={source.id}>{source.id}</span>
                  </div>
                  <div className="settings-grid provider-source-form">
                    <label>
                      {t.remoteProviders.sourceName}
                      <input
                        data-testid={`provider-source-name-${source.id}`}
                        type="text"
                        value={effectiveName}
                        disabled={busy}
                        aria-invalid={Boolean(nameIssue)}
                        aria-describedby={nameIssue ? nameErrorId : undefined}
                        onChange={(event) => changeField(source, "name", event.currentTarget.value)}
                      />
                    </label>
                    <label>
                      {t.remoteProviders.sourceUrl}
                      <input
                        data-testid={index === 0 ? "remote-provider-url-input" : `provider-source-url-${source.id}`}
                        type="text"
                        value={effectiveUrl}
                        disabled={busy}
                        placeholder={t.remoteProviders.registryUrlPlaceholder}
                        aria-invalid={Boolean(urlIssue)}
                        aria-describedby={urlIssue ? urlErrorId : undefined}
                        onChange={(event) => changeField(source, "url", event.currentTarget.value)}
                      />
                    </label>
                    <label>
                      {t.remoteProviders.providerProxyUrl}
                      <input
                        data-testid={index === 0 ? "remote-provider-proxy-url-input" : `provider-source-proxy-${source.id}`}
                        type="text"
                        value={effectiveProxyUrl}
                        disabled={busy}
                        placeholder={t.remoteProviders.providerProxyPlaceholder}
                        onChange={(event) => changeField(source, "providerProxyUrl", event.currentTarget.value)}
                      />
                    </label>
                    <div className="provider-source-toggles">
                      <label className="checkbox-row settings-toggle-row">
                        <input
                          type="checkbox"
                          data-testid={`registry-source-enabled-${source.id}`}
                          checked={source.enabled ?? true}
                          disabled={busy}
                          onChange={(event) => setSourceEnabled(source.id, event.currentTarget.checked)}
                        />
                        {t.remoteProviders.sourceEnabled}
                      </label>
                    </div>
                  </div>

                  {nameIssue ? (
                    <div className="field-error" id={nameErrorId} role="alert" data-testid={`provider-source-name-error-${source.id}`}>
                      {nameIssue}
                    </div>
                  ) : null}
                  {urlIssue ? (
                    <div className="field-error" id={urlErrorId} role="alert" data-testid={`provider-source-url-error-${source.id}`}>
                      {urlIssue}
                    </div>
                  ) : null}

                  <div className="registry-source-associations" data-testid={`registry-source-associations-${source.id}`}>
                    <span className="registry-source-associations__label">{copy.associatedLabel}</span>
                    <span className="registry-source-associations__chip" data-testid={`registry-source-provider-count-${source.id}`}>
                      {copy.providerCount(association.providerCount)}
                    </span>
                    <span className="registry-source-associations__chip" data-testid={`registry-source-account-count-${source.id}`}>
                      {copy.accountCount(association.accountCount)}
                    </span>
                    {association.mismatchCount > 0 ? (
                      <span className="registry-source-associations__mismatch" data-testid={`registry-source-address-mismatch-${source.id}`}>
                        {copy.addressMismatch(association.mismatchCount)}
                      </span>
                    ) : null}
                  </div>

                  {!effectiveUrl.trim() ? <p className="registry-source-hint">{copy.urlBlankHint}</p> : null}
                  {feedback ? (
                    <div
                      className={
                        feedback.ok
                          ? "settings-message registry-source-feedback"
                          : "settings-message registry-source-feedback registry-source-feedback--error"
                      }
                      role={feedback.ok ? "status" : "alert"}
                      data-testid={`registry-source-test-result-${source.id}`}
                    >
                      {feedback.message}
                    </div>
                  ) : null}

                  <div className="remote-provider-actions">
                    <button
                      type="button"
                      className="button-secondary button-compact"
                      data-testid={`registry-source-test-${source.id}`}
                      disabled={busy || testing || hasPendingDraft || !(source.url ?? "").trim()}
                      onClick={() => void testSource(source)}
                    >
                      {testing ? copy.testing : copy.testConnection}
                    </button>
                    <button
                      type="button"
                      className="button-danger button-compact"
                      data-testid={`registry-source-remove-${source.id}`}
                      disabled={busy}
                      onClick={() => openRemoveDialog(source.id)}
                    >
                      {t.remoteProviders.removeSource}
                    </button>
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </section>

      {removedSources.length > 0 ? (
        <section className="registry-source-removed" aria-label={copy.removedTitle} data-testid="removed-sources-banner">
          <div>
            <h4 className="registry-source-removed__title">{copy.removedTitle}</h4>
            <p className="registry-source-removed__hint">{copy.removedHint}</p>
          </div>
          <ul className="registry-source-removed__list">
            {removedSources.map((entry) => (
              <li className="registry-source-removed__item" key={entry.source.id} data-testid={`removed-source-item-${entry.source.id}`}>
                <div className="registry-source-removed__identity">
                  <strong>{sourceLabel(entry.source)}</strong>
                  <span title={entry.source.id}>{(entry.source.url ?? "").trim() || entry.source.id}</span>
                </div>
                <div className="registry-source-removed__actions">
                  {restoreErrors[entry.source.id] ? (
                    <span className="field-error" role="alert" data-testid={`restore-source-error-${entry.source.id}`}>
                      {restoreErrors[entry.source.id]}
                    </span>
                  ) : null}
                  <button
                    type="button"
                    className="button-secondary button-compact"
                    data-testid={`restore-removed-source-${entry.source.id}`}
                    disabled={busy}
                    onClick={() => restoreRemovedSource(entry)}
                  >
                    {copy.restore}
                  </button>
                </div>
              </li>
            ))}
          </ul>
        </section>
      ) : null}

      {pendingRemovalSource && pendingAssociation && modalTitleId ? (
        <div className="dialog-overlay" role="presentation">
          <section
            className="dialog registry-source-dialog"
            role="dialog"
            aria-modal="true"
            aria-labelledby={modalTitleId}
            data-testid="remove-source-dialog"
          >
            <h3 id={modalTitleId}>{copy.removeTitle(sourceLabel(pendingRemovalSource))}</h3>
            <p data-testid="remove-source-summary">
              {copy.removeIntro(pendingAssociation.providerCount, pendingAssociation.accountCount)}
            </p>
            {resolvedSources.length <= 1 ? (
              <p className="registry-source-dialog__last" data-testid="remove-source-last-note">
                {copy.lastSourceNote}
              </p>
            ) : null}

            <h4 className="registry-source-dialog__section-title">{copy.affectedHeading}</h4>
            {pendingAssociation.groups.length === 0 ? (
              <p data-testid="remove-source-no-affected">{copy.noAffectedAccounts}</p>
            ) : (
              <ul className="registry-source-affected-list" data-testid="remove-source-affected-list">
                {pendingAssociation.groups.map((group) => (
                  <li
                    key={group.key}
                    className="registry-source-affected-provider"
                    data-testid={`remove-source-affected-provider-${group.manifestId}`}
                  >
                    <div className="registry-source-affected-provider__head">
                      <span className="registry-source-affected-provider__name">{group.displayName}</span>
                      <span className="registry-source-associations__chip" data-testid={`remove-source-affected-count-${group.manifestId}`}>
                        {copy.accountCount(group.accounts.length)}
                      </span>
                    </div>
                    {group.displayName !== group.manifestId ? (
                      <code className="registry-source-affected-provider__meta">{group.manifestId}</code>
                    ) : null}
                    <ul className="registry-source-account-list">
                      {group.accounts.map((account) => (
                        <li key={account.id} data-testid={`remove-source-affected-account-${account.id}`}>
                          {account.name?.trim() || account.id}
                          <code>{account.id}</code>
                        </li>
                      ))}
                    </ul>
                  </li>
                ))}
              </ul>
            )}

            <label className="checkbox-row settings-toggle-row registry-source-dialog__ack">
              <input
                type="checkbox"
                data-testid={`remove-source-acknowledge-${pendingRemovalSource.id}`}
                checked={removalAcknowledged}
                disabled={busy}
                onChange={(event) => setRemovalAcknowledged(event.currentTarget.checked)}
              />
              {copy.acknowledgeRemoval}
            </label>
            <div className="dialog-actions">
              <button type="button" className="button-secondary" data-testid="cancel-remove-source" disabled={busy} onClick={closeRemoveDialog}>
                {t.settings.cancel}
              </button>
              <button
                type="button"
                className="button-danger"
                data-testid={`confirm-remove-source-${pendingRemovalSource.id}`}
                disabled={!removalAcknowledged || busy}
                onClick={confirmRemoveSource}
              >
                {t.remoteProviders.removeSource}
              </button>
            </div>
          </section>
        </div>
      ) : null}
    </>
  );
}
