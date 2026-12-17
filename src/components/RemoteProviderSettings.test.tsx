import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, test, vi } from "vitest";
import type { ComponentProps, ReactElement } from "react";
import { RemoteProviderSettings } from "./RemoteProviderSettings";
import { DEFAULT_REMOTE_PROVIDER_REGISTRY_URL } from "../lib/defaults";
import { I18nProvider } from "../i18n";
import type {
  RemoteProviderCatalogEntry,
  RemoteProviderCatalogResult,
  RemoteProviderConfig,
  RemoteProviderManifest,
  RemoteProviderRegistrySettings,
  RemoteProviderRegistrySource,
  RegistryMigrationResult
} from "../types";

function source(
  overrides: Partial<RemoteProviderRegistrySource> = {}
): RemoteProviderRegistrySource {
  return {
    id: "official",
    name: "Project-maintained source",
    url: DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
    providerProxyUrl: null,
    autoUpdate: true,
    enabled: true,
    ...overrides
  };
}

const defaultSource = source();
const registrySettings: RemoteProviderRegistrySettings = {
  registryUrl: defaultSource.url,
  providerProxyUrl: null,
  autoUpdate: true,
  sources: [defaultSource]
};

const alphaSource = source({
  id: "alpha",
  name: "Alpha Source",
  url: "https://example.com/alpha/registry.json"
});
const betaSource = source({
  id: "beta",
  name: "Beta Source",
  url: "https://example.com/beta/registry.json",
  providerProxyUrl: "socks5://127.0.0.1:1080"
});

function catalogEntry(
  overrides: Partial<RemoteProviderCatalogEntry> = {}
): RemoteProviderCatalogEntry {
  return {
    id: "kimi-coding",
    displayName: "Kimi Coding",
    version: "1.0.0",
    description: "Kimi usage",
    providerUrl: "https://example.com/kimi/provider.json",
    checksum: "sha256:manifest",
    installed: false,
    error: null,
    ...overrides
  };
}

function catalogResult(
  entries: RemoteProviderCatalogEntry[] = [catalogEntry()],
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

const kimiManifest: RemoteProviderManifest = {
  schemaVersion: 2,
  id: "kimi-coding",
  displayName: "Kimi Coding",
  version: "1.0.0",
  runtime: "builtin-js",
  entry: "provider.js",
  output: "provider-snapshot-v1",
  permissions: ["network"]
};

function manifest(
  overrides: Partial<RemoteProviderManifest> = {}
): RemoteProviderManifest {
  return { ...kimiManifest, ...overrides };
}

const installedProvider: RemoteProviderConfig = {
  id: "kimi-coding",
  name: "Work",
  enabled: true,
  kind: "remote",
  version: "1.0.0",
  manifestUrl: "https://example.com/kimi/provider.json",
  sourceUrl: "https://example.com/kimi/provider.cjs",
  runtime: "node",
  autoUpdate: true,
  updateIntervalSeconds: 3600,
  timeoutSeconds: 30,
  installSource: {
    type: "registry",
    manifestId: "kimi-coding",
    registryId: "official",
    registryName: "Project-maintained source",
    registryUrl: DEFAULT_REMOTE_PROVIDER_REGISTRY_URL
  }
};

const kimiManifests: Record<string, RemoteProviderManifest | null> = {
  "kimi-coding": kimiManifest
};

const migratedResult: RegistryMigrationResult = {
  migrated: ["kimi-coding"],
  skipped: [],
  failed: []
};

function renderRemoteProviderSettings(
  props: Partial<ComponentProps<typeof RemoteProviderSettings>> = {},
  language: "en" | "zh-CN" = "en"
) {
  const merged: ComponentProps<typeof RemoteProviderSettings> = {
    view: "add",
    registrySettings,
    installedProviders: [],
    installedManifests: {},
    updateInfo: {},
    onRegistrySettingsChange: vi.fn(),
    onPreviewRegistry: vi.fn(async () => catalogResult()),
    onInstallManifest: vi.fn(async () => installedProvider),
    onApplyUpdates: vi.fn(),
    onCheckUpdates: vi.fn(),
    checkingUpdates: false,
    onMigrateSource: vi.fn(async () => migratedResult),
    onOpenGuide: vi.fn(async () => undefined),
    onBackToSettings: vi.fn(),
    onBackToAddProvider: vi.fn(),
    onManageSources: vi.fn(),
    ...props
  };

  const result = render(
    <I18nProvider language={language}>
      <RemoteProviderSettings {...merged} />
    </I18nProvider>
  );
  const ui = (language: "en" | "zh-CN", nextProps: ComponentProps<typeof RemoteProviderSettings>): ReactElement => (
    <I18nProvider language={language}>
      <RemoteProviderSettings {...nextProps} />
    </I18nProvider>
  );
  return { ...result, props: merged, ui };
}

type RenderedSettings = ReturnType<typeof renderRemoteProviderSettings>;

function rerenderRemoteProviderSettings(
  rendered: RenderedSettings,
  overrides: Partial<ComponentProps<typeof RemoteProviderSettings>>
) {
  const next = { ...rendered.props, ...overrides };
  rendered.rerender(rendered.ui("en", next));
  rendered.props = next;
  return next;
}

describe("RemoteProviderSettings", () => {
  test("add_page_loads_enabled_sources_and_opens_the_guide", async () => {
    const onOpenGuide = vi.fn(async () => undefined);
    const { props } = renderRemoteProviderSettings({ onOpenGuide });

    expect(screen.getByTestId("add-provider-page")).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Add Provider" })).toBeInTheDocument();
    expect(
      screen.getByText("Security notice: only install and use Providers you trust.")
    ).toBeInTheDocument();
    expect(await screen.findByText("Kimi Coding")).toBeInTheDocument();
    expect(props.onPreviewRegistry).toHaveBeenCalledWith(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
      false
    );
    expect(screen.getByRole("button", { name: "Refresh List" })).toBeEnabled();

    fireEvent.click(screen.getByTestId("open-remote-provider-guide"));
    expect(onOpenGuide).toHaveBeenCalledTimes(1);
  });

  test("empty_and_omitted_sources_never_load_a_default_registry", async () => {
    const first = renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: null,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: []
      }
    });
    expect(await screen.findByTestId("provider-catalog-no-sources")).toHaveTextContent(
      /No sources are configured/
    );
    expect(screen.queryByTestId("provider-catalog-search")).toBeNull();
    expect(screen.queryByTestId("provider-catalog-source-filter")).toBeNull();
    expect(screen.getByTestId("remote-provider-manifest-url-input")).toBeInTheDocument();
    expect(first.props.onPreviewRegistry).not.toHaveBeenCalled();
    first.unmount();

    const omittedPreview = vi.fn(async () => catalogResult());
    const second = renderRemoteProviderSettings({
      registrySettings: { registryUrl: null, providerProxyUrl: null, autoUpdate: true },
      onPreviewRegistry: omittedPreview
    });
    expect(await screen.findByTestId("provider-catalog-no-sources")).toBeInTheDocument();
    expect(omittedPreview).not.toHaveBeenCalled();
    second.unmount();

    const legacyPreview = vi.fn(async () =>
      catalogResult([catalogEntry({ id: "legacy-provider", displayName: "Legacy Provider" })])
    );
    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: "https://example.com/legacy/registry.json",
        providerProxyUrl: "http://proxy:8080",
        autoUpdate: false
      },
      onPreviewRegistry: legacyPreview
    });
    expect(await screen.findByText("Legacy Provider")).toBeInTheDocument();
    expect(legacyPreview).toHaveBeenCalledTimes(1);
    expect(legacyPreview).toHaveBeenCalledWith(
      "https://example.com/legacy/registry.json",
      "http://proxy:8080",
      false
    );
  });

  test("same_manifest_url_is_deduplicated_and_filtered_installs_use_that_source_snapshot", async () => {
    const sharedUrl = "https://example.com/shared/provider.json";
    const alphaProxy = "http://alpha-proxy:8080";
    const alpha = { ...alphaSource, providerProxyUrl: alphaProxy, autoUpdate: false };
    const alphaEntry = catalogEntry({
      id: "shared",
      displayName: "Shared Provider",
      providerUrl: sharedUrl,
      checksum: "sha256:alpha-shared",
      version: "2.0.0"
    });
    const betaEntry = catalogEntry({
      id: "shared",
      displayName: "Shared Provider",
      providerUrl: sharedUrl,
      checksum: "sha256:beta-shared",
      version: "1.9.0"
    });
    const alphaOnly = catalogEntry({
      id: "alpha-only",
      displayName: "Alpha Only",
      providerUrl: "https://example.com/alpha/only/provider.json",
      checksum: "sha256:alpha-only"
    });
    const betaOnly = catalogEntry({
      id: "beta-only",
      displayName: "Beta Only",
      providerUrl: "https://example.com/beta/only/provider.json",
      checksum: "sha256:beta-only"
    });
    const onPreviewRegistry = vi.fn(async (url: string) =>
      url === alpha.url
        ? catalogResult([alphaEntry, alphaOnly], {
            fromCache: true,
            cachedAt: "2026-12-01T00:00:00Z"
          })
        : catalogResult([betaEntry, betaOnly])
    );
    const onInstallManifest = vi.fn(async () => installedProvider);

    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: alpha.url,
        providerProxyUrl: null,
        autoUpdate: false,
        sources: [alpha, betaSource]
      },
      onPreviewRegistry,
      onInstallManifest
    });

    await screen.findByText("Shared Provider");
    expect(screen.getAllByText("Shared Provider")).toHaveLength(1);
    expect(screen.getByText("Alpha Only")).toBeInTheDocument();
    expect(screen.getByText("Beta Only")).toBeInTheDocument();

    const sharedRow = screen.getByTestId("provider-catalog-entry-alpha-shared");
    expect(within(sharedRow).getByText("Alpha Source")).toBeInTheDocument();
    expect(within(sharedRow).getByText("Beta Source")).toBeInTheDocument();
    expect(within(sharedRow).getByText("2.0.0")).toBeInTheDocument();

    fireEvent.click(within(sharedRow).getByTestId("install-provider-alpha-shared"));
    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenLastCalledWith(
        sharedUrl,
        "sha256:alpha-shared",
        alphaProxy,
        false,
        alpha.url,
        "2026-12-01T00:00:00Z"
      )
    );

    fireEvent.click(screen.getByTestId("show-shared-providers-beta"));
    expect(screen.getByTestId("provider-catalog-source-filter")).toHaveValue("beta");
    expect(screen.queryByText("Alpha Only")).toBeNull();
    expect(screen.getByText("Beta Only")).toBeInTheDocument();
    const betaShared = screen.getByTestId("provider-catalog-entry-beta-shared");
    expect(within(betaShared).getByText("1.9.0")).toBeInTheDocument();
    expect(within(betaShared).queryByText("2.0.0")).toBeNull();
    expect(within(betaShared).getByText("Shared Provider")).toBeInTheDocument();
    expect(within(betaShared).queryByText("Alpha Source")).toBeNull();

    fireEvent.click(within(betaShared).getByTestId("install-provider-beta-shared"));
    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenLastCalledWith(
        sharedUrl,
        "sha256:beta-shared",
        "socks5://127.0.0.1:1080",
        true,
        betaSource.url,
        null
      )
    );
  });

  test("same_provider_id_from_different_sources_stays_independent", async () => {
    const alphaEntry = catalogEntry({
      id: "shared-id",
      displayName: "Alpha Shared",
      providerUrl: "https://example.com/alpha/shared/provider.json",
      checksum: "sha256:alpha-id"
    });
    const betaEntry = catalogEntry({
      id: "shared-id",
      displayName: "Beta Shared",
      providerUrl: "https://example.com/beta/shared/provider.json",
      checksum: "sha256:beta-id"
    });
    const onPreviewRegistry = vi.fn(async (url: string) =>
      url === alphaSource.url
        ? catalogResult([alphaEntry])
        : catalogResult([betaEntry])
    );
    const onInstallManifest = vi.fn(async () => installedProvider);

    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: alphaSource.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [alphaSource, betaSource]
      },
      onPreviewRegistry,
      onInstallManifest
    });

    expect(await screen.findByText("Alpha Shared")).toBeInTheDocument();
    expect(screen.getByText("Beta Shared")).toBeInTheDocument();
    const alphaRow = screen.getByTestId("provider-catalog-entry-alpha-shared-id");
    const betaRow = screen.getByTestId("provider-catalog-entry-beta-shared-id");
    expect(within(alphaRow).getByTestId("install-provider-alpha-shared-id")).toBeEnabled();
    expect(within(betaRow).getByTestId("install-provider-beta-shared-id")).toBeEnabled();
    expect(
      screen.queryByText(/appears in multiple sources|同时出现在多个来源/)
    ).toBeNull();
    expect(
      within(screen.getByTestId("provider-source-group-alpha")).getByText("1 provider")
    ).toBeInTheDocument();
    expect(
      within(screen.getByTestId("provider-source-group-beta")).getByText("1 provider")
    ).toBeInTheDocument();

    fireEvent.click(within(alphaRow).getByTestId("install-provider-alpha-shared-id"));
    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenLastCalledWith(
        "https://example.com/alpha/shared/provider.json",
        "sha256:alpha-id",
        null,
        true,
        alphaSource.url,
        null
      )
    );
    fireEvent.click(within(betaRow).getByTestId("install-provider-beta-shared-id"));
    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenLastCalledWith(
        "https://example.com/beta/shared/provider.json",
        "sha256:beta-id",
        "socks5://127.0.0.1:1080",
        true,
        betaSource.url,
        null
      )
    );
  });

  test("catalog_install_uses_snapshot_metadata_and_counts_current_accounts", async () => {
    const secondAccount = {
      ...installedProvider,
      id: "kimi-coding-2",
      name: "Second"
    };
    const onInstallManifest = vi.fn(async () => secondAccount);
    const onPreviewRegistry = vi.fn(async () =>
      catalogResult([catalogEntry()], {
        fromCache: true,
        cachedAt: "2026-12-09T00:00:00Z"
      })
    );
    renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      onPreviewRegistry,
      onInstallManifest
    });

    const row = await screen.findByTestId("provider-catalog-entry-official-kimi-coding");
    expect(within(row).getByText("1 account")).toBeInTheDocument();
    expect(within(row).queryByText("Up to date")).toBeNull();
    fireEvent.click(within(row).getByTestId("install-provider-official-kimi-coding"));

    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenCalledWith(
        "https://example.com/kimi/provider.json",
        "sha256:manifest",
        null,
        true,
        DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        "2026-12-09T00:00:00Z"
      )
    );
    expect(await screen.findByText("Account added")).toBeInTheDocument();
  });

  test("installed_accounts_with_the_same_manifest_render_as_one_card_without_account_management", async () => {
    const second = { ...installedProvider, id: "kimi-personal", name: "Personal" };
    renderRemoteProviderSettings({
      installedProviders: [installedProvider, second],
      installedManifests: {
        "kimi-coding": kimiManifest,
        "kimi-personal": kimiManifest
      },
      onPreviewRegistry: vi.fn(async () => catalogResult([catalogEntry()]))
    });

    const card = await screen.findByTestId("installed-provider-kimi-coding");
    expect(screen.queryByTestId("installed-provider-kimi-personal")).toBeNull();
    expect(within(card).getByText("Kimi Coding", { selector: "strong" })).toBeInTheDocument();
    expect(within(card).getByText("kimi-coding")).toBeInTheDocument();
    expect(within(card).getByText("Project-maintained source")).toBeInTheDocument();
    expect(within(card).getByText("2 accounts")).toBeInTheDocument();
    expect(within(card).getByText("1.0.0")).toBeInTheDocument();
    expect(within(card).getByText("Ready")).toBeInTheDocument();
    expect(within(card).queryByText(/Work|Personal/)).toBeNull();
    expect(within(card).getAllByRole("button")).toHaveLength(1);
    expect(
      within(card).getByTestId("installed-provider-add-account-kimi-coding")
    ).toBeInTheDocument();
    expect(
      within(card).queryByTestId("installed-provider-apply-update-kimi-coding")
    ).toBeNull();
    expect(within(card).queryByTestId("installed-provider-migrate-kimi-coding")).toBeNull();
    expect(
      within(card).queryByTestId("installed-provider-restore-source-kimi-coding")
    ).toBeNull();
    for (const testId of [
      "installed-provider-enabled-kimi-coding",
      "installed-provider-setup-kimi-coding",
      "installed-provider-remove-kimi-coding",
      "installed-provider-enabled-kimi-personal",
      "installed-provider-setup-kimi-personal",
      "installed-provider-remove-kimi-personal"
    ]) {
      expect(screen.queryByTestId(testId)).toBeNull();
    }
  });

  test("update_button_confirms_with_count_and_isolates_failed_accounts", async () => {
    const second = { ...installedProvider, id: "kimi-personal", name: "Personal" };
    const manifests = {
      "kimi-coding": kimiManifest,
      "kimi-personal": kimiManifest
    };
    const onApplyUpdates = vi.fn();
    const partialUpdates = {
      "kimi-coding": {
        id: "kimi-coding",
        available: true,
        newChecksum: "sha256:new",
        newVersion: "1.1.0",
        checkedAt: "2026-12-10T00:00:00Z"
      },
      "kimi-personal": {
        id: "kimi-personal",
        available: false,
        newChecksum: null,
        error: "Network timeout"
      }
    };
    const rendered = renderRemoteProviderSettings({
      installedProviders: [installedProvider, second],
      installedManifests: manifests,
      updateInfo: partialUpdates,
      onApplyUpdates,
      onPreviewRegistry: vi.fn(async () => catalogResult([catalogEntry()]))
    });

    const card = await screen.findByTestId("installed-provider-kimi-coding");
    const error = await within(card).findByTestId(
      "installed-provider-update-error-kimi-personal"
    );
    expect(error).toHaveTextContent(
      "Account name · Personal: update check failed. Network timeout"
    );
    expect(
      within(card).queryByTestId("installed-provider-update-error-kimi-coding")
    ).toBeNull();
    expect(within(card).getByTestId("installed-provider-apply-update-kimi-coding")).toHaveTextContent(
      "Update provider"
    );
    expect(
      within(card).queryByTestId("installed-provider-apply-update-kimi-personal")
    ).toBeNull();
    expect(within(card).getByText(/Update available/)).toHaveTextContent(
      "Update available · 1.1.0"
    );

    fireEvent.click(within(card).getByTestId("installed-provider-apply-update-kimi-coding"));
    let dialog = screen.getByTestId("apply-updates-dialog");
    expect(
      within(dialog).getByRole("heading", { name: "Apply provider updates" })
    ).toBeInTheDocument();
    expect(
      within(dialog).getByText(
        "Apply updates for 1 account in this group? Account settings stay unchanged."
      )
    ).toBeInTheDocument();
    expect(within(dialog).getByText("Account name · Work")).toBeInTheDocument();
    expect(within(dialog).queryByText("Account name · Personal")).toBeNull();
    expect(within(dialog).getByTestId("confirm-apply-updates")).toHaveTextContent(
      "Apply 1 update"
    );
    expect(within(dialog).getByTestId("cancel-apply-updates")).toHaveTextContent("Cancel");
    expect(onApplyUpdates).not.toHaveBeenCalled();

    fireEvent.click(within(dialog).getByTestId("cancel-apply-updates"));
    expect(screen.queryByTestId("apply-updates-dialog")).toBeNull();
    expect(onApplyUpdates).not.toHaveBeenCalled();

    fireEvent.click(within(card).getByTestId("installed-provider-apply-update-kimi-coding"));
    dialog = screen.getByTestId("apply-updates-dialog");
    fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));
    expect(onApplyUpdates).toHaveBeenCalledTimes(1);
    expect(onApplyUpdates).toHaveBeenLastCalledWith(["kimi-coding"]);
    expect(screen.queryByTestId("apply-updates-dialog")).toBeNull();

    rerenderRemoteProviderSettings(rendered, {
      updateInfo: {
        "kimi-coding": partialUpdates["kimi-coding"],
        "kimi-personal": {
          id: "kimi-personal",
          available: true,
          newChecksum: "sha256:new-2",
          newVersion: "1.1.0",
          checkedAt: "2026-12-10T00:00:00Z"
        }
      }
    });
    await waitFor(() =>
      expect(
        screen.queryByTestId("installed-provider-update-error-kimi-personal")
      ).toBeNull()
    );
    expect(
      screen.getByTestId("installed-provider-apply-update-kimi-coding")
    ).toHaveTextContent("Update provider (2)");
    expect(
      screen.getByTestId("provider-catalog-entry-official-kimi-coding")
    ).toBeInTheDocument();

    fireEvent.click(screen.getByTestId("installed-provider-apply-update-kimi-coding"));
    dialog = screen.getByTestId("apply-updates-dialog");
    expect(
      within(dialog).getByText(
        "Apply updates for 2 accounts in this group? Account settings stay unchanged."
      )
    ).toBeInTheDocument();
    expect(within(dialog).getByText("Account name · Work")).toBeInTheDocument();
    expect(within(dialog).getByText("Account name · Personal")).toBeInTheDocument();
    expect(within(dialog).getByTestId("confirm-apply-updates")).toHaveTextContent(
      "Apply 2 updates"
    );
    fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));
    expect(onApplyUpdates).toHaveBeenCalledTimes(2);
    expect(onApplyUpdates).toHaveBeenLastCalledWith(["kimi-coding", "kimi-personal"]);

    fireEvent.click(screen.getByTestId("catalog-updates-official-kimi-coding"));
    dialog = screen.getByTestId("apply-updates-dialog");
    expect(within(dialog).getByText("Account name · Work")).toBeInTheDocument();
    expect(within(dialog).getByText("Account name · Personal")).toBeInTheDocument();
    fireEvent.click(within(dialog).getByTestId("cancel-apply-updates"));
    expect(screen.queryByTestId("apply-updates-dialog")).toBeNull();
  });

  test("update_check_errors_clear_and_catalog_marks_checked_groups_up_to_date", async () => {
    const rendered = renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      updateInfo: {
        "kimi-coding": {
          id: "kimi-coding",
          available: false,
          newChecksum: null,
          error: "Offline"
        }
      },
      onPreviewRegistry: vi.fn(async () => catalogResult([catalogEntry()]))
    });

    const card = await screen.findByTestId("installed-provider-kimi-coding");
    expect(await within(card).findByTestId("installed-provider-update-error-kimi-coding")).toHaveTextContent(
      "Account name · Work: update check failed. Offline"
    );
    const row = screen.getByTestId("provider-catalog-entry-official-kimi-coding");
    expect(within(row).getByText("1 account")).toBeInTheDocument();
    expect(within(row).queryByText("Up to date")).toBeNull();

    rerenderRemoteProviderSettings(rendered, {
      updateInfo: {
        "kimi-coding": {
          id: "kimi-coding",
          available: false,
          newChecksum: null,
          checkedAt: "2026-12-10T00:00:00Z"
        }
      }
    });
    await waitFor(() =>
      expect(
        screen.queryByTestId("installed-provider-update-error-kimi-coding")
      ).toBeNull()
    );
    expect(
      within(screen.getByTestId("provider-catalog-entry-official-kimi-coding")).getByText(
        "Up to date"
      )
    ).toBeInTheDocument();
    expect(screen.queryByTestId("installed-provider-apply-update-kimi-coding")).toBeNull();
  });

  test("deleted_source_warns_and_restores_into_the_draft_without_sending_requests", async () => {
    const teamSource = source({
      id: "team",
      name: "Team Registry",
      url: "https://example.com/team/registry.json"
    });
    const settingsWithTeam: RemoteProviderRegistrySettings = {
      registryUrl: teamSource.url,
      providerProxyUrl: null,
      autoUpdate: true,
      sources: [teamSource]
    };
    const onPreviewRegistry = vi.fn(async (url: string) =>
      url === teamSource.url ? catalogResult([]) : catalogResult([catalogEntry()])
    );
    const onRegistrySettingsChange = vi.fn();
    const rendered = renderRemoteProviderSettings({
      registrySettings: settingsWithTeam,
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      onPreviewRegistry,
      onRegistrySettingsChange
    });

    await waitFor(() =>
      expect(onPreviewRegistry).toHaveBeenCalledWith(teamSource.url, null, false)
    );
    const card = screen.getByTestId("installed-provider-kimi-coding");
    const warning = within(card).getByTestId(
      "installed-provider-source-warning-kimi-coding"
    );
    expect(warning).toHaveTextContent("Source removed");
    expect(warning).toHaveTextContent(
      "The source for this group was removed. Accounts can still be updated manually; restore the source or re-link them to another source."
    );
    expect(warning).toHaveAttribute("data-source-issue", "deleted");
    expect(within(card).getByText("Project-maintained source")).toBeInTheDocument();
    expect(within(card).queryByText("Ready")).toBeNull();
    expect(within(card).queryByText("Up to date")).toBeNull();
    expect(
      within(card).getByTestId("installed-provider-migrate-kimi-coding")
    ).toBeInTheDocument();

    fireEvent.click(
      within(card).getByTestId("installed-provider-restore-source-kimi-coding")
    );
    expect(onRegistrySettingsChange).toHaveBeenCalledTimes(1);
    const nextSettings = onRegistrySettingsChange.mock.calls[0][0] as RemoteProviderRegistrySettings;
    expect(nextSettings.sources).toEqual([teamSource, defaultSource]);
    expect(nextSettings.registryUrl).toBe(teamSource.url);
    expect(nextSettings.providerProxyUrl).toBeNull();
    expect(nextSettings.autoUpdate).toBe(true);
    expect(await screen.findByTestId("installed-provider-notice")).toHaveTextContent(
      "Source restored: Project-maintained source"
    );
    expect(rendered.props.onInstallManifest).not.toHaveBeenCalled();
    expect(rendered.props.onMigrateSource).not.toHaveBeenCalled();

    rerenderRemoteProviderSettings(rendered, { registrySettings: nextSettings });
    await waitFor(() =>
      expect(
        screen.queryByTestId("installed-provider-source-warning-kimi-coding")
      ).toBeNull()
    );
    await waitFor(() =>
      expect(onPreviewRegistry).toHaveBeenCalledWith(
        DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        null,
        false
      )
    );
  });

  test("disabled_source_warns_and_restore_enables_the_existing_url", async () => {
    const disabledSource = { ...defaultSource, enabled: false };
    const onPreviewRegistry = vi.fn(async () => catalogResult());
    const onRegistrySettingsChange = vi.fn();
    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: disabledSource.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [disabledSource]
      },
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      onPreviewRegistry,
      onRegistrySettingsChange
    });

    const card = screen.getByTestId("installed-provider-kimi-coding");
    expect(
      within(card).getByTestId("installed-provider-source-warning-kimi-coding")
    ).toHaveTextContent("Source disabled");
    const group = screen.getByTestId("provider-source-group-official");
    expect(within(group).getByText("Disabled")).toBeInTheDocument();
    expect(within(group).getByText("Enable this source to list its providers.")).toBeInTheDocument();
    expect(within(group).queryByTestId("refresh-provider-source-official")).toBeNull();
    expect(onPreviewRegistry).not.toHaveBeenCalled();

    fireEvent.click(within(group).getByTestId("restore-provider-source-official"));
    expect(onRegistrySettingsChange).toHaveBeenCalledTimes(1);
    let nextSettings = onRegistrySettingsChange.mock.calls[0][0] as RemoteProviderRegistrySettings;
    expect(nextSettings.sources).toEqual([{ ...disabledSource, enabled: true }]);
    expect(nextSettings.sources?.[0].url).toBe(defaultSource.url);

    fireEvent.click(
      within(card).getByTestId("installed-provider-restore-source-kimi-coding")
    );
    expect(onRegistrySettingsChange).toHaveBeenCalledTimes(2);
    nextSettings = onRegistrySettingsChange.mock.calls[1][0] as RemoteProviderRegistrySettings;
    expect(nextSettings.sources).toEqual([{ ...disabledSource, enabled: true }]);
    expect(nextSettings.sources?.[0].url).toBe(defaultSource.url);
    expect(onPreviewRegistry).not.toHaveBeenCalled();
  });

  test("changed_source_address_warns_and_offers_relink_instead_of_rebinding_by_id", async () => {
    const newOfficial = source({
      id: "official",
      name: "Project-maintained source",
      url: "https://example.com/project-v2/registry.json"
    });
    const targetUrl = "https://example.com/kimi/provider.json";
    const onPreviewRegistry = vi.fn(async () =>
      catalogResult([
        catalogEntry({ id: "kimi-coding", providerUrl: targetUrl, checksum: "sha256:manifest" })
      ])
    );
    const onMigrateSource = vi.fn(async () => migratedResult);

    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: newOfficial.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [newOfficial]
      },
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      onPreviewRegistry,
      onMigrateSource
    });

    await waitFor(() =>
      expect(onPreviewRegistry).toHaveBeenCalledWith(newOfficial.url, null, false)
    );
    const card = screen.getByTestId("installed-provider-kimi-coding");
    const warning = within(card).getByTestId(
      "installed-provider-source-warning-kimi-coding"
    );
    expect(warning).toHaveTextContent("Source address changed");
    expect(warning).toHaveTextContent(
      "The configured source address no longer matches this group."
    );
    expect(warning).toHaveAttribute("data-source-issue", "addressChanged");
    expect(within(card).getByText("Project-maintained source")).toBeInTheDocument();
    expect(
      within(card).queryByTestId("installed-provider-restore-source-kimi-coding")
    ).toBeNull();

    fireEvent.click(within(card).getByTestId("installed-provider-migrate-kimi-coding"));
    const dialog = screen.getByTestId("relink-source-dialog");
    expect(within(dialog).getByTestId("relink-current-source-url")).toHaveTextContent(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL
    );
    expect(within(dialog).getByTestId("relink-current-manifest-url")).toHaveTextContent(
      targetUrl
    );
    expect(within(dialog).getByTestId("relink-new-source-url")).toHaveTextContent(
      newOfficial.url
    );
    expect(within(dialog).getByTestId("relink-new-manifest-url")).toHaveTextContent(
      targetUrl
    );
    const select = within(dialog).getByTestId("relink-target-select");
    expect(
      within(select).getByRole("option", { name: "Project-maintained source · 1.0.0" })
    ).toBeInTheDocument();
    fireEvent.click(within(dialog).getByTestId("confirm-relink-source"));

    await waitFor(() =>
      expect(onMigrateSource).toHaveBeenCalledWith(newOfficial.url, null, [
        {
          id: "kimi-coding",
          fromManifestUrl: targetUrl,
          manifestUrl: targetUrl,
          checksum: "sha256:manifest"
        }
      ])
    );
    expect(await screen.findByTestId("installed-provider-notice")).toHaveTextContent(
      "Re-link complete: 1 migrated, 0 skipped, 0 failed."
    );
  });

  test("unconfirmed_legacy_account_warns_and_relink_without_targets_cannot_confirm", async () => {
    const legacy: RemoteProviderConfig = {
      ...installedProvider,
      id: "legacy-custom",
      name: "Legacy",
      manifestUrl: "https://example.com/legacy/provider.json",
      sourceUrl: "https://example.com/legacy/provider.cjs",
      installSource: null
    };
    renderRemoteProviderSettings({
      installedProviders: [legacy],
      installedManifests: {
        "legacy-custom": manifest({ id: "legacy-provider", displayName: "Legacy Provider" })
      },
      onPreviewRegistry: vi.fn(async () =>
        catalogResult([
          catalogEntry({
            id: "other-provider",
            displayName: "Other Provider",
            providerUrl: "https://example.com/other/provider.json"
          })
        ])
      )
    });

    expect(await screen.findByText("Other Provider")).toBeInTheDocument();
    const card = screen.getByTestId("installed-provider-legacy-custom");
    expect(within(card).getByText("Legacy Provider", { selector: "strong" })).toBeInTheDocument();
    expect(within(card).getByText("Manifest URL")).toBeInTheDocument();
    const warning = within(card).getByTestId(
      "installed-provider-source-warning-legacy-custom"
    );
    expect(warning).toHaveTextContent("Legacy source unconfirmed");
    expect(warning).toHaveTextContent(
      "This Provider was installed before source tracking."
    );
    expect(
      within(card).queryByTestId("installed-provider-restore-source-legacy-custom")
    ).toBeNull();

    fireEvent.click(within(card).getByTestId("installed-provider-migrate-legacy-custom"));
    const dialog = screen.getByTestId("relink-source-dialog");
    expect(
      within(dialog).getByText("No other source offers a verified manifest for this provider.")
    ).toBeInTheDocument();
    expect(within(dialog).queryByTestId("relink-target-select")).toBeNull();
    expect(within(dialog).getByTestId("confirm-relink-source")).toBeDisabled();
    expect(
      within(dialog).getByText(
        "The new Provider script can access the credentials configured for these accounts."
      )
    ).toBeInTheDocument();
    fireEvent.click(within(dialog).getByTestId("cancel-relink-source"));
    expect(screen.queryByTestId("relink-source-dialog")).toBeNull();
  });

  test("delisted_warning_only_appears_for_a_fresh_source_fetch", async () => {
    const fresh = renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      onPreviewRegistry: vi.fn(async () =>
        catalogResult([
          catalogEntry({
            id: "other-provider",
            displayName: "Other Provider",
            providerUrl: "https://example.com/other/provider.json"
          })
        ])
      )
    });

    expect(await screen.findByText("Other Provider")).toBeInTheDocument();
    const card = screen.getByTestId("installed-provider-kimi-coding");
    const warning = await within(card).findByTestId(
      "installed-provider-listing-warning-kimi-coding"
    );
    expect(warning).toHaveTextContent("Delisted by source");
    expect(warning).toHaveTextContent("The source no longer lists this Provider.");
    expect(within(card).queryByText("Ready")).toBeNull();
    expect(
      within(card).queryByTestId("installed-provider-source-warning-kimi-coding")
    ).toBeNull();
    fireEvent.click(within(card).getByTestId("installed-provider-migrate-kimi-coding"));
    const dialog = screen.getByTestId("relink-source-dialog");
    expect(
      within(dialog).getByText("No other source offers a verified manifest for this provider.")
    ).toBeInTheDocument();
    expect(within(dialog).getByTestId("confirm-relink-source")).toBeDisabled();
    fireEvent.click(within(dialog).getByTestId("cancel-relink-source"));
    fresh.unmount();

    const cached = renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      onPreviewRegistry: vi.fn(async () =>
        catalogResult([], { fromCache: true, cachedAt: "2026-12-01T00:00:00Z" })
      )
    });
    await screen.findByText(/using local cache from/);
    const cachedCard = screen.getByTestId("installed-provider-kimi-coding");
    expect(
      within(cachedCard).queryByTestId("installed-provider-listing-warning-kimi-coding")
    ).toBeNull();
    expect(within(cachedCard).queryByTestId("installed-provider-source-warning-kimi-coding")).toBeNull();
    expect(screen.queryByText("Not listed by source")).toBeNull();
    cached.unmount();
  });

  test("changed_manifest_address_in_fresh_catalog_offers_relink_to_the_verified_entry", async () => {
    const oldUrl = "https://example.com/kimi/provider.json";
    const newUrl = "https://example.com/kimi/provider-v2.json";
    const onMigrateSource = vi.fn(async () => migratedResult);
    renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      onPreviewRegistry: vi.fn(async () =>
        catalogResult([
          catalogEntry({
            id: "kimi-coding",
            displayName: "Kimi Coding",
            version: "2.0.0",
            providerUrl: newUrl,
            checksum: "sha256:v2",
            permissions: ["network", "filesystem"]
          })
        ])
      ),
      onMigrateSource
    });

    const row = await screen.findByTestId("provider-catalog-entry-official-kimi-coding");
    expect(within(row).getByText("2.0.0")).toBeInTheDocument();
    const card = screen.getByTestId("installed-provider-kimi-coding");
    const warning = await within(card).findByTestId(
      "installed-provider-listing-warning-kimi-coding"
    );
    expect(warning).toHaveTextContent("Manifest address changed");
    expect(warning).toHaveTextContent(
      "The source now lists a different manifest address for this Provider."
    );
    expect(within(card).queryByText("Ready")).toBeNull();
    expect(
      within(card).queryByTestId("installed-provider-source-warning-kimi-coding")
    ).toBeNull();

    fireEvent.click(within(card).getByTestId("installed-provider-migrate-kimi-coding"));
    const dialog = screen.getByTestId("relink-source-dialog");
    expect(within(dialog).getByTestId("relink-current-source-url")).toHaveTextContent(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL
    );
    expect(within(dialog).getByTestId("relink-current-manifest-url")).toHaveTextContent(
      oldUrl
    );
    expect(within(dialog).getByTestId("relink-new-source-url")).toHaveTextContent(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL
    );
    expect(within(dialog).getByTestId("relink-new-manifest-url")).toHaveTextContent(
      newUrl
    );
    expect(within(dialog).getByText("1.0.0")).toBeInTheDocument();
    expect(within(dialog).getByText("network")).toBeInTheDocument();
    expect(within(dialog).getByText("2.0.0")).toBeInTheDocument();
    expect(within(dialog).getByText("network, filesystem")).toBeInTheDocument();
    expect(within(dialog).getByText("Account name · Work")).toBeInTheDocument();
    fireEvent.click(within(dialog).getByTestId("confirm-relink-source"));

    await waitFor(() =>
      expect(onMigrateSource).toHaveBeenCalledWith(DEFAULT_REMOTE_PROVIDER_REGISTRY_URL, null, [
        {
          id: "kimi-coding",
          fromManifestUrl: oldUrl,
          manifestUrl: newUrl,
          checksum: "sha256:v2"
        }
      ])
    );
  });

  test("relink_dialog_shows_old_and_new_source_version_permissions_and_filters_unverified_targets", async () => {
    const officialSource = source({
      id: "official",
      name: "Project-maintained source",
      url: "https://example.com/project/registry.json"
    });
    const teamSource = source({
      id: "team",
      name: "Team Registry",
      url: "https://example.com/team/registry.json",
      providerProxyUrl: "http://proxy:8080",
      autoUpdate: false
    });
    const mirrorSource = source({
      id: "mirror",
      name: "Mirror Registry",
      url: "https://example.com/mirror/registry.json"
    });
    const communitySource = source({
      id: "community",
      name: "Community Registry",
      url: "https://example.com/community/registry.json"
    });
    const oldUrl = "https://example.com/project/kimi/provider.json";
    const teamUrl = "https://example.com/team/kimi/provider.json";
    const communityUrl = "https://example.com/community/kimi/provider.json";
    const work: RemoteProviderConfig = {
      ...installedProvider,
      id: "kimi-work",
      name: "Work",
      manifestUrl: oldUrl,
      installSource: {
        type: "registry",
        manifestId: "kimi-coding",
        registryId: "official",
        registryName: "Project-maintained source",
        registryUrl: officialSource.url
      }
    };
    const entriesByUrl: Record<string, RemoteProviderCatalogEntry[]> = {
      [officialSource.url]: [
        catalogEntry({
          id: "kimi-coding",
          providerUrl: oldUrl,
          version: "9.9.9",
          checksum: "sha256:old",
          permissions: ["remote-only"]
        })
      ],
      [teamSource.url]: [
        catalogEntry({
          id: "kimi-coding",
          providerUrl: teamUrl,
          version: "2.0.0",
          checksum: "sha256:team",
          permissions: ["network", "auth:session"]
        })
      ],
      [mirrorSource.url]: [
        catalogEntry({
          id: "kimi-coding",
          providerUrl: "https://example.com/mirror/kimi/provider.json",
          version: "3.0.0",
          checksum: null,
          permissions: ["filesystem"]
        })
      ],
      [communitySource.url]: [
        catalogEntry({
          id: "kimi-coding",
          providerUrl: communityUrl,
          version: "2.1.0",
          checksum: "sha256:community",
          permissions: ["network"]
        })
      ]
    };
    const onPreviewRegistry = vi.fn(async (url: string) =>
      catalogResult(entriesByUrl[url] ?? [])
    );
    const onMigrateSource = vi.fn(async () => migratedResult);

    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: officialSource.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [officialSource, teamSource, mirrorSource, communitySource]
      },
      installedProviders: [work],
      installedManifests: { "kimi-work": kimiManifest },
      onPreviewRegistry,
      onMigrateSource
    });

    await waitFor(() => expect(onPreviewRegistry).toHaveBeenCalledTimes(4));
    await screen.findByTestId("provider-catalog-entry-team-kimi-coding");
    const card = screen.getByTestId("installed-provider-kimi-work");
    const relink = within(card).getByTestId("installed-provider-migrate-kimi-work");
    fireEvent.click(relink);

    let dialog = screen.getByTestId("relink-source-dialog");
    expect(
      within(dialog).getByRole("heading", { name: "Re-link provider source" })
    ).toBeInTheDocument();
    expect(
      within(dialog).getByText(
        "Move the 1 account in this group to the selected source? Account settings stay unchanged; the manifest and script will be replaced."
      )
    ).toBeInTheDocument();
    expect(within(dialog).getByText("Project-maintained source")).toBeInTheDocument();
    expect(within(dialog).getByText("1.0.0")).toBeInTheDocument();
    expect(within(dialog).getByText("network")).toBeInTheDocument();
    expect(within(dialog).getByText("2.0.0")).toBeInTheDocument();
    expect(within(dialog).getByText("network, auth:session")).toBeInTheDocument();
    expect(within(dialog).getByTestId("relink-current-source-url")).toHaveTextContent(
      officialSource.url
    );
    expect(within(dialog).getByTestId("relink-current-manifest-url")).toHaveTextContent(
      oldUrl
    );
    expect(within(dialog).getByTestId("relink-new-source-url")).toHaveTextContent(
      teamSource.url
    );
    expect(within(dialog).getByTestId("relink-new-manifest-url")).toHaveTextContent(
      teamUrl
    );
    expect(within(dialog).getByTestId("relink-current-permissions")).toHaveTextContent(
      "network"
    );
    expect(dialog).not.toHaveTextContent("9.9.9");
    expect(dialog).not.toHaveTextContent("remote-only");
    expect(within(dialog).getByText("Account name · Work")).toBeInTheDocument();
    expect(
      within(dialog).getByText(
        "The new Provider script can access the credentials configured for these accounts."
      )
    ).toBeInTheDocument();

    const select = within(dialog).getByTestId("relink-target-select") as HTMLSelectElement;
    const options = within(select).getAllByRole("option") as HTMLOptionElement[];
    expect(options.map((option) => option.textContent)).toEqual([
      "Team Registry · 2.0.0",
      "Community Registry · 2.1.0"
    ]);
    expect(within(select).queryByText(/Mirror Registry|3\.0\.0/)).toBeNull();
    expect(dialog).not.toHaveTextContent("Mirror Registry");
    expect(dialog).not.toHaveTextContent("3.0.0");

    const communityOption = options.find((option) =>
      option.textContent?.includes("Community Registry")
    )!;
    fireEvent.change(select, { target: { value: communityOption.value } });
    expect(within(dialog).getByText("2.1.0")).toBeInTheDocument();
    expect(dialog).toHaveTextContent("Community Registry");
    expect(within(dialog).getByTestId("relink-new-source-url")).toHaveTextContent(
      communitySource.url
    );
    expect(within(dialog).getByTestId("relink-new-manifest-url")).toHaveTextContent(
      communityUrl
    );

    fireEvent.click(within(dialog).getByTestId("confirm-relink-source"));
    await waitFor(() =>
      expect(onMigrateSource).toHaveBeenNthCalledWith(
        1,
        communitySource.url,
        null,
        [
          {
            id: "kimi-work",
            fromManifestUrl: oldUrl,
            manifestUrl: communityUrl,
            checksum: "sha256:community"
          }
        ]
      )
    );
    await waitFor(() =>
      expect(screen.getByTestId("installed-provider-notice")).toHaveTextContent(
        "Re-link complete: 1 migrated, 0 skipped, 0 failed."
      )
    );
    expect(screen.queryByTestId("relink-source-dialog")).toBeNull();

    onMigrateSource.mockResolvedValueOnce({
      migrated: [],
      skipped: [],
      failed: [{ id: "kimi-work", error: "Checksum mismatch" }]
    });
    fireEvent.click(within(card).getByTestId("installed-provider-migrate-kimi-work"));
    dialog = screen.getByTestId("relink-source-dialog");
    fireEvent.click(within(dialog).getByTestId("confirm-relink-source"));
    await waitFor(() =>
      expect(screen.getByTestId("installed-provider-notice")).toHaveTextContent(
        "Re-link complete: 0 migrated, 0 skipped, 1 failed."
      )
    );
    expect(screen.getByTestId("installed-provider-notice")).toHaveTextContent(
      "Account name · Work: Checksum mismatch"
    );
    expect(onMigrateSource).toHaveBeenNthCalledWith(
      2,
      teamSource.url,
      "http://proxy:8080",
      [
        {
          id: "kimi-work",
          fromManifestUrl: oldUrl,
          manifestUrl: teamUrl,
          checksum: "sha256:team"
        }
      ]
    );
  });

  test("relink_uses_only_locally_installed_permissions_and_notes_a_union", async () => {
    const officialSource = source({
      id: "official",
      name: "Project-maintained source",
      url: "https://example.com/project/registry.json"
    });
    const teamSource = source({
      id: "team",
      name: "Team Registry",
      url: "https://example.com/team/registry.json",
      providerProxyUrl: "http://proxy:8080",
      autoUpdate: false
    });
    const oldUrl = "https://example.com/project/kimi/provider.json";
    const teamUrl = "https://example.com/team/kimi/provider.json";
    const installSource = {
      type: "registry" as const,
      manifestId: "kimi-coding",
      registryId: "official",
      registryName: "Project-maintained source",
      registryUrl: officialSource.url
    };
    const work: RemoteProviderConfig = {
      ...installedProvider,
      id: "kimi-work",
      name: "Work",
      manifestUrl: oldUrl,
      version: "1.0.0",
      installSource
    };
    const personal: RemoteProviderConfig = {
      ...installedProvider,
      id: "kimi-personal",
      name: "Personal",
      manifestUrl: oldUrl,
      version: "1.1.0",
      installSource
    };
    const onPreviewRegistry = vi.fn(async (url: string) =>
      url === officialSource.url
        ? catalogResult([
            catalogEntry({
              id: "kimi-coding",
              providerUrl: oldUrl,
              version: "9.9.9",
              checksum: "sha256:old",
              permissions: ["remote-only"]
            })
          ])
        : catalogResult([
            catalogEntry({
              id: "kimi-coding",
              providerUrl: teamUrl,
              version: "2.0.0",
              checksum: "sha256:team",
              permissions: ["network", "auth:session"]
            })
          ])
    );
    const onMigrateSource = vi.fn(async () => ({
      migrated: ["kimi-work", "kimi-personal"],
      skipped: [],
      failed: []
    }));
    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: officialSource.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [officialSource, teamSource]
      },
      installedProviders: [work, personal],
      installedManifests: {
        "kimi-work": manifest({ version: "1.0.0", permissions: ["network"] }),
        "kimi-personal": manifest({
          version: "1.1.0",
          permissions: ["filesystem", "network"]
        })
      },
      onPreviewRegistry,
      onMigrateSource
    });

    await waitFor(() => expect(onPreviewRegistry).toHaveBeenCalledTimes(2));
    await screen.findByTestId("provider-catalog-entry-team-kimi-coding");
    const card = screen.getByTestId("installed-provider-kimi-work");
    expect(screen.queryByTestId("installed-provider-kimi-personal")).toBeNull();
    expect(within(card).getByText("1.0.0 · 1.1.0")).toBeInTheDocument();
    fireEvent.click(within(card).getByTestId("installed-provider-migrate-kimi-work"));

    const dialog = screen.getByTestId("relink-source-dialog");
    expect(within(dialog).getByText("1.0.0 · 1.1.0")).toBeInTheDocument();
    expect(within(dialog).getByTestId("relink-current-permissions")).toHaveTextContent(
      "network, filesystem"
    );
    expect(within(dialog).getByTestId("relink-permissions-union-note")).toHaveTextContent(
      "Installed accounts declare different permissions; showing their union."
    );
    expect(dialog).not.toHaveTextContent("9.9.9");
    expect(dialog).not.toHaveTextContent("remote-only");
    expect(within(dialog).getByText("Account name · Work")).toBeInTheDocument();
    expect(within(dialog).getByText("Account name · Personal")).toBeInTheDocument();
    expect(within(dialog).getByText("2.0.0")).toBeInTheDocument();
    expect(within(dialog).getByText("network, auth:session")).toBeInTheDocument();
    expect(within(dialog).getByTestId("confirm-relink-source")).toBeEnabled();

    fireEvent.click(within(dialog).getByTestId("confirm-relink-source"));
    await waitFor(() =>
      expect(onMigrateSource).toHaveBeenCalledWith(teamSource.url, "http://proxy:8080", [
        {
          id: "kimi-work",
          fromManifestUrl: oldUrl,
          manifestUrl: teamUrl,
          checksum: "sha256:team"
        },
        {
          id: "kimi-personal",
          fromManifestUrl: oldUrl,
          manifestUrl: teamUrl,
          checksum: "sha256:team"
        }
      ])
    );
    expect(await screen.findByTestId("installed-provider-notice")).toHaveTextContent(
      "Re-link complete: 2 migrated, 0 skipped, 0 failed."
    );
  });

  test("relink_is_disabled_until_every_installed_manifest_is_loaded", async () => {
    const officialSource = source({
      id: "official",
      name: "Project-maintained source",
      url: "https://example.com/project/registry.json"
    });
    const teamSource = source({
      id: "team",
      name: "Team Registry",
      url: "https://example.com/team/registry.json"
    });
    const oldUrl = "https://example.com/project/kimi/provider.json";
    const teamUrl = "https://example.com/team/kimi/provider.json";
    const work: RemoteProviderConfig = {
      ...installedProvider,
      id: "kimi-work",
      name: "Work",
      manifestUrl: oldUrl,
      installSource: {
        type: "registry",
        manifestId: "kimi-coding",
        registryId: "official",
        registryName: "Project-maintained source",
        registryUrl: officialSource.url
      }
    };
    const onPreviewRegistry = vi.fn(async (url: string) =>
      url === officialSource.url
        ? catalogResult([
            catalogEntry({
              id: "kimi-coding",
              providerUrl: oldUrl,
              checksum: "sha256:old",
              permissions: ["remote-only"]
            })
          ])
        : catalogResult([
            catalogEntry({
              id: "kimi-coding",
              providerUrl: teamUrl,
              checksum: "sha256:team",
              permissions: ["network", "auth:session"]
            })
          ])
    );
    const onMigrateSource = vi.fn(async () => migratedResult);
    const rendered = renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: officialSource.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [officialSource, teamSource]
      },
      installedProviders: [work],
      installedManifests: { "kimi-work": null },
      onPreviewRegistry,
      onMigrateSource
    });

    await waitFor(() => expect(onPreviewRegistry).toHaveBeenCalledTimes(2));
    const card = await screen.findByTestId("installed-provider-kimi-work");
    fireEvent.click(within(card).getByTestId("installed-provider-migrate-kimi-work"));
    let dialog = screen.getByTestId("relink-source-dialog");
    expect(within(dialog).getByTestId("relink-permissions-missing")).toHaveTextContent(
      "The installed manifest or its permissions could not be loaded for at least one account. Re-linking is disabled until all installed manifests are available."
    );
    expect(within(dialog).getByTestId("relink-current-permissions")).toHaveTextContent("—");
    expect(within(dialog).getByTestId("confirm-relink-source")).toBeDisabled();
    expect(within(dialog).getByTestId("relink-target-select")).toBeInTheDocument();
    fireEvent.click(within(dialog).getByTestId("confirm-relink-source"));
    expect(onMigrateSource).not.toHaveBeenCalled();

    rerenderRemoteProviderSettings(rendered, {
      installedManifests: {
        "kimi-work": manifest({ version: "1.0.0", permissions: ["network"] })
      }
    });
    await waitFor(() =>
      expect(screen.queryByTestId("relink-permissions-missing")).toBeNull()
    );
    dialog = screen.getByTestId("relink-source-dialog");
    expect(within(dialog).getByTestId("relink-current-permissions")).toHaveTextContent(
      "network"
    );
    expect(dialog).not.toHaveTextContent("remote-only");
    const confirm = within(dialog).getByTestId("confirm-relink-source");
    expect(confirm).toBeEnabled();
    fireEvent.click(confirm);
    await waitFor(() =>
      expect(onMigrateSource).toHaveBeenCalledWith(teamSource.url, null, [
        {
          id: "kimi-work",
          fromManifestUrl: oldUrl,
          manifestUrl: teamUrl,
          checksum: "sha256:team"
        }
      ])
    );
  });

  test("changing_a_source_url_discards_the_previous_catalog_for_the_same_source_id", async () => {
    const urlA = "https://example.com/project/registry.json";
    const urlB = "https://example.com/project-v2/registry.json";
    let rejectB!: (reason?: unknown) => void;
    const onPreviewRegistry = vi.fn((url: string) => {
      if (url === urlA) {
        return Promise.resolve(
          catalogResult([
            catalogEntry({ id: "alpha-old", displayName: "Alpha Old", providerUrl: "https://example.com/old/provider.json" })
          ])
        );
      }
      return new Promise<RemoteProviderCatalogResult>((_resolve, reject) => {
        rejectB = reject;
      });
    });
    const rendered = renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: urlA,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [source({ id: "official", url: urlA })]
      },
      onPreviewRegistry
    });

    expect(await screen.findByText("Alpha Old")).toBeInTheDocument();
    rerenderRemoteProviderSettings(rendered, {
      registrySettings: {
        registryUrl: urlB,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [source({ id: "official", url: urlB })]
      }
    });
    await waitFor(() =>
      expect(onPreviewRegistry).toHaveBeenLastCalledWith(urlB, null, false)
    );
    // While the new URL is still loading, the previous URL's entries must not
    // be shown or reported as this source's catalog.
    expect(screen.queryByText("Alpha Old")).toBeNull();
    expect(screen.getByTestId("provider-source-group-official")).toBeInTheDocument();

    await act(async () => {
      rejectB(new Error("New URL offline"));
    });
    expect(
      await screen.findByText("Project-maintained source: New URL offline")
    ).toBeInTheDocument();
    expect(screen.queryByText("Alpha Old")).toBeNull();
    expect(
      within(screen.getByTestId("provider-source-group-official")).getByText(
        "Failed to load"
      )
    ).toBeInTheDocument();
  });

  test("initial_load_shows_fast_sources_without_waiting_for_the_slowest", async () => {
    let resolveBeta!: (result: RemoteProviderCatalogResult) => void;
    const alphaEntry = catalogEntry({
      id: "alpha-fast",
      displayName: "Alpha Fast",
      providerUrl: "https://example.com/alpha/fast/provider.json",
      checksum: "sha256:alpha"
    });
    const betaEntry = catalogEntry({
      id: "beta-slow",
      displayName: "Beta Slow",
      providerUrl: "https://example.com/beta/slow/provider.json",
      checksum: "sha256:beta"
    });
    const onPreviewRegistry = vi.fn((url: string) =>
      url === alphaSource.url
        ? Promise.resolve(catalogResult([alphaEntry]))
        : new Promise<RemoteProviderCatalogResult>((resolve) => {
            resolveBeta = resolve;
          })
    );
    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: alphaSource.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [alphaSource, betaSource]
      },
      onPreviewRegistry
    });

    expect(await screen.findByText("Alpha Fast")).toBeInTheDocument();
    expect(screen.queryByText("Beta Slow")).toBeNull();
    const betaGroup = screen.getByTestId("provider-source-group-beta");
    expect(within(betaGroup).getByText("Loading...")).toBeInTheDocument();
    expect(
      screen.getByTestId("install-provider-alpha-alpha-fast")
    ).toBeEnabled();

    await act(async () => {
      resolveBeta(catalogResult([betaEntry]));
    });
    expect(await screen.findByText("Beta Slow")).toBeInTheDocument();
    expect(
      within(screen.getByTestId("provider-source-group-beta")).getByText("Loaded")
    ).toBeInTheDocument();
  });

  test("source_refresh_is_independent_and_failed_refresh_keeps_previous_entries", async () => {
    const alphaEntry = catalogEntry({
      id: "alpha-kimi",
      displayName: "Kimi Coding",
      providerUrl: "https://example.com/alpha/kimi/provider.json",
      checksum: "sha256:alpha"
    });
    const betaEntry = catalogEntry({
      id: "beta-tool",
      displayName: "Beta Tool",
      providerUrl: "https://example.com/beta/tool/provider.json",
      checksum: "sha256:beta"
    });
    let handlers: Record<string, () => Promise<RemoteProviderCatalogResult>> = {
      [alphaSource.url]: async () => catalogResult([alphaEntry]),
      [betaSource.url]: async () => {
        throw new Error("Beta offline");
      }
    };
    const onPreviewRegistry = vi.fn((url: string) => handlers[url]());
    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: alphaSource.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [alphaSource, betaSource]
      },
      onPreviewRegistry
    });

    expect(await screen.findByText("Kimi Coding")).toBeInTheDocument();
    await waitFor(() => expect(onPreviewRegistry).toHaveBeenCalledTimes(2));
    expect(
      await within(screen.getByTestId("provider-source-group-beta")).findByText(
        "Beta Source: Beta offline"
      )
    ).toBeInTheDocument();
    expect(
      within(screen.getByTestId("provider-source-group-beta")).getByText("Failed to load")
    ).toBeInTheDocument();
    expect(
      within(screen.getByTestId("provider-source-group-beta")).queryByText(
        "No providers found in this source"
      )
    ).toBeNull();
    expect(screen.getByTestId("install-provider-alpha-alpha-kimi")).toBeEnabled();

    handlers = {
      ...handlers,
      [alphaSource.url]: async () =>
        catalogResult([
          catalogEntry({
            id: "alpha-fresh",
            displayName: "Kimi Fresh",
            providerUrl: "https://example.com/alpha/fresh/provider.json",
            checksum: "sha256:fresh"
          })
        ])
    };
    fireEvent.click(screen.getByTestId("refresh-provider-source-alpha"));
    await waitFor(() =>
      expect(onPreviewRegistry).toHaveBeenLastCalledWith(alphaSource.url, null, true)
    );
    expect(await screen.findByText("Kimi Fresh")).toBeInTheDocument();
    expect(screen.queryByText("Kimi Coding")).toBeNull();

    handlers = {
      ...handlers,
      [betaSource.url]: async () => catalogResult([betaEntry])
    };
    fireEvent.click(screen.getByTestId("refresh-provider-source-beta"));
    await waitFor(() =>
      expect(onPreviewRegistry).toHaveBeenLastCalledWith(
        betaSource.url,
        "socks5://127.0.0.1:1080",
        true
      )
    );
    expect(await screen.findByText("Beta Tool")).toBeInTheDocument();
    await waitFor(() =>
      expect(
        within(screen.getByTestId("provider-source-group-beta")).queryByText(
          "Beta Source: Beta offline"
        )
      ).toBeNull()
    );
    expect(
      within(screen.getByTestId("provider-source-group-beta")).getByText("Loaded")
    ).toBeInTheDocument();

    handlers = {
      ...handlers,
      [alphaSource.url]: async () => {
        throw new Error("Alpha offline again");
      }
    };
    fireEvent.click(screen.getByTestId("refresh-provider-source-alpha"));
    expect(
      await screen.findByText(
        /Alpha Source: refresh failed; showing the previous cached list\. Alpha offline again/
      )
    ).toBeInTheDocument();
    expect(screen.getByText("Kimi Fresh")).toBeInTheDocument();
    expect(screen.getByText("Beta Tool")).toBeInTheDocument();
    const alphaGroup = screen.getByTestId("provider-source-group-alpha");
    expect(within(alphaGroup).getByText("Cached · refresh failed")).toBeInTheDocument();
    expect(within(alphaGroup).getByTestId("install-provider-alpha-alpha-fresh")).toBeEnabled();
    expect(
      within(screen.getByTestId("provider-source-group-beta")).getByText("Loaded")
    ).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByTestId("refresh-provider-source-alpha")).toBeEnabled()
    );
  });

  test("source_groups_collapse_and_catalog_supports_search_and_source_filter", async () => {
    const installedAlpha: RemoteProviderConfig = {
      ...installedProvider,
      installSource: {
        type: "registry",
        manifestId: "kimi-coding",
        registryId: "alpha",
        registryName: "Alpha Source",
        registryUrl: alphaSource.url
      }
    };
    const onPreviewRegistry = vi.fn(async (url: string) =>
      url === alphaSource.url
        ? catalogResult([catalogEntry()])
        : catalogResult([
            catalogEntry({
              id: "beta-tool",
              displayName: "Beta Tool",
              description: "Beta utility",
              providerUrl: "https://example.com/beta/tool/provider.json",
              checksum: "sha256:beta"
            })
          ])
    );
    renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: alphaSource.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [alphaSource, betaSource]
      },
      installedProviders: [installedAlpha],
      installedManifests: kimiManifests,
      onPreviewRegistry
    });

    expect(await screen.findByText("Beta Tool")).toBeInTheDocument();
    const alphaGroup = screen.getByTestId("provider-source-group-alpha");
    expect(within(alphaGroup).getByText("All installed")).toBeInTheDocument();
    expect(within(alphaGroup).getByText("1 provider")).toBeInTheDocument();
    expect(within(alphaGroup).getByText("1 account")).toBeInTheDocument();

    const toggle = within(alphaGroup).getByTestId("provider-source-toggle-alpha");
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(toggle).toHaveAttribute("aria-label", "Collapse Alpha Source");
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(toggle).toHaveAttribute("aria-label", "Expand Alpha Source");
    expect(screen.queryByTestId("provider-catalog-entry-alpha-kimi-coding")).toBeNull();
    expect(screen.getByTestId("provider-catalog-entry-beta-beta-tool")).toBeInTheDocument();
    fireEvent.click(toggle);
    expect(screen.getByTestId("provider-catalog-entry-alpha-kimi-coding")).toBeInTheDocument();

    const search = screen.getByTestId("provider-catalog-search");
    fireEvent.change(search, { target: { value: "usage" } });
    expect(screen.getByTestId("provider-catalog-entry-alpha-kimi-coding")).toBeInTheDocument();
    expect(screen.queryByTestId("provider-source-group-beta")).toBeNull();
    expect(screen.getByTestId("clear-provider-catalog-filters")).toBeInTheDocument();

    fireEvent.change(search, { target: { value: "Beta" } });
    expect(screen.queryByTestId("provider-source-group-alpha")).toBeNull();
    expect(screen.getByTestId("provider-source-group-beta")).toBeInTheDocument();
    expect(screen.getByTestId("provider-catalog-entry-beta-beta-tool")).toBeInTheDocument();

    fireEvent.click(screen.getByTestId("clear-provider-catalog-filters"));
    expect(screen.getByTestId("provider-source-group-alpha")).toBeInTheDocument();
    expect(screen.getByTestId("provider-source-group-beta")).toBeInTheDocument();
    expect(search).toHaveValue("");

    const filter = screen.getByTestId("provider-catalog-source-filter");
    fireEvent.change(filter, { target: { value: "beta" } });
    expect(screen.queryByTestId("provider-source-group-alpha")).toBeNull();
    expect(screen.queryByTestId("provider-catalog-entry-beta-kimi-coding")).toBeNull();
    expect(screen.getByTestId("provider-catalog-entry-beta-beta-tool")).toBeInTheDocument();

    fireEvent.change(search, { target: { value: "no-such-provider" } });
    expect(screen.getByTestId("provider-catalog-empty")).toHaveTextContent(
      "No providers match the current filters"
    );
    expect(screen.queryByTestId("provider-source-group-beta")).toBeNull();
    expect(screen.queryByTestId("provider-source-group-alpha")).toBeNull();

    fireEvent.click(screen.getByTestId("clear-provider-catalog-filters"));
    expect(screen.getByTestId("provider-source-group-alpha")).toBeInTheDocument();
    expect(screen.getByTestId("provider-catalog-entry-beta-beta-tool")).toBeInTheDocument();
    expect(search).toHaveValue("");
    expect(filter).toHaveValue("all");
  });

  test("top_refresh_runs_catalog_refresh_and_check_updates_together_with_busy_states", async () => {
    const onCheckUpdates = vi.fn();
    const onPreviewRegistry = vi.fn(async () => catalogResult([catalogEntry()]));
    const rendered = renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      onPreviewRegistry,
      onCheckUpdates
    });
    await screen.findByTestId("provider-catalog-entry-official-kimi-coding");

    const refresh = screen.getByTestId("installed-providers-check-updates");
    expect(refresh).toHaveTextContent("Refresh list and check for updates");
    expect(refresh).toBeEnabled();
    fireEvent.click(refresh);
    expect(onCheckUpdates).toHaveBeenCalledTimes(1);
    const refreshCatalog = onCheckUpdates.mock.calls[0][0] as () => Promise<void>;
    expect(typeof refreshCatalog).toBe("function");
    expect(onPreviewRegistry).toHaveBeenCalledTimes(1);
    await act(async () => {
      await refreshCatalog();
    });
    expect(onPreviewRegistry).toHaveBeenLastCalledWith(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
      true
    );
    expect(onPreviewRegistry).toHaveBeenCalledTimes(2);

    rerenderRemoteProviderSettings(rendered, { checkingUpdates: true });
    const checking = screen.getByTestId("installed-providers-check-updates");
    expect(checking).toBeDisabled();
    expect(checking).toHaveTextContent("Checking...");
    expect(screen.getByTestId("installed-provider-add-account-kimi-coding")).toBeDisabled();
    expect(screen.queryByTestId("installed-provider-apply-update-kimi-coding")).toBeNull();

    rerenderRemoteProviderSettings(rendered, { checkingUpdates: false });
    expect(screen.getByTestId("installed-providers-check-updates")).toBeEnabled();
    expect(
      screen.getByTestId("installed-provider-add-account-kimi-coding")
    ).toBeEnabled();
  });

  test("refresh_without_accounts_shows_loading_and_forces_the_catalog_reload", async () => {
    let resolveInitial!: (result: RemoteProviderCatalogResult) => void;
    const onPreviewRegistry = vi.fn(
      () =>
        new Promise<RemoteProviderCatalogResult>((resolve) => {
          resolveInitial = resolve;
        })
    );
    renderRemoteProviderSettings({ onPreviewRegistry });

    expect(screen.getByRole("button", { name: "Loading..." })).toBeDisabled();
    expect(screen.queryByTestId("installed-providers-check-updates")).toBeNull();
    await act(async () => {
      resolveInitial(catalogResult([catalogEntry()]));
    });
    expect(await screen.findByText("Kimi Coding")).toBeInTheDocument();
    const refresh = screen.getByRole("button", { name: "Refresh List" });
    expect(refresh).toBeEnabled();
    expect(onPreviewRegistry).toHaveBeenCalledWith(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
      false
    );

    let resolveRefresh!: (result: RemoteProviderCatalogResult) => void;
    onPreviewRegistry.mockImplementationOnce(
      () =>
        new Promise<RemoteProviderCatalogResult>((resolve) => {
          resolveRefresh = resolve;
        })
    );
    fireEvent.click(refresh);
    expect(screen.getByRole("button", { name: "Loading..." })).toBeDisabled();
    expect(onPreviewRegistry).toHaveBeenLastCalledWith(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
      true
    );
    await act(async () => {
      resolveRefresh(catalogResult([]));
    });
    expect(await screen.findByText("No providers found in this source")).toBeInTheDocument();
  });

  test("failed_catalog_load_keeps_update_results_and_apply_available", async () => {
    const onApplyUpdates = vi.fn();
    renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      updateInfo: {
        "kimi-coding": {
          id: "kimi-coding",
          available: true,
          newChecksum: "sha256:new",
          newVersion: "1.1.0",
          checkedAt: "2026-12-10T00:00:00Z"
        }
      },
      managementMessage: "1 update(s) available",
      onApplyUpdates,
      onPreviewRegistry: vi.fn(async () => {
        throw new Error("Catalog offline");
      })
    });

    const card = await screen.findByTestId("installed-provider-kimi-coding");
    const warning = await within(card).findByTestId(
      "installed-provider-source-warning-kimi-coding"
    );
    expect(warning).toHaveTextContent("Source temporarily unavailable");
    expect(within(warning).getByText("Catalog offline")).toBeInTheDocument();
    expect(screen.getByText("1 update(s) available")).toBeInTheDocument();
    const apply = within(card).getByTestId("installed-provider-apply-update-kimi-coding");
    expect(apply).toBeEnabled();

    fireEvent.click(apply);
    fireEvent.click(screen.getByTestId("confirm-apply-updates"));
    expect(onApplyUpdates).toHaveBeenCalledWith(["kimi-coding"]);
    expect(
      within(card).getByTestId("installed-provider-source-warning-kimi-coding")
    ).toBeInTheDocument();
  });

  test("direct_url_and_local_manifest_installs_stay_available_without_a_source_proxy", async () => {
    const onPreviewRegistry = vi.fn(async () => catalogResult([]));
    const onInstallManifest = vi.fn(async () => installedProvider);
    const rendered = renderRemoteProviderSettings({ onPreviewRegistry, onInstallManifest });

    expect(await screen.findByText("No providers found in this source")).toBeInTheDocument();
    fireEvent.change(screen.getByTestId("remote-provider-manifest-url-input"), {
      target: { value: "  https://example.com/custom/provider.json  " }
    });
    fireEvent.change(screen.getByTestId("remote-provider-manifest-checksum-input"), {
      target: { value: "  sha256:abc  " }
    });
    fireEvent.click(screen.getByTestId("install-remote-provider-manifest"));

    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenCalledWith(
        "https://example.com/custom/provider.json",
        "sha256:abc",
        null,
        true,
        null,
        null
      )
    );
    expect(await screen.findByText("Provider installed")).toBeInTheDocument();
    expect(screen.getByTestId("remote-provider-manifest-url-input")).toHaveValue("");
    expect(screen.getByTestId("remote-provider-manifest-checksum-input")).toHaveValue("");
    await waitFor(() => expect(onPreviewRegistry.mock.calls.length).toBeGreaterThanOrEqual(2));
    expect(onPreviewRegistry.mock.calls.at(-1)).toEqual([
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
      false
    ]);
    rendered.unmount();

    const failingInstall = vi.fn(async () => {
      throw new Error("Manifest checksum mismatch");
    });
    renderRemoteProviderSettings({
      onPreviewRegistry: vi.fn(async () => catalogResult([])),
      onInstallManifest: failingInstall
    });
    expect(await screen.findByText("No providers found in this source")).toBeInTheDocument();
    const urlInput = screen.getByTestId("remote-provider-manifest-url-input");
    fireEvent.change(urlInput, { target: { value: "D:\\Providers\\provider.json" } });
    fireEvent.click(screen.getByTestId("install-remote-provider-manifest"));
    expect(await screen.findByText("Manifest checksum mismatch")).toBeInTheDocument();
    expect(failingInstall).toHaveBeenCalledWith(
      "D:\\Providers\\provider.json",
      null,
      null,
      true,
      null,
      null
    );
    expect(urlInput).toHaveValue("D:\\Providers\\provider.json");
    expect(screen.getByTestId("install-remote-provider-manifest")).toBeEnabled();
  });

  test("add_account_reuses_only_a_same_source_snapshot_and_never_falls_back_to_an_unrelated_source", async () => {
    const cachedAt = "2026-12-09T00:00:00Z";
    const second = { ...installedProvider, id: "kimi-coding-2", name: "Second" };
    const onInstallManifest = vi.fn(async () => second);
    const onPreviewRegistry = vi.fn(async () =>
      catalogResult([catalogEntry()], { fromCache: true, cachedAt })
    );
    const rendered = renderRemoteProviderSettings({
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      onPreviewRegistry,
      onInstallManifest
    });
    await screen.findByTestId("provider-catalog-entry-official-kimi-coding");

    fireEvent.click(screen.getByTestId("installed-provider-add-account-kimi-coding"));
    await waitFor(() =>
      expect(onInstallManifest).toHaveBeenLastCalledWith(
        "https://example.com/kimi/provider.json",
        "sha256:manifest",
        null,
        true,
        DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        cachedAt
      )
    );
    expect(await screen.findByText("Account added")).toBeInTheDocument();
    rendered.unmount();

    // A registry source whose URL changed keeps the account's original URL and
    // installs without borrowing the same-id source's snapshot or proxy.
    const changedOfficial = source({
      id: "official",
      name: "Project-maintained source",
      url: "https://example.com/project-v2/registry.json",
      providerProxyUrl: "http://new-source-proxy:8080",
      autoUpdate: false
    });
    const changedInstall = vi.fn(async () => installedProvider);
    const changed = renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: changedOfficial.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [changedOfficial]
      },
      installedProviders: [installedProvider],
      installedManifests: kimiManifests,
      onPreviewRegistry: vi.fn(async () =>
        catalogResult([catalogEntry()], { fromCache: true, cachedAt })
      ),
      onInstallManifest: changedInstall
    });
    await screen.findByTestId("provider-catalog-entry-official-kimi-coding");
    fireEvent.click(screen.getByTestId("installed-provider-add-account-kimi-coding"));
    await waitFor(() =>
      expect(changedInstall).toHaveBeenLastCalledWith(
        "https://example.com/kimi/provider.json",
        null,
        null,
        true,
        DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        null
      )
    );
    changed.unmount();

    // Legacy account without a saved origin and with no unique catalog match
    // stays unbound: no checksum, no source proxy, no registry URL.
    const legacy: RemoteProviderConfig = {
      ...installedProvider,
      id: "legacy-kimi",
      manifestUrl: "https://example.com/legacy-kimi/provider.json",
      sourceUrl: "https://example.com/legacy-kimi/provider.cjs",
      installSource: null
    };
    const legacyInstall = vi.fn(async () => legacy);
    const legacyView = renderRemoteProviderSettings({
      installedProviders: [legacy],
      installedManifests: { "legacy-kimi": kimiManifest },
      onPreviewRegistry: vi.fn(async () => catalogResult([catalogEntry()])),
      onInstallManifest: legacyInstall
    });
    await screen.findByTestId("provider-catalog-entry-official-kimi-coding");
    fireEvent.click(screen.getByTestId("installed-provider-add-account-legacy-kimi"));
    await waitFor(() =>
      expect(legacyInstall).toHaveBeenLastCalledWith(
        "https://example.com/legacy-kimi/provider.json",
        null,
        null,
        true,
        null,
        null
      )
    );
    legacyView.unmount();

    // Legacy account uniquely inferred to the only catalog source can reuse
    // that same source's snapshot for offline additions.
    const inferred: RemoteProviderConfig = {
      ...installedProvider,
      id: "inferred-kimi",
      name: "Inferred",
      installSource: null
    };
    const inferredInstall = vi.fn(async () => ({ ...inferred, id: "inferred-kimi-2" }));
    const inferredView = renderRemoteProviderSettings({
      installedProviders: [inferred],
      installedManifests: { "inferred-kimi": kimiManifest },
      onPreviewRegistry: vi.fn(async () =>
        catalogResult([catalogEntry()], { fromCache: true, cachedAt })
      ),
      onInstallManifest: inferredInstall
    });
    await screen.findByTestId("provider-catalog-entry-official-kimi-coding");
    fireEvent.click(screen.getByTestId("installed-provider-add-account-inferred-kimi"));
    await waitFor(() =>
      expect(inferredInstall).toHaveBeenLastCalledWith(
        "https://example.com/kimi/provider.json",
        "sha256:manifest",
        null,
        true,
        DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
        cachedAt
      )
    );
    inferredView.unmount();

    // Local manifests stay direct installs even when a catalog entry has the
    // same provider id, and never inherit an unrelated source proxy.
    const local: RemoteProviderConfig = {
      ...installedProvider,
      id: "local-custom",
      name: "Local Custom",
      manifestUrl: "D:\\Providers\\provider.json",
      sourceUrl: "D:\\Providers\\provider.cjs",
      installSource: {
        type: "local",
        manifestId: "kimi-coding"
      }
    };
    const localInstall = vi.fn(async () => local);
    renderRemoteProviderSettings({
      installedProviders: [local],
      installedManifests: { "local-custom": kimiManifest },
      onPreviewRegistry: vi.fn(async () => catalogResult([catalogEntry()])),
      onInstallManifest: localInstall
    });
    await screen.findByTestId("provider-catalog-entry-official-kimi-coding");
    fireEvent.click(screen.getByTestId("installed-provider-add-account-local-custom"));
    await waitFor(() =>
      expect(localInstall).toHaveBeenLastCalledWith(
        "D:\\Providers\\provider.json",
        null,
        null,
        true,
        null,
        null
      )
    );
  });

  test("source_page_renders_the_source_manager_and_preserves_empty_sources", () => {
    const onRegistrySettingsChange = vi.fn();
    const onBackToAddProvider = vi.fn();
    const view = renderRemoteProviderSettings({
      view: "sources",
      onRegistrySettingsChange,
      onBackToAddProvider
    });

    expect(screen.getByTestId("provider-source-page")).toBeInTheDocument();
    expect(screen.queryByTestId("add-provider-page")).toBeNull();
    expect(screen.queryByTestId("installed-providers-section")).toBeNull();
    expect(screen.getByTestId("remote-provider-url-input")).toHaveValue(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL
    );
    expect(screen.getByTestId("registry-source-item-official")).toBeInTheDocument();
    fireEvent.click(screen.getByTestId("back-to-add-provider"));
    expect(onBackToAddProvider).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByTestId("add-provider-source"));
    expect(onRegistrySettingsChange).toHaveBeenCalledTimes(1);
    const next = onRegistrySettingsChange.mock.calls[0][0] as RemoteProviderRegistrySettings;
    expect(next.sources).toHaveLength(2);
    expect(next.sources?.[0]).toMatchObject({
      id: "official",
      url: DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      enabled: true
    });
    expect(next.sources?.[1]).toMatchObject({ url: "", enabled: true });
    view.unmount();

    const empty = renderRemoteProviderSettings({
      view: "sources",
      registrySettings: {
        registryUrl: null,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: []
      }
    });
    expect(screen.getByTestId("provider-source-empty")).toBeInTheDocument();
    expect(screen.queryByTestId("registry-source-item-official")).toBeNull();
    empty.unmount();
  });

  test("source_page_keeps_raw_draft_values_and_counts_inferred_legacy_accounts", async () => {
    const rawAlpha = source({
      id: "alpha",
      name: "Alpha Source  ",
      url: "https://example.com/alpha/registry.json "
    });
    const legacy: RemoteProviderConfig = {
      ...installedProvider,
      id: "legacy-kimi",
      name: "Legacy",
      installSource: null
    };
    const rendered = renderRemoteProviderSettings({
      registrySettings: {
        registryUrl: rawAlpha.url,
        providerProxyUrl: null,
        autoUpdate: true,
        sources: [rawAlpha]
      },
      installedProviders: [legacy],
      installedManifests: { "legacy-kimi": kimiManifest },
      onPreviewRegistry: vi.fn(async () => catalogResult([catalogEntry()]))
    });

    expect(
      await screen.findByTestId("provider-catalog-entry-alpha-kimi-coding")
    ).toBeInTheDocument();
    const legacyCard = screen.getByTestId("installed-provider-legacy-kimi");
    expect(
      within(legacyCard).queryByTestId("installed-provider-source-warning-legacy-kimi")
    ).toBeNull();

    rerenderRemoteProviderSettings(rendered, { view: "sources" });
    expect(screen.getByTestId("provider-source-page")).toBeInTheDocument();
    expect(screen.getByTestId("provider-source-name-alpha")).toHaveValue("Alpha Source  ");
    expect(screen.getByTestId("remote-provider-url-input")).toHaveValue(
      "https://example.com/alpha/registry.json "
    );
    // The unique URL match inferred on the Add page also counts toward source
    // management's linked accounts even though no origin was written to config.
    expect(screen.getByTestId("registry-source-account-count-alpha")).toHaveTextContent(
      "1 account"
    );
    expect(screen.getByTestId("registry-source-provider-count-alpha")).toHaveTextContent(
      "1 provider"
    );
  });

  test("chinese_copy_covers_update_confirmation_and_removed_source_relink", async () => {
    const second = { ...installedProvider, id: "kimi-personal", name: "Personal" };
    const updateView = renderRemoteProviderSettings(
      {
        installedProviders: [installedProvider, second],
        installedManifests: {
          "kimi-coding": kimiManifest,
          "kimi-personal": kimiManifest
        },
        updateInfo: {
          "kimi-coding": {
            id: "kimi-coding",
            available: true,
            newChecksum: "sha256:new",
            newVersion: "1.1.0",
            checkedAt: "2026-12-10T00:00:00Z"
          },
          "kimi-personal": {
            id: "kimi-personal",
            available: false,
            newChecksum: null,
            error: "网络超时"
          }
        }
      },
      "zh-CN"
    );
    expect(await screen.findByTestId("installed-provider-update-error-kimi-personal")).toHaveTextContent(
      "账号名称 · Personal：更新检查失败。网络超时"
    );
    expect(screen.getByPlaceholderText("搜索提供方")).toBeInTheDocument();
    expect(screen.getByTestId("provider-catalog-source-filter")).toHaveAttribute(
      "aria-label",
      "来源"
    );
    fireEvent.click(screen.getByTestId("installed-provider-apply-update-kimi-coding"));
    const dialog = screen.getByTestId("apply-updates-dialog");
    expect(
      within(dialog).getByRole("heading", { name: "应用提供方更新" })
    ).toBeInTheDocument();
    expect(
      within(dialog).getByText("更新这组账号中的 1 个账号？账号设置保持不变。")
    ).toBeInTheDocument();
    expect(within(dialog).getByTestId("confirm-apply-updates")).toHaveTextContent(
      "应用 1 个更新"
    );
    expect(within(dialog).getByText("账号名称 · Work")).toBeInTheDocument();
    fireEvent.click(within(dialog).getByTestId("cancel-apply-updates"));
    expect(screen.queryByTestId("apply-updates-dialog")).toBeNull();
    updateView.unmount();

    const teamSource = source({
      id: "team",
      name: "Team Registry",
      url: "https://example.com/team/registry.json"
    });
    renderRemoteProviderSettings(
      {
        registrySettings: {
          registryUrl: teamSource.url,
          providerProxyUrl: null,
          autoUpdate: true,
          sources: [teamSource]
        },
        installedProviders: [installedProvider],
        installedManifests: kimiManifests,
        onPreviewRegistry: vi.fn(async () => catalogResult([]))
      },
      "zh-CN"
    );
    const card = await screen.findByTestId("installed-provider-kimi-coding");
    const warning = within(card).getByTestId("installed-provider-source-warning-kimi-coding");
    expect(warning).toHaveTextContent("来源已移除");
    expect(warning).toHaveTextContent(
      "这组账号对应的来源已被移除。仍可手动更新；可以恢复来源，或将账号重新关联到其他来源。"
    );
    expect(within(card).queryByText("可用")).toBeNull();
    expect(within(card).getByTestId("installed-provider-restore-source-kimi-coding")).toHaveTextContent(
      "恢复来源"
    );
    const relink = within(card).getByTestId("installed-provider-migrate-kimi-coding");
    expect(relink).toHaveTextContent("重新关联");
    fireEvent.click(relink);
    const relinkDialog = screen.getByTestId("relink-source-dialog");
    expect(
      within(relinkDialog).getByRole("heading", { name: "重新关联提供方来源" })
    ).toBeInTheDocument();
    expect(
      within(relinkDialog).getByText("其他来源中没有可验证的此提供方清单。")
    ).toBeInTheDocument();
    expect(
      within(relinkDialog).getByText("新提供方脚本可以访问这些账号已配置的凭据。")
    ).toBeInTheDocument();
  });
});
