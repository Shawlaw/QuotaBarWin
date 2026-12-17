import { describe, expect, test } from "vitest";
import { DEFAULT_REMOTE_PROVIDER_REGISTRY_URL } from "./defaults";
import type {
  ProviderInstallSource,
  RemoteProviderCatalogEntry,
  RemoteProviderCatalogResult,
  RemoteProviderConfig,
  RemoteProviderRegistrySettings,
} from "../types";
import type { UpdateInfo } from "./api";
import {
  buildCatalogGroups,
  buildProviderCatalog,
  buildSourceViews,
  countSourceAccounts,
  filterCatalogGroups,
  findMigrationTargets,
  findSourceNameConflict,
  findSourceUrlConflict,
  groupAccountOrigins,
  isUpdateAvailable,
  isUpdateCheckSuccessful,
  nextRegistrySourceId,
  normalizeProviderSources,
  observeAccountInCatalog,
  resolveAccountOrigin,
  resolveAccountOrigins,
  type NormalizedRegistrySource,
  type ProviderSourceLoad,
  type ProviderSourceView,
  type SourceCatalogEntry,
} from "./providerCatalog";

function makeSource(
  overrides: Partial<NormalizedRegistrySource> & { id: string }
): NormalizedRegistrySource {
  return {
    name: overrides.id,
    url: `https://${overrides.id}.example/registry.json`,
    providerProxyUrl: null,
    autoUpdate: true,
    enabled: true,
    ...overrides,
  };
}

function rawEntry(
  overrides: Partial<RemoteProviderCatalogEntry> = {}
): RemoteProviderCatalogEntry {
  return {
    id: "kimi",
    displayName: "Kimi",
    version: "1.0.0",
    description: null,
    providerUrl: "https://a.example/kimi/provider.json",
    checksum: "sha256:kimi",
    installed: false,
    error: null,
    permissions: ["network"],
    ...overrides,
  };
}

function catalogEntry(
  source: NormalizedRegistrySource,
  overrides: Partial<RemoteProviderCatalogEntry> = {}
): SourceCatalogEntry {
  return {
    ...rawEntry({
      providerUrl: `https://${source.id}.example/kimi/provider.json`,
      ...overrides,
    }),
    sourceId: source.id,
    sourceName: source.name,
    sourceRegistryUrl: source.url,
    sourceCachedAt: null,
    sourceProxyUrl: source.providerProxyUrl,
    sourceAutoUpdate: source.autoUpdate,
  };
}

function makeView(
  source: NormalizedRegistrySource,
  entries: SourceCatalogEntry[] = [],
  status: ProviderSourceView["status"] = "ok"
): ProviderSourceView {
  return {
    ...source,
    status,
    fresh: status === "ok",
    cachedAt: null,
    refreshError: null,
    error: status === "error" ? "source failed" : null,
    entries,
  };
}

function makeProvider(
  id: string,
  overrides: Partial<RemoteProviderConfig> = {}
): RemoteProviderConfig {
  return {
    id,
    name: id,
    enabled: true,
    kind: "remote",
    version: "1.0.0",
    manifestUrl: "https://a.example/kimi/provider.json",
    sourceUrl: "https://a.example/kimi/provider.cjs",
    runtime: "node",
    autoUpdate: true,
    updateIntervalSeconds: 3600,
    timeoutSeconds: 30,
    ...overrides,
  };
}

function registryInstall(
  registryUrl: string | null,
  overrides: Partial<ProviderInstallSource> = {}
): ProviderInstallSource {
  return {
    type: "registry",
    manifestId: "kimi",
    registryId: null,
    registryName: null,
    registryUrl,
    ...overrides,
  };
}

function makeUpdate(overrides: Partial<UpdateInfo> & { id: string }): UpdateInfo {
  return {
    available: false,
    newChecksum: null,
    updateManifestUrl: null,
    currentVersion: "1.0.0",
    newVersion: null,
    checkedAt: "2026-12-17T00:00:00Z",
    error: null,
    ...overrides,
  };
}

function updates(...items: UpdateInfo[]): Record<string, UpdateInfo> {
  return Object.fromEntries(items.map((item) => [item.id, item]));
}

function catalogResult(
  entries: RemoteProviderCatalogEntry[],
  overrides: Partial<RemoteProviderCatalogResult> = {}
): RemoteProviderCatalogResult {
  return {
    entries,
    fromCache: false,
    cachedAt: "2026-12-17T00:00:00Z",
    refreshError: null,
    ...overrides,
  };
}

const SOURCE_A = makeSource({ id: "a", name: "Source A", url: "https://a.example/registry.json" });
const SOURCE_B = makeSource({ id: "b", name: "Source B", url: "https://b.example/registry.json" });
const SOURCE_OFF = makeSource({
  id: "off",
  name: "Disabled source",
  url: "https://off.example/registry.json",
  enabled: false,
});
const MANIFEST_A = "https://a.example/kimi/provider.json";
const MANIFEST_B = "https://b.example/kimi/provider.json";

describe("normalizeProviderSources", () => {
  test("an explicitly empty source list stays empty even with a legacy registry URL", () => {
    const settings: RemoteProviderRegistrySettings = {
      registryUrl: "https://legacy.example/registry.json",
      providerProxyUrl: "http://proxy.example:8080",
      autoUpdate: true,
      sources: [],
    };
    expect(normalizeProviderSources(settings, "Official")).toEqual([]);
  });

  test("an undefined source list with an empty legacy URL stays empty", () => {
    for (const registryUrl of [null, undefined, "", "   "]) {
      const settings: RemoteProviderRegistrySettings = {
        registryUrl,
        providerProxyUrl: null,
        autoUpdate: true,
      };
      expect(normalizeProviderSources(settings, "Official")).toEqual([]);
    }
  });

  test("a legacy registry URL uses the supplied custom name, or the URL without sensitive parts", () => {
    const settings: RemoteProviderRegistrySettings = {
      registryUrl: "  https://legacy.example/registry.json  ",
      providerProxyUrl: "  http://proxy.example:8080  ",
      autoUpdate: false,
    };
    expect(normalizeProviderSources(settings, "Official", "Community")).toEqual([
      {
        id: "official",
        name: "Community",
        url: "https://legacy.example/registry.json",
        providerProxyUrl: "http://proxy.example:8080",
        autoUpdate: false,
        enabled: true,
      },
    ]);
    // Without a custom name, a custom URL must not claim to be the
    // project-maintained source. Userinfo, query, and hash are dropped.
    expect(
      normalizeProviderSources(
        {
          registryUrl:
            "https://user:secret-pass@mirror.example/registry.json?token=abc#frag",
          providerProxyUrl: null,
          autoUpdate: true,
        },
        "Official"
      )[0].name
    ).toBe("https://mirror.example/registry.json");
  });

  test("only the built-in default registry URL carries the official source name", () => {
    const legacyDefault: RemoteProviderRegistrySettings = {
      registryUrl: DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      providerProxyUrl: null,
      autoUpdate: true,
    };
    expect(normalizeProviderSources(legacyDefault, "Official")[0].name).toBe("Official");

    const customLegacy: RemoteProviderRegistrySettings = {
      registryUrl: "https://mirror.example/registry.json",
      providerProxyUrl: null,
      autoUpdate: true,
    };
    expect(normalizeProviderSources(customLegacy, "Official")[0].name).toBe(
      "https://mirror.example/registry.json"
    );

    const explicit: RemoteProviderRegistrySettings = {
      registryUrl: null,
      providerProxyUrl: null,
      autoUpdate: true,
      sources: [
        { id: "a", name: "", url: "https://mirror.example/registry.json", enabled: true },
        { id: "b", name: "  ", url: DEFAULT_REMOTE_PROVIDER_REGISTRY_URL, enabled: true },
        { id: "c", name: "", url: "", enabled: true },
      ],
    };
    const sources = normalizeProviderSources(explicit, "Official", "Community");
    expect(sources[0].name).toBe("Community 1");
    expect(sources[1].name).toBe("Official 2");
    // An empty draft URL still uses the custom label, never the official name.
    expect(sources[2].name).toBe("Community 3");
  });

  test("explicit sources fill ids and defaults while keeping drafts and disabling state", () => {
    const settings: RemoteProviderRegistrySettings = {
      registryUrl: "https://ignored.example/registry.json",
      providerProxyUrl: "http://ignored-proxy.example",
      autoUpdate: false,
      sources: [
        { id: "", name: "", url: "  https://one.example/registry.json  ", enabled: true },
        {
          id: "source-2",
          name: "Two",
          url: "https://two.example/registry.json",
          providerProxyUrl: "   ",
          autoUpdate: true,
          enabled: false,
        },
        { id: "source-2", name: "Three", url: "", enabled: true },
      ],
    };
    const sources = normalizeProviderSources(settings, "Official", "Community");
    expect(sources).toEqual([
      {
        id: "source-1",
        name: "Community 1",
        url: "https://one.example/registry.json",
        providerProxyUrl: null,
        autoUpdate: false,
        enabled: true,
      },
      {
        id: "source-2",
        name: "Two",
        url: "https://two.example/registry.json",
        providerProxyUrl: null,
        autoUpdate: true,
        enabled: false,
      },
      {
        id: "source-2-2",
        name: "Three",
        url: "",
        providerProxyUrl: null,
        autoUpdate: false,
        enabled: true,
      },
    ]);
  });
});

describe("source identity helpers", () => {
  test("nextRegistrySourceId returns the smallest unused id, including historical references", () => {
    expect(nextRegistrySourceId([])).toBe("source-1");
    expect(nextRegistrySourceId(["source-1", "source-3", "other"])).toBe("source-2");
    expect(
      nextRegistrySourceId(["source-1", "source-2", "source-3"])
    ).toBe("source-4");
  });

  test("URL and name conflicts trim input, skip the edited source, and keep URLs exact", () => {
    const sources = [
      makeSource({ id: "a", name: "Alpha", url: "https://a.example/registry.json" }),
      makeSource({ id: "b", name: "Beta", url: "https://b.example/registry.json" }),
    ];
    expect(findSourceUrlConflict(sources, { id: "a", url: " https://a.example/registry.json " })).toBeNull();
    expect(findSourceUrlConflict(sources, { url: "https://b.example/registry.json" })?.id).toBe("b");
    expect(findSourceUrlConflict(sources, { url: "https://b.example/registry.json/" })).toBeNull();
    expect(findSourceUrlConflict(sources, { url: "HTTPS://B.EXAMPLE/registry.json" })).toBeNull();
    expect(findSourceNameConflict(sources, { id: "b", name: "  alpha " })?.id).toBe("a");
    expect(findSourceNameConflict(sources, { id: "a", name: "Alpha" })).toBeNull();
  });
});

describe("buildSourceViews", () => {
  test("classifies fresh, cached, failed, disabled, unconfigured, and idle sources", () => {
    const sources = [
      makeSource({
        id: "ok",
        name: "OK source",
        url: "https://ok.example/registry.json",
        providerProxyUrl: "http://proxy.example:8080",
        autoUpdate: false,
      }),
      makeSource({ id: "cache", url: "https://cache.example/registry.json" }),
      makeSource({ id: "failed", url: "https://failed.example/registry.json" }),
      makeSource({ id: "cachedError", url: "https://cached-error.example/registry.json" }),
      makeSource({ id: "disabled", url: "https://disabled.example/registry.json", enabled: false }),
      makeSource({ id: "blank", url: "   " }),
      makeSource({ id: "idle", url: "https://idle.example/registry.json" }),
    ];
    const loads: Record<string, ProviderSourceLoad> = {
      ok: {
        result: catalogResult([rawEntry({ providerUrl: "https://ok.example/kimi/provider.json" })], {
          fromCache: false,
          cachedAt: "2026-12-17T01:00:00Z",
        }),
      },
      cache: {
        result: catalogResult([rawEntry({ providerUrl: "https://cache.example/kimi/provider.json" })], {
          fromCache: true,
          cachedAt: "2026-12-17T02:00:00Z",
        }),
      },
      failed: { error: "network down" },
      cachedError: {
        result: catalogResult([rawEntry({ providerUrl: "https://cached-error.example/kimi/provider.json" })], {
          fromCache: true,
          cachedAt: "2026-12-17T03:00:00Z",
        }),
        error: "manual refresh failed",
      },
      disabled: {
        result: catalogResult([rawEntry({ providerUrl: "https://disabled.example/kimi/provider.json" })]),
      },
      blank: {
        result: catalogResult([rawEntry({ providerUrl: "https://blank.example/kimi/provider.json" })]),
      },
    };

    const views = buildSourceViews(sources, loads);
    const byId = Object.fromEntries(views.map((view) => [view.id, view]));

    expect(byId.ok.status).toBe("ok");
    expect(byId.ok.fresh).toBe(true);
    expect(byId.ok.cachedAt).toBe("2026-12-17T01:00:00Z");
    expect(byId.ok.entries).toHaveLength(1);
    expect(byId.ok.entries[0]).toMatchObject({
      sourceId: "ok",
      sourceName: "OK source",
      sourceRegistryUrl: "https://ok.example/registry.json",
      sourceCachedAt: "2026-12-17T01:00:00Z",
      sourceProxyUrl: "http://proxy.example:8080",
      sourceAutoUpdate: false,
    });

    expect(byId.cache.status).toBe("cache");
    expect(byId.cache.fresh).toBe(false);
    expect(byId.cache.cachedAt).toBe("2026-12-17T02:00:00Z");
    expect(byId.cache.entries).toHaveLength(1);
    expect(byId.cache.error).toBeNull();

    expect(byId.failed.status).toBe("error");
    expect(byId.failed.fresh).toBe(false);
    expect(byId.failed.error).toBe("network down");
    expect(byId.failed.entries).toEqual([]);

    // A failed manual refresh keeps the previous entries for offline installs.
    expect(byId.cachedError.status).toBe("error");
    expect(byId.cachedError.fresh).toBe(false);
    expect(byId.cachedError.error).toBe("manual refresh failed");
    expect(byId.cachedError.cachedAt).toBe("2026-12-17T03:00:00Z");
    expect(byId.cachedError.entries.map((entry) => entry.providerUrl)).toEqual([
      "https://cached-error.example/kimi/provider.json",
    ]);

    expect(byId.disabled.status).toBe("disabled");
    expect(byId.disabled.entries).toEqual([]);
    expect(byId.blank.status).toBe("unconfigured");
    expect(byId.blank.entries).toEqual([]);
    expect(byId.idle.status).toBe("idle");
    expect(byId.idle.fresh).toBe(false);
    expect(byId.idle.entries).toEqual([]);
  });

  test("a refresh error inside the result is an error state that keeps cached entries", () => {
    const source = makeSource({ id: "r", url: "https://r.example/registry.json" });
    const [view] = buildSourceViews([source], {
      r: {
        result: catalogResult([rawEntry()], {
          fromCache: true,
          cachedAt: "2026-12-17T04:00:00Z",
          refreshError: "timeout",
        }),
      },
    });
    expect(view.status).toBe("error");
    expect(view.fresh).toBe(false);
    expect(view.error).toBe("timeout");
    expect(view.refreshError).toBe("timeout");
    expect(view.entries).toHaveLength(1);
  });
});

describe("buildCatalogGroups", () => {
  test("same id at different addresses stays independent while the same manifest URL merges sources", () => {
    const sources = [SOURCE_A, SOURCE_B];
    const sharedUrl = "https://shared.example/kimi/provider.json";
    const views = buildSourceViews(sources, {
      a: {
        result: catalogResult([
          rawEntry({ id: "kimi", displayName: "Kimi A", providerUrl: MANIFEST_A, checksum: "sha256:a" }),
          rawEntry({ id: "shared", displayName: "Shared", providerUrl: sharedUrl, checksum: "sha256:sa" }),
          rawEntry({ id: "shared", displayName: "Shared duplicate", providerUrl: sharedUrl, checksum: "sha256:dup" }),
        ]),
      },
      b: {
        result: catalogResult([
          rawEntry({ id: "kimi", displayName: "Kimi B", providerUrl: MANIFEST_B, checksum: "sha256:b" }),
          rawEntry({ id: "shared", displayName: "Shared B", providerUrl: `  ${sharedUrl}  `, checksum: "sha256:sb" }),
        ]),
      },
    });
    const providers = [
      makeProvider("kimi-a", { manifestUrl: MANIFEST_A }),
      makeProvider("kimi-b", { manifestUrl: MANIFEST_B }),
      makeProvider("shared-1", { manifestUrl: sharedUrl }),
      makeProvider("shared-2", { manifestUrl: sharedUrl }),
      makeProvider("other", { manifestUrl: "https://other.example/kimi/provider.json" }),
    ];
    const updateInfo = updates(
      makeUpdate({ id: "shared-1", available: true }),
      makeUpdate({ id: "shared-2", available: false })
    );

    const groups = buildCatalogGroups(
      views.flatMap((view) => view.entries),
      providers,
      updateInfo
    );
    expect(groups).toHaveLength(3);

    const kimiA = groups.find((group) => group.manifestUrl === MANIFEST_A)!;
    expect(kimiA.id).toBe("kimi");
    expect(kimiA.displayName).toBe("Kimi A");
    expect(kimiA.sources.map((option) => option.sourceId)).toEqual(["a"]);
    expect(kimiA.accountCount).toBe(1);
    expect(kimiA.updateAccountIds).toEqual([]);
    expect(kimiA.error).toBeNull();
    expect(kimiA.upToDate).toBe(false);

    const kimiB = groups.find((group) => group.manifestUrl === MANIFEST_B)!;
    expect(kimiB.displayName).toBe("Kimi B");
    expect(kimiB.sources.map((option) => option.sourceId)).toEqual(["b"]);
    expect(kimiB.accountCount).toBe(1);
    expect(kimiB.error).toBeNull();

    const shared = groups.find((group) => group.manifestUrl === sharedUrl)!;
    expect(shared.sources.map((option) => option.sourceId)).toEqual(["a", "b"]);
    expect(shared.sources.map((option) => option.checksum)).toEqual(["sha256:sa", "sha256:sb"]);
    expect(shared.preferredSource?.sourceId).toBe("a");
    expect(shared.accountCount).toBe(2);
    expect(shared.updateAccountIds).toEqual(["shared-1"]);
    expect(shared.updateCount).toBe(1);
    expect(shared.upToDate).toBe(false);
  });

  test("a group error needs every offering source to fail and prefers an installable option", () => {
    const shared = "https://shared.example/kimi/provider.json";
    const entriesAllBad = [
      catalogEntry(SOURCE_A, { error: "bad A", providerUrl: shared }),
      catalogEntry(SOURCE_B, { error: "bad B", providerUrl: shared }),
    ];
    const allBad = buildCatalogGroups(entriesAllBad)[0];
    expect(allBad.error).toBe("bad A");
    expect(allBad.preferredSource).toBeNull();
    expect(allBad.sources.map((option) => option.error)).toEqual(["bad A", "bad B"]);

    const mixed = buildCatalogGroups([
      catalogEntry(SOURCE_A, { error: "bad A", displayName: "Broken variant" }),
      catalogEntry(SOURCE_B, {
        providerUrl: MANIFEST_A,
        displayName: "Good variant",
        version: "2.0.0",
        checksum: "sha256:good",
      }),
    ]);
    expect(mixed).toHaveLength(1);
    expect(mixed[0].error).toBeNull();
    expect(mixed[0].preferredSource?.sourceId).toBe("b");
    expect(mixed[0].displayName).toBe("Good variant");
    expect(mixed[0].version).toBe("2.0.0");
    expect(mixed[0].sources.map((option) => option.sourceId)).toEqual(["a", "b"]);
  });

  test("duplicate entries from one source with the same manifest URL keep the first option", () => {
    const entries = [
      catalogEntry(SOURCE_A, { displayName: "First", checksum: "sha256:first" }),
      catalogEntry(SOURCE_A, { displayName: "Second", checksum: "sha256:second" }),
    ];
    const groups = buildCatalogGroups(entries);
    expect(groups).toHaveLength(1);
    expect(groups[0].sources).toHaveLength(1);
    expect(groups[0].displayName).toBe("First");
    expect(groups[0].sources[0].checksum).toBe("sha256:first");
  });

  test("update and account fields are keyed by manifest URL", () => {
    const entries = [
      catalogEntry(SOURCE_A, { providerUrl: MANIFEST_A }),
      catalogEntry(SOURCE_B, { providerUrl: MANIFEST_A }),
    ];
    const providers = [
      makeProvider("p1", { manifestUrl: MANIFEST_A }),
      makeProvider("p2", { manifestUrl: MANIFEST_A }),
      makeProvider("p3", { manifestUrl: MANIFEST_A }),
      makeProvider("p4", { manifestUrl: MANIFEST_A }),
    ];
    const [group] = buildCatalogGroups(
      entries,
      providers,
      updates(
        makeUpdate({ id: "p1", available: true }),
        makeUpdate({ id: "p2", available: false }),
        makeUpdate({ id: "p3", available: true, error: "timeout" }),
        makeUpdate({ id: "p4", available: false, checkedAt: null })
      )
    );
    expect(group.updateAccountIds).toEqual(["p1"]);
    expect(group.updateCount).toBe(1);
    expect(group.upToDate).toBe(false);

    const [upToDate] = buildCatalogGroups(
      entries,
      [makeProvider("p1", { manifestUrl: MANIFEST_A })],
      updates(makeUpdate({ id: "p1", checkedAt: "2026-12-17T00:00:00Z" }))
    );
    expect(upToDate.upToDate).toBe(true);
    const [noAccounts] = buildCatalogGroups(entries, [], {});
    expect(noAccounts.accountCount).toBe(0);
    expect(noAccounts.upToDate).toBe(false);
  });

  test("update helpers require a successful check and never treat an errored result as an update", () => {
    expect(isUpdateAvailable(makeUpdate({ id: "p", available: true }))).toBe(true);
    expect(isUpdateAvailable(makeUpdate({ id: "p", available: true, error: "offline" }))).toBe(false);
    expect(isUpdateAvailable(undefined)).toBe(false);
    expect(isUpdateCheckSuccessful(makeUpdate({ id: "p", checkedAt: "2026-12-17T00:00:00Z" }))).toBe(true);
    expect(
      isUpdateCheckSuccessful(
        makeUpdate({ id: "p", checkedAt: "2026-12-17T00:00:00Z", error: "offline" })
      )
    ).toBe(false);
    expect(isUpdateCheckSuccessful(makeUpdate({ id: "p", checkedAt: null }))).toBe(false);
    expect(isUpdateCheckSuccessful(undefined)).toBe(false);
  });
});

describe("resolveAccountOrigin", () => {
  const entries = [
    catalogEntry(SOURCE_A, { providerUrl: MANIFEST_A }),
    catalogEntry(SOURCE_B, { providerUrl: MANIFEST_B }),
  ];

  test("an explicit registry URL binds by exact trimmed URL, ignoring a stale id", () => {
    const provider = makeProvider("p", {
      manifestUrl: MANIFEST_A,
      installSource: registryInstall("  https://a.example/registry.json  ", {
        registryId: "renamed-or-stale",
        registryName: "Old label",
      }),
    });
    const origin = resolveAccountOrigin(provider, [SOURCE_A, SOURCE_B, SOURCE_OFF], entries);
    expect(origin).toMatchObject({
      state: "registry",
      sourceId: "a",
      sourceName: "Source A",
      sourceUrl: "https://a.example/registry.json",
      changedSourceId: null,
      groupKey: `registry:a:${MANIFEST_A}`,
    });
  });

  test("an explicitly linked disabled source stays attributed to it", () => {
    const provider = makeProvider("p", {
      installSource: registryInstall("https://off.example/registry.json", {
        registryId: "off",
      }),
    });
    const origin = resolveAccountOrigin(provider, [SOURCE_A, SOURCE_OFF], entries);
    expect(origin.state).toBe("registryDisabled");
    expect(origin.sourceId).toBe("off");
    expect(origin.groupKey).toBe(`registry:off:${MANIFEST_A}`);
  });

  test("the same registry id at another URL is an address change, not a rebind", () => {
    const oldUrl = "https://old-a.example/registry.json";
    const provider = makeProvider("p", {
      installSource: registryInstall(oldUrl, {
        registryId: "a",
        registryName: "Old A",
      }),
    });
    const origin = resolveAccountOrigin(provider, [SOURCE_A, SOURCE_B], entries);
    expect(origin.state).toBe("registryAddressChanged");
    expect(origin.sourceId).toBeNull();
    expect(origin.changedSourceId).toBe("a");
    expect(origin.sourceName).toBe("Old A");
    expect(origin.sourceUrl).toBe(oldUrl);
    expect(origin.groupKey).toBe(`changed:a:${oldUrl}:${MANIFEST_A}`);
  });

  test("URLs stay exact: a trailing slash is not the saved URL and only marks an address change", () => {
    const trailingSlash = "https://a.example/registry.json/";
    const withSameId = resolveAccountOrigin(
      makeProvider("p", {
        installSource: registryInstall(trailingSlash, { registryId: "a" }),
      }),
      [SOURCE_A],
      entries
    );
    expect(withSameId.state).toBe("registryAddressChanged");
    expect(withSameId.sourceId).toBeNull();
    expect(withSameId.changedSourceId).toBe("a");
    expect(withSameId.sourceUrl).toBe(trailingSlash);

    const withoutMatchingId = resolveAccountOrigin(
      makeProvider("p", {
        installSource: registryInstall(trailingSlash, { registryId: "other" }),
      }),
      [SOURCE_A],
      entries
    );
    expect(withoutMatchingId.state).toBe("registryDeleted");
    expect(withoutMatchingId.sourceId).toBeNull();
    expect(withoutMatchingId.sourceUrl).toBe(trailingSlash);
  });

  test("a deleted source keeps its saved labels", () => {
    const goneUrl = "https://gone.example/registry.json";
    const origin = resolveAccountOrigin(
      makeProvider("p", {
        installSource: registryInstall(goneUrl, {
          registryId: "gone",
          registryName: "Gone registry",
        }),
      }),
      [SOURCE_A, SOURCE_B],
      entries
    );
    expect(origin.state).toBe("registryDeleted");
    expect(origin.sourceId).toBeNull();
    expect(origin.changedSourceId).toBeNull();
    expect(origin.sourceName).toBe("Gone registry");
    expect(origin.sourceUrl).toBe(goneUrl);
    expect(origin.groupKey).toBe(`deleted:${goneUrl}:${MANIFEST_A}`);
  });

  test("without a saved URL a matching registry id only flags an address change", () => {
    const origin = resolveAccountOrigin(
      makeProvider("p", {
        installSource: {
          type: "registry",
          manifestId: "kimi",
          registryId: "a",
          registryName: "Saved A",
          registryUrl: null,
        },
      }),
      [SOURCE_A, SOURCE_B],
      entries
    );
    expect(origin.state).toBe("registryAddressChanged");
    expect(origin.sourceId).toBeNull();
    expect(origin.changedSourceId).toBe("a");
    expect(origin.sourceName).toBe("Saved A");
    expect(origin.sourceUrl).toBeNull();
    expect(origin.groupKey).toBe(`changed:a:${MANIFEST_A}`);
  });

  test("without URL or a matching id an explicit registry origin is deleted or inferred", () => {
    const deleted = resolveAccountOrigin(
      makeProvider("p", {
        installSource: {
          type: "registry",
          manifestId: "kimi",
          registryId: "gone",
          registryName: null,
          registryUrl: null,
        },
      }),
      [SOURCE_A],
      entries
    );
    expect(deleted.state).toBe("registryDeleted");
    expect(deleted.sourceId).toBeNull();
    expect(deleted.groupKey).toBe(`deleted:gone:${MANIFEST_A}`);

    const inferred = resolveAccountOrigin(
      makeProvider("p", { installSource: null }),
      [SOURCE_A],
      [catalogEntry(SOURCE_A, { providerUrl: MANIFEST_A })]
    );
    expect(inferred.state).toBe("registryInferred");
  });

  test("legacy accounts are inferred only from a unique exact manifest URL match", () => {
    const legacyA = makeProvider("p", { installSource: undefined });
    const inferredA = resolveAccountOrigin(legacyA, [SOURCE_A, SOURCE_B], entries);
    expect(inferredA).toMatchObject({
      state: "registryInferred",
      sourceId: "a",
      sourceName: "Source A",
      sourceUrl: "https://a.example/registry.json",
      groupKey: `registry:a:${MANIFEST_A}`,
    });
    expect(inferredA.manifestId).toBe("kimi");

    const unknown = resolveAccountOrigin(
      makeProvider("p", { manifestUrl: "https://unknown.example/kimi/provider.json" }),
      [SOURCE_A],
      entries
    );
    expect(unknown.state).toBe("unconfirmed");
    expect(unknown.sourceId).toBeNull();

    // The same manifest id at another address is not evidence.
    const sameIdOtherAddress = resolveAccountOrigin(
      makeProvider("p", { manifestUrl: "https://a.example/other/provider.json" }),
      [SOURCE_A],
      entries
    );
    expect(sameIdOtherAddress.state).toBe("unconfirmed");
    expect(sameIdOtherAddress.sourceId).toBeNull();
  });

  test("legacy accounts stay unconfirmed when several or no configured sources match", () => {
    const shared = "https://shared.example/kimi/provider.json";
    const ambiguousEntries = [
      catalogEntry(SOURCE_A, { providerUrl: shared }),
      catalogEntry(SOURCE_B, { providerUrl: shared }),
    ];
    const ambiguous = resolveAccountOrigin(
      makeProvider("p", { manifestUrl: shared }),
      [SOURCE_A, SOURCE_B],
      ambiguousEntries
    );
    expect(ambiguous.state).toBe("unconfirmed");
    expect(ambiguous.sourceId).toBeNull();
    expect(ambiguous.groupKey).toBe(`unconfirmed:${shared}`);

    const ghostOnly = resolveAccountOrigin(
      makeProvider("p", { manifestUrl: shared }),
      [SOURCE_A, SOURCE_B],
      [catalogEntry(SOURCE_A, { providerUrl: shared }), { ...catalogEntry(SOURCE_B, { providerUrl: shared }), sourceId: "ghost" }]
    );
    expect(ghostOnly.state).toBe("registryInferred");
    expect(ghostOnly.sourceId).toBe("a");
  });

  test("local and custom origins are kept even when the catalog lists the same manifest", () => {
    const local = resolveAccountOrigin(
      makeProvider("p", {
        manifestUrl: MANIFEST_A,
        installSource: { type: "local", manifestId: "kimi", registryUrl: null },
      }),
      [SOURCE_A],
      entries
    );
    expect(local).toMatchObject({
      state: "local",
      sourceId: null,
      sourceName: null,
      sourceUrl: null,
      groupKey: `local:${MANIFEST_A}`,
    });

    const custom = resolveAccountOrigin(
      makeProvider("p", {
        manifestUrl: MANIFEST_A,
        installSource: { type: "url", manifestId: "kimi", registryUrl: null },
      }),
      [SOURCE_A],
      entries
    );
    expect(custom).toMatchObject({
      state: "custom",
      sourceId: null,
      sourceName: null,
      sourceUrl: null,
      groupKey: `custom:${MANIFEST_A}`,
    });
  });

  test("manifest id falls back from the saved origin to installed manifest hints and the exact URL entry", () => {
    const hinted = resolveAccountOrigin(
      makeProvider("p", { installSource: null }),
      [SOURCE_A],
      [],
      { p: { displayName: "Kimi Coding", id: "kimi-id" } }
    );
    expect(hinted.manifestId).toBe("kimi-id");
    expect(hinted.state).toBe("unconfirmed");
    expect(hinted.manifestUrl).toBe(MANIFEST_A);

    const saved = resolveAccountOrigin(
      makeProvider("p", {
        installSource: registryInstall("https://a.example/registry.json", {
          manifestId: "saved-id",
        }),
      }),
      [SOURCE_A],
      entries,
      { p: { displayName: "Kimi Coding", id: "kimi-id" } }
    );
    expect(saved.manifestId).toBe("saved-id");
  });
});

describe("groupAccountOrigins", () => {
  test("accounts from one source and manifest aggregate in provider order with update state", () => {
    const sources = [SOURCE_A];
    const entries = [catalogEntry(SOURCE_A, { providerUrl: MANIFEST_A })];
    const providers = [
      makeProvider("work", {
        name: "Work account",
        version: "1.0.0",
        installSource: registryInstall("https://a.example/registry.json"),
      }),
      makeProvider("personal", {
        name: "Personal account",
        version: "1.0.0",
        installSource: registryInstall("https://a.example/registry.json"),
      }),
      makeProvider("legacy", { name: "Legacy account", version: "1.1.0", installSource: null }),
      makeProvider("unrelated", {
        name: "Other account",
        manifestUrl: "https://other.example/kimi/provider.json",
        installSource: registryInstall("https://a.example/registry.json"),
      }),
    ];
    const origins = resolveAccountOrigins(providers, sources, entries);
    const groups = groupAccountOrigins(
      origins,
      { work: { displayName: "Kimi Coding", id: "kimi" }, legacy: { displayName: "Kimi Legacy" } },
      updates(
        makeUpdate({ id: "work", available: true }),
        makeUpdate({ id: "personal" }),
        makeUpdate({ id: "legacy", available: true, error: "offline" })
      ),
      buildCatalogGroups(entries, providers)
    );
    const group = groups.find((item) => item.manifestUrl === MANIFEST_A)!;
    expect(group.key).toBe(`registry:a:${MANIFEST_A}`);
    expect(group.displayName).toBe("Kimi Coding");
    expect(group.sourceKind).toBe("registry");
    expect(group.sourceState).toBe("registry");
    expect(group.sourceId).toBe("a");
    expect(group.sourceName).toBe("Source A");
    expect(group.sourceUrl).toBe("https://a.example/registry.json");
    expect(group.accounts.map((account) => account.providerId)).toEqual([
      "work",
      "personal",
      "legacy",
    ]);
    expect(group.accounts.map((account) => account.state)).toEqual([
      "registry",
      "registry",
      "registryInferred",
    ]);
    expect(group.firstAccountId).toBe("work");
    expect(group.accountCount).toBe(3);
    expect(group.versions).toEqual(["1.0.0", "1.1.0"]);
    expect(group.updatableIds).toEqual(["work"]);
    expect(group.updateErrorIds).toEqual(["legacy"]);
    expect(group.upToDate).toBe(false);

    const other = groups.find((item) => item.manifestUrl === "https://other.example/kimi/provider.json")!;
    expect(other.accounts.map((account) => account.providerId)).toEqual(["unrelated"]);
    expect(other.upToDate).toBe(false);
  });

  test("explicit accounts dominate the shared inferred bucket and all-success is up to date", () => {
    const origins = resolveAccountOrigins(
      [
        makeProvider("legacy", { installSource: null }),
        makeProvider("explicit", {
          installSource: registryInstall("https://a.example/registry.json"),
        }),
      ],
      [SOURCE_A],
      [catalogEntry(SOURCE_A, { providerUrl: MANIFEST_A })]
    );
    expect(origins[0].groupKey).toBe(origins[1].groupKey);
    const [onlyInferred] = groupAccountOrigins([origins[0]], {}, {});
    expect(onlyInferred.sourceKind).toBe("registry");
    expect(onlyInferred.sourceState).toBe("registryInferred");
    expect(onlyInferred.accounts[0].state).toBe("registryInferred");

    const [group] = groupAccountOrigins(
      [origins[0], origins[1]],
      { explicit: { displayName: "Kimi" } },
      updates(
        makeUpdate({ id: "legacy" }),
        makeUpdate({ id: "explicit", available: false })
      )
    );
    expect(group.sourceState).toBe("registry");
    expect(group.displayName).toBe("Kimi");
    expect(group.accounts.map((account) => account.state)).toEqual([
      "registryInferred",
      "registry",
    ]);
    expect(group.updatableIds).toEqual([]);
    expect(group.updateErrorIds).toEqual([]);
    expect(group.upToDate).toBe(true);
  });

  test("disabled sources keep their group but surface the disabled state", () => {
    const origins = resolveAccountOrigins(
      [
        makeProvider("explicit", {
          installSource: registryInstall("https://off.example/registry.json"),
        }),
        makeProvider("legacy", { installSource: null }),
      ],
      [SOURCE_OFF],
      [catalogEntry(SOURCE_OFF, { providerUrl: MANIFEST_A })]
    );
    const [group] = groupAccountOrigins(origins);
    expect(group.key).toBe(`registry:off:${MANIFEST_A}`);
    expect(group.sourceKind).toBe("registry");
    expect(group.sourceState).toBe("registryDisabled");
    expect(group.sourceId).toBe("off");
    expect(group.sourceName).toBe("Disabled source");
    expect(group.accounts.map((account) => account.state)).toEqual([
      "registryDisabled",
      "registryInferred",
    ]);
  });

  test("local, custom, unconfirmed, deleted, and changed origins keep separate groups", () => {
    const oldUrl = "https://old-a.example/registry.json";
    const goneUrl = "https://gone.example/registry.json";
    const origins = resolveAccountOrigins(
      [
        makeProvider("local-1", {
          manifestUrl: "C:\\providers\\kimi\\provider.json",
          installSource: { type: "local", manifestId: "kimi" },
        }),
        makeProvider("local-2", {
          manifestUrl: "C:\\providers\\kimi\\provider.json",
          installSource: { type: "local", manifestId: "kimi" },
        }),
        makeProvider("custom-1", {
          manifestUrl: "https://custom.example/kimi/provider.json",
          installSource: { type: "url", manifestId: "kimi" },
        }),
        makeProvider("lost-1", {
          manifestUrl: "https://legacy.example/kimi/provider.json",
          installSource: null,
        }),
        makeProvider("deleted-1", {
          manifestUrl: "https://legacy.example/kimi/provider.json",
          installSource: registryInstall(goneUrl, {
            registryId: "gone",
            registryName: "Gone registry",
          }),
        }),
        makeProvider("changed-1", {
          manifestUrl: "https://legacy.example/kimi/provider.json",
          installSource: registryInstall(oldUrl, {
            registryId: "a",
            registryName: "Old A",
          }),
        }),
      ],
      [SOURCE_A],
      []
    );
    const groups = groupAccountOrigins(origins);
    expect(groups.map((group) => group.sourceKind)).toEqual([
      "local",
      "custom",
      "unconfirmed",
      "deleted",
      "addressChanged",
    ]);
    const [local, custom, unconfirmed, deleted, changed] = groups;
    expect(local.accounts.map((account) => account.providerId)).toEqual(["local-1", "local-2"]);
    expect(local.sourceState).toBe("local");
    expect(local.sourceId).toBeNull();
    expect(local.displayName).toBe("kimi");
    expect(custom.sourceState).toBe("custom");
    expect(custom.sourceId).toBeNull();
    expect(unconfirmed.sourceState).toBe("unconfirmed");
    expect(unconfirmed.sourceId).toBeNull();
    expect(deleted.sourceState).toBe("registryDeleted");
    expect(deleted.sourceId).toBeNull();
    expect(deleted.sourceName).toBe("Gone registry");
    expect(deleted.sourceUrl).toBe(goneUrl);
    expect(changed.sourceState).toBe("registryAddressChanged");
    expect(changed.sourceId).toBeNull();
    expect(changed.accounts[0].changedSourceId).toBe("a");
    expect(changed.sourceName).toBe("Old A");
    expect(changed.sourceUrl).toBe(oldUrl);
  });

  test("display names never fall back to the renamed account name", () => {
    const entries = [catalogEntry(SOURCE_A, { providerUrl: MANIFEST_A, displayName: "Catalog Kimi" })];
    const origins = resolveAccountOrigins(
      [makeProvider("p", { name: "Renamed account" })],
      [SOURCE_A],
      entries
    );
    const [fromCatalog] = groupAccountOrigins(
      origins,
      { p: null },
      {},
      buildCatalogGroups(entries)
    );
    expect(fromCatalog.displayName).toBe("Catalog Kimi");
    const [fromManifestId] = groupAccountOrigins(origins, { p: null }, {});
    expect(fromManifestId.displayName).toBe("kimi");

    // A deleted source with no installed manifest still must not show the
    // account's new name as the provider title.
    const renamed = makeProvider("p", {
      name: "Renamed account",
      manifestUrl: "https://legacy.example/kimi/provider.json",
      installSource: registryInstall("https://gone.example/registry.json", {
        manifestId: "kimi",
        registryName: "Gone registry",
      }),
    });
    const [deleted] = groupAccountOrigins(resolveAccountOrigins([renamed], [SOURCE_A], []));
    expect(deleted.displayName).toBe("kimi");
    const [withoutManifestId] = groupAccountOrigins(
      resolveAccountOrigins(
        [
          makeProvider("p", {
            name: "Renamed account",
            manifestUrl: "https://legacy.example/kimi/provider.json",
            installSource: {
              type: "url",
              manifestId: "",
              registryUrl: null,
            },
          }),
        ],
        [SOURCE_A],
        []
      )
    );
    expect(withoutManifestId.displayName).toBe("p");
  });
});

describe("observeAccountInCatalog", () => {
  const source = SOURCE_A;
  const linked = makeProvider("p", {
    installSource: registryInstall("https://a.example/registry.json"),
  });

  function freshViews(entries: SourceCatalogEntry[]): ProviderSourceView[] {
    return [makeView(source, entries, "ok")];
  }

  test("a fresh catalog reports present, a changed address, delisted, and ambiguous states", () => {
    const presentEntries = [catalogEntry(source, { providerUrl: MANIFEST_A })];
    const presentOrigin = resolveAccountOrigin(linked, [source], presentEntries);
    const present = observeAccountInCatalog(presentOrigin, freshViews(presentEntries));
    expect(present.status).toBe("present");
    if (present.status === "present") {
      expect(present.entry.id).toBe("kimi");
    }

    const newUrl = "https://a.example/kimi/v2/provider.json";
    const movedEntries = [
      catalogEntry(source, { id: "kimi", providerUrl: newUrl, checksum: "sha256:v2" }),
    ];
    const movedOrigin = resolveAccountOrigin(linked, [source], []);
    const moved = observeAccountInCatalog(movedOrigin, freshViews(movedEntries));
    expect(moved.status).toBe("addressChanged");
    if (moved.status === "addressChanged") {
      expect(moved.manifestUrl).toBe(newUrl);
      expect(moved.entry.checksum).toBe("sha256:v2");
    }

    const goneEntries = [
      catalogEntry(source, { id: "other", providerUrl: "https://a.example/other/provider.json" }),
    ];
    const goneOrigin = resolveAccountOrigin(linked, [source], []);
    expect(observeAccountInCatalog(goneOrigin, freshViews(goneEntries))).toEqual({ status: "delisted" });

    const ambiguousEntries = [
      catalogEntry(source, { id: "kimi", providerUrl: "https://a.example/kimi/v2/provider.json" }),
      catalogEntry(source, { id: "kimi", providerUrl: "https://a.example/kimi/v3/provider.json" }),
    ];
    const ambiguous = observeAccountInCatalog(goneOrigin, freshViews(ambiguousEntries));
    expect(ambiguous.status).toBe("ambiguous");
    if (ambiguous.status === "ambiguous") {
      expect(ambiguous.entries.map((entry) => entry.providerUrl)).toEqual([
        "https://a.example/kimi/v2/provider.json",
        "https://a.example/kimi/v3/provider.json",
      ]);
    }

    // An exact URL match wins even when the manifest id differs.
    const renamedEntries = [
      catalogEntry(source, { id: "kimi-renamed", providerUrl: MANIFEST_A }),
    ];
    expect(observeAccountInCatalog(goneOrigin, freshViews(renamedEntries)).status).toBe("present");
  });

  test("cached, failed, disabled, and non-registry origins can never assert delisting", () => {
    const origin = resolveAccountOrigin(linked, [source], []);
    const goneEntries = [
      catalogEntry(source, { id: "other", providerUrl: "https://a.example/other/provider.json" }),
    ];
    for (const status of ["cache", "error", "idle", "unconfigured"] as const) {
      const view = makeView(
        status === "unconfigured" ? { ...source, url: "" } : source,
        goneEntries,
        status
      );
      const observation = observeAccountInCatalog(origin, [view]);
      expect(observation).toEqual({ status: "unknown", reason: "source-not-fresh" });
    }

    const offOrigin = resolveAccountOrigin(
      makeProvider("off", {
        installSource: registryInstall("https://off.example/registry.json"),
      }),
      [SOURCE_OFF],
      []
    );
    expect(observeAccountInCatalog(offOrigin, [makeView(SOURCE_OFF, [], "disabled")])).toEqual({
      status: "unknown",
      reason: "source-disabled",
    });

    const unconfirmedOrigin = resolveAccountOrigin(
      makeProvider("lost", { installSource: null }),
      [source],
      []
    );
    expect(observeAccountInCatalog(unconfirmedOrigin, freshViews(goneEntries))).toEqual({
      status: "unknown",
      reason: "not-linked",
    });
    const customOrigin = resolveAccountOrigin(
      makeProvider("custom", { installSource: { type: "url", manifestId: "kimi" } }),
      [source],
      []
    );
    expect(observeAccountInCatalog(customOrigin, freshViews(goneEntries))).toEqual({
      status: "unknown",
      reason: "not-linked",
    });
  });

  test("a fresh catalog without an exact match or a manifest id stays unknown instead of delisted", () => {
    const noManifestId = resolveAccountOrigin(
      makeProvider("p", {
        manifestUrl: "https://a.example/kimi/v0/provider.json",
        installSource: {
          type: "registry",
          manifestId: "",
          registryId: null,
          registryName: null,
          registryUrl: "https://a.example/registry.json",
        },
      }),
      [source],
      []
    );
    expect(noManifestId.state).toBe("registry");
    expect(noManifestId.manifestId).toBe("");
    const goneEntries = [
      catalogEntry(source, { id: "other", providerUrl: "https://a.example/other/provider.json" }),
    ];
    expect(observeAccountInCatalog(noManifestId, freshViews(goneEntries))).toEqual({
      status: "unknown",
      reason: "no-manifest-id",
    });
  });
});

describe("findMigrationTargets", () => {
  const entries = [
    catalogEntry(SOURCE_A, { checksum: "sha256:a", providerUrl: MANIFEST_A }),
    catalogEntry(SOURCE_B, {
      checksum: "sha256:b",
      providerUrl: MANIFEST_B,
      version: "2.0.0",
      permissions: ["auth:session", "network"],
    }),
    catalogEntry(SOURCE_B, {
      id: "kimi",
      checksum: "sha256:b2",
      providerUrl: "https://b.example/kimi/v2/provider.json",
      version: "2.1.0",
    }),
    catalogEntry(SOURCE_B, {
      id: "other",
      checksum: "sha256:other",
      providerUrl: "https://b.example/other/provider.json",
    }),
    catalogEntry(SOURCE_A, {
      id: "kimi",
      checksum: "sha256:bad",
      providerUrl: "https://a.example/kimi/broken.json",
      error: "manifest invalid",
    }),
    catalogEntry(SOURCE_A, {
      id: "kimi",
      checksum: "   ",
      providerUrl: "https://a.example/kimi/no-checksum.json",
    }),
  ];
  const cachedSource = makeSource({ id: "cached", name: "Cached source" });
  const failedSource = makeSource({ id: "failed", name: "Failed source" });
  const sources = [
    SOURCE_A,
    SOURCE_B,
    SOURCE_OFF,
    cachedSource,
    failedSource,
    makeSource({ id: "unconfigured", name: "No URL", url: "" }),
  ];
  const entriesWithExtra = [
    ...entries,
    catalogEntry(SOURCE_OFF, { checksum: "sha256:off", providerUrl: "https://off.example/kimi/provider.json" }),
    catalogEntry(cachedSource, { checksum: "sha256:cached", providerUrl: "https://cached.example/kimi/provider.json" }),
    catalogEntry(failedSource, { checksum: "sha256:failed", providerUrl: "https://failed.example/kimi/provider.json" }),
    catalogEntry(sources[5], { checksum: "sha256:no-url", providerUrl: "https://no-url.example/kimi/provider.json" }),
  ];
  const views = [
    makeView(SOURCE_A, entries.filter((entry) => entry.sourceId === "a"), "ok"),
    makeView(SOURCE_B, entries.filter((entry) => entry.sourceId === "b"), "ok"),
    makeView(SOURCE_OFF, [entriesWithExtra[7]], "disabled"),
    makeView(cachedSource, [entriesWithExtra[8]], "cache"),
    makeView(failedSource, [entriesWithExtra[9]], "error"),
    makeView(sources[5], [entriesWithExtra[10]], "unconfigured"),
  ];

  function groupFor(provider: RemoteProviderConfig, allEntries = entriesWithExtra) {
    const origins = resolveAccountOrigins([provider], sources, allEntries);
    return groupAccountOrigins(origins)[0];
  }

  test("a linked account targets other sources and same-source entries at another manifest URL only", () => {
    const group = groupFor(
      makeProvider("p", {
        installSource: registryInstall("https://a.example/registry.json"),
      })
    );
    const targets = findMigrationTargets(group, entriesWithExtra, sources, views);
    expect(targets.map((target) => `${target.sourceId}|${target.manifestUrl}`)).toEqual([
      `b|${MANIFEST_B}`,
      "b|https://b.example/kimi/v2/provider.json",
      "cached|https://cached.example/kimi/provider.json",
    ]);
    const first = targets[0];
    expect(first).toMatchObject({
      sourceId: "b",
      sourceName: "Source B",
      registryUrl: "https://b.example/registry.json",
      proxyUrl: null,
      autoUpdate: true,
      manifestUrl: MANIFEST_B,
      checksum: "sha256:b",
      version: "2.0.0",
      permissions: ["auth:session", "network"],
    });
    expect(first.accountTargets).toEqual([
      {
        id: "p",
        fromManifestUrl: MANIFEST_A,
        manifestUrl: MANIFEST_B,
        checksum: "sha256:b",
      },
    ]);
    // The current source at the current manifest URL is not a target.
    expect(targets.some((target) => target.sourceId === "a")).toBe(false);
    // Disabled, failed, unconfigured, errored, and checksum-less entries are not targets.
    expect(targets.some((target) => ["off", "failed", "unconfigured"].includes(target.sourceId))).toBe(false);
  });

  test("a manifest move inside the same source can be re-associated", () => {
    const oldManifest = "https://a.example/kimi/old/provider.json";
    const group = groupFor(
      makeProvider("p", {
        manifestUrl: oldManifest,
        installSource: registryInstall("https://a.example/registry.json"),
      })
    );
    const targets = findMigrationTargets(group, entriesWithExtra, sources, views);
    const sameSource = targets.find((target) => target.sourceId === "a");
    expect(sameSource).toBeDefined();
    expect(sameSource?.manifestUrl).toBe(MANIFEST_A);
    expect(sameSource?.accountTargets).toEqual([
      { id: "p", fromManifestUrl: oldManifest, manifestUrl: MANIFEST_A, checksum: "sha256:a" },
    ]);
  });

  test("an address-changed, deleted, custom, or local account can be re-associated through a target", () => {
    const oldUrl = "https://old-a.example/registry.json";
    const addressChanged = groupFor(
      makeProvider("p", {
        manifestUrl: "https://a.example/kimi/old/provider.json",
        installSource: registryInstall(oldUrl, { registryId: "a" }),
      })
    );
    expect(addressChanged.sourceState).toBe("registryAddressChanged");
    const changedTargets = findMigrationTargets(addressChanged, entriesWithExtra, sources, views);
    expect(changedTargets.some((target) => target.sourceId === "a" && target.manifestUrl === MANIFEST_A)).toBe(true);

    const deleted = groupFor(
      makeProvider("p", {
        manifestUrl: "https://a.example/kimi/old/provider.json",
        installSource: registryInstall("https://gone.example/registry.json", { registryId: "gone" }),
      })
    );
    expect(deleted.sourceState).toBe("registryDeleted");
    const deletedTargets = findMigrationTargets(deleted, entriesWithExtra, sources, views);
    expect(deletedTargets.some((target) => target.sourceId === "a" && target.manifestUrl === MANIFEST_A)).toBe(true);

    const custom = groupFor(
      makeProvider("p", {
        manifestUrl: "https://custom.example/kimi/provider.json",
        installSource: { type: "url", manifestId: "kimi" },
      })
    );
    expect(custom.sourceState).toBe("custom");
    const customTargets = findMigrationTargets(custom, entriesWithExtra, sources, views);
    expect(customTargets.map((target) => target.sourceId)).toEqual(["a", "b", "b", "cached"]);

    const local = groupFor(
      makeProvider("p", {
        manifestUrl: "C:\\providers\\kimi\\provider.json",
        installSource: { type: "local", manifestId: "kimi" },
      })
    );
    expect(local.sourceState).toBe("local");
    expect(findMigrationTargets(local, entriesWithExtra, sources, views).length).toBe(4);
  });

  test("an unconfirmed legacy account can be confirmed through migration only when its manifest id is known", () => {
    const provider = makeProvider("p", {
      manifestUrl: "https://legacy.example/kimi/provider.json",
      installSource: null,
    });
    const withoutHint = groupFor(provider);
    expect(withoutHint.sourceState).toBe("unconfirmed");
    expect(withoutHint.accounts[0].manifestId).toBe("");
    expect(findMigrationTargets(withoutHint, entriesWithExtra, sources, views)).toEqual([]);

    const withHint = groupAccountOrigins(
      resolveAccountOrigins([provider], sources, entriesWithExtra, {
        p: { displayName: "Kimi", id: "kimi" },
      })
    )[0];
    const targets = findMigrationTargets(withHint, entriesWithExtra, sources, views);
    expect(targets.map((target) => `${target.sourceId}|${target.manifestUrl}`)).toEqual([
      `a|${MANIFEST_A}`,
      `b|${MANIFEST_B}`,
      "b|https://b.example/kimi/v2/provider.json",
      "cached|https://cached.example/kimi/provider.json",
    ]);
  });

  test("account targets include only accounts whose manifest id matches, once each", () => {
    const providers = [
      makeProvider("one", {
        installSource: registryInstall("https://a.example/registry.json", { manifestId: "kimi" }),
      }),
      makeProvider("two", {
        installSource: registryInstall("https://a.example/registry.json", { manifestId: "other" }),
      }),
    ];
    const origins = resolveAccountOrigins(providers, sources, entriesWithExtra);
    const [group] = groupAccountOrigins(origins);
    // Both accounts have the same manifest URL, but different manifest ids.
    expect(group.accounts.map((account) => account.providerId)).toEqual(["one", "two"]);
    const targets = findMigrationTargets(group, entriesWithExtra, sources, views);
    const kimiTarget = targets.find((target) => target.sourceId === "b" && target.manifestUrl === MANIFEST_B)!;
    expect(kimiTarget.accountTargets.map((item) => item.id)).toEqual(["one"]);
    const otherTarget = targets.find((target) => target.manifestUrl === "https://b.example/other/provider.json")!;
    expect(otherTarget.accountTargets.map((item) => item.id)).toEqual(["two"]);
  });
});

describe("countSourceAccounts", () => {
  test("counts linked and inferred accounts per source and groups them by manifest URL", () => {
    const entries = [catalogEntry(SOURCE_A, { providerUrl: MANIFEST_A })];
    const providers = [
      makeProvider("linked-1", {
        manifestUrl: MANIFEST_A,
        installSource: registryInstall("https://a.example/registry.json"),
      }),
      makeProvider("linked-2", {
        manifestUrl: MANIFEST_B,
        installSource: registryInstall("https://a.example/registry.json", { manifestId: "kimi-b" }),
      }),
      makeProvider("inferred", { manifestUrl: MANIFEST_A, installSource: null }),
      makeProvider("deleted", {
        manifestUrl: MANIFEST_A,
        installSource: registryInstall("https://gone.example/registry.json"),
      }),
      makeProvider("changed", {
        manifestUrl: MANIFEST_A,
        installSource: registryInstall("https://old-a.example/registry.json", { registryId: "a" }),
      }),
      makeProvider("disabled", {
        manifestUrl: MANIFEST_A,
        installSource: registryInstall("https://off.example/registry.json"),
      }),
    ];
    const counts = countSourceAccounts([SOURCE_A, SOURCE_B, SOURCE_OFF], providers, entries);
    expect(counts.a).toMatchObject({
      sourceId: "a",
      linkedAccountIds: ["linked-1", "linked-2"],
      inferredAccountIds: ["inferred"],
      accountIds: ["linked-1", "linked-2", "inferred"],
      accountCount: 3,
      manifestCount: 2,
    });
    expect(counts.a.manifests).toEqual([
      { manifestUrl: MANIFEST_A, manifestIds: ["kimi"], accountIds: ["linked-1", "inferred"] },
      { manifestUrl: MANIFEST_B, manifestIds: ["kimi-b"], accountIds: ["linked-2"] },
    ]);
    expect(counts.b).toMatchObject({
      linkedAccountIds: [],
      inferredAccountIds: [],
      accountIds: [],
      accountCount: 0,
      manifestCount: 0,
    });
    expect(counts.off.linkedAccountIds).toEqual(["disabled"]);
    expect(counts.off.inferredAccountIds).toEqual([]);
    expect(counts.off.accountCount).toBe(1);
    // address-changed, deleted, custom, and unconfirmed accounts belong to no source.
    for (const summary of Object.values(counts)) {
      for (const id of ["deleted", "changed"]) {
        expect(summary.accountIds).not.toContain(id);
      }
    }
  });

  test("without loaded catalog entries legacy accounts stay unconfirmed and unattributed", () => {
    const counts = countSourceAccounts(
      [SOURCE_A],
      [
        makeProvider("legacy", { installSource: null }),
        makeProvider("linked", {
          installSource: registryInstall("https://a.example/registry.json"),
        }),
      ]
    );
    expect(counts.a).toMatchObject({
      linkedAccountIds: ["linked"],
      inferredAccountIds: [],
      accountIds: ["linked"],
      accountCount: 1,
      manifestCount: 1,
    });
  });
});

describe("provider catalog filters", () => {
  const sources = [SOURCE_A, SOURCE_B];
  const entries = [
    catalogEntry(SOURCE_A, {
      id: "kimi",
      displayName: "Kimi Coding",
      description: "Kimi quota",
      providerUrl: MANIFEST_A,
    }),
    catalogEntry(SOURCE_A, {
      id: "codex",
      displayName: "Codex Usage",
      description: "OpenAI quota",
      providerUrl: "https://a.example/codex/provider.json",
    }),
    catalogEntry(SOURCE_B, {
      id: "kimi",
      displayName: "Kimi Mirror",
      description: "Mirror copy",
      providerUrl: MANIFEST_B,
    }),
  ];
  const groups = buildCatalogGroups(entries);

  test("catalog search matches names, ids, descriptions, and URLs, and source filtering keeps all options", () => {
    expect(filterCatalogGroups(groups, "kimi coding").map((group) => group.id)).toEqual(["kimi"]);
    expect(filterCatalogGroups(groups, "openai").map((group) => group.id)).toEqual(["codex"]);
    expect(filterCatalogGroups(groups, "b.example").map((group) => group.manifestUrl)).toEqual([MANIFEST_B]);
    expect(filterCatalogGroups(groups, "source a").map((group) => group.manifestUrl).sort()).toEqual(
      [MANIFEST_A, "https://a.example/codex/provider.json"].sort()
    );
    const onlyA = filterCatalogGroups(groups, "", "a");
    expect(onlyA.map((group) => group.id)).toEqual(["kimi", "codex"]);
    const fromB = filterCatalogGroups(groups, "", "b");
    expect(fromB.map((group) => group.manifestUrl)).toEqual([MANIFEST_B]);
    expect(filterCatalogGroups(groups, "", "all")).toHaveLength(3);
    expect(filterCatalogGroups(groups, "", null)).toHaveLength(3);
    expect(filterCatalogGroups(groups, "kimi", "b").map((group) => group.manifestUrl)).toEqual([MANIFEST_B]);
  });

});

describe("buildProviderCatalog", () => {
  test("assembles sources, deduplicated catalog, installed groups, and observations", () => {
    const sharedUrl = "https://shared.example/kimi/provider.json";
    const cacheSource = makeSource({ id: "cache", name: "Cache source" });
    const sources = [SOURCE_A, SOURCE_B, cacheSource];
    const loads: Record<string, ProviderSourceLoad> = {
      a: {
        result: catalogResult([
          rawEntry({ id: "kimi", providerUrl: sharedUrl, checksum: "sha256:shared-a" }),
          rawEntry({ id: "solo", providerUrl: "https://a.example/solo/provider.json", checksum: "sha256:solo" }),
        ]),
      },
      b: {
        result: catalogResult(
          [rawEntry({ id: "kimi", providerUrl: sharedUrl, checksum: "sha256:shared-b" })],
          { fromCache: true, cachedAt: "2026-12-16T00:00:00Z" }
        ),
      },
      cache: {
        result: catalogResult(
          [rawEntry({ id: "kimi", providerUrl: MANIFEST_B, checksum: "sha256:b" })],
          { fromCache: true, cachedAt: "2026-12-16T00:00:00Z" }
        ),
      },
    };
    const providers = [
      makeProvider("work", {
        name: "Work account",
        manifestUrl: sharedUrl,
        installSource: registryInstall("https://a.example/registry.json"),
      }),
      makeProvider("mirror-account", {
        name: "Mirror account",
        manifestUrl: sharedUrl,
        installSource: registryInstall("https://b.example/registry.json"),
      }),
      makeProvider("legacy", {
        name: "Legacy account",
        manifestUrl: MANIFEST_B,
        installSource: null,
      }),
      makeProvider("custom", {
        name: "Custom account",
        manifestUrl: "https://custom.example/kimi/provider.json",
        installSource: { type: "url", manifestId: "kimi" },
      }),
      makeProvider("lost", {
        name: "Lost account",
        manifestUrl: "https://lost.example/kimi/provider.json",
        installSource: null,
      }),
      makeProvider("deleted", {
        name: "Deleted account",
        manifestUrl: sharedUrl,
        installSource: registryInstall("https://gone.example/registry.json", {
          registryId: "gone",
          registryName: "Gone source",
        }),
      }),
    ];
    const updateInfo = updates(
      makeUpdate({ id: "work", available: true, newVersion: "2.0.0" }),
      makeUpdate({ id: "mirror-account", error: "offline", checkedAt: null }),
      makeUpdate({ id: "legacy" })
    );
    const model = buildProviderCatalog({
      sources,
      loads,
      providers,
      updateInfo,
      installedManifests: {
        work: { displayName: "Kimi Coding", id: "kimi" },
      },
    });

    const sourceById = Object.fromEntries(model.sources.map((source) => [source.id, source]));
    expect(sourceById.a.status).toBe("ok");
    expect(sourceById.a.fresh).toBe(true);
    expect(sourceById.b.status).toBe("cache");
    expect(sourceById.b.fresh).toBe(false);
    expect(sourceById.cache.status).toBe("cache");
    const counts = countSourceAccounts(sources, providers, model.entries);
    expect(counts.a.linkedAccountIds).toEqual(["work"]);
    expect(counts.b.linkedAccountIds).toEqual(["mirror-account"]);
    expect(counts.cache.inferredAccountIds).toEqual(["legacy"]);

    // One deduplicated catalog group for the shared manifest URL.
    const sharedGroup = model.groups.find((group) => group.manifestUrl === sharedUrl)!;
    expect(model.groups).toHaveLength(3);
    expect(sharedGroup.sources.map((option) => option.sourceId)).toEqual(["a", "b"]);
    expect(sharedGroup.accountCount).toBe(3);
    expect(sharedGroup.updateAccountIds).toEqual(["work"]);
    expect(sharedGroup.updateCount).toBe(1);
    expect(sharedGroup.upToDate).toBe(false);

    // Same source + manifest URL aggregate; other source is its own group even for the same manifest.
    const workGroup = model.installedGroups.find((group) => group.key === `registry:a:${sharedUrl}`)!;
    const mirrorGroup = model.installedGroups.find((group) => group.key === `registry:b:${sharedUrl}`)!;
    expect(workGroup.accounts.map((account) => account.providerId)).toEqual(["work"]);
    expect(workGroup.displayName).toBe("Kimi Coding");
    expect(workGroup.updatableIds).toEqual(["work"]);
    expect(mirrorGroup.accounts.map((account) => account.providerId)).toEqual(["mirror-account"]);
    expect(mirrorGroup.updateErrorIds).toEqual(["mirror-account"]);
    const legacyGroup = model.installedGroups.find((group) => group.key === `registry:cache:${MANIFEST_B}`)!;
    expect(legacyGroup.sourceState).toBe("registryInferred");
    expect(legacyGroup.accounts.map((account) => account.state)).toEqual(["registryInferred"]);
    expect(legacyGroup.upToDate).toBe(true);

    const customGroup = model.installedGroups.find((group) => group.sourceState === "custom")!;
    expect(customGroup.accounts.map((account) => account.providerId)).toEqual(["custom"]);
    const lostGroup = model.installedGroups.find((group) => group.sourceState === "unconfirmed")!;
    expect(lostGroup.accounts.map((account) => account.providerId)).toEqual(["lost"]);
    const deletedGroup = model.installedGroups.find((group) => group.sourceState === "registryDeleted")!;
    expect(deletedGroup.accounts.map((account) => account.providerId)).toEqual(["deleted"]);

    // Only fresh source A can assert anything about its linked account.
    expect(model.observations.work.status).toBe("present");
    // Cache source status never asserts presence or delisting.
    expect(model.observations["mirror-account"]).toEqual({
      status: "unknown",
      reason: "source-not-fresh",
    });
    expect(model.observations.legacy).toEqual({ status: "unknown", reason: "source-not-fresh" });
    expect(model.observations.custom).toEqual({ status: "unknown", reason: "not-linked" });
    expect(model.observations.deleted).toEqual({ status: "unknown", reason: "not-linked" });
    expect(model.observations.lost).toEqual({ status: "unknown", reason: "not-linked" });

    // The shared manifest id lets the linked a-account target b (another source
    // serving the same URL) and cache (another URL); it never targets its own
    // source at its own manifest URL.
    const workTargets = findMigrationTargets(workGroup, model.entries, sources, model.sources);
    expect(workTargets.map((target) => `${target.sourceId}|${target.manifestUrl}`)).toEqual([
      `b|${sharedUrl}`,
      `cache|${MANIFEST_B}`,
    ]);
    const customTargets = findMigrationTargets(customGroup, model.entries, sources, model.sources);
    expect(customTargets.map((target) => target.sourceId)).toEqual(["a", "b", "cache"]);
    expect(findMigrationTargets(lostGroup, model.entries, sources, model.sources)).toEqual([]);
    expect(model.entries).toHaveLength(4);
  });

  test("a failed refresh with retained cache is visible for offline use but never asserts delisting", () => {
    const source = makeSource({ id: "a", name: "Source A", url: "https://a.example/registry.json" });
    const cachedEntry = rawEntry({ id: "other", providerUrl: "https://a.example/other/provider.json" });
    const model = buildProviderCatalog({
      sources: [source],
      loads: {
        a: {
          result: catalogResult([cachedEntry], { fromCache: true, cachedAt: "2026-12-16T00:00:00Z" }),
          error: "refresh timeout",
        },
      },
      providers: [
        makeProvider("p", {
          manifestUrl: MANIFEST_A,
          installSource: registryInstall("https://a.example/registry.json"),
        }),
      ],
    });
    expect(model.sources[0].status).toBe("error");
    expect(model.sources[0].fresh).toBe(false);
    expect(model.sources[0].entries).toHaveLength(1);
    expect(model.entries).toHaveLength(1);
    expect(model.groups[0].manifestUrl).toBe("https://a.example/other/provider.json");
    expect(model.observations.p).toEqual({ status: "unknown", reason: "source-not-fresh" });
  });

  test("a fresh source with the manifest id at a new URL reports addressChanged and offers a migration target", () => {
    const source = makeSource({ id: "a", name: "Source A", url: "https://a.example/registry.json" });
    const oldManifest = "https://a.example/kimi/old/provider.json";
    const newManifest = "https://a.example/kimi/v2/provider.json";
    const model = buildProviderCatalog({
      sources: [source],
      loads: {
        a: {
          result: catalogResult([
            rawEntry({ id: "kimi", providerUrl: newManifest, checksum: "sha256:new" }),
          ]),
        },
      },
      providers: [
        makeProvider("p", {
          manifestUrl: oldManifest,
          installSource: registryInstall("https://a.example/registry.json"),
        }),
      ],
    });
    expect(model.observations.p.status).toBe("addressChanged");
    if (model.observations.p.status === "addressChanged") {
      expect(model.observations.p.manifestUrl).toBe(newManifest);
    }
    const targets = findMigrationTargets(
      model.installedGroups[0],
      model.entries,
      [source],
      model.sources
    );
    expect(targets).toEqual([
      {
        sourceId: "a",
        sourceName: "Source A",
        registryUrl: "https://a.example/registry.json",
        proxyUrl: null,
        autoUpdate: true,
        manifestUrl: newManifest,
        checksum: "sha256:new",
        version: "1.0.0",
        permissions: ["network"],
        accountTargets: [
          {
            id: "p",
            fromManifestUrl: oldManifest,
            manifestUrl: newManifest,
            checksum: "sha256:new",
          },
        ],
      },
    ]);
  });
});
