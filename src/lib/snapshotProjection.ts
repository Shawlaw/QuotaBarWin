import type {
  AppConfig,
  AppSnapshot,
  ProviderSnapshot,
  QuotaWindow,
  RefreshInstance,
  RemoteProviderConfig,
} from "../types";
import { providerStatusForInstance } from "./providerStatus";

function configuredWindowIds(visibleWindowIds: string[] | undefined): string[] {
  return Array.from(
    new Set((visibleWindowIds ?? []).map((id) => id.trim()).filter(Boolean)),
  );
}

/**
 * Applies the user's visible-window list to quota windows.
 *
 * Mirrors `remote_provider_runner::apply_visible_windows`: entries match by id
 * first, then by the provider-supplied label, and windows missing from a
 * non-empty list stay hidden. Keeping the projection identical is what lets a
 * reorder show up immediately instead of waiting for the next provider run.
 */
export function applyVisibleWindowOrder(
  windows: QuotaWindow[],
  visibleWindowIds: string[] | undefined,
): QuotaWindow[] {
  const configured = configuredWindowIds(visibleWindowIds);
  if (configured.length === 0) {
    return windows;
  }

  const selected = new Set<number>();
  const ordered: QuotaWindow[] = [];
  for (const wanted of configured) {
    for (const [index, window] of windows.entries()) {
      if (!selected.has(index) && window.id === wanted) {
        selected.add(index);
        ordered.push(window);
      }
    }
    for (const [index, window] of windows.entries()) {
      if (!selected.has(index) && window.label === wanted) {
        selected.add(index);
        ordered.push(window);
      }
    }
  }
  return ordered;
}

export function projectProviderSnapshot(
  provider: ProviderSnapshot,
  config: RemoteProviderConfig,
): ProviderSnapshot {
  const labelOverrides = config.windowLabelOverrides ?? {};
  return {
    ...provider,
    name: config.name,
    windows: applyVisibleWindowOrder(provider.windows, config.visibleWindowIds).map(
      (window) => ({
        ...window,
        label: labelOverrides[window.id] ?? window.label,
      }),
    ),
  };
}

export function projectSnapshotForConfig(
  snapshot: AppSnapshot | null,
  config: AppConfig,
): AppSnapshot | null {
  if (!snapshot) {
    return snapshot;
  }

  const providersById = new Map(snapshot.providers.map((provider) => [provider.id, provider]));
  return {
    ...snapshot,
    providers: config.providers.flatMap((providerConfig) => {
      if (!providerConfig.enabled) {
        return [];
      }

      const provider = providersById.get(providerConfig.id);
      return provider ? [projectProviderSnapshot(provider, providerConfig)] : [];
    }),
  };
}

/** A provider that is usable in the overview: enabled and past guided setup. */
export function isUsableProvider(provider: RemoteProviderConfig): boolean {
  return (
    provider.enabled && provider.setupState !== "pending" && provider.setupState !== "unverified"
  );
}

/**
 * Overlay for the "Save and test" preview. The test run never commits to the
 * backend store, so its row is client-only state that is shown until the
 * backend holds data for the same provider.
 */
export function mergeTestedProviderSnapshot(
  snapshot: AppSnapshot | null,
  testedProvider: ProviderSnapshot | null | undefined,
): AppSnapshot | null {
  if (!testedProvider) {
    return snapshot;
  }

  const refreshedAt =
    testedProvider.updatedAt ?? snapshot?.refreshedAt ?? new Date().toISOString();
  const base: AppSnapshot = snapshot ?? {
    schemaVersion: 1,
    refreshedAt,
    providers: []
  };
  return {
    ...base,
    refreshedAt,
    providers: [
      ...base.providers.filter((provider) => provider.id !== testedProvider.id),
      testedProvider
    ]
  };
}

/**
 * Whether a "Save and test" preview row is still the freshest data the UI has
 * for its provider. The backend wins as soon as it holds a row that is at
 * least as fresh as the test; a preview is also dropped when the instance was
 * superseded (its credentials changed, so the preview belongs to another
 * account) or a later attempt already finished without producing a row.
 */
export function testedProviderIsCurrent(
  testedProvider: ProviderSnapshot,
  view: { snapshot: AppSnapshot | null; instances: readonly RefreshInstance[] } | null,
): boolean {
  if (!view) {
    return true;
  }

  const testedAt = testedProvider.updatedAt ?? "";
  const row = view.snapshot?.providers.find((provider) => provider.id === testedProvider.id);
  if (row) {
    return (row.updatedAt ?? "") < testedAt;
  }

  const instance = view.instances.find((entry) => entry.instanceId === testedProvider.id);
  if (!instance) {
    return true;
  }
  if (instance.outcome === "superseded" || instance.outcome === "disabled") {
    return false;
  }
  if (
    instance.rowIds.length === 0 &&
    instance.phase === "idle" &&
    (instance.lastAttemptAt ?? "") > testedAt
  ) {
    return false;
  }
  return true;
}

/**
 * The synthetic row for an instance that holds no accepted data (cold start,
 * or rows dropped by a credential change). It never carries numbers: the
 * status is `error` after a failure and `unknown` otherwise, so the UI shows a
 * placeholder instead of 0% or a fabricated update time.
 */
export function placeholderProviderForInstance(
  instance: RefreshInstance,
  config: RemoteProviderConfig,
): ProviderSnapshot {
  return {
    id: instance.instanceId,
    name: config.name,
    status: providerStatusForInstance(instance),
    source: config.kind === "remote" ? "remote" : "native",
    updatedAt: null,
    windows: [],
    error: null,
    diagnostics: null,
    metadata: null,
  };
}

/**
 * Rows for the main overview, in config order: the backend snapshot projected
 * through the committed config (disabled, deleted and unknown rows are
 * dropped, names and window display follow the config), the "Save and test"
 * preview where it is still current, and a placeholder for every enabled
 * instance that has no row yet.
 */
export function projectOverviewRows(
  snapshot: AppSnapshot | null,
  config: AppConfig | null,
  instances: readonly RefreshInstance[],
  testedProvider: ProviderSnapshot | null = null,
): ProviderSnapshot[] {
  if (!config) {
    // Without a config the backend projection is the only filter available.
    return mergeTestedProviderSnapshot(snapshot, testedProvider)?.providers ?? [];
  }

  const rows =
    projectSnapshotForConfig(mergeTestedProviderSnapshot(snapshot, testedProvider), config)
      ?.providers ?? [];
  const rowIds = new Set(rows.map((row) => row.id));
  const configById = new Map(config.providers.map((provider) => [provider.id, provider]));
  const placeholders = new Map<string, ProviderSnapshot>();
  for (const instance of instances) {
    if (instance.rowIds.length > 0 || rowIds.has(instance.instanceId)) {
      continue;
    }
    const providerConfig = configById.get(instance.instanceId);
    // A deleted or disabled provider never gets a card, whatever a late
    // envelope still claims.
    if (!providerConfig?.enabled) {
      continue;
    }
    placeholders.set(instance.instanceId, placeholderProviderForInstance(instance, providerConfig));
  }

  if (placeholders.size === 0) {
    return rows;
  }

  const rowsById = new Map(rows.map((row) => [row.id, row]));
  return config.providers.flatMap((provider) => {
    const row = rowsById.get(provider.id);
    if (row) {
      return [row];
    }
    const placeholder = placeholders.get(provider.id);
    return placeholder ? [placeholder] : [];
  });
}

function isDeepEqual(left: unknown, right: unknown): boolean {
  if (left === right) {
    return true;
  }
  if (typeof left !== "object" || typeof right !== "object" || left === null || right === null) {
    return false;
  }
  if (Array.isArray(left) || Array.isArray(right)) {
    if (!Array.isArray(left) || !Array.isArray(right) || left.length !== right.length) {
      return false;
    }
    return left.every((item, index) => isDeepEqual(item, right[index]));
  }
  const leftRecord = left as Record<string, unknown>;
  const rightRecord = right as Record<string, unknown>;
  const leftKeys = Object.keys(leftRecord);
  const rightKeys = Object.keys(rightRecord);
  if (leftKeys.length !== rightKeys.length) {
    return false;
  }
  return leftKeys.every(
    (key) =>
      Object.prototype.hasOwnProperty.call(rightRecord, key) &&
      isDeepEqual(leftRecord[key], rightRecord[key]),
  );
}

/**
 * Structural sharing across envelopes: every row of `next` that is deep-equal
 * to the row with the same id in `previous` is replaced by that previous
 * object. Envelopes arrive as fresh IPC payloads, so without this every card
 * would re-render on every accepted group even though its data did not change.
 */
export function retainUnchangedProviders(
  previous: readonly ProviderSnapshot[],
  next: readonly ProviderSnapshot[],
): ProviderSnapshot[] {
  if (previous.length === 0 || next.length === 0) {
    return [...next];
  }
  const previousById = new Map(previous.map((row) => [row.id, row]));
  return next.map((row) => {
    const candidate = previousById.get(row.id);
    return candidate !== undefined && isDeepEqual(candidate, row) ? candidate : row;
  });
}
