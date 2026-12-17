import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import { describe, expect, test, vi } from "vitest";
import type { ComponentProps } from "react";
import {
  RegistrySourceManager,
  type RegistrySourceTestResult
} from "./RegistrySourceManager";
import { I18nProvider } from "../i18n";
import { DEFAULT_REMOTE_PROVIDER_REGISTRY_URL } from "../lib/defaults";
import type { SourceCatalogEntry } from "../lib/providerCatalog";
import type {
  RemoteProviderConfig,
  RemoteProviderManifest,
  RemoteProviderRegistrySource
} from "../types";

type ManagerProps = ComponentProps<typeof RegistrySourceManager>;
type ManifestHints = Record<string, Pick<RemoteProviderManifest, "displayName"> | null>;

const officialSource: RemoteProviderRegistrySource = {
  id: "official",
  name: "Project-maintained source",
  url: DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
  providerProxyUrl: null,
  autoUpdate: true,
  enabled: true
};

const teamSource: RemoteProviderRegistrySource = {
  id: "team",
  name: "Team registry",
  url: "https://example.com/team/registry.json",
  providerProxyUrl: "http://proxy.example.com:8080",
  autoUpdate: false,
  enabled: true
};

const mirrorSource: RemoteProviderRegistrySource = {
  id: "mirror",
  name: "Mirror registry",
  url: "https://example.com/mirror/registry.json",
  providerProxyUrl: null,
  autoUpdate: true,
  enabled: false
};

const thirdSource: RemoteProviderRegistrySource = {
  id: "third",
  name: "Third registry",
  url: "https://example.com/third/registry.json",
  providerProxyUrl: null,
  autoUpdate: true,
  enabled: true
};

const extraSource: RemoteProviderRegistrySource = {
  id: "extra",
  name: "Extra registry",
  url: "https://example.com/extra/registry.json",
  providerProxyUrl: null,
  autoUpdate: true,
  enabled: true
};

function makeAccount(
  id: string,
  name: string,
  manifestId: string,
  source: { id: string; url: string } | null,
  overrides: Partial<RemoteProviderConfig> = {}
): RemoteProviderConfig {
  return {
    id,
    name,
    enabled: true,
    kind: "remote",
    version: "1.0.0",
    manifestUrl: `https://manifests.example.com/${manifestId}/provider.json`,
    sourceUrl: `https://manifests.example.com/${manifestId}/provider.cjs`,
    runtime: "builtin-js",
    autoUpdate: true,
    updateIntervalSeconds: 3600,
    timeoutSeconds: 30,
    installSource: source
      ? {
          type: "registry",
          manifestId,
          registryId: source.id,
          registryUrl: source.url
        }
      : null,
    ...overrides
  };
}

const kimiAccount1 = makeAccount(
  "kimi-1",
  "Kimi account 1",
  "kimi-coding",
  officialSource
);
const kimiAccount2 = makeAccount(
  "kimi-2",
  "Kimi account 2",
  "kimi-coding",
  officialSource
);
const codexAccount = makeAccount(
  "codex-1",
  "Codex account 1",
  "codex-usage",
  officialSource
);
// Saved URL wins over a stale registryId (e.g. the source was restored with a
// different id, or an older config never recorded an id).
const legacyUrlAccount = makeAccount(
  "legacy-url-1",
  "Legacy URL account",
  "kimi-coding",
  { id: "previous-official-id", url: officialSource.url }
);
const teamAccount = makeAccount("team-1", "Team account 1", "team-tool", teamSource);
const mirrorAccount = makeAccount(
  "mirror-1",
  "Mirror account 1",
  "mirror-tool",
  mirrorSource
);
// The id matches a configured source, but the saved address differs: this is
// an address change, never an automatic re-bind.
const movedAccount = makeAccount("moved-1", "Moved account", "kimi-coding", null, {
  installSource: {
    type: "registry",
    manifestId: "kimi-coding",
    registryId: "official",
    registryName: "Project-maintained source",
    registryUrl: "https://old.example.com/registry.json"
  }
});
// Missing saved URL: the id alone only flags a changed address, never binds.
const noUrlAccount = makeAccount("no-url-1", "No URL account", "kimi-coding", null, {
  installSource: {
    type: "registry",
    manifestId: "kimi-coding",
    registryId: "official",
    registryName: "Project-maintained source",
    registryUrl: null
  }
});
const customAccount = makeAccount("custom-1", "Custom account", "kimi-coding", null, {
  installSource: {
    type: "url",
    manifestId: "kimi-coding",
    registryUrl: officialSource.url
  }
});
const localAccount = makeAccount("local-1", "Local account", "kimi-coding", null, {
  installSource: {
    type: "local",
    manifestId: "kimi-coding",
    registryUrl: officialSource.url
  }
});
const unconfirmedAccount = makeAccount(
  "unconfirmed-1",
  "Unconfirmed account",
  "kimi-coding",
  null,
  { installSource: null }
);

const attributionAccounts: RemoteProviderConfig[] = [
  kimiAccount1,
  kimiAccount2,
  codexAccount,
  legacyUrlAccount,
  teamAccount,
  mirrorAccount,
  movedAccount,
  noUrlAccount,
  customAccount,
  localAccount,
  unconfirmedAccount
];

const attributionManifests: ManifestHints = {
  "kimi-1": { displayName: "Kimi Coding" },
  "kimi-2": { displayName: "Kimi Coding" },
  "legacy-url-1": { displayName: "Kimi Coding" },
  "codex-1": { displayName: "Codex Usage" },
  "team-1": { displayName: "Team Tool" },
  "mirror-1": { displayName: "Mirror Tool" },
  "moved-1": { displayName: "Kimi Coding" },
  "no-url-1": { displayName: "Kimi Coding" },
  "custom-1": { displayName: "Kimi Coding" },
  "local-1": { displayName: "Kimi Coding" },
  "unconfirmed-1": { displayName: "Kimi Coding" }
};

function catalogEntry(
  sourceId: string,
  providerUrl: string,
  id: string,
  displayName = id
): SourceCatalogEntry {
  return {
    id,
    displayName,
    version: "1.0.0",
    description: null,
    providerUrl,
    checksum: null,
    installed: false,
    error: null,
    sourceId,
    sourceName: sourceId,
    sourceRegistryUrl: sourceId === "official" ? officialSource.url : teamSource.url,
    sourceCachedAt: null,
    sourceProxyUrl: null,
    sourceAutoUpdate: true
  };
}

type HarnessOptions = {
  initialSources?: RemoteProviderRegistrySource[];
  installedProviders?: RemoteProviderConfig[];
  installedManifests?: ManifestHints;
  catalogEntries?: SourceCatalogEntry[];
  language?: "en" | "zh-CN";
  onTestSource?: ManagerProps["onTestSource"];
  onOpenGuide?: () => void | Promise<void>;
  onBackToAddProvider?: () => void;
  busy?: boolean;
};

type ManagerHarnessProps = HarnessOptions & {
  onSourcesChangeSpy: (sources: RemoteProviderRegistrySource[]) => void;
  testSource: ManagerProps["onTestSource"];
};

function ManagerHarness({
  initialSources,
  installedProviders = [],
  installedManifests,
  catalogEntries,
  language = "en",
  onOpenGuide,
  onBackToAddProvider,
  busy = false,
  onSourcesChangeSpy,
  testSource
}: ManagerHarnessProps) {
  const [sources, setSources] = useState(initialSources ?? [officialSource, teamSource]);
  return (
    <I18nProvider language={language}>
      <RegistrySourceManager
        sources={sources}
        installedProviders={installedProviders}
        installedManifests={installedManifests}
        catalogEntries={catalogEntries}
        onSourcesChange={(next) => {
          onSourcesChangeSpy(next);
          setSources(next);
        }}
        onTestSource={testSource}
        onOpenGuide={onOpenGuide}
        onBackToAddProvider={onBackToAddProvider}
        busy={busy}
      />
    </I18nProvider>
  );
}

function renderManager(options: HarnessOptions = {}) {
  const onSourcesChangeSpy = vi.fn();
  const defaultTestSource = async (): Promise<RegistrySourceTestResult> => ({
    ok: true,
    entryCount: 0
  });
  const initialSources = options.initialSources ?? [officialSource, teamSource];
  let current: HarnessOptions & { initialSources: RemoteProviderRegistrySource[] } = {
    ...options,
    initialSources
  };
  const build = () => (
    <ManagerHarness
      initialSources={initialSources}
      installedProviders={current.installedProviders}
      installedManifests={current.installedManifests}
      catalogEntries={current.catalogEntries}
      language={current.language}
      onOpenGuide={current.onOpenGuide}
      onBackToAddProvider={current.onBackToAddProvider}
      busy={current.busy}
      onSourcesChangeSpy={onSourcesChangeSpy}
      testSource={current.onTestSource ?? defaultTestSource}
    />
  );
  const view = render(build());
  return {
    ...view,
    onSourcesChangeSpy,
    rerenderManager(next: Partial<HarnessOptions> = {}) {
      current = { ...current, ...next };
      view.rerender(build());
    }
  };
}

function latestSources(onSourcesChangeSpy: ReturnType<typeof vi.fn>): RemoteProviderRegistrySource[] {
  return onSourcesChangeSpy.mock.calls.at(-1)?.[0] as RemoteProviderRegistrySource[];
}

describe("RegistrySourceManager", () => {
  test("renders_source_cards_with_old_styles_and_testids", () => {
    const onOpenGuide = vi.fn();
    const onBackToAddProvider = vi.fn();
    renderManager({ onOpenGuide, onBackToAddProvider });

    expect(
      screen.getByRole("heading", { name: "Provider Sources" })
    ).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "Source settings" })
    ).toBeInTheDocument();

    const officialItem = screen.getByTestId("registry-source-item-official");
    expect(officialItem).toHaveClass("remote-provider-item");
    expect(
      within(officialItem).getByTestId("provider-source-name-official")
    ).toHaveValue("Project-maintained source");
    expect(
      within(officialItem).getByTestId("remote-provider-url-input")
    ).toHaveValue(DEFAULT_REMOTE_PROVIDER_REGISTRY_URL);
    expect(
      within(officialItem).getByTestId("remote-provider-proxy-url-input")
    ).toHaveValue("");
    expect(
      within(officialItem).getByTestId("registry-source-enabled-official")
    ).toBeChecked();
    // The misleading auto-update toggle was removed; legacy field values stay
    // untouched in the draft.
    expect(
      screen.queryByTestId("registry-source-autoupdate-official")
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText("Auto-update when available")
    ).not.toBeInTheDocument();

    const teamItem = screen.getByTestId("registry-source-item-team");
    expect(
      within(teamItem).getByTestId("provider-source-name-team")
    ).toHaveValue("Team registry");
    expect(
      within(teamItem).getByTestId("provider-source-url-team")
    ).toHaveValue("https://example.com/team/registry.json");
    expect(
      within(teamItem).getByTestId("provider-source-proxy-team")
    ).toHaveValue("http://proxy.example.com:8080");
    expect(
      within(teamItem).getByTestId("registry-source-enabled-team")
    ).toBeChecked();
    expect(
      within(teamItem).getByTestId("registry-source-test-team")
    ).toHaveTextContent("Test connection");
    expect(
      within(teamItem).getByTestId("registry-source-remove-team")
    ).toHaveTextContent("Remove Source");

    expect(screen.getByTestId("add-provider-source")).toHaveTextContent("Add Source");
    expect(screen.getByTestId("open-remote-provider-guide")).toHaveTextContent("Open Guide");
    expect(document.querySelector(".provider-source-list")).toBeInTheDocument();
    expect(document.querySelector(".provider-source-form")).toBeInTheDocument();
    expect(document.querySelector(".provider-source-toggles")).toBeInTheDocument();
    expect(document.querySelector(".remote-provider-actions")).toBeInTheDocument();
    // Whole-registry migration now lives on the installed-provider cards.
    expect(screen.queryByTestId("migrate-provider-source-official")).not.toBeInTheDocument();
    expect(screen.queryByText("Migrate installed Providers")).not.toBeInTheDocument();

    fireEvent.click(screen.getByTestId("back-to-add-provider"));
    expect(onBackToAddProvider).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByTestId("open-remote-provider-guide"));
    expect(onOpenGuide).toHaveBeenCalledTimes(1);
  });

  test("edits_and_toggles_sources_through_the_draft_callback", () => {
    const { onSourcesChangeSpy } = renderManager();

    fireEvent.change(screen.getByTestId("provider-source-name-team"), {
      target: { value: "Team mirrors" }
    });
    let next = latestSources(onSourcesChangeSpy);
    expect(next.map((source) => source.name)).toEqual([
      "Project-maintained source",
      "Team mirrors"
    ]);
    expect(next[1]).toMatchObject({
      id: "team",
      url: teamSource.url,
      providerProxyUrl: teamSource.providerProxyUrl
    });

    fireEvent.change(screen.getByTestId("provider-source-url-team"), {
      target: { value: "https://example.com/team-next/registry.json" }
    });
    next = latestSources(onSourcesChangeSpy);
    expect(next[1]).toMatchObject({
      name: "Team mirrors",
      url: "https://example.com/team-next/registry.json"
    });

    fireEvent.change(screen.getByTestId("provider-source-proxy-team"), {
      target: { value: "socks5://127.0.0.1:1080" }
    });
    next = latestSources(onSourcesChangeSpy);
    expect(next[1].providerProxyUrl).toBe("socks5://127.0.0.1:1080");

    fireEvent.click(screen.getByTestId("registry-source-enabled-team"));
    next = latestSources(onSourcesChangeSpy);
    expect(next[1].enabled).toBe(false);
    // Legacy autoUpdate is kept as-is (teamSource has autoUpdate: false) even
    // though the control is gone.
    expect(next[1].autoUpdate).toBe(false);
    expect(next[1]).toMatchObject({
      name: "Team mirrors",
      url: "https://example.com/team-next/registry.json",
      providerProxyUrl: "socks5://127.0.0.1:1080"
    });

    expect(next[0]).toEqual(officialSource);
    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(4);
  });

  test("adds_sources_with_stable_unique_ids_and_unique_default_names", () => {
    const existingCustom = {
      ...teamSource,
      id: "custom-3",
      name: "Custom source 3",
      url: "https://example.com/custom-3/registry.json",
      autoUpdate: false
    };
    const { onSourcesChangeSpy } = renderManager({
      initialSources: [officialSource, existingCustom]
    });

    fireEvent.click(screen.getByTestId("add-provider-source"));
    let next = latestSources(onSourcesChangeSpy);
    expect(next).toHaveLength(3);
    const firstAdded = next[2];
    expect(firstAdded).toMatchObject({
      id: "source-1",
      name: "Custom source 4",
      url: "",
      providerProxyUrl: null,
      autoUpdate: true,
      enabled: true
    });
    expect(next.map((source) => source.id)).toEqual(["official", "custom-3", "source-1"]);

    // An empty-URL source cannot be tested yet; the hint is visible.
    expect(
      screen.getByTestId("registry-source-test-source-1")
    ).toBeDisabled();
    expect(
      screen.getByText("Enter a registry URL or local path to test this source.")
    ).toBeInTheDocument();

    fireEvent.change(screen.getByTestId("provider-source-url-source-1"), {
      target: { value: "https://example.com/new/registry.json" }
    });
    expect(screen.getByTestId("registry-source-test-source-1")).toBeEnabled();

    fireEvent.click(screen.getByTestId("add-provider-source"));
    next = latestSources(onSourcesChangeSpy);
    expect(next).toHaveLength(4);
    const secondAdded = next[3];
    expect(secondAdded.id).toBe("source-2");
    expect(secondAdded.id).not.toBe(firstAdded.id);
    expect(secondAdded.name).toBe("Custom source 5");
    expect(new Set(next.map((source) => source.name)).size).toBe(4);
    expect(new Set(next.map((source) => source.id)).size).toBe(4);
    expect(secondAdded.autoUpdate).toBe(true);

    // Renaming keeps the generated ID stable for later edit/delete/restore.
    fireEvent.change(screen.getByTestId("provider-source-name-source-1"), {
      target: { value: "Renamed source" }
    });
    next = latestSources(onSourcesChangeSpy);
    expect(next.find((source) => source.id === "source-1")).toMatchObject({
      name: "Renamed source",
      url: "https://example.com/new/registry.json"
    });
    expect(screen.getByTestId("registry-source-item-source-1")).toBeInTheDocument();
  });

  test("normalizes_missing_and_duplicate_ids_and_keeps_identity_by_id", () => {
    const initial: RemoteProviderRegistrySource[] = [
      {
        id: "",
        name: "Alpha",
        url: "https://example.com/alpha.json",
        providerProxyUrl: null,
        autoUpdate: true,
        enabled: true
      },
      {
        id: "",
        name: "Beta",
        url: "https://example.com/beta.json",
        providerProxyUrl: null,
        autoUpdate: true,
        enabled: true
      },
      {
        id: "dup",
        name: "Gamma",
        url: "https://example.com/gamma.json",
        providerProxyUrl: null,
        autoUpdate: true,
        enabled: true
      },
      {
        id: "dup",
        name: "Delta",
        url: "https://example.com/delta.json",
        providerProxyUrl: null,
        autoUpdate: true,
        enabled: true
      }
    ];
    const { onSourcesChangeSpy } = renderManager({ initialSources: initial });

    expect(onSourcesChangeSpy).not.toHaveBeenCalled();
    for (const id of ["source-1", "source-2", "dup", "dup-2"]) {
      expect(screen.getByTestId(`registry-source-item-${id}`)).toBeInTheDocument();
    }

    fireEvent.change(screen.getByTestId("provider-source-name-dup-2"), {
      target: { value: "Delta renamed" }
    });
    const next = latestSources(onSourcesChangeSpy);
    expect(next.map((source) => source.id)).toEqual([
      "source-1",
      "source-2",
      "dup",
      "dup-2"
    ]);
    expect(next.map((source) => source.name)).toEqual([
      "Alpha",
      "Beta",
      "Gamma",
      "Delta renamed"
    ]);
    expect(next[0]).toEqual({ ...initial[0], id: "source-1" });
    expect(next[1]).toEqual({ ...initial[1], id: "source-2" });
    expect(next[2]).toEqual(initial[2]);
    expect(next[3]).toEqual({ ...initial[3], id: "dup-2", name: "Delta renamed" });
    // The same stable IDs still address the cards after the parent update.
    expect(screen.getByTestId("registry-source-item-source-1")).toBeInTheDocument();
    expect(screen.getByTestId("registry-source-item-dup-2")).toBeInTheDocument();
  });

  test("rejects_empty_names_duplicate_names_and_duplicate_urls", () => {
    const customOfficial = {
      ...officialSource,
      url: "https://example.com/official/registry.json"
    };
    const { onSourcesChangeSpy } = renderManager({
      initialSources: [customOfficial, teamSource]
    });

    const nameInput = screen.getByTestId("provider-source-name-team");
    fireEvent.change(nameInput, {
      target: { value: "  project-maintained source  " }
    });
    expect(onSourcesChangeSpy).not.toHaveBeenCalled();
    expect(nameInput).toHaveValue("  project-maintained source  ");
    expect(nameInput).toHaveAttribute("aria-invalid", "true");
    expect(
      screen.getByTestId("provider-source-name-error-team")
    ).toHaveTextContent(/already exists/);
    expect(screen.getByTestId("registry-source-item-team")).toBeInTheDocument();

    fireEvent.change(nameInput, { target: { value: "   " } });
    expect(onSourcesChangeSpy).not.toHaveBeenCalled();
    expect(
      screen.getByTestId("provider-source-name-error-team")
    ).toHaveTextContent("Source name is required.");

    fireEvent.change(nameInput, { target: { value: "Team registry" } });
    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId("provider-source-name-error-team")).not.toBeInTheDocument();
    expect(latestSources(onSourcesChangeSpy)[1].name).toBe("Team registry");

    onSourcesChangeSpy.mockClear();
    const urlInput = screen.getByTestId("provider-source-url-team");
    fireEvent.change(urlInput, {
      target: { value: " https://example.com/official/registry.json " }
    });
    expect(onSourcesChangeSpy).not.toHaveBeenCalled();
    expect(urlInput).toHaveValue(" https://example.com/official/registry.json ");
    expect(urlInput).toHaveAttribute("aria-invalid", "true");
    expect(
      screen.getByTestId("provider-source-url-error-team")
    ).toHaveTextContent(
      "Another source already uses this address: https://example.com/official/registry.json"
    );

    // Registration URLs use exact trimmed matching: a trailing slash is a
    // distinct address, not the same source.
    fireEvent.change(urlInput, {
      target: { value: "https://example.com/official/registry.json/" }
    });
    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId("provider-source-url-error-team")).not.toBeInTheDocument();
    expect(latestSources(onSourcesChangeSpy)[1].url).toBe(
      "https://example.com/official/registry.json/"
    );
  });

  test("shows_associated_provider_and_account_counts_without_cross_binding", () => {
    const sources = [officialSource, teamSource, mirrorSource];
    const { onSourcesChangeSpy, rerenderManager } = renderManager({
      initialSources: sources,
      installedProviders: attributionAccounts,
      installedManifests: attributionManifests
    });

    // official: kimi-1, kimi-2, codex-1 and legacy-url-1 (URL wins over the
    // stale id) => 2 providers / 4 accounts. moved-1 and no-url-1 are not bound.
    expect(
      screen.getByTestId("registry-source-provider-count-official")
    ).toHaveTextContent("2 providers");
    expect(
      screen.getByTestId("registry-source-account-count-official")
    ).toHaveTextContent("4 accounts");
    expect(
      screen.getByTestId("registry-source-address-mismatch-official")
    ).toHaveTextContent(
      "2 accounts still reference a different address and are not linked."
    );
    // team: explicit binding => 1 provider / 1 account.
    expect(
      screen.getByTestId("registry-source-provider-count-team")
    ).toHaveTextContent("1 provider");
    expect(
      screen.getByTestId("registry-source-account-count-team")
    ).toHaveTextContent("1 account");
    // Disabled sources keep their linked accounts in the count.
    expect(
      screen.getByTestId("registry-source-provider-count-mirror")
    ).toHaveTextContent("1 provider");
    expect(
      screen.getByTestId("registry-source-account-count-mirror")
    ).toHaveTextContent("1 account");
    expect(
      screen.queryByTestId("registry-source-address-mismatch-team")
    ).not.toBeInTheDocument();
    expect(onSourcesChangeSpy).not.toHaveBeenCalled();

    // Counts follow the installed accounts prop without modifying sources.
    rerenderManager({
      installedProviders: attributionAccounts.filter(
        (account) =>
          account.id !== "kimi-2" &&
          account.id !== "legacy-url-1" &&
          account.id !== "moved-1"
      )
    });
    expect(
      screen.getByTestId("registry-source-provider-count-official")
    ).toHaveTextContent("2 providers");
    expect(
      screen.getByTestId("registry-source-account-count-official")
    ).toHaveTextContent("2 accounts");
    expect(
      screen.getByTestId("registry-source-address-mismatch-official")
    ).toHaveTextContent(
      "1 account still references a different address and is not linked."
    );
    expect(onSourcesChangeSpy).not.toHaveBeenCalled();
  });

  test("does_not_double_count_legacy_sources_sharing_an_address", () => {
    const sharedUrl = "https://example.com/shared/registry.json";
    const sources: RemoteProviderRegistrySource[] = [
      {
        id: "first",
        name: "First",
        url: sharedUrl,
        providerProxyUrl: null,
        autoUpdate: true,
        enabled: true
      },
      {
        id: "second",
        name: "Second",
        url: sharedUrl,
        providerProxyUrl: null,
        autoUpdate: true,
        enabled: true
      }
    ];
    const sharedAccount = makeAccount(
      "shared-1",
      "Shared account",
      "shared-provider",
      { id: "second", url: sharedUrl }
    );
    renderManager({
      initialSources: sources,
      installedProviders: [sharedAccount],
      installedManifests: { "shared-1": { displayName: "Shared Provider" } }
    });

    // Address-first resolution binds to one source only; the account is never
    // attributed to both same-address sources.
    expect(
      screen.getByTestId("registry-source-provider-count-first")
    ).toHaveTextContent("1 provider");
    expect(
      screen.getByTestId("registry-source-account-count-first")
    ).toHaveTextContent("1 account");
    expect(
      screen.getByTestId("registry-source-provider-count-second")
    ).toHaveTextContent("0 providers");
    expect(
      screen.getByTestId("registry-source-account-count-second")
    ).toHaveTextContent("0 accounts");
  });

  test("includes_uniquely_catalog_inferred_legacy_accounts_in_associations_and_removal", () => {
    const inferredProvider = makeAccount(
      "legacy-inferred",
      "Legacy inferred account",
      "inferred-tool",
      null,
      {
        installSource: null,
        manifestUrl: "https://manifests.example.com/inferred-tool/provider.json"
      }
    );
    const { onSourcesChangeSpy } = renderManager({
      initialSources: [officialSource, teamSource],
      installedProviders: [inferredProvider],
      installedManifests: { "legacy-inferred": { displayName: "Inferred Tool" } },
      catalogEntries: [
        catalogEntry("team", inferredProvider.manifestUrl, "inferred-tool", "Inferred Tool")
      ]
    });

    // Exactly one source's loaded catalog lists this manifest URL, so the
    // legacy account is inferred for that source.
    expect(
      screen.getByTestId("registry-source-provider-count-team")
    ).toHaveTextContent("1 provider");
    expect(
      screen.getByTestId("registry-source-account-count-team")
    ).toHaveTextContent("1 account");
    expect(
      screen.getByTestId("registry-source-account-count-official")
    ).toHaveTextContent("0 accounts");

    fireEvent.click(screen.getByTestId("registry-source-remove-team"));
    expect(
      screen.getByTestId("remove-source-affected-account-legacy-inferred")
    ).toHaveTextContent("Legacy inferred account");
    expect(
      screen.getByTestId("remove-source-affected-count-inferred-tool")
    ).toHaveTextContent("1 account");
    fireEvent.click(screen.getByTestId("remove-source-acknowledge-team"));
    fireEvent.click(screen.getByTestId("confirm-remove-source-team"));

    expect(latestSources(onSourcesChangeSpy).map((source) => source.id)).toEqual([
      "official"
    ]);
    // Deleting the source only edits the source draft; the installed account
    // keeps its settings and still has no saved origin.
    expect(inferredProvider.installSource).toBeNull();
    expect(inferredProvider.name).toBe("Legacy inferred account");
  });

  test("does_not_infer_legacy_accounts_when_multiple_sources_list_the_manifest", () => {
    const ambiguousProvider = makeAccount(
      "legacy-ambiguous",
      "Legacy ambiguous account",
      "ambiguous-tool",
      null,
      {
        installSource: null,
        manifestUrl: "https://manifests.example.com/ambiguous-tool/provider.json"
      }
    );
    renderManager({
      initialSources: [officialSource, teamSource],
      installedProviders: [ambiguousProvider],
      installedManifests: { "legacy-ambiguous": { displayName: "Ambiguous Tool" } },
      catalogEntries: [
        catalogEntry("official", ambiguousProvider.manifestUrl, "ambiguous-tool"),
        catalogEntry("team", ambiguousProvider.manifestUrl, "ambiguous-tool")
      ]
    });

    expect(
      screen.getByTestId("registry-source-account-count-official")
    ).toHaveTextContent("0 accounts");
    expect(
      screen.getByTestId("registry-source-account-count-team")
    ).toHaveTextContent("0 accounts");
    fireEvent.click(screen.getByTestId("registry-source-remove-official"));
    expect(
      screen.queryByTestId("remove-source-affected-account-legacy-ambiguous")
    ).not.toBeInTheDocument();
    expect(screen.getByTestId("remove-source-no-affected")).toBeInTheDocument();
  });

  test("tests_connection_with_loading_and_independent_success_feedback", async () => {
    const resolvers = new Map<
      string,
      (result: RegistrySourceTestResult) => void
    >();
    const onTestSource = vi.fn(
      (source: RemoteProviderRegistrySource) =>
        new Promise<RegistrySourceTestResult>((resolve) => {
          resolvers.set(source.id, resolve);
        })
    );
    renderManager({ onTestSource });

    const officialButton = screen.getByTestId("registry-source-test-official");
    const teamButton = screen.getByTestId("registry-source-test-team");
    expect(officialButton).toBeEnabled();
    expect(teamButton).toBeEnabled();

    fireEvent.click(officialButton);
    expect(onTestSource).toHaveBeenCalledTimes(1);
    expect(onTestSource).toHaveBeenCalledWith(officialSource);
    expect(officialButton).toBeDisabled();
    expect(officialButton).toHaveTextContent("Testing...");
    // Another source can be tested independently while the first is pending.
    expect(teamButton).toBeEnabled();

    fireEvent.click(teamButton);
    expect(onTestSource).toHaveBeenCalledTimes(2);
    expect(onTestSource).toHaveBeenLastCalledWith(teamSource);

    await act(async () => {
      resolvers.get("team")?.({ ok: true, entryCount: 1 });
    });
    const teamFeedback = screen.getByTestId("registry-source-test-result-team");
    expect(teamFeedback).toHaveTextContent(
      "Connection successful: 1 provider available."
    );
    expect(teamFeedback).toHaveAttribute("role", "status");
    expect(teamButton).toBeEnabled();
    expect(teamButton).toHaveTextContent("Test connection");
    expect(
      screen.queryByTestId("registry-source-test-result-official")
    ).not.toBeInTheDocument();

    await act(async () => {
      resolvers.get("official")?.({ ok: true, entryCount: 3 });
    });
    const officialFeedback = screen.getByTestId(
      "registry-source-test-result-official"
    );
    expect(officialFeedback).toHaveTextContent(
      "Connection successful: 3 providers available."
    );
    expect(officialFeedback).toHaveAttribute("role", "status");
    expect(officialButton).toBeEnabled();
    expect(officialButton).toHaveTextContent("Test connection");
  });

  test("shows_parent_success_message_or_default_feedback", async () => {
    const onTestSource = vi
      .fn()
      .mockResolvedValueOnce({
        ok: true,
        message: "Registry reachable",
        entryCount: 5
      })
      .mockResolvedValueOnce({ ok: true });
    renderManager({ onTestSource });

    const officialButton = screen.getByTestId("registry-source-test-official");
    fireEvent.click(officialButton);
    expect(await screen.findByText("Registry reachable")).toBeInTheDocument();
    expect(screen.queryByText(/5 providers/)).not.toBeInTheDocument();

    fireEvent.click(officialButton);
    expect(await screen.findByText("Connection successful.")).toBeInTheDocument();
    expect(screen.queryByText("Registry reachable")).not.toBeInTheDocument();
  });

  test("reports_failed_connection_feedback_and_clears_it_on_url_edit", async () => {
    const onTestSource = vi.fn(
      async (source: RemoteProviderRegistrySource): Promise<RegistrySourceTestResult> => {
        if (source.id === "official") {
          throw new Error("Registry unreachable");
        }
        if (source.id === "team") {
          return { ok: false, message: "Network offline" };
        }
        return { ok: false };
      }
    );
    renderManager({
      initialSources: [officialSource, teamSource, extraSource],
      onTestSource
    });

    fireEvent.click(screen.getByTestId("registry-source-test-official"));
    const officialFeedback = await screen.findByTestId(
      "registry-source-test-result-official"
    );
    expect(officialFeedback).toHaveTextContent(
      "Connection failed: Registry unreachable"
    );
    expect(officialFeedback).toHaveAttribute("role", "alert");

    fireEvent.click(screen.getByTestId("registry-source-test-team"));
    const teamFeedback = await screen.findByTestId(
      "registry-source-test-result-team"
    );
    expect(teamFeedback).toHaveTextContent("Connection failed: Network offline");
    expect(teamFeedback).toHaveAttribute("role", "alert");

    fireEvent.click(screen.getByTestId("registry-source-test-extra"));
    const extraFeedback = await screen.findByTestId(
      "registry-source-test-result-extra"
    );
    expect(extraFeedback).toHaveTextContent("Connection failed.");
    expect(extraFeedback).toHaveAttribute("role", "alert");

    expect(
      screen.getByTestId("registry-source-test-official")
    ).toBeEnabled();
    expect(screen.getByTestId("registry-source-test-team")).toBeEnabled();

    // Editing the address invalidates that source's old feedback only.
    fireEvent.change(screen.getByTestId("provider-source-url-team"), {
      target: { value: "https://example.com/team-next/registry.json" }
    });
    expect(
      screen.queryByTestId("registry-source-test-result-team")
    ).not.toBeInTheDocument();
    expect(
      screen.getByTestId("registry-source-test-result-official")
    ).toBeInTheDocument();
    expect(
      screen.getByTestId("registry-source-test-result-extra")
    ).toBeInTheDocument();
  });

  test("drops_stale_connection_feedback_after_url_change", async () => {
    let resolveTest: ((result: RegistrySourceTestResult) => void) | undefined;
    const onTestSource = vi.fn(
      () =>
        new Promise<RegistrySourceTestResult>((resolve) => {
          resolveTest = resolve;
        })
    );
    const { onSourcesChangeSpy } = renderManager({ onTestSource });

    const officialButton = screen.getByTestId("registry-source-test-official");
    fireEvent.click(officialButton);
    expect(officialButton).toBeDisabled();
    expect(officialButton).toHaveTextContent("Testing...");

    fireEvent.change(screen.getByTestId("remote-provider-url-input"), {
      target: { value: "https://example.com/official-next/registry.json" }
    });
    expect(latestSources(onSourcesChangeSpy)[0].url).toBe(
      "https://example.com/official-next/registry.json"
    );
    expect(officialButton).toBeEnabled();
    expect(officialButton).toHaveTextContent("Test connection");

    await act(async () => {
      resolveTest?.({ ok: true, entryCount: 9 });
    });
    expect(
      screen.queryByTestId("registry-source-test-result-official")
    ).not.toBeInTheDocument();
    expect(officialButton).toBeEnabled();
    expect(officialButton).toHaveTextContent("Test connection");
  });

  test("remove_dialog_lists_affected_accounts_and_requires_second_confirmation", () => {
    const { onSourcesChangeSpy } = renderManager({
      initialSources: [officialSource, teamSource],
      installedProviders: attributionAccounts,
      installedManifests: attributionManifests
    });

    fireEvent.click(screen.getByTestId("registry-source-remove-official"));
    expect(onSourcesChangeSpy).not.toHaveBeenCalled();
    let dialog = screen.getByTestId("remove-source-dialog");
    expect(dialog).toHaveAttribute("role", "dialog");
    expect(
      within(dialog).getByRole("heading", {
        name: "Remove source “Project-maintained source”?"
      })
    ).toBeInTheDocument();
    expect(screen.getByTestId("remove-source-summary")).toHaveTextContent(
      "This source is linked to 2 providers and 4 accounts."
    );
    expect(screen.getByTestId("remove-source-summary")).toHaveTextContent(
      "does not delete, disable, or move any account"
    );

    const kimiGroup = screen.getByTestId(
      "remove-source-affected-provider-kimi-coding"
    );
    expect(kimiGroup).toHaveTextContent("Kimi Coding");
    expect(
      within(kimiGroup).getByTestId("remove-source-affected-count-kimi-coding")
    ).toHaveTextContent("3 accounts");
    expect(
      within(kimiGroup).getByTestId("remove-source-affected-account-kimi-1")
    ).toHaveTextContent("Kimi account 1");
    expect(
      within(kimiGroup).getByTestId("remove-source-affected-account-kimi-2")
    ).toHaveTextContent("Kimi account 2");
    expect(
      within(kimiGroup).getByTestId("remove-source-affected-account-legacy-url-1")
    ).toHaveTextContent("Legacy URL account");
    expect(
      screen.getByTestId("remove-source-affected-count-codex-usage")
    ).toHaveTextContent("1 account");
    expect(
      screen.getByTestId("remove-source-affected-account-codex-1")
    ).toHaveTextContent("Codex account 1");
    // Accounts from other sources, changed addresses, custom/local installs
    // and unconfirmed legacy accounts are not listed for removal.
    for (const externalId of [
      "team-1",
      "mirror-1",
      "moved-1",
      "no-url-1",
      "custom-1",
      "local-1",
      "unconfirmed-1"
    ]) {
      expect(
        screen.queryByTestId(`remove-source-affected-account-${externalId}`)
      ).not.toBeInTheDocument();
    }
    expect(
      screen.queryByTestId("remove-source-affected-provider-team-tool")
    ).not.toBeInTheDocument();

    const confirmButton = screen.getByTestId("confirm-remove-source-official");
    expect(confirmButton).toBeDisabled();
    fireEvent.click(confirmButton);
    expect(onSourcesChangeSpy).not.toHaveBeenCalled();

    // Cancel closes without a draft change.
    fireEvent.click(screen.getByTestId("cancel-remove-source"));
    expect(screen.queryByTestId("remove-source-dialog")).not.toBeInTheDocument();
    expect(onSourcesChangeSpy).not.toHaveBeenCalled();

    fireEvent.click(screen.getByTestId("registry-source-remove-official"));
    dialog = screen.getByTestId("remove-source-dialog");
    const reopenedConfirm = within(dialog).getByTestId(
      "confirm-remove-source-official"
    );
    expect(reopenedConfirm).toBeDisabled();
    fireEvent.click(screen.getByTestId("remove-source-acknowledge-official"));
    expect(reopenedConfirm).toBeEnabled();
    fireEvent.click(reopenedConfirm);

    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(1);
    const next = latestSources(onSourcesChangeSpy);
    expect(next.map((source) => source.id)).toEqual(["team"]);
    expect(screen.queryByTestId("remove-source-dialog")).not.toBeInTheDocument();
    expect(
      screen.queryByTestId("registry-source-item-official")
    ).not.toBeInTheDocument();
    expect(screen.getByTestId("registry-source-item-team")).toBeInTheDocument();
    expect(screen.getByTestId("removed-sources-banner")).toBeInTheDocument();
    expect(screen.getByTestId("removed-source-item-official")).toHaveTextContent(
      "Project-maintained source"
    );
    // Installed accounts are untouched: they are not passed to any callback and
    // the remaining source still counts its own account only.
    expect(
      screen.getByTestId("registry-source-account-count-team")
    ).toHaveTextContent("1 account");
    expect(attributionAccounts.map((account) => account.id)).toContain("kimi-1");
    expect(teamAccount.installSource?.registryId).toBe("team");
  });

  test("remove_dialog_handles_a_source_without_linked_accounts", () => {
    const { onSourcesChangeSpy } = renderManager({
      initialSources: [officialSource, teamSource],
      installedProviders: [teamAccount],
      installedManifests: { "team-1": { displayName: "Team Tool" } }
    });

    fireEvent.click(screen.getByTestId("registry-source-remove-official"));
    expect(screen.getByTestId("remove-source-summary")).toHaveTextContent(
      "This source is linked to 0 providers and 0 accounts."
    );
    expect(
      screen.getByTestId("remove-source-no-affected")
    ).toHaveTextContent(
      "No installed accounts are linked to this source. Removing it does not change any account."
    );
    expect(
      screen.queryByTestId("remove-source-affected-list")
    ).not.toBeInTheDocument();
    expect(screen.queryByTestId("remove-source-last-note")).not.toBeInTheDocument();

    const confirmButton = screen.getByTestId("confirm-remove-source-official");
    expect(confirmButton).toBeDisabled();
    fireEvent.click(screen.getByTestId("remove-source-acknowledge-official"));
    fireEvent.click(confirmButton);

    expect(latestSources(onSourcesChangeSpy).map((source) => source.id)).toEqual([
      "team"
    ]);
    expect(
      screen.queryByTestId("remove-source-affected-list")
    ).not.toBeInTheDocument();
  });

  test("removes_last_source_to_empty_without_backfill_and_restores_default", () => {
    const { onSourcesChangeSpy } = renderManager({
      initialSources: [officialSource],
      installedProviders: [kimiAccount1, kimiAccount2],
      installedManifests: attributionManifests
    });

    fireEvent.click(screen.getByTestId("registry-source-remove-official"));
    expect(screen.getByTestId("remove-source-summary")).toHaveTextContent(
      "This source is linked to 1 provider and 2 accounts."
    );
    expect(screen.getByTestId("remove-source-last-note")).toHaveTextContent(
      "This is the last source."
    );
    fireEvent.click(screen.getByTestId("remove-source-acknowledge-official"));
    fireEvent.click(screen.getByTestId("confirm-remove-source-official"));

    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(1);
    expect(latestSources(onSourcesChangeSpy)).toEqual([]);
    // No default source is backfilled automatically.
    expect(screen.getByTestId("provider-source-empty")).toBeInTheDocument();
    expect(screen.queryByTestId(/^registry-source-item-/)).not.toBeInTheDocument();
    expect(screen.getByTestId("removed-source-item-official")).toBeInTheDocument();
    expect(
      screen.getByTestId("restore-default-provider-source")
    ).toHaveTextContent("Restore default source");

    fireEvent.click(screen.getByTestId("restore-default-provider-source"));
    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(2);
    const restored = latestSources(onSourcesChangeSpy);
    expect(restored).toEqual([officialSource]);
    expect(screen.queryByTestId("provider-source-empty")).not.toBeInTheDocument();
    expect(screen.getByTestId("registry-source-item-official")).toBeInTheDocument();
    expect(screen.queryByTestId("removed-sources-banner")).not.toBeInTheDocument();
    expect(
      screen.getByTestId("registry-source-account-count-official")
    ).toHaveTextContent("2 accounts");
  });

  test("empty_sources_state_is_preserved_and_restore_default_adds_official_source", () => {
    const { onSourcesChangeSpy } = renderManager({ initialSources: [] });

    expect(onSourcesChangeSpy).not.toHaveBeenCalled();
    expect(screen.getByTestId("provider-source-empty")).toBeInTheDocument();
    expect(screen.getByText("No sources configured")).toBeInTheDocument();
    expect(screen.queryByTestId("registry-source-item-official")).not.toBeInTheDocument();
    expect(screen.queryByTestId("registry-source-item-source-1")).not.toBeInTheDocument();
    expect(screen.getByTestId("add-provider-source")).toBeEnabled();
    expect(screen.getByTestId("restore-default-provider-source")).toBeEnabled();

    fireEvent.click(screen.getByTestId("restore-default-provider-source"));
    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(1);
    expect(latestSources(onSourcesChangeSpy)).toEqual([
      {
        id: "official",
        name: "Project-maintained source",
        url: DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        providerProxyUrl: null,
        autoUpdate: true,
        enabled: true
      }
    ]);
    expect(screen.queryByTestId("provider-source-empty")).not.toBeInTheDocument();
    expect(screen.getByTestId("registry-source-item-official")).toBeInTheDocument();
  });

  test("restores_removed_source_with_same_id_in_its_original_position", () => {
    const { onSourcesChangeSpy } = renderManager({
      initialSources: [officialSource, teamSource, thirdSource]
    });

    fireEvent.click(screen.getByTestId("registry-source-remove-team"));
    fireEvent.click(screen.getByTestId("remove-source-acknowledge-team"));
    fireEvent.click(screen.getByTestId("confirm-remove-source-team"));
    expect(latestSources(onSourcesChangeSpy).map((source) => source.id)).toEqual([
      "official",
      "third"
    ]);
    expect(screen.getByTestId("removed-source-item-team")).toBeInTheDocument();
    expect(screen.queryByTestId("registry-source-item-team")).not.toBeInTheDocument();

    fireEvent.click(screen.getByTestId("restore-removed-source-team"));
    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(2);
    const restored = latestSources(onSourcesChangeSpy);
    expect(restored.map((source) => source.id)).toEqual([
      "official",
      "team",
      "third"
    ]);
    expect(restored[1]).toEqual(teamSource);
    expect(screen.queryByTestId("removed-sources-banner")).not.toBeInTheDocument();
    expect(screen.getByTestId("registry-source-item-team")).toBeInTheDocument();
    expect(
      screen.getByTestId("provider-source-name-team")
    ).toHaveValue("Team registry");
    expect(
      screen.getByTestId("provider-source-proxy-team")
    ).toHaveValue("http://proxy.example.com:8080");
  });

  test("blocks_restore_on_name_or_url_conflict", () => {
    const { onSourcesChangeSpy } = renderManager({
      initialSources: [officialSource, teamSource]
    });

    fireEvent.click(screen.getByTestId("registry-source-remove-team"));
    fireEvent.click(screen.getByTestId("remove-source-acknowledge-team"));
    fireEvent.click(screen.getByTestId("confirm-remove-source-team"));
    expect(latestSources(onSourcesChangeSpy).map((source) => source.id)).toEqual([
      "official"
    ]);

    fireEvent.click(screen.getByTestId("add-provider-source"));
    expect(latestSources(onSourcesChangeSpy).map((source) => source.id)).toEqual([
      "official",
      "source-1"
    ]);

    fireEvent.change(screen.getByTestId("provider-source-name-source-1"), {
      target: { value: "Team registry" }
    });
    const callsBeforeNameRestore = onSourcesChangeSpy.mock.calls.length;
    fireEvent.click(screen.getByTestId("restore-removed-source-team"));
    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(callsBeforeNameRestore);
    expect(screen.getByTestId("restore-source-error-team")).toHaveTextContent(
      "Cannot restore: a source named “Team registry” already exists."
    );
    expect(screen.getByTestId("removed-source-item-team")).toBeInTheDocument();
    expect(screen.queryByTestId("registry-source-item-team")).not.toBeInTheDocument();

    fireEvent.change(screen.getByTestId("provider-source-name-source-1"), {
      target: { value: "Team registry copy" }
    });
    fireEvent.change(screen.getByTestId("provider-source-url-source-1"), {
      target: { value: teamSource.url }
    });
    const callsBeforeUrlRestore = onSourcesChangeSpy.mock.calls.length;
    fireEvent.click(screen.getByTestId("restore-removed-source-team"));
    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(callsBeforeUrlRestore);
    expect(screen.getByTestId("restore-source-error-team")).toHaveTextContent(
      "Cannot restore: another source already uses https://example.com/team/registry.json"
    );
    expect(screen.queryByTestId("registry-source-item-team")).not.toBeInTheDocument();

    fireEvent.change(screen.getByTestId("provider-source-url-source-1"), {
      target: { value: "https://example.com/copy/registry.json" }
    });
    fireEvent.click(screen.getByTestId("restore-removed-source-team"));
    expect(onSourcesChangeSpy).toHaveBeenCalledTimes(callsBeforeUrlRestore + 2);
    expect(latestSources(onSourcesChangeSpy).map((source) => source.id)).toEqual([
      "official",
      "team",
      "source-1"
    ]);
    expect(screen.queryByTestId("removed-sources-banner")).not.toBeInTheDocument();
    expect(screen.getByTestId("registry-source-item-team")).toBeInTheDocument();
    expect(
      screen.queryByTestId("provider-source-name-error-source-1")
    ).not.toBeInTheDocument();
    expect(screen.getByTestId("provider-source-name-source-1")).toHaveValue(
      "Team registry copy"
    );
  });

  test("busy_disables_source_editing_testing_and_removal", () => {
    const onTestSource = vi.fn(
      async (): Promise<RegistrySourceTestResult> => ({ ok: true })
    );
    const { rerenderManager, onSourcesChangeSpy: spy } = renderManager({
      busy: true,
      installedProviders: [teamAccount],
      onTestSource
    });
    expect(screen.getByTestId("add-provider-source")).toBeDisabled();
    for (const testId of [
      "provider-source-name-official",
      "provider-source-name-team",
      "remote-provider-url-input",
      "provider-source-url-team",
      "remote-provider-proxy-url-input",
      "provider-source-proxy-team",
      "registry-source-enabled-official",
      "registry-source-test-official",
      "registry-source-test-team",
      "registry-source-remove-official",
      "registry-source-remove-team"
    ]) {
      expect(screen.getByTestId(testId)).toBeDisabled();
    }

    fireEvent.click(screen.getByTestId("registry-source-remove-team"));
    expect(screen.queryByTestId("remove-source-dialog")).not.toBeInTheDocument();
    fireEvent.click(screen.getByTestId("registry-source-test-team"));
    expect(onTestSource).not.toHaveBeenCalled();
    expect(spy).not.toHaveBeenCalled();

    rerenderManager({ busy: false });
    expect(screen.getByTestId("add-provider-source")).toBeEnabled();
    expect(screen.getByTestId("provider-source-name-team")).toBeEnabled();
    expect(screen.getByTestId("registry-source-test-team")).toBeEnabled();
    fireEvent.click(screen.getByTestId("registry-source-enabled-team"));
    expect(spy).toHaveBeenCalledTimes(1);
    expect(latestSources(spy)[1].enabled).toBe(false);
  });

  test("renders_chinese_copy_and_flows", async () => {
    const zhSources: RemoteProviderRegistrySource[] = [
      { ...officialSource, name: "项目维护来源" },
      { ...teamSource, name: "团队来源" }
    ];
    const zhAccounts = [
      makeAccount("kimi-1", "Kimi 账号一", "kimi-coding", zhSources[0]),
      makeAccount("kimi-2", "Kimi 账号二", "kimi-coding", zhSources[0]),
      makeAccount("team-1", "团队账号", "team-tool", zhSources[1])
    ];
    const zhManifests: ManifestHints = {
      "kimi-1": { displayName: "Kimi 编程" },
      "kimi-2": { displayName: "Kimi 编程" },
      "team-1": { displayName: "团队工具" }
    };
    const onOpenGuide = vi.fn();
    const onBackToAddProvider = vi.fn();
    const onTestSource = vi.fn(
      async (source: RemoteProviderRegistrySource): Promise<RegistrySourceTestResult> =>
        source.id === "official"
          ? { ok: true, entryCount: 2 }
          : { ok: false, message: "网络不可用" }
    );
    const { onSourcesChangeSpy } = renderManager({
      language: "zh-CN",
      initialSources: zhSources,
      installedProviders: zhAccounts,
      installedManifests: zhManifests,
      onTestSource,
      onOpenGuide,
      onBackToAddProvider
    });

    expect(
      screen.getByRole("heading", { name: "提供方来源" })
    ).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "来源设置" })
    ).toBeInTheDocument();
    expect(screen.getByTestId("add-provider-source")).toHaveTextContent("添加来源");
    expect(screen.getByTestId("back-to-add-provider")).toHaveTextContent(
      "返回添加提供方"
    );
    expect(screen.getByTestId("open-remote-provider-guide")).toHaveTextContent(
      "打开指南"
    );
    expect(screen.getByTestId("provider-source-name-official")).toHaveValue(
      "项目维护来源"
    );
    expect(screen.getByTestId("registry-source-enabled-official")).toBeChecked();
    expect(
      screen.queryByText("有更新时自动更新")
    ).not.toBeInTheDocument();
    expect(screen.getByTestId("registry-source-test-official")).toHaveTextContent(
      "测试连接"
    );
    expect(screen.getByTestId("registry-source-remove-official")).toHaveTextContent(
      "移除来源"
    );
    expect(
      screen.getByTestId("registry-source-provider-count-official")
    ).toHaveTextContent("1 个提供方");
    expect(
      screen.getByTestId("registry-source-account-count-official")
    ).toHaveTextContent("2 个账号");
    expect(
      screen.getByTestId("registry-source-provider-count-team")
    ).toHaveTextContent("1 个提供方");
    expect(
      screen.getByTestId("registry-source-account-count-team")
    ).toHaveTextContent("1 个账号");

    fireEvent.click(screen.getByTestId("registry-source-test-team"));
    const failed = await screen.findByTestId(
      "registry-source-test-result-team"
    );
    expect(failed).toHaveTextContent("连接失败：网络不可用");
    expect(failed).toHaveAttribute("role", "alert");

    fireEvent.click(screen.getByTestId("registry-source-test-official"));
    const succeeded = await screen.findByTestId(
      "registry-source-test-result-official"
    );
    expect(succeeded).toHaveTextContent("连接成功：发现 2 个提供方。");
    expect(succeeded).toHaveAttribute("role", "status");

    fireEvent.click(screen.getByTestId("registry-source-remove-official"));
    const dialog = screen.getByTestId("remove-source-dialog");
    expect(
      within(dialog).getByRole("heading", { name: "移除来源“项目维护来源”？" })
    ).toBeInTheDocument();
    expect(dialog).toHaveTextContent("此来源关联了 1 个提供方、2 个账号。");
    expect(dialog).toHaveTextContent("不会删除、停用或移动任何账号");
    expect(
      screen.getByTestId("remove-source-acknowledge-official")
    ).toBeEnabled();
    expect(dialog).toHaveTextContent(
      "我了解已安装账号不会被自动删除或迁移。"
    );
    expect(screen.getByTestId("confirm-remove-source-official")).toBeDisabled();
    fireEvent.click(screen.getByTestId("remove-source-acknowledge-official"));
    fireEvent.click(screen.getByTestId("confirm-remove-source-official"));
    expect(latestSources(onSourcesChangeSpy).map((source) => source.id)).toEqual([
      "team"
    ]);
    expect(screen.getByTestId("removed-sources-banner")).toHaveTextContent(
      "已移除的来源"
    );
    expect(screen.getByTestId("restore-removed-source-official")).toHaveTextContent(
      "恢复"
    );

    fireEvent.click(screen.getByTestId("restore-removed-source-official"));
    expect(latestSources(onSourcesChangeSpy).map((source) => source.id)).toEqual([
      "official",
      "team"
    ]);
    expect(screen.queryByTestId("removed-sources-banner")).not.toBeInTheDocument();

    fireEvent.click(screen.getByTestId("back-to-add-provider"));
    fireEvent.click(screen.getByTestId("open-remote-provider-guide"));
    expect(onBackToAddProvider).toHaveBeenCalledTimes(1);
    expect(onOpenGuide).toHaveBeenCalledTimes(1);
  });

  test("renders_chinese_empty_state_and_restore_default_source", () => {
    const { onSourcesChangeSpy } = renderManager({
      language: "zh-CN",
      initialSources: []
    });

    expect(screen.getByTestId("provider-source-empty")).toHaveTextContent(
      "尚未配置来源"
    );
    expect(screen.getByTestId("restore-default-provider-source")).toHaveTextContent(
      "恢复默认来源"
    );
    fireEvent.click(screen.getByTestId("restore-default-provider-source"));
    expect(latestSources(onSourcesChangeSpy)).toEqual([
      {
        id: "official",
        name: "项目维护来源",
        url: DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        providerProxyUrl: null,
        autoUpdate: true,
        enabled: true
      }
    ]);
    expect(screen.getByTestId("registry-source-item-official")).toBeInTheDocument();
  });
});
