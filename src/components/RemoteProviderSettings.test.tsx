import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, test, vi } from "vitest";
import type { ComponentProps, ReactElement } from "react";
import { RemoteProviderSettings } from "./RemoteProviderSettings";
import { DEFAULT_REMOTE_PROVIDER_REGISTRY_URL } from "../lib/defaults";
import { I18nProvider } from "../i18n";
import type {
  RemoteProviderCatalogEntry,
  RemoteProviderCatalogResult,
  RemoteProviderConfig,
  RegistryMigrationResult,
  RemoteProviderRegistrySettings
} from "../types";

const registrySettings: RemoteProviderRegistrySettings = {
  registryUrl: null,
  providerProxyUrl: null,
  autoUpdate: true
};

const catalog: RemoteProviderCatalogEntry[] = [
  {
    id: "kimi-coding",
    displayName: "Kimi Coding",
    version: "1.0.0",
    description: "Kimi usage",
    providerUrl: "https://example.com/kimi/provider.json",
    checksum: "sha256:manifest",
    installed: false,
    error: null
  }
];

function catalogResult(
  entries: RemoteProviderCatalogEntry[] = catalog,
  overrides: Partial<RemoteProviderCatalogResult> = {}
): RemoteProviderCatalogResult {
  return {
    entries,
    fromCache: false,
    cachedAt: null,
    refreshError: null,
    ...overrides
  };
}

const installedProvider: RemoteProviderConfig = {
  id: "kimi-coding",
  name: "Kimi Coding",
  enabled: true,
  kind: "remote",
  version: "1.0.0",
  manifestUrl: "https://example.com/kimi/provider.json",
  sourceUrl: "https://example.com/kimi/provider.cjs",
  runtime: "node",
  autoUpdate: true,
  updateIntervalSeconds: 3600,
  timeoutSeconds: 30
};

const migratedSource: RegistryMigrationResult = {
  migrated: ["kimi-coding"],
  skipped: [],
  failed: []
};

function renderWithEnglish(ui: ReactElement) {
  return render(ui, {
    wrapper: ({ children }) => (
      <I18nProvider language="en">{children}</I18nProvider>
    )
  });
}

function renderRemoteProviderSettings(
  props: Partial<ComponentProps<typeof RemoteProviderSettings>> = {}
) {
  const mergedProps: ComponentProps<typeof RemoteProviderSettings> = {
    view: "add",
    registrySettings,
    installedProviders: [],
    updateInfo: {},
    onRegistrySettingsChange: vi.fn(),
    onPreviewRegistry: vi.fn(async () => catalogResult()),
    onInstallManifest: vi.fn(async () => installedProvider),
    onConfigureProvider: vi.fn(),
    onRemoveProvider: vi.fn(),
    onApplyUpdate: vi.fn(),
    onToggleProviderEnabled: vi.fn(),
    onCheckUpdates: vi.fn(),
    checkingUpdates: false,
    onMigrateSource: vi.fn(async () => migratedSource),
    onOpenGuide: vi.fn(async () => undefined),
    onBackToSettings: vi.fn(),
    onBackToAddProvider: vi.fn(),
    onManageSources: vi.fn(),
    ...props
  };

  return {
    ...renderWithEnglish(<RemoteProviderSettings {...mergedProps} />),
    props: mergedProps
  };
}

describe("RemoteProviderSettings", () => {
  test("add_page_loads_catalog_and_opens_guide", async () => {
    const onOpenGuide = vi.fn(async () => undefined);
    const { props } = renderRemoteProviderSettings({ onOpenGuide });

    expect(screen.getByTestId("add-provider-page")).toBeInTheDocument();
    expect(
      screen.getByText("Security notice: only install and use Providers you trust.")
    ).toBeInTheDocument();
    expect(
      screen.getByText(/Provider scripts can read the AI credentials/)
    ).toBeInTheDocument();
    await screen.findByText("Kimi Coding");
    expect(props.onPreviewRegistry).toHaveBeenCalledWith(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
      false
    );

    fireEvent.click(screen.getByTestId("open-remote-provider-guide"));
    expect(onOpenGuide).toHaveBeenCalledTimes(1);
  });

  test("catalog_install_button_installs_manifest", async () => {
    const onInstallManifest = vi.fn(async () => installedProvider);
    renderRemoteProviderSettings({ onInstallManifest });

    await screen.findByText("Kimi Coding");
    fireEvent.click(screen.getByRole("button", { name: "Install" }));

    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenCalledWith(
        "https://example.com/kimi/provider.json",
        "sha256:manifest",
        null,
        true,
        DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        null
      )
    );
    expect(await screen.findByText("Provider installed")).toBeInTheDocument();
  });

  test("catalog_add_account_count_tracks_current_instances", async () => {
    const secondAccount = {
      ...installedProvider,
      id: "kimi-coding-2",
      name: "Kimi Coding 2"
    };
    const { props, rerender } = renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      onInstallManifest: vi.fn(async () => secondAccount),
      onPreviewRegistry: vi.fn(async () =>
        catalogResult([
          {
            ...catalog[0],
            installed: true,
            installedCount: 1
          }
        ])
      )
    });

    const catalogRow = within((await screen.findByText("Kimi usage")).closest("li")!);
    expect(catalogRow.getByText("1 account")).toBeInTheDocument();
    fireEvent.click(catalogRow.getByRole("button", { name: "Add account" }));

    await waitFor(() =>
      expect(props.onInstallManifest).toHaveBeenCalledWith(
        "https://example.com/kimi/provider.json",
        "sha256:manifest",
        null,
        true,
        DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        null
      )
    );
    expect(await screen.findByText("Account added")).toBeInTheDocument();
    rerender(<RemoteProviderSettings {...props} installedProviders={[installedProvider, secondAccount]} />);
    expect(catalogRow.getByText("2 accounts")).toBeInTheDocument();

    rerender(<RemoteProviderSettings {...props} installedProviders={[]} />);
    expect(catalogRow.getByRole("button", { name: "Install" })).toBeInTheDocument();
    expect(props.onPreviewRegistry).toHaveBeenCalledTimes(1);
  });

  test("custom_manifest_install_calls_handler", async () => {
    const onInstallManifest = vi.fn(async () => installedProvider);
    renderRemoteProviderSettings({ onInstallManifest });

    fireEvent.change(screen.getByTestId("remote-provider-manifest-url-input"), {
      target: { value: "D:\\Providers\\provider.json" }
    });
    fireEvent.change(screen.getByTestId("remote-provider-manifest-checksum-input"), {
      target: { value: "sha256:abc" }
    });
    fireEvent.click(screen.getByTestId("install-remote-provider-manifest"));

    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenCalledWith(
        "D:\\Providers\\provider.json",
        "sha256:abc",
        null,
        true,
        null,
        null
      )
    );
  });

  test("source_page_edits_registry_settings", () => {
    const onRegistrySettingsChange = vi.fn();
    renderRemoteProviderSettings({
      view: "sources",
      registrySettings: {
        registryUrl: null,
        providerProxyUrl: null,
        autoUpdate: true
      },
      onRegistrySettingsChange
    });

    expect(screen.getByTestId("provider-source-page")).toBeInTheDocument();
    expect(screen.getByTestId("remote-provider-url-input")).toHaveValue(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL
    );

    fireEvent.change(screen.getByTestId("remote-provider-url-input"), {
      target: { value: "https://example.com/registry.json" }
    });
    expect(onRegistrySettingsChange).toHaveBeenLastCalledWith({
      registryUrl: "https://example.com/registry.json",
      providerProxyUrl: null,
      autoUpdate: true,
      sources: [
        {
          id: "official",
          name: "Project-maintained source",
          url: "https://example.com/registry.json",
          providerProxyUrl: null,
          autoUpdate: true,
          enabled: true
        }
      ]
    });
  });

  test("source_page_adds_multiple_registry_sources", () => {
    const onRegistrySettingsChange = vi.fn();
    renderRemoteProviderSettings({
      view: "sources",
      onRegistrySettingsChange
    });

    fireEvent.click(screen.getByTestId("add-provider-source"));

    const nextSettings = onRegistrySettingsChange.mock.calls.at(-1)?.[0];
    expect(nextSettings.sources).toHaveLength(2);
    expect(nextSettings.sources[0].url).toBe(DEFAULT_REMOTE_PROVIDER_REGISTRY_URL);
    expect(nextSettings.sources[1]).toMatchObject({
      name: "Custom source 2",
      url: "",
      enabled: true
    });
  });

  test("source_page_migrates_installed_providers_only_after_confirmation", async () => {
    const onMigrateSource = vi.fn(async () => migratedSource);
    renderRemoteProviderSettings({
      view: "sources",
      onMigrateSource,
    });

    fireEvent.click(screen.getByTestId("migrate-provider-source-official"));
    expect(onMigrateSource).not.toHaveBeenCalled();
    fireEvent.click(await screen.findByTestId("confirm-migrate-source"));

    await waitFor(() =>
      expect(onMigrateSource).toHaveBeenCalledWith(
        DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        null
      )
    );
    expect(await screen.findByText("Migration complete: 1 migrated, 0 skipped, 0 failed.")).toBeInTheDocument();
  });

  test("add_page_loads_all_enabled_sources", async () => {
    const onPreviewRegistry = vi.fn(async (url: string) =>
      catalogResult([
        {
          ...catalog[0],
          id: url.includes("team") ? "team-provider" : "project-provider",
          displayName: url.includes("team") ? "Team Provider" : "Project Provider",
          providerUrl: `${url}/provider.json`
        }
      ])
    );

    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: null,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [
          {
            id: "official",
            name: "Project-maintained",
            url: "https://example.com/project/registry.json",
            providerProxyUrl: null,
            autoUpdate: true,
            enabled: true
          },
          {
            id: "team",
            name: "Team",
            url: "https://example.com/team/registry.json",
            providerProxyUrl: "http://proxy:8080",
            autoUpdate: false,
            enabled: true
          }
        ]
      },
      onPreviewRegistry
    });

    await screen.findByText("Project Provider");
    await screen.findByText("Team Provider");
    expect(onPreviewRegistry).toHaveBeenCalledWith(
      "https://example.com/project/registry.json",
      null,
      false
    );
    expect(onPreviewRegistry).toHaveBeenCalledWith(
      "https://example.com/team/registry.json",
      "http://proxy:8080",
      false
    );
  });

  test("cached catalog supports forced refresh and keeps working after refresh failure", async () => {
    const cachedAt = "2026-11-03T08:00:00Z";
    const onPreviewRegistry = vi
      .fn()
      .mockResolvedValueOnce(
        catalogResult(catalog, { fromCache: true, cachedAt })
      )
      .mockResolvedValueOnce(
        catalogResult(catalog, {
          fromCache: true,
          cachedAt,
          refreshError: "Network offline"
        })
      );
    const { props } = renderRemoteProviderSettings({ onPreviewRegistry });

    expect(
      await screen.findByText(/Project-maintained source: using local cache from/)
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Refresh List" }));

    expect(
      await screen.findByText(/refresh failed; showing the previous cached list/)
    ).toBeInTheDocument();
    expect(onPreviewRegistry).toHaveBeenNthCalledWith(
      1,
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
      false
    );
    expect(onPreviewRegistry).toHaveBeenNthCalledWith(
      2,
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
      true
    );
    expect(screen.getByRole("button", { name: "Install" })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(props.onInstallManifest).toHaveBeenCalledWith(
        "https://example.com/kimi/provider.json",
        "sha256:manifest",
        null,
        true,
        DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        cachedAt
      )
    );
  });

  test("late catalog failure does not overwrite a newer successful load", async () => {
    let rejectInitialLoad: (reason?: unknown) => void = () => undefined;
    let resolveLatestLoad: (result: RemoteProviderCatalogResult) => void = () => undefined;
    const onPreviewRegistry = vi.fn(
      (_url: string, proxyUrl: string | null) =>
        new Promise<RemoteProviderCatalogResult>((resolve, reject) => {
          if (proxyUrl) {
            resolveLatestLoad = resolve;
          } else {
            rejectInitialLoad = reject;
          }
        })
    );
    const initialSettings: RemoteProviderRegistrySettings = {
      registryUrl: "https://example.com/registry.json",
      providerProxyUrl: null,
      autoUpdate: true
    };
    const { rerender } = renderRemoteProviderSettings({
      registrySettings: initialSettings,
      onPreviewRegistry
    });

    await waitFor(() => expect(onPreviewRegistry).toHaveBeenCalledTimes(1));
    rerender(
      <I18nProvider language="en">
        <RemoteProviderSettings
          view="add"
          registrySettings={{
            ...initialSettings,
            providerProxyUrl: "socks5h://127.0.0.1:10818"
          }}
          installedProviders={[]}
          updateInfo={{}}
          onRegistrySettingsChange={vi.fn()}
          onPreviewRegistry={onPreviewRegistry}
          onInstallManifest={vi.fn(async () => installedProvider)}
          onConfigureProvider={vi.fn()}
          onRemoveProvider={vi.fn()}
          onApplyUpdate={vi.fn()}
          onToggleProviderEnabled={vi.fn()}
          onCheckUpdates={vi.fn()}
          checkingUpdates={false}
          onMigrateSource={vi.fn(async () => migratedSource)}
          onOpenGuide={vi.fn(async () => undefined)}
          onBackToSettings={vi.fn()}
          onBackToAddProvider={vi.fn()}
          onManageSources={vi.fn()}
        />
      </I18nProvider>
    );
    await waitFor(() => expect(onPreviewRegistry).toHaveBeenCalledTimes(2));

    resolveLatestLoad(catalogResult([{ ...catalog[0], displayName: "Fresh Catalog" }]));
    expect(await screen.findByText("Fresh Catalog")).toBeInTheDocument();

    rejectInitialLoad(new Error("Network error: stale request"));
    await waitFor(() => expect(screen.getByText("Fresh Catalog")).toBeInTheDocument());
    expect(screen.queryByText(/stale request/)).not.toBeInTheDocument();
  });

  test("add_page_lists_installed_providers_with_source_and_setup_badges", async () => {
    const customProvider: RemoteProviderConfig = {
      ...installedProvider,
      id: "local-custom",
      name: "Local Custom",
      version: "0.9.0",
      manifestUrl: "D:\\Providers\\provider.json",
      sourceUrl: "D:\\Providers\\provider.cjs"
    };
    renderRemoteProviderSettings({
      installedProviders: [installedProvider, customProvider]
    });

    const catalogRow = await screen.findByTestId("installed-provider-kimi-coding");
    await waitFor(() =>
      expect(within(catalogRow).getByText("Available in catalog")).toBeInTheDocument()
    );
    expect(within(catalogRow).getByText("Kimi Coding")).toBeInTheDocument();
    expect(within(catalogRow).getByText("kimi-coding")).toBeInTheDocument();
    expect(within(catalogRow).getByText("1.0.0")).toBeInTheDocument();
    expect(within(catalogRow).getByText("Ready")).toBeInTheDocument();

    const customRow = screen.getByTestId("installed-provider-local-custom");
    expect(within(customRow).getByText("Local Custom")).toBeInTheDocument();
    expect(within(customRow).getByText("local-custom")).toBeInTheDocument();
    expect(within(customRow).getByText("0.9.0")).toBeInTheDocument();
    expect(within(customRow).getByText("Local manifest")).toBeInTheDocument();
    expect(within(customRow).getByText("Ready")).toBeInTheDocument();
  });

  test("installed_provider_configure_and_enabled_toggle_work_without_a_catalog", async () => {
    const onConfigureProvider = vi.fn();
    const onToggleProviderEnabled = vi.fn();
    renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      onPreviewRegistry: vi.fn(async () => { throw new Error("Offline registry"); }),
      onConfigureProvider,
      onToggleProviderEnabled
    });
    await screen.findByText(/Offline registry/);

    fireEvent.click(screen.getByTestId("installed-provider-setup-kimi-coding"));
    expect(onConfigureProvider).toHaveBeenCalledWith("kimi-coding");

    const toggle = screen.getByTestId("installed-provider-enabled-kimi-coding");
    expect(toggle).toBeChecked();
    fireEvent.click(toggle);
    expect(onToggleProviderEnabled).toHaveBeenCalledWith("kimi-coding", false);
  });

  test("installed_provider_configure_label_follows_setup_state", async () => {
    renderRemoteProviderSettings({
      installedProviders: [
        { ...installedProvider, id: "pending-provider", setupState: "pending" },
        { ...installedProvider, id: "unverified-provider", setupState: "unverified" },
        { ...installedProvider, id: "ready-provider", setupState: "ready" }
      ],
      onPreviewRegistry: vi.fn(async () => catalogResult([]))
    });
    await screen.findByText("No providers found in this source");

    const pendingRow = await screen.findByTestId("installed-provider-pending-provider");
    expect(within(pendingRow).getByTestId("installed-provider-setup-pending-provider")).toHaveTextContent(
      "Complete setup"
    );
    const unverifiedRow = screen.getByTestId("installed-provider-unverified-provider");
    expect(
      within(unverifiedRow).getByTestId("installed-provider-setup-unverified-provider")
    ).toHaveTextContent("Test configuration");
    const readyRow = screen.getByTestId("installed-provider-ready-provider");
    expect(
      within(readyRow).getByTestId("installed-provider-setup-ready-provider")
    ).toHaveTextContent("Configure");
  });

  test("installed_provider_add_account_reuses_matching_catalog_entry", async () => {
    const cachedAt = "2026-12-09T00:00:00Z";
    const onInstallManifest = vi.fn(async () => ({
      ...installedProvider,
      id: "kimi-coding-2"
    }));
    renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      onInstallManifest,
      onPreviewRegistry: vi.fn(async () => catalogResult(catalog, { fromCache: true, cachedAt }))
    });

    const row = await screen.findByTestId("installed-provider-kimi-coding");
    await waitFor(() =>
      expect(within(row).getByText("Available in catalog")).toBeInTheDocument()
    );
    fireEvent.click(screen.getByTestId("installed-provider-add-account-kimi-coding"));

    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenCalledWith(
        "https://example.com/kimi/provider.json",
        "sha256:manifest",
        null,
        true,
        DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        cachedAt
      )
    );
  });

  test("installed_provider_add_account_uses_its_local_manifest_when_catalog_ids_match", async () => {
    const customProvider: RemoteProviderConfig = {
      ...installedProvider,
      name: "Local Custom",
      manifestUrl: "D:\\Providers\\provider.json",
      sourceUrl: "D:\\Providers\\provider.cjs"
    };
    const onInstallManifest = vi.fn(async () => ({
      ...customProvider,
      id: "kimi-coding-2"
    }));
    renderRemoteProviderSettings({
      installedProviders: [customProvider],
      onInstallManifest
    });

    await screen.findByText("Kimi Coding");
    const installedRow = within(screen.getByTestId("installed-provider-kimi-coding"));
    expect(installedRow.getByText("Local manifest")).toBeInTheDocument();
    fireEvent.click(installedRow.getByRole("button", { name: "Add account" }));

    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenCalledWith(
        "D:\\Providers\\provider.json",
        null,
        null,
        true,
        null,
        null
      )
    );
  });

  test("installed_provider_remove_apply_update_and_check_updates", async () => {
    const onRemoveProvider = vi.fn();
    const onApplyUpdate = vi.fn();
    const onCheckUpdates = vi.fn();
    renderRemoteProviderSettings({
      installedProviders: [
        installedProvider,
        { ...installedProvider, id: "other-provider", name: "Other Provider" }
      ],
      updateInfo: {
        "kimi-coding": {
          id: "kimi-coding",
          available: true,
          newChecksum: "sha256:new"
        }
      },
      onPreviewRegistry: vi.fn(async () => catalogResult([])),
      onRemoveProvider,
      onApplyUpdate,
      onCheckUpdates
    });
    await screen.findByText("No providers found in this source");

    expect(
      screen.queryByTestId("installed-provider-apply-update-other-provider")
    ).not.toBeInTheDocument();
    fireEvent.click(screen.getByTestId("installed-provider-apply-update-kimi-coding"));
    expect(onApplyUpdate).toHaveBeenCalledWith("kimi-coding");

    fireEvent.click(screen.getByTestId("installed-provider-remove-kimi-coding"));
    expect(onRemoveProvider).toHaveBeenCalledWith("kimi-coding");

    fireEvent.click(screen.getByTestId("installed-providers-check-updates"));
    expect(onCheckUpdates).toHaveBeenCalledTimes(1);
  });

  test("empty_installed_providers_shows_empty_state_without_check_updates", async () => {
    renderRemoteProviderSettings({ installedProviders: [] });

    expect(screen.getByTestId("installed-providers-section")).toBeInTheDocument();
    expect(screen.getByText("Installed providers")).toBeInTheDocument();
    expect(screen.getByText("0 installed")).toBeInTheDocument();
    expect(screen.getByText("No remote providers installed")).toBeInTheDocument();
    expect(
      screen.queryByTestId("installed-providers-check-updates")
    ).not.toBeInTheDocument();
    await screen.findByText("Kimi Coding");
  });

  test("sources_view_does_not_render_installed_providers_section", () => {
    renderRemoteProviderSettings({
      view: "sources",
      installedProviders: [installedProvider]
    });

    expect(screen.getByTestId("provider-source-page")).toBeInTheDocument();
    expect(
      screen.queryByTestId("installed-providers-section")
    ).not.toBeInTheDocument();
  });
});
