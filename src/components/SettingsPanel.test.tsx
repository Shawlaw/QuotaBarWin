import { useState } from "react";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, vi } from "vitest";
import { SettingsPanel } from "./SettingsPanel";
import { I18nProvider } from "../i18n";
import { DEFAULT_REMOTE_PROVIDER_REGISTRY_URL } from "../lib/defaults";
import type {
  AppConfig,
  ConfigStorageInfo,
  LocalApiStatus,
  ProviderSnapshot,
  QuotaWindow,
  RemoteProviderConfig,
} from "../types";
import type { AppUpdateInfo, UpdateInfo } from "../lib/api";

const apiMocks = vi.hoisted(() => {
  const state: { config: AppConfig | null } = { config: null };
  return {
    state,
    applyAppUpdate: vi.fn(async () => undefined),
    applyRemoteUpdate: vi.fn(async (id: string) => {
      if (state.config) {
        state.config = {
          ...state.config,
          providers: state.config.providers.map((provider) =>
            provider.id === id
              ? { ...provider, version: "1.1.0", updatedAt: "2026-06-18T09:30:00Z" }
              : provider
          ),
        };
      }
    }),
    checkAppUpdate: vi.fn(async () => ({
      configured: true,
      currentVersion: "1.0.3",
      available: true,
      version: "1.0.4",
      notesUrl: "https://example.com/releases/v1.0.4",
      downloaded: false,
    })),
    checkRemoteUpdates: vi.fn(async (): Promise<UpdateInfo[]> => [
      {
        id: "remote-kimi",
        available: true,
        newChecksum: "sha256:new",
        updateManifestUrl: "https://example.com/provider.json",
        currentVersion: "1.0.0",
        newVersion: "1.1.0",
        checkedAt: "2026-06-18T09:00:00Z",
      },
    ]),
    downloadAppUpdate: vi.fn(async () => ({
      configured: true,
      currentVersion: "1.0.3",
      available: true,
      version: "1.0.4",
      notesUrl: "https://example.com/releases/v1.0.4",
      downloaded: true,
    })),
    getAppUpdateStatus: vi.fn(async () => ({
      configured: true,
      currentVersion: "1.0.3",
      available: false,
      version: null,
      notesUrl: null,
      downloaded: false,
    })),
    getLocalApiAccessToken: vi.fn(async () => ({ token: "x".repeat(32) })),
    getLocalApiStatus: vi.fn<() => Promise<LocalApiStatus>>(
      () => new Promise<never>(() => undefined),
    ),
    getManagedSecretsEncryptionStatus: vi.fn<() => Promise<never>>(
      () => new Promise<never>(() => undefined),
    ),
    enableManagedSecretsEncryption: vi.fn(async () => 0),
    disableManagedSecretsEncryption: vi.fn(async () => 0),
    dismissManagedSecretsEncryptionPrompt: vi.fn(async () => undefined),
    getConfig: vi.fn(async () => state.config),
    devPreviewCloneSource: vi.fn(async () => ({
      sourceDir: "C:\Users\tester\AppData\Roaming\QuotaBarWin",
      fromPortableProcess: false,
    })),
    devCloneReleaseConfig: vi.fn(async () => ({
      sourceDir: "C:\Users\tester\AppData\Roaming\QuotaBarWin",
      fromPortableProcess: false,
    })),
    devRestartApp: vi.fn(async () => undefined),
    sendTestNotification: vi.fn(async () => ({
      toast: { status: "skipped", detail: "disabled" },
      webhook: { status: "skipped", detail: "disabled" },
    })),
    listenForAppUpdateStatus: vi.fn(async () => () => undefined),
    getInstalledRemoteProviderManifest: vi.fn(async (id: string) => ({
      schemaVersion: 1,
      id,
      displayName: "Remote Kimi",
      runtime: "node",
      entry: "provider.cjs",
      requiredEnvVars: ["KIMI_API_KEY"],
      output: "provider-snapshot-v1",
      parameters: [
        {
          name: "KIMI_API_KEY",
          label: "Kimi API Key",
          kind: "secret",
          required: true,
          defaultValue: "${secret:KIMI_API_KEY}",
          description: "Used to read Kimi coding quota."
        }
      ]
    })),
    getProviderSetup: vi.fn(async (providerId: string) => ({
      providerId,
      providerType: "catalog-kimi",
      displayName: "Catalog Kimi",
      setupState: "pending",
      fields: [],
      hasUnknownEnvVars: false,
      canAutoDetect: true,
    })),
    installRemoteProviderRegistry: vi.fn(async () => ({
      installed: [],
      skipped: [],
      failed: [],
    })),
    listLocalApiNetworkInterfaces: vi.fn(() => new Promise<never>(() => undefined)),
    installRemoteProviderManifest: vi.fn(async (url: string) => {
      const provider: RemoteProviderConfig = {
        id: "catalog-kimi",
        name: "Catalog Kimi",
        enabled: true,
        kind: "remote",
        version: "1.0.0",
        manifestUrl: url,
        sourceUrl: "https://example.com/catalog-kimi/provider.cjs",
        runtime: "node",
        autoUpdate: true,
        updateIntervalSeconds: 3600,
        timeoutSeconds: 30,
      };
      if (state.config) {
        state.config = {
          ...state.config,
          providers: [...state.config.providers, provider],
        };
      }
      return provider;
    }),
    migrateRemoteProvidersToRegistry: vi.fn(async () => ({
      migrated: ["remote-kimi"],
      skipped: [],
      failed: [],
    })),
    openAppUpdateNotes: vi.fn(async () => undefined),
    fetchAppUpdateNotes: vi.fn(async () => "## [1.0.4]\n\n- Mocked in-app release notes.\n"),
    openRemoteProviderGuide: vi.fn(async () => undefined),
    previewRemoteProviderRegistry: vi.fn(async () => ({
      entries: [
        {
          id: "catalog-kimi",
          displayName: "Catalog Kimi",
          version: "1.0.0",
          description: "Catalog provider",
          providerUrl: "https://example.com/catalog-kimi/provider.json",
          checksum: "sha256:manifest",
          installed: false,
          error: null,
        },
      ],
      fromCache: false,
      cachedAt: null,
      refreshError: null,
    })),
    removeRemoteProvider: vi.fn(async (id: string) => {
      if (state.config) {
        state.config = {
          ...state.config,
          providers: state.config.providers.filter((provider) => provider.id !== id),
        };
      }
    }),
    saveProviderSetup: vi.fn(async () => undefined),
    setLocalApiAccessToken: vi.fn(async () => ({ token: "x".repeat(32) })),
    testProviderSetup: vi.fn(async () => ({ success: true, provider: null })),
  };
});

vi.mock("../lib/api", () => apiMocks);

afterEach(() => {
  vi.restoreAllMocks();
  apiMocks.state.config = null;
});

const remoteProvider: RemoteProviderConfig = {
  id: "remote-kimi",
  name: "Remote Kimi",
  enabled: true,
  kind: "remote",
  version: "1.0.0",
  manifestUrl: "https://example.com/provider.json",
  sourceUrl: "https://example.com/provider.cjs",
  providerDir: "C:\\Users\\tester\\AppData\\Roaming\\QuotaBarWin\\providers\\remote\\remote-kimi",
  runtime: "node",
  resolvedRuntime: "C:\\Program Files\\nodejs\\node.exe",
  proxyUrl: null,
  autoUpdate: true,
  updateIntervalSeconds: 3600,
  timeoutSeconds: 30,
  trustedChecksum: "sha256:abcdef1234567890",
  installedAt: "2026-06-18T08:00:00Z",
  updatedAt: "2026-06-18T08:10:00Z",
  lastCheckedAt: "2026-06-18T08:20:00Z",
  windowLabelOverrides: {
    weekly: "Weekly limit",
  },
  visibleWindowIds: ["weekly"],
  envVars: {
    KIMI_API_KEY: "${secret:KIMI_API_KEY}",
  },
};

type MockRemoteUpdate = Awaited<ReturnType<typeof apiMocks.checkRemoteUpdates>>[number];

const remoteUpdate: MockRemoteUpdate = {
  id: "remote-kimi",
  available: true,
  newChecksum: "sha256:new",
  updateManifestUrl: "https://example.com/provider.json",
  currentVersion: "1.0.0",
  newVersion: "1.1.0",
  checkedAt: "2026-06-18T09:00:00Z",
};

// A result that points at another manifest address (for example a registry
// entry that advertises the same Provider id from a different source). Both
// update entries must ignore it for an account saved against another manifest.
const crossAddressUpdate: MockRemoteUpdate = {
  ...remoteUpdate,
  updateManifestUrl: "https://registry.example.com/kimi/provider.json",
};

const configStorageInfo: ConfigStorageInfo = {
  mode: "app-data",
  configPath:
    "C:\\Users\\tester\\AppData\\Roaming\\QuotaBarWin\\config.quotaBarWin.json",
  configDir: "C:\\Users\\tester\\AppData\\Roaming\\QuotaBarWin",
  appDataConfigPath:
    "C:\\Users\\tester\\AppData\\Roaming\\QuotaBarWin\\config.quotaBarWin.json",
  portableConfigPath: "C:\\Tools\\QuotaBarWin\\config.quotaBarWin.json",
  portableMarkerPath: "C:\\Tools\\QuotaBarWin\\quotabarwin.portable",
};

function configWithProviders(providers: AppConfig["providers"]): AppConfig {
  return {
    schemaVersion: 17,
    logMaxBytes: 10 * 1024 * 1024,
    logQuotaData: false,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "system",
    networkProxy: null,
    remoteProviderRegistry: {
      registryUrl: DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      providerProxyUrl: null,
      autoUpdate: true,
    },
    providers,
  };
}

function quotaWindow(id: string, label: string): QuotaWindow {
  return {
    id,
    label,
    used: null,
    limit: null,
    usedPercent: null,
    remainingPercent: null,
    resetAt: null,
    confidence: "unknown",
  };
}

function providerSnapshot(
  id: string,
  windows: QuotaWindow[],
): ProviderSnapshot {
  return {
    id,
    name: id,
    status: "ok",
    source: "remote",
    updatedAt: "2026-06-14T00:00:00Z",
    windows,
  };
}

function renderSettings(
  initialConfig = configWithProviders([remoteProvider]),
  snapshotProviders: ProviderSnapshot[] = [],
  storageInfo: ConfigStorageInfo | null = configStorageInfo,
  onSave: () => Promise<AppConfig | void> = async () => undefined,
  navigation: {
    closeRequest?: number;
    appUpdateFocusRequest?: number;
    onAppUpdateFocusHandled?: () => void;
    onAppUpdateStatusChange?: (info: AppUpdateInfo) => void;
    initialProviderSettingsView?: "main" | "add";
    onRequestClose?: () => void;
  } = {},
  onReload: () => Promise<AppConfig | void> = async () => undefined,
) {
  apiMocks.state.config = initialConfig;

  function Harness() {
    const [config, setConfig] = useState(initialConfig);
    function handleChange(next: AppConfig) {
      apiMocks.state.config = next;
      setConfig(next);
    }
    return (
      <I18nProvider language="en">
        <SettingsPanel
          appVersion="1.0.5-test"
          config={config}
          configStorageInfo={storageInfo}
          isConfigStorageBusy={false}
          isSaving={false}
          onChange={handleChange}
          onOpenConfigFolder={async () => undefined}
          onResetConfig={async () => undefined}
          onSave={onSave}
          onReload={onReload}
          onSetPortableMode={() => undefined}
          onPersistedConfigChanged={handleChange}
          onRequestClose={navigation.onRequestClose ?? (() => undefined)}
          closeRequest={navigation.closeRequest ?? 0}
          settingsHomeRequest={0}
          appUpdateFocusRequest={navigation.appUpdateFocusRequest ?? 0}
          onAppUpdateFocusHandled={navigation.onAppUpdateFocusHandled ?? (() => undefined)}
          onAppUpdateStatusChange={navigation.onAppUpdateStatusChange ?? (() => undefined)}
          initialProviderSettingsView={navigation.initialProviderSettingsView ?? "main"}
          snapshotProviders={snapshotProviders}
        />
      </I18nProvider>
    );
  }

  return render(<Harness />);
}

// The settings page lands on the Providers category; controls in other
// categories need the left navigation clicked first, exactly like a user.
function switchSettingsCategory(category: string) {
  fireEvent.click(screen.getByTestId(`settings-nav-${category}`));
}

test("settings_renders_registry_and_remote_provider_metadata", async () => {
  renderSettings();

  expect(screen.getByRole("button", { name: "Add Provider" })).toBeInTheDocument();
  expect(screen.getByText("Remote Kimi")).toBeInTheDocument();
  expect(screen.getByText("1.0.0")).toBeInTheDocument();

  fireEvent.click(screen.getByTestId("edit-provider-remote-kimi"));

  expect(screen.getByText(/Version: 1.0.0/)).toBeInTheDocument();
  expect(screen.getByText(/Runtime: node/)).toBeInTheDocument();
  expect(screen.getByText(/Manifest:/)).toHaveTextContent("https://example.com/provider.json");
  expect(
    screen.getByText(/For multiple accounts, keep the left side as the script env var/)
  ).toBeInTheDocument();
  expect(await screen.findByText("Kimi API Key")).toBeInTheDocument();
  expect(screen.getByText(/Default: \$\{secret:KIMI_API_KEY\}/)).toBeInTheDocument();
});

test("settings_keeps_provider_metadata_and_actions_in_their_header_groups", () => {
  renderSettings(configWithProviders([{ ...remoteProvider, setupState: "unverified" }]));

  const provider = screen.getByTestId("settings-provider-remote-kimi");
  const metadata = provider.querySelector(".settings-provider__meta");
  const controls = provider.querySelector(".settings-provider__controls");

  expect(metadata).toHaveTextContent("1.0.0");
  expect(metadata).toHaveTextContent("Unverified");
  expect(controls).toContainElement(screen.getByTestId("setup-provider-remote-kimi"));
  expect(controls).toContainElement(screen.getByTestId("edit-provider-remote-kimi"));
  expect(controls).toContainElement(screen.getByTestId("more-provider-remote-kimi"));
});

test("settings_does_not_replay_a_close_request_when_the_provider_catalog_mounts", async () => {
  const onRequestClose = vi.fn();
  renderSettings(
    configWithProviders([]),
    [],
    configStorageInfo,
    async () => undefined,
    {
      closeRequest: 1,
      initialProviderSettingsView: "add",
      onRequestClose,
    },
  );

  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  await waitFor(() => expect(apiMocks.previewRemoteProviderRegistry).toHaveBeenCalled());
  expect(onRequestClose).not.toHaveBeenCalled();
});

test("settings_checks_and_applies_signed application updates", async () => {
  renderSettings();
  switchSettingsCategory("app-update");

  expect(screen.getByText("Current version: 1.0.5-test")).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Check for updates" }));
  expect((await screen.findAllByText("QuotaBarWin 1.0.4 is available.")).length).toBeGreaterThan(0);

  fireEvent.click(screen.getByRole("button", { name: "Release notes" }));
  await waitFor(() =>
    expect(apiMocks.openAppUpdateNotes).toHaveBeenCalledWith(
      "https://example.com/releases/v1.0.4"
    )
  );

  fireEvent.click(screen.getByRole("button", { name: "Download and restart to update" }));
  await waitFor(() => expect(apiMocks.downloadAppUpdate).toHaveBeenCalledTimes(1));
  await waitFor(() => expect(apiMocks.applyAppUpdate).toHaveBeenCalledTimes(1));
  expect(apiMocks.checkAppUpdate).toHaveBeenCalledTimes(1);
});

test("manual application update checks notify the owning main window directly", async () => {
  const onAppUpdateStatusChange = vi.fn();
  renderSettings(configWithProviders([remoteProvider]), [], configStorageInfo, async () => undefined, {
    onAppUpdateStatusChange,
  });
  switchSettingsCategory("app-update");

  fireEvent.click(screen.getByRole("button", { name: "Check for updates" }));

  await waitFor(() =>
    expect(onAppUpdateStatusChange).toHaveBeenCalledWith(
      expect.objectContaining({ available: true, version: "1.0.4" }),
    ),
  );
});

test("settings_saves_the_application_update_auto_check_toggle", async () => {
  renderSettings();
  switchSettingsCategory("app-update");

  const toggle = screen.getByTestId("app-update-auto-check") as HTMLInputElement;
  expect(toggle.checked).toBe(true);
  fireEvent.click(toggle);

  await waitFor(() => expect(apiMocks.state.config?.appUpdate?.autoCheck).toBe(false));
});

test("settings_toggles_provider_tray_visibility", async () => {
  renderSettings();

  fireEvent.click(screen.getByTestId("edit-provider-remote-kimi"));
  const trayToggle = await screen.findByTestId("provider-show-in-tray-remote-kimi");
  expect(trayToggle).toBeChecked();

  fireEvent.click(trayToggle);

  expect(apiMocks.state.config?.providers[0].showInTray).toBe(false);
});

test("settings_toggles_provider_notifications", async () => {
  renderSettings();

  fireEvent.click(screen.getByTestId("edit-provider-remote-kimi"));
  const notificationsToggle = await screen.findByTestId(
    "provider-notifications-enabled-remote-kimi",
  );
  expect(notificationsToggle).toBeChecked();

  fireEvent.click(notificationsToggle);

  expect(apiMocks.state.config?.providers[0].notificationsEnabled).toBe(false);
});

test("settings_toggles_provider_screenshot_inclusion", async () => {
  renderSettings();

  fireEvent.click(screen.getByTestId("edit-provider-remote-kimi"));
  const screenshotToggle = await screen.findByTestId(
    "provider-show-in-screenshot-remote-kimi",
  );
  expect(screenshotToggle).toBeChecked();

  fireEvent.click(screenshotToggle);

  expect(apiMocks.state.config?.providers[0].showInScreenshot).toBe(false);
});

test("settings_edits_local_log_limit_in_megabytes", () => {
  renderSettings();
  switchSettingsCategory("advanced");

  const input = screen.getByTestId("log-max-size-input");
  expect(input).toHaveValue(10);

  fireEvent.change(input, { target: { value: "25" } });

  expect(apiMocks.state.config?.logMaxBytes).toBe(25 * 1024 * 1024);
});

test("settings_confirms_before_enabling_quota_data_logging", () => {
  const confirm = vi.spyOn(window, "confirm");
  renderSettings();
  switchSettingsCategory("advanced");

  const checkbox = screen.getByRole("checkbox", { name: "Log refreshed quota data" });
  fireEvent.click(checkbox);

  expect(confirm).not.toHaveBeenCalled();
  expect(screen.getByRole("dialog", { name: "Enable quota data logging?" })).toBeInTheDocument();
  expect(apiMocks.state.config?.logQuotaData).toBe(false);

  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

  expect(screen.queryByRole("dialog", { name: "Enable quota data logging?" })).not.toBeInTheDocument();
  expect(apiMocks.state.config?.logQuotaData).toBe(false);

  fireEvent.click(checkbox);
  fireEvent.click(screen.getByRole("button", { name: "Enable logging" }));

  expect(apiMocks.state.config?.logQuotaData).toBe(true);

  fireEvent.click(screen.getByRole("checkbox", { name: "Log refreshed quota data" }));

  expect(apiMocks.state.config?.logQuotaData).toBe(false);
  expect(confirm).not.toHaveBeenCalled();
});

test("settings_add_provider_page_installs_catalog_provider", async () => {
  renderSettings(configWithProviders([]));

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));

  expect(screen.getByTestId("add-provider-page")).toBeInTheDocument();
  await screen.findByText("Catalog Kimi");
  fireEvent.click(screen.getByRole("button", { name: "Install" }));

  await waitFor(() =>
    expect(apiMocks.installRemoteProviderManifest).toHaveBeenCalledWith(
      "https://example.com/catalog-kimi/provider.json",
      "sha256:manifest",
      null,
      true,
      "https://raw.githubusercontent.com/Shawlaw/QuotaBarWin/main/examples/remote-providers/registry.json",
      null,
    ),
  );

  expect(await screen.findByTestId("provider-setup-page")).toBeInTheDocument();
  fireEvent.click(await screen.findByRole("button", { name: "Back" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  expect(await screen.findByTestId("installed-provider-catalog-kimi")).toBeInTheDocument();
});

test("providers_configure_opens_setup_and_back_returns_to_providers", async () => {
  renderSettings(configWithProviders([remoteProvider]));

  // Configuration lives on the first-level Providers page now; the Add page
  // only installs and groups accounts.
  expect(screen.getByTestId("providers-settings-section")).toBeInTheDocument();
  fireEvent.click(await screen.findByTestId("setup-provider-remote-kimi"));

  expect(await screen.findByTestId("provider-setup-page")).toBeInTheDocument();
  await screen.findByRole("button", { name: "Back" });
  fireEvent.click(screen.getByRole("button", { name: "Back" }));

  expect(await screen.findByTestId("providers-settings-section")).toBeInTheDocument();
  expect(screen.queryByTestId("provider-setup-page")).not.toBeInTheDocument();
});

test("providers_toggles_a_provider_enabled_state_on_the_first_level_page", () => {
  renderSettings(configWithProviders([remoteProvider]));

  const provider = screen.getByTestId("settings-provider-remote-kimi");
  const enabled = within(provider).getAllByRole("checkbox")[0];
  expect(enabled).toBeChecked();
  expect(apiMocks.state.config?.providers[0].enabled).toBe(true);

  fireEvent.click(enabled);
  expect(apiMocks.state.config?.providers[0].enabled).toBe(false);
  expect(screen.getByTestId("fixed-save-bar")).toHaveTextContent("Unsaved changes");

  fireEvent.click(within(provider).getAllByRole("checkbox")[0]);
  expect(apiMocks.state.config?.providers[0].enabled).toBe(true);
});

test("providers_removes_an_installed_provider_after_confirmation", async () => {
  apiMocks.removeRemoteProvider.mockClear();
  const catalogProvider: RemoteProviderConfig = {
    ...remoteProvider,
    id: "catalog-kimi",
    name: "Catalog Kimi",
    manifestUrl: "https://example.com/catalog-kimi/provider.json",
  };
  renderSettings(configWithProviders([catalogProvider]));

  expect(screen.getByTestId("settings-provider-catalog-kimi")).toBeInTheDocument();
  fireEvent.click(screen.getByTestId("more-provider-catalog-kimi"));
  fireEvent.click(screen.getByTestId("remove-provider-catalog-kimi"));

  const dialog = await screen.findByRole("dialog", {
    name: "Remove provider Catalog Kimi?",
  });
  expect(apiMocks.removeRemoteProvider).not.toHaveBeenCalled();
  expect(within(dialog).getByTestId("remove-managed-secrets")).toBeChecked();
  fireEvent.click(within(dialog).getByTestId("confirm-remove-provider"));

  await waitFor(() =>
    expect(apiMocks.removeRemoteProvider).toHaveBeenCalledWith("catalog-kimi", true),
  );
  await waitFor(() =>
    expect(screen.queryByTestId("settings-provider-catalog-kimi")).not.toBeInTheDocument(),
  );
  expect(screen.getByText("Provider removed")).toBeInTheDocument();
  expect(
    screen.getByText("No providers yet. Add one to start monitoring quota."),
  ).toBeInTheDocument();

  // The Add page is derived from the live config: the removed account leaves
  // the installed section and the catalog row returns to its install state.
  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  await waitFor(() =>
    expect(screen.queryByTestId("installed-provider-catalog-kimi")).not.toBeInTheDocument(),
  );
  expect(screen.getByText("No remote providers installed")).toBeInTheDocument();
  // With the instance gone, the catalog row falls back to showing its entry id.
  expect(await screen.findByText("catalog-kimi")).toBeInTheDocument();
  expect(screen.queryByText("1 account")).not.toBeInTheDocument();
});

test("custom_manifest_install_finishes_setup_back_on_the_add_page", async () => {
  renderSettings(configWithProviders([]));

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  fireEvent.change(screen.getByTestId("remote-provider-manifest-url-input"), {
    target: { value: "D:\\Providers\\provider.json" },
  });
  fireEvent.click(screen.getByTestId("install-remote-provider-manifest"));

  await waitFor(() =>
    expect(apiMocks.installRemoteProviderManifest).toHaveBeenCalledWith(
      "D:\\Providers\\provider.json",
      null,
      null,
      true,
      null,
      null,
    ),
  );

  expect(await screen.findByTestId("provider-setup-page")).toBeInTheDocument();
  fireEvent.click(await screen.findByRole("button", { name: "Save and test" }));
  fireEvent.click(await screen.findByRole("button", { name: "Done" }));

  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  expect(await screen.findByTestId("installed-provider-catalog-kimi")).toBeInTheDocument();
});

const catalogManifestUrl = "https://example.com/catalog-kimi/provider.json";

// Installed cards only settle once the selected manifests have loaded: before
// that the card falls back to the instance id and the rendered node may be
// replaced. Wait for the manifest display name, then return the live node.
async function installedCard(firstId: string): Promise<HTMLElement> {
  await waitFor(() => {
    const card = screen.getByTestId(`installed-provider-${firstId}`);
    expect(card.querySelector("strong")).toHaveTextContent("Remote Kimi");
  });
  return screen.getByTestId(`installed-provider-${firstId}`);
}

test("add_provider_page_aggregates_same_manifest_accounts_into_one_card", async () => {
  const preview = apiMocks.previewRemoteProviderRegistry;
  preview.mockClear();
  apiMocks.checkRemoteUpdates.mockClear();
  const otherManifestUrl = "D:\\Providers\\other-provider.json";
  renderSettings(configWithProviders([
    { ...remoteProvider, name: "Work", manifestUrl: catalogManifestUrl },
    { ...remoteProvider, id: "remote-kimi-2", name: "Personal", manifestUrl: catalogManifestUrl },
    { ...remoteProvider, id: "remote-kimi-3", name: "Other", manifestUrl: otherManifestUrl },
  ]));
  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  const installed = await screen.findByTestId("installed-providers-section");
  const work = await installedCard("remote-kimi");
  const other = await installedCard("remote-kimi-3");
  expect(installed).toContainElement(work);
  expect(installed).toContainElement(other);

  // Two accounts saved against one manifest collapse into the first account's
  // card; another saved manifest with the same Provider id stays separate.
  expect(within(installed).queryByTestId("installed-provider-remote-kimi-2")).toBeNull();
  expect(within(work).getByText("2 accounts")).toBeVisible();
  expect(within(other).getByText("1 account")).toBeVisible();
  expect(within(installed).getByText("3 installed accounts")).toBeVisible();

  // Account names and every per-account control belong to the first-level
  // Providers page now; the add page card only aggregates the counts.
  expect(within(installed).queryByText(/Account name/)).toBeNull();
  expect(within(installed).queryByText("Work")).toBeNull();
  expect(within(installed).queryByText("Personal")).toBeNull();
  expect(within(installed).queryByTestId("installed-provider-enabled-remote-kimi")).toBeNull();
  expect(within(installed).queryByTestId("installed-provider-setup-remote-kimi")).toBeNull();
  expect(within(installed).queryByTestId("installed-provider-remove-remote-kimi")).toBeNull();
  expect(within(work).getByTestId("installed-provider-add-account-remote-kimi")).toBeEnabled();
  expect(within(other).getByTestId("installed-provider-add-account-remote-kimi-3")).toBeEnabled();
  expect(within(work).queryByTestId("installed-provider-apply-update-remote-kimi")).toBeNull();
  expect(within(installed).queryByText("Up to date")).toBeNull();

  expect(preview).toHaveBeenCalledWith(DEFAULT_REMOTE_PROVIDER_REGISTRY_URL, null, false);
  const refresh = screen.getByTestId("installed-providers-check-updates");
  expect(refresh).toHaveTextContent("Refresh list and check for updates");
  // Every account in the fixture reports a result; only the first account of
  // the first manifest has an update.
  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, updateManifestUrl: catalogManifestUrl },
    {
      ...remoteUpdate,
      id: "remote-kimi-2",
      available: false,
      newChecksum: null,
      updateManifestUrl: null,
      newVersion: "1.0.0",
    },
    {
      ...remoteUpdate,
      id: "remote-kimi-3",
      available: false,
      newChecksum: null,
      updateManifestUrl: null,
      newVersion: "1.0.0",
    },
  ]);
  fireEvent.click(refresh);
  await waitFor(() => expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledWith(true));
  await waitFor(() =>
    expect(preview).toHaveBeenLastCalledWith(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
      true,
    ),
  );
  expect(await screen.findByText("1 update(s) available")).toBeInTheDocument();
  expect(
    await within(work).findByTestId("installed-provider-apply-update-remote-kimi"),
  ).toBeEnabled();
  expect(
    within(other).queryByTestId("installed-provider-apply-update-remote-kimi-3"),
  ).toBeNull();
});

test("add_provider_page_checks_saved_manifests_and_confirms_only_updated_accounts", async () => {
  apiMocks.checkRemoteUpdates.mockClear();
  apiMocks.applyRemoteUpdate.mockClear();
  renderSettings(configWithProviders([
    { ...remoteProvider, name: "Work", manifestUrl: catalogManifestUrl },
    { ...remoteProvider, id: "remote-kimi-2", name: "Personal", manifestUrl: catalogManifestUrl },
  ]));
  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  let card = await installedCard("remote-kimi");
  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, updateManifestUrl: catalogManifestUrl },
    {
      ...remoteUpdate,
      id: "remote-kimi-2",
      available: false,
      newChecksum: null,
      updateManifestUrl: null,
      newVersion: "1.0.0",
    },
  ]);

  fireEvent.click(screen.getByTestId("installed-providers-check-updates"));
  await waitFor(() => expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledWith(true));
  expect(await screen.findByText("1 update(s) available")).toBeInTheDocument();
  const apply = await within(card).findByTestId(
    "installed-provider-apply-update-remote-kimi",
  );
  expect(apply).toHaveTextContent("Update provider");

  // The catalog hint opens the same confirmation for the account from this
  // manifest instead of focusing a per-account row button.
  fireEvent.click(screen.getByRole("button", { name: /Updates for 1 account/ }));
  let dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  expect(within(dialog).getByText(/Account name · Work/)).toBeVisible();
  expect(within(dialog).queryByText(/Account name · Personal/)).toBeNull();
  expect(within(dialog).getByTestId("confirm-apply-updates")).toHaveTextContent(
    "Apply 1 update",
  );
  fireEvent.click(within(dialog).getByTestId("cancel-apply-updates"));
  expect(screen.queryByRole("dialog", { name: "Apply provider updates" })).toBeNull();
  expect(apiMocks.applyRemoteUpdate).not.toHaveBeenCalled();

  fireEvent.click(apply);
  dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  expect(within(dialog).getByText(/Account name · Work/)).toBeVisible();
  expect(within(dialog).queryByText(/Account name · Personal/)).toBeNull();
  fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));

  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledWith(
      "remote-kimi",
      catalogManifestUrl,
    ),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  await waitFor(() =>
    expect(
      within(card).queryByTestId("installed-provider-apply-update-remote-kimi"),
    ).toBeNull(),
  );
  expect(card).toHaveTextContent("1.1.0");
  expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledTimes(1);
});

test("add_provider_page_keeps_accounts_from_different_sources_in_separate_groups", async () => {
  apiMocks.checkRemoteUpdates.mockClear();
  apiMocks.applyRemoteUpdate.mockClear();
  const officialUrl = DEFAULT_REMOTE_PROVIDER_REGISTRY_URL;
  const alphaUrl = "https://example.com/alpha/registry.json";
  const kimiManifest = "https://example.com/kimi/provider.json";
  const linkedProvider = (
    id: string,
    name: string,
    registryId: string,
    registryName: string,
    registryUrl: string,
  ): RemoteProviderConfig => ({
    ...remoteProvider,
    id,
    name,
    manifestUrl: kimiManifest,
    installSource: {
      type: "registry",
      manifestId: "kimi",
      registryId,
      registryName,
      registryUrl,
    },
  });
  renderSettings({
    ...configWithProviders([
      linkedProvider("remote-kimi", "Work", "official", "Main", officialUrl),
      linkedProvider("remote-kimi-beta", "Beta", "alpha", "Alpha", alphaUrl),
    ]),
    remoteProviderRegistry: {
      registryUrl: officialUrl,
      providerProxyUrl: null,
      autoUpdate: true,
      sources: [
        {
          id: "official",
          name: "Main",
          url: officialUrl,
          providerProxyUrl: null,
          autoUpdate: true,
          enabled: true,
        },
        {
          id: "alpha",
          name: "Alpha",
          url: alphaUrl,
          providerProxyUrl: null,
          autoUpdate: true,
          enabled: true,
        },
      ],
    },
  });
  const catalogResult = {
    entries: [
      {
        id: "kimi",
        displayName: "Kimi",
        version: "1.0.0",
        description: "Kimi from a catalog",
        providerUrl: kimiManifest,
        checksum: "sha256:kimi",
        installed: false,
        error: null,
      },
    ],
    fromCache: false,
    cachedAt: null,
    refreshError: null,
  };
  const preview = apiMocks.previewRemoteProviderRegistry;
  preview.mockClear();
  preview
    .mockResolvedValueOnce(catalogResult)
    .mockResolvedValueOnce(catalogResult);

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  const officialCard = await installedCard("remote-kimi");
  const alphaCard = await installedCard("remote-kimi-beta");

  // The same manifest address installed from two configured sources stays as
  // two cards; grouping is by source + manifest address, not by id or URL alone.
  expect(within(officialCard).getByText("Main")).toBeVisible();
  expect(within(alphaCard).getByText("Alpha")).toBeVisible();
  expect(within(officialCard).getByText("1 account")).toBeVisible();
  expect(within(alphaCard).getByText("1 account")).toBeVisible();

  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, id: "remote-kimi", updateManifestUrl: kimiManifest },
    {
      ...remoteUpdate,
      id: "remote-kimi-beta",
      newChecksum: "sha256:new-beta",
      updateManifestUrl: kimiManifest,
    },
  ]);
  fireEvent.click(screen.getByTestId("installed-providers-check-updates"));
  expect(await screen.findByText("2 update(s) available")).toBeInTheDocument();
  expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledWith(true);

  // Applying from the first source's card only lists and applies its own
  // account; the same manifest in another source is untouched.
  fireEvent.click(
    await within(officialCard).findByTestId("installed-provider-apply-update-remote-kimi"),
  );
  let dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  expect(within(dialog).getByText(/Account name · Work/)).toBeVisible();
  expect(within(dialog).queryByText(/Beta/)).toBeNull();
  fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));
  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledWith("remote-kimi", kimiManifest),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledTimes(1);
  expect(
    await within(alphaCard).findByTestId("installed-provider-apply-update-remote-kimi-beta"),
  ).toBeEnabled();

  fireEvent.click(
    within(alphaCard).getByTestId("installed-provider-apply-update-remote-kimi-beta"),
  );
  dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  expect(within(dialog).getByText(/Account name · Beta/)).toBeVisible();
  expect(within(dialog).queryByText(/Work/)).toBeNull();
  fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));
  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenNthCalledWith(
      2,
      "remote-kimi-beta",
      kimiManifest,
    ),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledTimes(2);
});

test("add_provider_page_partial_check_failure_reports_counts_and_keeps_failed_account_retryable", async () => {
  apiMocks.checkRemoteUpdates.mockClear();
  apiMocks.applyRemoteUpdate.mockClear();
  renderSettings(configWithProviders([
    { ...remoteProvider, name: "Work", manifestUrl: catalogManifestUrl },
    { ...remoteProvider, id: "remote-kimi-2", name: "Personal", manifestUrl: catalogManifestUrl },
  ]));
  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  let card = await installedCard("remote-kimi");

  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, updateManifestUrl: catalogManifestUrl },
    {
      id: "remote-kimi-2",
      available: false,
      newChecksum: null,
      updateManifestUrl: null,
      error: "Provider manifest could not be fetched",
    },
  ]);
  fireEvent.click(screen.getByTestId("installed-providers-check-updates"));
  expect(
    await screen.findByText("1 update(s) available, 1 account check(s) failed"),
  ).toBeInTheDocument();
  const error = await within(card).findByTestId(
    "installed-provider-update-error-remote-kimi-2",
  );
  expect(error).toHaveAttribute("role", "alert");
  expect(error).toHaveTextContent(
    "Account name · Personal: update check failed. Provider manifest could not be fetched",
  );
  const refresh = screen.getByTestId("installed-providers-check-updates");
  expect(refresh).toBeEnabled();

  // The healthy account still has an update; the failed sibling is not offered
  // for update and its error is not hidden by applying the healthy one.
  fireEvent.click(
    within(card).getByTestId("installed-provider-apply-update-remote-kimi"),
  );
  let dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  expect(within(dialog).getByText(/Account name · Work/)).toBeVisible();
  expect(within(dialog).queryByText(/Personal/)).toBeNull();
  fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));
  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledWith(
      "remote-kimi",
      catalogManifestUrl,
    ),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  expect(
    within(card).getByTestId("installed-provider-update-error-remote-kimi-2"),
  ).toBeInTheDocument();
  expect(
    within(card).queryByTestId("installed-provider-apply-update-remote-kimi"),
  ).toBeNull();

  // The next check retries the failed account and replaces its error with the
  // newly available update; the failed check never blocks the retry.
  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    {
      ...remoteUpdate,
      available: false,
      newChecksum: null,
      updateManifestUrl: null,
      newVersion: "1.0.0",
    },
    {
      ...remoteUpdate,
      id: "remote-kimi-2",
      newChecksum: "sha256:new2",
      updateManifestUrl: catalogManifestUrl,
    },
  ]);
  fireEvent.click(refresh);
  expect(await screen.findByText("1 update(s) available")).toBeInTheDocument();
  await waitFor(() =>
    expect(
      within(card).queryByTestId("installed-provider-update-error-remote-kimi-2"),
    ).toBeNull(),
  );
  expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledTimes(2);
  expect(apiMocks.checkRemoteUpdates).toHaveBeenLastCalledWith(true);

  fireEvent.click(
    within(card).getByTestId("installed-provider-apply-update-remote-kimi"),
  );
  dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  expect(within(dialog).getByText(/Account name · Personal/)).toBeVisible();
  expect(within(dialog).queryByText(/Work/)).toBeNull();
  fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));
  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenNthCalledWith(
      2,
      "remote-kimi-2",
      catalogManifestUrl,
    ),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  await waitFor(() =>
    expect(
      within(card).queryByTestId("installed-provider-apply-update-remote-kimi"),
    ).toBeNull(),
  );
  card = screen.getByTestId("installed-provider-remote-kimi");
});

test("add_provider_page_batch_update_applies_only_group_members_and_keeps_failures_retryable", async () => {
  apiMocks.checkRemoteUpdates.mockClear();
  apiMocks.applyRemoteUpdate.mockClear();
  const otherManifestUrl = "https://example.com/deepseek/provider.json";
  renderSettings(configWithProviders([
    { ...remoteProvider, name: "Work", manifestUrl: catalogManifestUrl },
    { ...remoteProvider, id: "remote-kimi-2", name: "Personal", manifestUrl: catalogManifestUrl },
    { ...remoteProvider, id: "remote-kimi-3", name: "Other", manifestUrl: catalogManifestUrl },
    { ...remoteProvider, id: "remote-deepseek", name: "DeepSeek", manifestUrl: otherManifestUrl },
  ]));
  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  let kimiCard = await installedCard("remote-kimi");
  let deepseekCard = await installedCard("remote-deepseek");
  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, updateManifestUrl: catalogManifestUrl },
    { ...remoteUpdate, id: "remote-kimi-2", updateManifestUrl: catalogManifestUrl },
    {
      ...remoteUpdate,
      id: "remote-kimi-3",
      available: false,
      newChecksum: null,
      updateManifestUrl: null,
      newVersion: "1.0.0",
    },
    { ...remoteUpdate, id: "remote-deepseek", updateManifestUrl: otherManifestUrl },
  ]);
  fireEvent.click(screen.getByTestId("installed-providers-check-updates"));
  expect(await screen.findByText("3 update(s) available")).toBeInTheDocument();

  const kimiApply = await within(kimiCard).findByTestId(
    "installed-provider-apply-update-remote-kimi",
  );
  expect(kimiApply).toHaveTextContent("Update provider (2)");
  expect(
    within(deepseekCard).getByTestId("installed-provider-apply-update-remote-deepseek"),
  ).toHaveTextContent("Update provider");

  // Confirm the first group: the up-to-date sibling and the other group's
  // account are not part of the batch. The first account succeeds, the second
  // fails and must stay available for a retry.
  apiMocks.applyRemoteUpdate
    .mockResolvedValueOnce(undefined)
    .mockRejectedValueOnce("Provider update failed");
  fireEvent.click(kimiApply);
  let dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  expect(within(dialog).getByText(/Account name · Work/)).toBeVisible();
  expect(within(dialog).getByText(/Account name · Personal/)).toBeVisible();
  expect(within(dialog).queryByText(/Other/)).toBeNull();
  expect(within(dialog).queryByText(/DeepSeek/)).toBeNull();
  expect(within(dialog).getByTestId("confirm-apply-updates")).toHaveTextContent(
    "Apply 2 updates",
  );
  fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));

  expect(await screen.findByText("1 updated, 1 failed")).toBeInTheDocument();
  expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledTimes(2);
  expect(apiMocks.applyRemoteUpdate).toHaveBeenNthCalledWith(
    1,
    "remote-kimi",
    catalogManifestUrl,
  );
  expect(apiMocks.applyRemoteUpdate).toHaveBeenNthCalledWith(
    2,
    "remote-kimi-2",
    catalogManifestUrl,
  );

  // The failed account keeps its update available for a retry; the other group
  // was never touched and still updates independently.
  kimiCard = await installedCard("remote-kimi");
  deepseekCard = await installedCard("remote-deepseek");
  const retryKimi = within(kimiCard).getByTestId(
    "installed-provider-apply-update-remote-kimi",
  );
  expect(retryKimi).toHaveTextContent("Update provider");
  const deepseekApply = within(deepseekCard).getByTestId(
    "installed-provider-apply-update-remote-deepseek",
  );
  expect(deepseekApply).toBeEnabled();

  fireEvent.click(deepseekApply);
  dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  expect(within(dialog).getByText(/Account name · DeepSeek/)).toBeVisible();
  expect(within(dialog).queryByText(/Work|Personal|Other/)).toBeNull();
  fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));
  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenNthCalledWith(
      3,
      "remote-deepseek",
      otherManifestUrl,
    ),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  await waitFor(() =>
    expect(
      within(deepseekCard).queryByTestId(
        "installed-provider-apply-update-remote-deepseek",
      ),
    ).toBeNull(),
  );

  // Retrying the failed account lists only that account and does not re-apply
  // the account that already succeeded.
  kimiCard = await installedCard("remote-kimi");
  const retryAfterOtherGroup = within(kimiCard).getByTestId(
    "installed-provider-apply-update-remote-kimi",
  );
  fireEvent.click(retryAfterOtherGroup);
  dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  expect(within(dialog).getByText(/Account name · Personal/)).toBeVisible();
  expect(within(dialog).queryByText(/Work/)).toBeNull();
  expect(within(dialog).getByTestId("confirm-apply-updates")).toHaveTextContent(
    "Apply 1 update",
  );
  fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));
  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenNthCalledWith(
      4,
      "remote-kimi-2",
      catalogManifestUrl,
    ),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  await waitFor(() =>
    expect(
      within(kimiCard).queryByTestId("installed-provider-apply-update-remote-kimi"),
    ).toBeNull(),
  );
  expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledTimes(4);
});

test("add_provider_page_checks_and_applies_updates_after_the_initial_catalog_load_fails", async () => {
  apiMocks.checkRemoteUpdates.mockClear();
  apiMocks.applyRemoteUpdate.mockClear();
  const preview = apiMocks.previewRemoteProviderRegistry;
  preview.mockClear();
  preview.mockRejectedValueOnce(new Error("Catalog offline"));
  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, updateManifestUrl: remoteProvider.manifestUrl },
  ]);
  renderSettings(configWithProviders([remoteProvider]));

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  expect(await screen.findByText(/Catalog offline/)).toBeInTheDocument();
  const refresh = screen.getByTestId("installed-providers-check-updates");
  expect(refresh).toBeEnabled();
  fireEvent.click(refresh);
  await waitFor(() => expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledWith(true));
  expect(await screen.findByText("1 update(s) available")).toBeInTheDocument();
  await waitFor(() =>
    expect(preview).toHaveBeenLastCalledWith(
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
      true,
    ),
  );

  fireEvent.click(
    await screen.findByTestId("installed-provider-apply-update-remote-kimi"),
  );
  const dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));
  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledWith(
      "remote-kimi",
      remoteProvider.manifestUrl,
    ),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  await waitFor(() =>
    expect(
      screen.queryByTestId("installed-provider-apply-update-remote-kimi"),
    ).toBeNull(),
  );
  expect(
    within(screen.getByTestId("installed-provider-remote-kimi")).getByText("1.1.0"),
  ).toBeInTheDocument();
});

test("add_provider_page_freezes_actions_while_updates_are_checked_and_applied", async () => {
  apiMocks.checkRemoteUpdates.mockClear();
  apiMocks.applyRemoteUpdate.mockClear();
  let resolveCheck: (updates: MockRemoteUpdate[]) => void = () => undefined;
  apiMocks.checkRemoteUpdates.mockImplementationOnce(
    () =>
      new Promise<MockRemoteUpdate[]>((resolve) => {
        resolveCheck = resolve;
      }),
  );
  renderSettings(configWithProviders([remoteProvider]));

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  await installedCard("remote-kimi");
  const addAccount = screen.getByTestId("installed-provider-add-account-remote-kimi");
  const checkButton = screen.getByTestId("installed-providers-check-updates");
  fireEvent.click(checkButton);
  await waitFor(() => expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledTimes(1));
  expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledWith(true);
  expect(addAccount).toBeDisabled();
  expect(checkButton).toBeDisabled();
  expect(checkButton).toHaveTextContent("Checking...");

  await act(async () => {
    resolveCheck([{ ...remoteUpdate, updateManifestUrl: null }]);
  });
  expect(await screen.findByText("1 update(s) available")).toBeInTheDocument();
  expect(addAccount).toBeEnabled();
  expect(checkButton).toBeEnabled();

  // A failed apply stays readable and keeps the action available for retry.
  let rejectApply: (reason: string) => void = () => undefined;
  apiMocks.applyRemoteUpdate.mockImplementationOnce(
    () =>
      new Promise<void>((_resolve, reject) => {
        rejectApply = reject;
      }),
  );
  fireEvent.click(
    await screen.findByTestId("installed-provider-apply-update-remote-kimi"),
  );
  const dialog = await screen.findByRole("dialog", { name: "Apply provider updates" });
  fireEvent.click(within(dialog).getByTestId("confirm-apply-updates"));
  await waitFor(() => expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledTimes(1));
  expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledWith("remote-kimi", null);
  expect(screen.getByTestId("installed-provider-apply-update-remote-kimi")).toBeDisabled();
  expect(addAccount).toBeDisabled();
  expect(checkButton).toBeDisabled();

  await act(async () => {
    rejectApply("Provider update failed");
  });
  expect(await screen.findByText("Provider update failed")).toBeInTheDocument();
  expect(screen.getByTestId("installed-provider-apply-update-remote-kimi")).toBeEnabled();
  expect(addAccount).toBeEnabled();
  expect(checkButton).toBeEnabled();
});

test("add_provider_page_check_updates_failure_shows_the_ipc_error_string", async () => {
  apiMocks.checkRemoteUpdates.mockClear();
  apiMocks.checkRemoteUpdates.mockRejectedValueOnce("Registry is unavailable");
  renderSettings(configWithProviders([remoteProvider]));

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  fireEvent.click(screen.getByTestId("installed-providers-check-updates"));

  expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledWith(true);
  expect(await screen.findByText("Registry is unavailable")).toBeInTheDocument();
  expect(
    screen.queryByTestId("installed-provider-apply-update-remote-kimi"),
  ).not.toBeInTheDocument();
  expect(screen.getByTestId("installed-provider-add-account-remote-kimi")).toBeEnabled();
});

test("an_update_for_another_manifest_address_never_appears_on_either_entry", async () => {
  apiMocks.checkRemoteUpdates.mockClear();
  renderSettings(configWithProviders([remoteProvider]));

  // The main Providers view checks each saved manifest. Even a stale result
  // that points at another address must not surface on the main page...
  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([crossAddressUpdate]);
  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));
  await waitFor(() => expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledTimes(1));
  expect(apiMocks.checkRemoteUpdates).not.toHaveBeenCalledWith(true);
  // The filtered cross-address result leaves the account without a current
  // check result, so the page asks for a re-check instead of claiming it is
  // up to date or reporting a failed check.
  expect(
    await screen.findByText("Some accounts have no current result. Check again."),
  ).toBeInTheDocument();
  expect(screen.queryByText(/account check\(s\) failed/)).toBeNull();
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Check Updates" })).toBeEnabled(),
  );
  expect(screen.queryByTestId("apply-provider-update-remote-kimi")).toBeNull();

  // ...nor on the Add page, where the same saved manifest is checked again.
  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  expect(await screen.findByTestId("installed-provider-remote-kimi")).toBeInTheDocument();
  expect(
    screen.queryByTestId("installed-provider-apply-update-remote-kimi"),
  ).not.toBeInTheDocument();

  // Checking from Add uses the saved manifest and surfaces the update under
  // that address, with checkRemoteUpdates(true).
  apiMocks.checkRemoteUpdates.mockClear();
  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, updateManifestUrl: remoteProvider.manifestUrl },
  ]);
  fireEvent.click(screen.getByTestId("installed-providers-check-updates"));
  expect(
    await screen.findByTestId("installed-provider-apply-update-remote-kimi"),
  ).toBeInTheDocument();
  expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledWith(true);
});

test("manifest_install_failure_shows_inline_error_and_allows_retry", async () => {
  apiMocks.installRemoteProviderManifest.mockClear();
  renderSettings(configWithProviders([remoteProvider]));

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();

  let rejectInstall: (reason: string) => void = () => undefined;
  apiMocks.installRemoteProviderManifest.mockImplementationOnce(
    () =>
      new Promise<RemoteProviderConfig>((_resolve, reject) => {
        rejectInstall = reject;
      }),
  );

  fireEvent.change(screen.getByTestId("remote-provider-manifest-url-input"), {
    target: { value: "D:\\Providers\\provider.json" },
  });
  fireEvent.click(screen.getByTestId("install-remote-provider-manifest"));

  await waitFor(() => expect(apiMocks.installRemoteProviderManifest).toHaveBeenCalledTimes(1));
  await waitFor(() => {
    expect(screen.getByTestId("installed-provider-add-account-remote-kimi")).toBeDisabled();
    expect(screen.getByTestId("install-remote-provider-manifest")).toBeDisabled();
    expect(screen.getByTestId("installed-providers-check-updates")).toBeDisabled();
  });

  // The rejection reaches the caller and renders inline without leaving the page.
  await act(async () => {
    rejectInstall("Manifest download failed");
  });
  expect(await screen.findByText("Manifest download failed")).toBeInTheDocument();
  expect(screen.getByTestId("add-provider-page")).toBeInTheDocument();
  expect(screen.queryByTestId("provider-setup-page")).not.toBeInTheDocument();
  await waitFor(() => {
    expect(screen.getByTestId("installed-provider-add-account-remote-kimi")).toBeEnabled();
    expect(screen.getByTestId("install-remote-provider-manifest")).toBeEnabled();
  });

  // The form is usable again: a second install succeeds.
  fireEvent.click(screen.getByTestId("install-remote-provider-manifest"));
  expect(await screen.findByTestId("provider-setup-page")).toBeInTheDocument();
});

test("add_provider_page_failed_add_account_shows_the_ipc_error_string", async () => {
  apiMocks.installRemoteProviderManifest.mockClear();
  apiMocks.installRemoteProviderManifest.mockRejectedValueOnce(
    "Provider source is unavailable",
  );
  renderSettings(configWithProviders([remoteProvider]));

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  const card = await installedCard("remote-kimi");
  fireEvent.click(within(card).getByTestId("installed-provider-add-account-remote-kimi"));

  await waitFor(() =>
    expect(apiMocks.installRemoteProviderManifest).toHaveBeenCalledWith(
      "https://example.com/provider.json",
      null,
      null,
      true,
      null,
      null,
    ),
  );
  // Tauri rejects with a plain string; it surfaces as the inline account error.
  const accountError = await screen.findByTestId(
    "installed-provider-add-account-error-remote-kimi",
  );
  expect(accountError).toHaveAttribute("role", "alert");
  expect(accountError).toHaveTextContent("Provider source is unavailable");
  expect(screen.getByTestId("add-provider-page")).toBeInTheDocument();
  expect(screen.queryByTestId("provider-setup-page")).not.toBeInTheDocument();
  expect(screen.getByTestId("installed-provider-add-account-remote-kimi")).toBeEnabled();
});

test("add_provider_page_add_account_reuses_the_matching_catalog_snapshot", async () => {
  apiMocks.installRemoteProviderManifest.mockClear();
  renderSettings(configWithProviders([
    { ...remoteProvider, name: "Work", manifestUrl: catalogManifestUrl },
  ]));

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  const card = await installedCard("remote-kimi");
  fireEvent.click(within(card).getByTestId("installed-provider-add-account-remote-kimi"));

  // The saved manifest address is used for another account; checksum and
  // registry come from the same-source catalog entry, never a cache token.
  await waitFor(() =>
    expect(apiMocks.installRemoteProviderManifest).toHaveBeenCalledWith(
      catalogManifestUrl,
      "sha256:manifest",
      null,
      true,
      DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
      null,
    ),
  );
  expect(await screen.findByTestId("provider-setup-page")).toBeInTheDocument();
});

test("providers_removal_failure_is_readable_in_the_dialog", async () => {
  apiMocks.removeRemoteProvider.mockRejectedValueOnce(
    "Could not remove the Provider",
  );
  renderSettings(configWithProviders([remoteProvider]));

  fireEvent.click(screen.getByTestId("more-provider-remote-kimi"));
  fireEvent.click(screen.getByTestId("remove-provider-remote-kimi"));
  const dialog = await screen.findByRole("dialog", {
    name: "Remove provider Remote Kimi?",
  });
  fireEvent.click(within(dialog).getByTestId("confirm-remove-provider"));

  expect(
    await within(dialog).findByText("Could not remove the Provider"),
  ).toBeInTheDocument();
  expect(within(dialog).getByTestId("remove-provider-error")).toHaveAttribute("role", "alert");
  // The dialog stays open for a retry, and its controls are usable again.
  expect(within(dialog).getByTestId("confirm-remove-provider")).toBeEnabled();
  expect(within(dialog).getByTestId("remove-managed-secrets")).toBeEnabled();
  expect(within(dialog).getByRole("button", { name: "Cancel" })).toBeEnabled();
  expect(screen.getByTestId("settings-provider-remote-kimi")).toBeInTheDocument();

  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

  // Reopening starts clean instead of replaying the previous error.
  // The "More" actions stay expanded after Cancel, so Remove is still visible.
  fireEvent.click(screen.getByTestId("remove-provider-remote-kimi"));
  const reopened = await screen.findByRole("dialog", {
    name: "Remove provider Remote Kimi?",
  });
  expect(within(reopened).queryByTestId("remove-provider-error")).not.toBeInTheDocument();
});

test("providers_removal_freezes_the_dialog_and_saving_while_in_flight", async () => {
  apiMocks.removeRemoteProvider.mockClear();
  let finishRemoval: () => void = () => undefined;
  apiMocks.removeRemoteProvider.mockImplementationOnce(
    (id: string) =>
      new Promise<void>((resolve) => {
        finishRemoval = () => {
          if (apiMocks.state.config) {
            apiMocks.state.config = {
              ...apiMocks.state.config,
              providers: apiMocks.state.config.providers.filter(
                (provider) => provider.id !== id,
              ),
            };
          }
          resolve();
        };
      }),
  );
  renderSettings(configWithProviders([remoteProvider]));

  fireEvent.click(screen.getByTestId("more-provider-remote-kimi"));
  fireEvent.click(screen.getByTestId("remove-provider-remote-kimi"));
  const dialog = await screen.findByRole("dialog", {
    name: "Remove provider Remote Kimi?",
  });
  fireEvent.click(within(dialog).getByTestId("confirm-remove-provider"));

  await waitFor(() => expect(apiMocks.removeRemoteProvider).toHaveBeenCalledTimes(1));
  expect(within(dialog).getByTestId("confirm-remove-provider")).toBeDisabled();
  expect(within(dialog).getByRole("button", { name: "Cancel" })).toBeDisabled();
  expect(within(dialog).getByTestId("remove-managed-secrets")).toBeDisabled();
  // A persisted removal may reload the whole config, so saving the draft is
  // frozen until the removal settles.
  expect(screen.getByTestId("save-settings-button")).toBeDisabled();
  // A second confirmation in flight does not start another removal.
  fireEvent.click(within(dialog).getByTestId("confirm-remove-provider"));
  expect(apiMocks.removeRemoteProvider).toHaveBeenCalledTimes(1);

  await act(async () => {
    finishRemoval();
  });
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect(screen.queryByTestId("settings-provider-remote-kimi")).not.toBeInTheDocument();
  expect(screen.getByText("Provider removed")).toBeInTheDocument();
});

test("saving a provider source returns to the catalog and refreshes it with its proxy", async () => {
  const onSave = vi.fn(async () => undefined);
  renderSettings(configWithProviders([]), [], configStorageInfo, onSave);

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  await screen.findByText("Catalog Kimi");
  fireEvent.click(screen.getByRole("button", { name: "Manage Sources" }));
  expect(await screen.findByTestId("provider-source-page")).toBeInTheDocument();

  const proxyInput = await screen.findByTestId("remote-provider-proxy-url-input");
  fireEvent.change(proxyInput, { target: { value: "socks5://127.0.0.1:1080" } });
  expect(screen.getByTestId("remote-provider-proxy-url-input")).toHaveAttribute(
    "placeholder",
    "http://host:port or socks5://host:port",
  );
  fireEvent.click(screen.getByTestId("save-settings-button"));

  await waitFor(() =>
    expect(onSave).toHaveBeenCalled(),
  );
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
  await waitFor(() =>
    expect(apiMocks.previewRemoteProviderRegistry).toHaveBeenLastCalledWith(
      "https://raw.githubusercontent.com/Shawlaw/QuotaBarWin/main/examples/remote-providers/registry.json",
      "socks5://127.0.0.1:1080",
      false,
    ),
  );
});

test("saved message stays visible until the next edit", async () => {
  const onSave = vi.fn(async () => undefined);
  renderSettings(configWithProviders([remoteProvider]), [], configStorageInfo, onSave);
  switchSettingsCategory("general");

  fireEvent.change(screen.getByTestId("refresh-interval-input"), { target: { value: "120" } });
  fireEvent.click(screen.getByTestId("save-settings-button"));

  await waitFor(() => expect(onSave).toHaveBeenCalled());
  expect(await screen.findByText("Saved")).toBeInTheDocument();

  fireEvent.change(screen.getByTestId("refresh-interval-input"), { target: { value: "180" } });
  expect(screen.getByText("Unsaved changes")).toBeInTheDocument();
  expect(screen.queryByText("Saved")).not.toBeInTheDocument();
});

test("settings_edits_theme_preference", () => {
  renderSettings();
  switchSettingsCategory("general");

  const theme = screen.getByTestId("theme-select");
  expect(theme).toHaveValue("system");

  fireEvent.change(theme, { target: { value: "dark" } });

  expect(apiMocks.state.config?.theme).toBe("dark");
  expect(screen.getByTestId("save-settings-button")).toBeEnabled();
});

test("ctrl+s saves when there are unsaved changes", async () => {
  const onSave = vi.fn(async () => undefined);
  renderSettings(configWithProviders([remoteProvider]), [], configStorageInfo, onSave);
  switchSettingsCategory("general");

  expect(screen.getByTestId("save-settings-button")).toHaveAttribute("title", "Save (Ctrl+S)");

  fireEvent.keyDown(window, { key: "s", ctrlKey: true });
  expect(onSave).not.toHaveBeenCalled();

  fireEvent.change(screen.getByTestId("refresh-interval-input"), { target: { value: "120" } });
  fireEvent.keyDown(window, { key: "s", ctrlKey: true });

  await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1));
  expect(await screen.findByText("Saved")).toBeInTheDocument();
});

test("settings_edits_remote_env_vars_and_window_display", async () => {
  renderSettings(configWithProviders([remoteProvider]), [
    providerSnapshot("remote-kimi", [
      quotaWindow("weekly", "Weekly"),
      quotaWindow("daily", "Daily"),
    ]),
  ]);

  fireEvent.click(screen.getByTestId("edit-provider-remote-kimi"));
  expect(await screen.findByText("Kimi API Key")).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Environment variables"), {
    target: { value: "KIMI_API_KEY=${secret:TEAM_KIMI_API_KEY}" },
  });
  fireEvent.click(screen.getByLabelText("Show daily"));
  fireEvent.change(screen.getByLabelText("Custom label for daily"), {
    target: { value: "Team daily" },
  });

  expect(screen.getByLabelText("Environment variables")).toHaveValue(
    "KIMI_API_KEY=${secret:TEAM_KIMI_API_KEY}",
  );
  expect(screen.getByLabelText("Show daily")).toBeChecked();
  expect(screen.getByLabelText("Custom label for daily")).toHaveValue("Team daily");
});

test("settings_offers_a_reload_action_after_a_save_conflict", async () => {
  const reloaded = configWithProviders([remoteProvider]);
  const onReload = vi.fn(async () => reloaded);
  const onSave = vi.fn(async () => {
    throw Object.assign(new Error("Configuration changed on disk"), {
      kind: "conflict",
      fields: ["providers[remote-kimi].envVars"],
    });
  });
  renderSettings(configWithProviders([remoteProvider]), [], configStorageInfo, onSave, {}, onReload);
  switchSettingsCategory("general");

  fireEvent.change(screen.getByTestId("refresh-interval-input"), { target: { value: "120" } });
  fireEvent.click(screen.getByTestId("save-settings-button"));

  expect(await screen.findByText("Configuration changed elsewhere")).toBeInTheDocument();
  expect(screen.getByText("providers[remote-kimi].envVars")).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Reload configuration" }));

  await waitFor(() => expect(onReload).toHaveBeenCalled());
  await waitFor(() =>
    expect(screen.queryByText("Configuration changed elsewhere")).not.toBeInTheDocument()
  );
});

test("managed credential bindings stay hidden in the advanced editor until shown", async () => {
  const managedProvider = {
    ...remoteProvider,
    envVars: {
      KIMI_API_KEY: "${secret:providers/remote-kimi/KIMI_API_KEY}",
      OTHER_SETTING: "1",
    },
  };
  renderSettings(configWithProviders([managedProvider]));

  fireEvent.click(screen.getByTestId("edit-provider-remote-kimi"));
  const editor = await screen.findByLabelText("Environment variables");
  expect(editor).toHaveValue("OTHER_SETTING=1");
  expect(
    screen.queryByDisplayValue("KIMI_API_KEY=${secret:providers/remote-kimi/KIMI_API_KEY}")
  ).not.toBeInTheDocument();

  fireEvent.click(
    screen.getByLabelText("Show 1 app-managed credential binding(s)")
  );
  expect(screen.getByLabelText("Environment variables")).toHaveValue(
    "KIMI_API_KEY=${secret:providers/remote-kimi/KIMI_API_KEY}\nOTHER_SETTING=1"
  );
});

test("settings_marks a ready provider with a refresh error as needing attention", () => {
  renderSettings(configWithProviders([{ ...remoteProvider, setupState: "ready" }]), [
    {
      ...providerSnapshot("remote-kimi", []),
      status: "error",
      error: "Request timed out",
    },
  ]);

  expect(screen.getByText("Needs attention")).toBeInTheDocument();
  expect(screen.getByTestId("setup-provider-remote-kimi")).toHaveTextContent("Repair configuration");
});

test("settings_edits_remote_provider_timeout", async () => {
  renderSettings();

  fireEvent.click(screen.getByTestId("edit-provider-remote-kimi"));
  expect(await screen.findByText("Kimi API Key")).toBeInTheDocument();
  const timeoutInput = screen.getByLabelText("Timeout (seconds)");
  expect(timeoutInput).toHaveValue(30);

  fireEvent.change(timeoutInput, { target: { value: "45" } });

  expect(apiMocks.state.config?.providers[0].timeoutSeconds).toBe(45);
});

test("settings_checks_and_applies_remote_provider_update", async () => {
  renderSettings();

  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));

  await screen.findByText("1 update(s) available");
  expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledTimes(1);
  expect(apiMocks.checkRemoteUpdates).not.toHaveBeenCalledWith(true);
  expect(screen.getByTestId("apply-provider-update-remote-kimi")).toBeInTheDocument();

  fireEvent.click(screen.getByTestId("apply-provider-update-remote-kimi"));

  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledWith(
      "remote-kimi",
      "https://example.com/provider.json"
    )
  );
  expect(await screen.findByText("1.1.0")).toBeInTheDocument();
});

test("settings_applies_an_update_with_no_checked_address_as_null", async () => {
  renderSettings();
  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, updateManifestUrl: null },
  ]);

  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));
  await screen.findByText("1 update(s) available");
  fireEvent.click(screen.getByTestId("apply-provider-update-remote-kimi"));

  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledWith("remote-kimi", null),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
});

test("settings_reports_partial_update_check_failures_and_allows_retry", async () => {
  apiMocks.checkRemoteUpdates.mockClear();
  apiMocks.applyRemoteUpdate.mockClear();
  renderSettings(configWithProviders([
    remoteProvider,
    {
      ...remoteProvider,
      id: "remote-deepseek",
      name: "Remote DeepSeek",
      manifestUrl: "https://example.com/deepseek/provider.json",
    },
  ]));

  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, updateManifestUrl: "https://example.com/provider.json" },
    {
      id: "remote-deepseek",
      available: false,
      newChecksum: null,
      updateManifestUrl: null,
      error: "Provider manifest could not be fetched",
    },
  ]);
  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));

  expect(
    await screen.findByText("1 update(s) available, 1 account check(s) failed"),
  ).toBeInTheDocument();
  expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledTimes(1);
  expect(apiMocks.checkRemoteUpdates).not.toHaveBeenCalledWith(true);
  expect(screen.getByTestId("apply-provider-update-remote-kimi")).toBeInTheDocument();
  expect(screen.queryByTestId("apply-provider-update-remote-deepseek")).toBeNull();
  const failure = screen.getByTestId("provider-update-error-remote-deepseek");
  expect(failure).toHaveTextContent("Failed to check updates");
  expect(failure).toHaveAttribute("title", "Provider manifest could not be fetched");
  expect(screen.getByRole("button", { name: "Check Updates" })).toBeEnabled();

  // The healthy account's update still applies while the failed account has no
  // update button and keeps its readable failure marker.
  fireEvent.click(screen.getByTestId("apply-provider-update-remote-kimi"));
  await waitFor(() =>
    expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledWith(
      "remote-kimi",
      "https://example.com/provider.json",
    ),
  );
  expect(await screen.findByText("Update applied")).toBeInTheDocument();
  expect(screen.getByTestId("provider-update-error-remote-deepseek")).toBeInTheDocument();

  // The next check retries the failed account; a result replaces the error and
  // makes that account updateable.
  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    {
      ...remoteUpdate,
      available: false,
      newChecksum: null,
      updateManifestUrl: null,
      newVersion: "1.0.0",
    },
    {
      ...remoteUpdate,
      id: "remote-deepseek",
      newChecksum: "sha256:new2",
      updateManifestUrl: "https://example.com/deepseek/provider.json",
    },
  ]);
  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));
  expect(await screen.findByText("1 update(s) available")).toBeInTheDocument();
  await waitFor(() =>
    expect(screen.queryByTestId("provider-update-error-remote-deepseek")).toBeNull(),
  );
  expect(screen.getByTestId("apply-provider-update-remote-deepseek")).toBeInTheDocument();
  expect(screen.queryByText(/account check\(s\) failed/)).toBeNull();
});

test("settings_asks_to_recheck_when_an_account_has_no_current_result", async () => {
  renderSettings(configWithProviders([
    remoteProvider,
    {
      ...remoteProvider,
      id: "remote-deepseek",
      name: "Remote DeepSeek",
      manifestUrl: "https://example.com/deepseek/provider.json",
    },
  ]));

  // Only one of the two accounts reports a result this round.
  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, updateManifestUrl: "https://example.com/provider.json" },
  ]);
  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));

  expect(
    await screen.findByText(/Some accounts have no current result\. Check again\./),
  ).toBeInTheDocument();
  expect(screen.getByText(/1 update\(s\) available/)).toBeInTheDocument();
  expect(screen.queryByText(/account check\(s\) failed/)).toBeNull();
  expect(screen.getByTestId("apply-provider-update-remote-kimi")).toBeInTheDocument();
  expect(screen.queryByTestId("apply-provider-update-remote-deepseek")).toBeNull();
  expect(screen.queryByTestId("provider-update-error-remote-deepseek")).toBeNull();
});

test("settings_batch_update_keeps_failed_accounts_retryable_and_skips_applied_ones", async () => {
  apiMocks.checkRemoteUpdates.mockClear();
  apiMocks.applyRemoteUpdate.mockClear();
  renderSettings(configWithProviders([
    remoteProvider,
    {
      ...remoteProvider,
      id: "remote-deepseek",
      name: "Remote DeepSeek",
      manifestUrl: "https://example.com/deepseek/provider.json",
    },
  ]));

  apiMocks.checkRemoteUpdates.mockResolvedValueOnce([
    { ...remoteUpdate, updateManifestUrl: "https://example.com/provider.json" },
    {
      ...remoteUpdate,
      id: "remote-deepseek",
      updateManifestUrl: "https://example.com/deepseek/provider.json",
    },
  ]);
  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));
  expect(await screen.findByText("2 update(s) available")).toBeInTheDocument();

  apiMocks.applyRemoteUpdate
    .mockRejectedValueOnce("Provider update failed")
    .mockResolvedValueOnce(undefined);
  fireEvent.click(screen.getByTestId("apply-all-provider-updates"));

  expect(await screen.findByText("1 updated, 1 failed")).toBeInTheDocument();
  expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledTimes(2);
  expect(apiMocks.applyRemoteUpdate).toHaveBeenNthCalledWith(
    1,
    "remote-kimi",
    "https://example.com/provider.json",
  );
  expect(apiMocks.applyRemoteUpdate).toHaveBeenNthCalledWith(
    2,
    "remote-deepseek",
    "https://example.com/deepseek/provider.json",
  );
  // The failed account keeps its update and the batch action stays available
  // for just that account; the applied account is no longer offered.
  expect(screen.getByTestId("apply-provider-update-remote-kimi")).toBeInTheDocument();
  expect(screen.queryByTestId("apply-provider-update-remote-deepseek")).toBeNull();
  expect(screen.getByTestId("apply-all-provider-updates")).toHaveTextContent(
    "Apply all updates (1)",
  );

  fireEvent.click(screen.getByTestId("apply-all-provider-updates"));
  await waitFor(() => expect(apiMocks.applyRemoteUpdate).toHaveBeenCalledTimes(3));
  expect(apiMocks.applyRemoteUpdate).toHaveBeenNthCalledWith(
    3,
    "remote-kimi",
    "https://example.com/provider.json",
  );
  expect(await screen.findByText("1 update(s) applied")).toBeInTheDocument();
  await waitFor(() =>
    expect(screen.queryByTestId("apply-all-provider-updates")).toBeNull(),
  );
  expect(screen.queryByTestId("apply-provider-update-remote-kimi")).toBeNull();
});

test("settings_clears_stale_provider_updates_when_a_later_check_fails", async () => {
  renderSettings();

  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));
  expect(await screen.findByTestId("apply-provider-update-remote-kimi")).toBeInTheDocument();

  apiMocks.checkRemoteUpdates.mockRejectedValueOnce(new Error("Provider source is unavailable"));
  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));

  expect(await screen.findByText("Provider source is unavailable")).toBeInTheDocument();
  expect(screen.queryByTestId("apply-provider-update-remote-kimi")).not.toBeInTheDocument();
  expect(screen.queryByTestId("apply-all-provider-updates")).not.toBeInTheDocument();
});

test("settings_reorders_and_removes_remote_providers", async () => {
  renderSettings(
    configWithProviders([
      remoteProvider,
      { ...remoteProvider, id: "remote-deepseek", name: "Remote DeepSeek" },
    ]),
  );

  fireEvent.click(screen.getAllByRole("button", { name: "More" })[1]);
  fireEvent.click(screen.getByRole("button", { name: "Up" }));
  expect(screen.getByText("Remote DeepSeek")).toBeInTheDocument();

  fireEvent.click(screen.getAllByRole("button", { name: "Remove" })[0]);
  expect(screen.getByRole("dialog", { name: "Unsaved changes" })).toBeInTheDocument();
  fireEvent.click(screen.getByTestId("discard-unsaved-changes"));

  expect(await screen.findByRole("dialog", { name: "Remove provider Remote DeepSeek?" })).toBeInTheDocument();
  expect(screen.getByTestId("remove-managed-secrets")).toBeChecked();
  fireEvent.click(screen.getByTestId("confirm-remove-provider"));

  await waitFor(() => expect(apiMocks.removeRemoteProvider).toHaveBeenCalled());
  expect(apiMocks.removeRemoteProvider).toHaveBeenCalledWith("remote-deepseek", true);
  expect(screen.queryByText("Remote DeepSeek")).not.toBeInTheDocument();
});

test("settings_save_bar_tracks_dirty_state_and_validation", () => {
  renderSettings();
  switchSettingsCategory("general");

  expect(screen.getByTestId("fixed-save-bar")).toHaveTextContent("No changes");
  expect(screen.getByTestId("save-settings-button")).toBeDisabled();

  fireEvent.change(
    screen.getByRole("spinbutton", { name: /Refresh interval/ }),
    {
      target: { value: "0" },
    },
  );

  expect(
    screen.getByText("Refresh interval must be greater than 0."),
  ).toBeInTheDocument();
  expect(screen.getByTestId("save-settings-button")).toBeDisabled();
});

test("settings blocks saving an external local API listener until a token is saved", async () => {
  apiMocks.getLocalApiStatus.mockResolvedValue({
    enabled: false,
    running: false,
    endpoints: [],
    requiresAuth: false,
    tokenConfigured: false,
    error: null,
  });
  renderSettings({
    ...configWithProviders([remoteProvider]),
    localApi: {
      enabled: true,
      bindTarget: { kind: "all-network-interfaces", includeLoopback: true },
      port: 41833,
    },
  });
  switchSettingsCategory("advanced");

  fireEvent.change(screen.getByTestId("local-api-port"), { target: { value: "41834" } });

  await waitFor(() => {
    expect(
      screen.getAllByText("Save an access token before saving network listener settings."),
    ).toHaveLength(2);
  });
  expect(screen.getByTestId("save-settings-button")).toBeDisabled();
});

test("settings_protects_unsaved_changes_before_opening_provider_catalog", async () => {
  const onSave = vi.fn(async () => undefined);
  renderSettings(configWithProviders([]), [], configStorageInfo, onSave);

  // Dirty the draft in General, then switch back to Providers: the draft
  // must survive the category switch and still gate provider navigation.
  switchSettingsCategory("general");
  fireEvent.change(screen.getByTestId("refresh-interval-input"), { target: { value: "120" } });
  switchSettingsCategory("providers");
  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));

  expect(screen.getByRole("dialog", { name: "Unsaved changes" })).toBeInTheDocument();
  expect(screen.queryByTestId("add-provider-page")).not.toBeInTheDocument();

  fireEvent.click(screen.getByTestId("cancel-unsaved-changes"));
  expect(screen.queryByRole("dialog", { name: "Unsaved changes" })).not.toBeInTheDocument();
  expect(screen.getByTestId("providers-settings-section")).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Add Provider" }));
  fireEvent.click(screen.getByTestId("save-and-continue-unsaved-changes"));

  await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1));
  expect(await screen.findByTestId("add-provider-page")).toBeInTheDocument();
});

test("settings_protects_unsaved_changes_before_provider_update_check", async () => {
  renderSettings();

  switchSettingsCategory("general");
  fireEvent.change(screen.getByTestId("refresh-interval-input"), { target: { value: "120" } });
  switchSettingsCategory("providers");
  fireEvent.click(screen.getByRole("button", { name: "Check Updates" }));

  expect(screen.getByRole("dialog", { name: "Unsaved changes" })).toBeInTheDocument();
  expect(apiMocks.checkRemoteUpdates).not.toHaveBeenCalled();

  fireEvent.click(screen.getByTestId("discard-unsaved-changes"));

  await waitFor(() => expect(apiMocks.checkRemoteUpdates).toHaveBeenCalledTimes(1));
});

test("settings_blocks_invalid_remote_provider_timeout", async () => {
  renderSettings();

  fireEvent.click(screen.getByTestId("edit-provider-remote-kimi"));
  expect(await screen.findByText("Kimi API Key")).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Timeout (seconds)"), {
    target: { value: "0" },
  });

  expect(screen.getByText("Timeout must be greater than 0.")).toBeInTheDocument();
  expect(screen.getByTestId("save-settings-button")).toBeDisabled();
});

test("settings_opens_on_the_providers_category_with_category_navigation", () => {
  renderSettings();

  expect(screen.getByTestId("providers-settings-section")).toBeInTheDocument();
  expect(screen.queryByTestId("general-settings-section")).not.toBeInTheDocument();
  expect(screen.queryByTestId("notification-settings-section")).not.toBeInTheDocument();
  expect(screen.queryByTestId("app-update-section")).not.toBeInTheDocument();
  expect(screen.queryByTestId("advanced-settings-section")).not.toBeInTheDocument();

  const navigation = screen.getByTestId("settings-nav");
  for (const label of ["Providers", "General", "Notifications", "Application update", "Advanced"]) {
    expect(navigation).toHaveTextContent(label);
  }
  // The guide link lives on the rail below the category tabs and opens the
  // same exported guide as the provider catalog entry.
  expect(screen.getByTestId("settings-guide-link")).toHaveTextContent("Open guide");
  expect(apiMocks.openRemoteProviderGuide).not.toHaveBeenCalled();
  fireEvent.click(screen.getByTestId("settings-guide-link"));
  expect(apiMocks.openRemoteProviderGuide).toHaveBeenCalledTimes(1);
});

test("switching_categories_keeps_the_unsaved_draft", () => {
  renderSettings();

  switchSettingsCategory("general");
  fireEvent.change(screen.getByTestId("refresh-interval-input"), { target: { value: "120" } });
  switchSettingsCategory("notifications");
  expect(screen.getByTestId("notification-settings-section")).toBeInTheDocument();

  switchSettingsCategory("general");
  expect(screen.getByTestId("refresh-interval-input")).toHaveValue(120);
  expect(screen.getByTestId("fixed-save-bar")).toHaveTextContent("Unsaved changes");
});

test("general_low_quota_summary_links_to_the_notification_editor", () => {
  renderSettings();

  switchSettingsCategory("general");
  expect(screen.getByTestId("low-quota-summary")).toHaveTextContent("Current 20%");
  expect(screen.queryByTestId("low-quota-warning-input")).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Open notification settings" }));

  expect(screen.getByTestId("notification-settings-section")).toBeInTheDocument();
  expect(screen.getByTestId("low-quota-warning-input")).toHaveValue(20);
});

test("notifications_category_edits_the_shared_low_quota_threshold", () => {
  renderSettings();

  switchSettingsCategory("notifications");
  fireEvent.change(screen.getByTestId("low-quota-warning-input"), { target: { value: "35" } });

  expect(apiMocks.state.config?.lowQuotaWarningThreshold).toBe(35);
  expect(screen.getByTestId("fixed-save-bar")).toHaveTextContent("Unsaved changes");
});

function ResetEpochHarness() {
  const [config, setConfig] = useState(configWithProviders([remoteProvider]));
  const [epoch, setEpoch] = useState(0);
  const reset = async () => {
    // Mirrors App: the backend resets the file and pushes the defaults.
    const defaults = { ...configWithProviders([]), refreshIntervalSeconds: 300 };
    setConfig(defaults);
    setEpoch((current) => current + 1);
  };
  return (
    <I18nProvider language="en">
      <SettingsPanel
        appVersion="1.0.5-test"
        persistedConfigEpoch={epoch}
        config={config}
        configStorageInfo={configStorageInfo}
        isConfigStorageBusy={false}
        isSaving={false}
        onChange={setConfig}
        onOpenConfigFolder={async () => undefined}
        onResetConfig={reset}
        onSave={async () => undefined}
        onSetPortableMode={() => undefined}
        onPersistedConfigChanged={() => undefined}
        onRequestClose={() => undefined}
        closeRequest={0}
        settingsHomeRequest={0}
        appUpdateFocusRequest={0}
        onAppUpdateFocusHandled={() => undefined}
        onAppUpdateStatusChange={() => undefined}
        initialProviderSettingsView="main"
      />
    </I18nProvider>
  );
}

test("resetting_config_to_defaults_does_not_require_a_manual_save", async () => {
  render(<ResetEpochHarness />);
  switchSettingsCategory("advanced");

  fireEvent.click(screen.getByRole("button", { name: "Reset config" }));
  fireEvent.click(screen.getByTestId("confirm-reset-config"));

  // The draft is rebased onto the persisted defaults: no unsaved state.
  await waitFor(() => {
    expect(screen.getByTestId("fixed-save-bar")).toHaveTextContent("Saved");
  });
  expect(screen.getByTestId("save-settings-button")).toBeDisabled();
});

test("copying_a_storage_path_shows_a_copied_hint", async () => {
  const writeText = vi.fn(async () => undefined);
  Object.defineProperty(window.navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });

  renderSettings();
  switchSettingsCategory("advanced");

  expect(screen.queryByTestId("path-copied-hint")).not.toBeInTheDocument();
  fireEvent.click(screen.getByTitle(configStorageInfo.configPath));

  expect(writeText).toHaveBeenCalledWith(configStorageInfo.configPath);
  // The hint appears after the clipboard promise resolves.
  await waitFor(() => expect(screen.getByTestId("path-copied-hint")).toBeInTheDocument());
  expect(screen.getByTestId("path-copied-hint")).toHaveTextContent("Path copied to the clipboard.");
});

test("dev_clone_shows_the_resolved_source_before_copying", async () => {
  apiMocks.state.config = configWithProviders([remoteProvider]);
  render(
    <I18nProvider language="en">
      <SettingsPanel
        appVersion="1.0.5-test"
        isDevBuild
        config={configWithProviders([remoteProvider])}
        configStorageInfo={configStorageInfo}
        isConfigStorageBusy={false}
        isSaving={false}
        onChange={() => undefined}
        onOpenConfigFolder={async () => undefined}
        onResetConfig={async () => undefined}
        onSave={async () => undefined}
        onSetPortableMode={() => undefined}
        onPersistedConfigChanged={() => undefined}
        onRequestClose={() => undefined}
        closeRequest={0}
        settingsHomeRequest={0}
        appUpdateFocusRequest={0}
        onAppUpdateFocusHandled={() => undefined}
        onAppUpdateStatusChange={() => undefined}
        initialProviderSettingsView="main"
      />
    </I18nProvider>,
  );

  switchSettingsCategory("advanced");
  fireEvent.click(screen.getByTestId("dev-clone-config-button"));

  // The confirm dialog resolves and shows the exact source first.
  const dialog = await screen.findByRole("dialog", { name: "Copy release config" });
  expect(dialog).toBeInTheDocument();
  expect(screen.getByTestId("dev-clone-source")).toHaveTextContent("AppData installation");
  expect(apiMocks.devCloneReleaseConfig).not.toHaveBeenCalled();

  fireEvent.click(screen.getByTestId("confirm-dev-clone"));
  await waitFor(() => expect(apiMocks.devCloneReleaseConfig).toHaveBeenCalledTimes(1));
});

test("dev_builds_lock_autostart_and_app_update_controls", () => {
  apiMocks.state.config = configWithProviders([remoteProvider]);
  render(
    <I18nProvider language="en">
      <SettingsPanel
        appVersion="1.0.5-test"
        isDevBuild
        config={configWithProviders([remoteProvider])}
        configStorageInfo={configStorageInfo}
        isConfigStorageBusy={false}
        isSaving={false}
        onChange={() => undefined}
        onOpenConfigFolder={async () => undefined}
        onResetConfig={async () => undefined}
        onSave={async () => undefined}
        onSetPortableMode={() => undefined}
        onPersistedConfigChanged={() => undefined}
        onRequestClose={() => undefined}
        closeRequest={0}
        settingsHomeRequest={0}
        appUpdateFocusRequest={0}
        onAppUpdateFocusHandled={() => undefined}
        onAppUpdateStatusChange={() => undefined}
        initialProviderSettingsView="main"
      />
    </I18nProvider>,
  );

  switchSettingsCategory("general");
  const startup = screen.getByTestId("launch-at-startup-toggle");
  expect(startup).toBeDisabled();
  expect(screen.getByText("Not available in development builds.")).toBeInTheDocument();

  switchSettingsCategory("app-update");
  expect(screen.getByTestId("app-update-auto-check")).toBeDisabled();
  expect(screen.getByTestId("app-update-dev-hint")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Check for updates" })).toBeDisabled();
});
