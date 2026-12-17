import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type {
  AppConfig,
  AppSnapshot,
  AdoptSecretResult,
  RevealSecretResult,
  ConfigStorageInfo,
  LocalApiAccessToken,
  LocalApiNetworkInterface,
  LocalApiStatus,
  ManagedSecretsEncryptionStatus,
  NotificationSettings,
  ProxyConfig,
  ProxyTestResult,
  QuotaEvent,
  RefreshRequestScope,
  RefreshView,
  RemoteProviderCatalogResult,
  RemoteProviderConfig,
  RemoteProviderManifest,
  ProviderSignInAttempt,
  ProviderSetupDescriptor,
  ProviderSetupTestResult,
  RegistryMigrationResult,
  RegistryMigrationTarget,
  SaveProviderSetupRequest,
  SaveConfigOutcome,
  TestChannelOutcome,
  TestNotificationResult,
} from "../types";
import { DEFAULT_REMOTE_PROVIDER_REGISTRY_URL } from "./defaults";
import { parseRefreshView } from "./refreshView";

function hasTauriInternals(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

const fallbackConfig: AppConfig = {
  schemaVersion: 20,
  refreshIntervalSeconds: 300,
  displayMode: "remaining",
  lowQuotaWarningThreshold: 20,
  launchAtStartup: false,
  logLevel: "info",
  logMaxBytes: 10 * 1024 * 1024,
  logQuotaData: false,
  language: "zh-CN",
  theme: "system",
  networkProxy: null,
  appUpdate: {
    autoCheck: true,
  },
  localApi: {
    enabled: false,
    bindTarget: { kind: "loopback" },
    port: 41833,
  },
  notifications: {
    toastEnabled: false,
    webhookEnabled: false,
    webhooks: [],
    events: [
      "app-update-applied",
      "quota-reset",
      "quota-recovered-unexpected",
      "quota-exhausted",
      "quota-low",
      "provider-error",
      "provider-recovered",
    ],
  },
  remoteProviderRegistry: {
    registryUrl: DEFAULT_REMOTE_PROVIDER_REGISTRY_URL,
    providerProxyUrl: null,
    autoUpdate: true,
  },
  providers: [],
};

const fallbackSnapshot: AppSnapshot = {
  schemaVersion: 1,
  refreshedAt: new Date().toISOString(),
  providers: [
    {
      id: "browser-preview",
      name: "Browser Preview",
      status: "ok",
      source: "mock",
      updatedAt: new Date().toISOString(),
      error: null,
      diagnostics: null,
      metadata: null,
      windows: [
        {
          id: "5h",
          label: "5h window",
          used: 28,
          limit: 100,
          unit: "percent",
          usedPercent: 28,
          remainingPercent: 72,
          resetAt: null,
          resetText: "resets in 2h 30m",
          confidence: "estimated",
        },
        {
          id: "weekly",
          label: "Weekly limit",
          used: 12,
          limit: 100,
          unit: "percent",
          usedPercent: 12,
          remainingPercent: 88,
          resetAt: null,
          resetText: "resets Fri 10:01",
          confidence: "estimated",
        },
        {
          id: "daily",
          label: "Daily",
          used: 55,
          limit: 100,
          unit: "percent",
          usedPercent: 55,
          remainingPercent: 45,
          resetAt: null,
          resetText: "resets tomorrow",
          confidence: "estimated",
        },
        {
          id: "monthly",
          label: "Monthly",
          used: 70,
          limit: 100,
          unit: "percent",
          usedPercent: 70,
          remainingPercent: 30,
          resetAt: null,
          resetText: "resets 2026/06/30",
          confidence: "estimated",
        },
        {
          id: "token",
          label: "Token pool",
          used: 92,
          limit: 100,
          unit: "percent",
          usedPercent: 92,
          remainingPercent: 8,
          resetAt: null,
          resetText: "resets soon",
          confidence: "estimated",
        },
      ],
    },
  ],
};

const fallbackStorageInfo: ConfigStorageInfo = {
  mode: "app-data",
  configPath:
    "Browser preview: Tauri config path is available in the desktop app",
  configDir: "Browser preview",
  appDataConfigPath: "Browser preview AppData path",
  portableConfigPath: "Browser preview portable path",
  portableMarkerPath: "Browser preview portable marker",
};

export async function refreshSnapshot(): Promise<AppSnapshot> {
  if (!hasTauriInternals()) {
    return fallbackSnapshot;
  }

  return invoke<AppSnapshot>("refresh_snapshot");
}

export async function refreshProvider(
  providerId: string,
): Promise<AppSnapshot> {
  if (!hasTauriInternals()) {
    return {
      ...fallbackSnapshot,
      providers: fallbackSnapshot.providers.filter(
        (provider) => provider.id === providerId,
      ),
    };
  }

  return invoke<AppSnapshot>("refresh_provider", { providerId });
}

export async function getCachedSnapshot(): Promise<AppSnapshot | null> {
  if (!hasTauriInternals()) {
    return fallbackSnapshot;
  }

  return invoke<AppSnapshot | null>("get_cached_snapshot");
}

export async function getQuotaEventHistory(): Promise<QuotaEvent[]> {
  if (!hasTauriInternals()) {
    return [];
  }

  return invoke<QuotaEvent[]>("get_quota_event_history");
}

export async function clearQuotaEventHistory(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  await invoke<void>("clear_quota_event_history");
}

export async function sendTestNotification(
  settings: NotificationSettings,
): Promise<TestNotificationResult> {
  if (!hasTauriInternals()) {
    void settings;
    return {
      toast: { status: "skipped", detail: "desktop only" },
      webhooks: [],
    };
  }

  return invoke<TestNotificationResult>("send_test_notification", { settings });
}

export async function getConfig(): Promise<AppConfig> {
  if (!hasTauriInternals()) {
    return fallbackConfig;
  }

  return invoke<AppConfig>("get_config");
}

export async function getConfigStorageInfo(): Promise<ConfigStorageInfo> {
  if (!hasTauriInternals()) {
    return fallbackStorageInfo;
  }

  return invoke<ConfigStorageInfo>("get_config_storage_info");
}

export async function getLocalApiStatus(): Promise<LocalApiStatus> {
  if (!hasTauriInternals()) {
    return {
      enabled: false,
      running: false,
      endpoints: [],
      requiresAuth: false,
      tokenConfigured: false,
      error: null,
    };
  }

  return invoke<LocalApiStatus>("get_local_api_status");
}

export async function listLocalApiNetworkInterfaces(): Promise<LocalApiNetworkInterface[]> {
  if (!hasTauriInternals()) {
    return [];
  }

  return invoke<LocalApiNetworkInterface[]>("list_local_api_network_interfaces");
}

export async function getLocalApiAccessToken(): Promise<LocalApiAccessToken> {
  if (!hasTauriInternals()) {
    throw new Error("Local integration API tokens are available only in the desktop app");
  }

  return invoke<LocalApiAccessToken>("get_local_api_access_token");
}

export async function setLocalApiAccessToken(
  token?: string,
): Promise<LocalApiAccessToken> {
  if (!hasTauriInternals()) {
    throw new Error("Local integration API tokens are available only in the desktop app");
  }

  return invoke<LocalApiAccessToken>("set_local_api_access_token", { token });
}

const FALLBACK_MANAGED_SECRETS_STATUS: ManagedSecretsEncryptionStatus = {
  storage: "encrypted",
  promptPending: false,
  plaintextCount: 0,
  encryptedCount: 0,
};

export async function getManagedSecretsEncryptionStatus(): Promise<ManagedSecretsEncryptionStatus> {
  if (!hasTauriInternals()) {
    return FALLBACK_MANAGED_SECRETS_STATUS;
  }

  return invoke<ManagedSecretsEncryptionStatus>("get_managed_secrets_encryption_status");
}

export async function enableManagedSecretsEncryption(): Promise<number> {
  if (!hasTauriInternals()) {
    return 0;
  }

  return invoke<number>("enable_managed_secrets_encryption");
}

export async function disableManagedSecretsEncryption(): Promise<number> {
  if (!hasTauriInternals()) {
    return 0;
  }

  return invoke<number>("disable_managed_secrets_encryption");
}

export async function dismissManagedSecretsEncryptionPrompt(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  return invoke<void>("dismiss_managed_secrets_encryption_prompt");
}

export async function getAppVersion(): Promise<string> {
  if (!hasTauriInternals()) {
    return "browser-preview";
  }
  return invoke<string>("get_app_version");
}

export type ClipboardImagePayload = {
  width: number;
  height: number;
  rgbaBase64: string;
};

export async function copyImageToClipboard(image: ClipboardImagePayload): Promise<void> {
  if (!hasTauriInternals()) {
    void image;
    throw new Error("Image clipboard capture is available only in the desktop app");
  }

  return invoke<void>("copy_image_to_clipboard", { image });
}

// Dev builds (identifier com.quotabarwin.app.dev from tauri.dev.conf.json)
// disable release-only features such as autostart and app updates.
export async function getIsDevBuild(): Promise<boolean> {
  if (!hasTauriInternals()) {
    return false;
  }
  return invoke<boolean>("get_is_dev_build");
}

// Dev-build only: copy a running release's config, secrets, and caches into
// this dev exe's portable directory, then restart so the dev build walks the
// real upgrade/migration path. The source prefers a running portable release's
// directory and falls back to the AppData installation.
export type DevConfigCloneResult = {
  sourceDir: string;
  fromPortableProcess: boolean;
};

export async function devPreviewCloneSource(): Promise<DevConfigCloneResult> {
  if (!hasTauriInternals()) {
    return { sourceDir: "", fromPortableProcess: false };
  }
  return invoke<DevConfigCloneResult>("dev_preview_clone_source");
}

export async function devCloneReleaseConfig(): Promise<DevConfigCloneResult> {
  if (!hasTauriInternals()) {
    return { sourceDir: "", fromPortableProcess: false };
  }
  return invoke<DevConfigCloneResult>("dev_clone_release_config");
}

export async function devRestartApp(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }
  return invoke<void>("dev_restart_app");
}

export async function openProjectGithub(): Promise<void> {
  if (!hasTauriInternals()) {
    window.open("https://github.com/Shawlaw/QuotaBarWin", "_blank", "noopener,noreferrer");
    return;
  }

  return invoke<void>("open_project_github");
}

export async function saveConfig(
  base: AppConfig | null,
  next: AppConfig,
): Promise<SaveConfigOutcome> {
  if (!hasTauriInternals()) {
    return { config: next, warnings: [] };
  }

  return invoke<SaveConfigOutcome>("save_config", { base, next });
}

export async function setPortableMode(
  enabled: boolean,
): Promise<ConfigStorageInfo> {
  if (!hasTauriInternals()) {
    void enabled;
    return fallbackStorageInfo;
  }

  return invoke<ConfigStorageInfo>("set_portable_mode", { enabled });
}

export async function resetConfig(): Promise<AppConfig> {
  if (!hasTauriInternals()) {
    return fallbackConfig;
  }

  return invoke<AppConfig>("reset_config");
}

export async function openConfigFolder(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  return invoke<void>("open_config_folder");
}

export async function openRemoteProviderGuide(): Promise<void> {
  if (!hasTauriInternals()) {
    window.open("/remote-provider-guide.html", "_blank", "noopener,noreferrer");
    return;
  }

  return invoke<void>("open_remote_provider_guide");
}

export async function openWebhookTemplateGuide(): Promise<void> {
  if (!hasTauriInternals()) {
    window.open("/webhook-template-guide.html", "_blank", "noopener,noreferrer");
    return;
  }

  return invoke<void>("open_webhook_template_guide");
}

export type UpdateInfo = {
  id: string;
  error?: string | null;
  available: boolean;
  newChecksum: string | null;
  updateManifestUrl?: string | null;
  currentVersion?: string | null;
  newVersion?: string | null;
  checkedAt?: string | null;
};

export type AppUpdateInfo = {
  configured: boolean;
  currentVersion: string;
  available: boolean;
  version: string | null;
  notesUrl: string | null;
  downloaded: boolean;
  checkedAt?: string | null;
  error?: string | null;
  dismissed?: boolean;
};

export type AppUpdateStatusEvent = {
  info: AppUpdateInfo;
  animate: boolean;
};

const unavailableAppUpdate: AppUpdateInfo = {
  configured: false,
  currentVersion: "Browser Preview",
  available: false,
  version: null,
  notesUrl: null,
  downloaded: false,
  checkedAt: null,
  error: null,
  dismissed: false,
};

export async function getAppUpdateStatus(): Promise<AppUpdateInfo> {
  if (!hasTauriInternals()) {
    return unavailableAppUpdate;
  }

  return invoke<AppUpdateInfo>("get_app_update_status");
}

export async function checkAppUpdate(): Promise<AppUpdateInfo> {
  if (!hasTauriInternals()) {
    return unavailableAppUpdate;
  }

  return invoke<AppUpdateInfo>("check_app_update");
}

export async function dismissAppUpdateNotice(): Promise<AppUpdateInfo> {
  if (!hasTauriInternals()) {
    return { ...unavailableAppUpdate, dismissed: true };
  }

  return invoke<AppUpdateInfo>("dismiss_app_update_notice");
}

export async function downloadAppUpdate(): Promise<AppUpdateInfo> {
  if (!hasTauriInternals()) {
    return unavailableAppUpdate;
  }

  return invoke<AppUpdateInfo>("download_app_update");
}

export async function applyAppUpdate(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  return invoke<void>("apply_app_update");
}

// Fetches the release notes of the currently offered update for in-app
// display. Rejects when notes are unavailable; callers fall back to the
// external release-page button.
export async function fetchAppUpdateNotes(language: string): Promise<string> {
  if (!hasTauriInternals()) {
    throw new Error("Application update notes are unavailable in the browser preview");
  }

  return invoke<string>("fetch_app_update_notes", { language });
}

export async function openAppUpdateNotes(notesUrl: string): Promise<void> {
  if (!hasTauriInternals()) {
    window.open(notesUrl, "_blank", "noopener,noreferrer");
    return;
  }

  return invoke<void>("open_app_update_notes", { notesUrl });
}

export async function openExternalLink(url: string): Promise<void> {
  if (!hasTauriInternals()) {
    window.open(url, "_blank", "noopener,noreferrer");
    return;
  }

  return invoke<void>("open_external_link", { url });
}

export async function getNetworkProxy(): Promise<ProxyConfig | null> {
  if (!hasTauriInternals()) {
    return null;
  }

  return invoke<ProxyConfig | null>("get_network_proxy");
}

export async function setNetworkProxy(
  proxy: ProxyConfig | null,
): Promise<void> {
  if (!hasTauriInternals()) {
    void proxy;
    return;
  }

  return invoke<void>("set_network_proxy", { proxy });
}

export async function testNetworkProxy(
  proxy: ProxyConfig,
  targetUrl: string,
): Promise<ProxyTestResult> {
  if (!hasTauriInternals()) {
    throw new Error("Proxy testing is not available in browser preview");
  }

  return invoke<ProxyTestResult>("test_network_proxy", { proxy, targetUrl });
}

export type RegistryInstallFailure = {
  id: string;
  error: string;
};

export type RegistryInstallResult = {
  installed: RemoteProviderConfig[];
  skipped: string[];
  failed: RegistryInstallFailure[];
};

export async function previewRemoteProviderRegistry(
  url: string,
  proxyUrl: string | null,
  forceRefresh = false,
): Promise<RemoteProviderCatalogResult> {
  if (!hasTauriInternals()) {
    void url;
    void proxyUrl;
    void forceRefresh;
    return {
      entries: [],
      fromCache: false,
      cachedAt: null,
      refreshError: null,
    };
  }

  return invoke<RemoteProviderCatalogResult>("preview_remote_provider_registry", {
    url,
    proxyUrl,
    forceRefresh,
  });
}

export async function installRemoteProviderManifest(
  url: string,
  checksum: string | null,
  proxyUrl: string | null,
  autoUpdate: boolean,
  registryUrl: string | null = null,
  catalogCachedAt: string | null = null,
): Promise<RemoteProviderConfig> {
  if (!hasTauriInternals()) {
    void url;
    void checksum;
    void proxyUrl;
    void autoUpdate;
    void registryUrl;
    void catalogCachedAt;
    throw new Error(
      "Installing a remote provider manifest is not available in browser preview",
    );
  }

  return invoke<RemoteProviderConfig>("install_remote_provider_manifest", {
    url,
    checksum,
    proxyUrl,
    autoUpdate,
    registryUrl,
    catalogCachedAt,
  });
}

export async function installRemoteProviderRegistry(
  url: string,
  proxyUrl: string | null,
  autoUpdate: boolean,
): Promise<RegistryInstallResult> {
  if (!hasTauriInternals()) {
    void url;
    void proxyUrl;
    void autoUpdate;
    throw new Error(
      "Installing remote provider registry is not available in browser preview",
    );
  }

  return invoke<RegistryInstallResult>("install_remote_provider_registry", {
    url,
    proxyUrl,
    autoUpdate,
  });
}

export async function migrateRemoteProvidersToRegistry(
  url: string,
  proxyUrl: string | null,
  targets: RegistryMigrationTarget[],
): Promise<RegistryMigrationResult> {
  if (!hasTauriInternals()) {
    void url;
    void proxyUrl;
    throw new Error(
      "Migrating installed remote providers is not available in browser preview",
    );
  }

  return invoke<RegistryMigrationResult>("migrate_remote_providers_to_registry", {
    url,
    proxyUrl,
    targets,
  });
}

export async function getInstalledRemoteProviderManifest(
  id: string,
): Promise<RemoteProviderManifest> {
  if (!hasTauriInternals()) {
    void id;
    return {
      schemaVersion: 1,
      id: "browser-preview",
      displayName: "Browser Preview",
      runtime: "node",
      entry: "provider.cjs",
      requiredEnvVars: [],
      output: "provider-snapshot-v1",
      permissions: [],
      defaultConfig: {},
      parameters: [],
      checksums: {},
    };
  }

  return invoke<RemoteProviderManifest>("get_installed_remote_provider_manifest", { id });
}

export async function getProviderSetup(
  providerId: string,
): Promise<ProviderSetupDescriptor> {
  if (!hasTauriInternals()) {
    return {
      providerId,
      providerType: "browser-preview",
      displayName: "Browser Preview",
      setupState: "ready",
      fields: [],
      unknownEnvVars: [],
      hasUnknownEnvVars: false,
      canAutoDetect: true,
    };
  }

  return invoke<ProviderSetupDescriptor>("get_provider_setup", { providerId });
}

export async function startProviderSignIn(providerId: string): Promise<ProviderSignInAttempt> {
  return invoke<ProviderSignInAttempt>("start_provider_sign_in", { providerId });
}

export async function pollProviderSignIn(providerId: string, attemptId: string): Promise<boolean> {
  return invoke<boolean>("poll_provider_sign_in", { providerId, attemptId });
}

export async function cancelProviderSignIn(providerId: string, attemptId: string): Promise<void> {
  return invoke<void>("cancel_provider_sign_in", { providerId, attemptId });
}

export async function disconnectProviderSignIn(providerId: string): Promise<void> {
  return invoke<void>("disconnect_provider_sign_in", { providerId });
}

export async function adoptParameterAsManagedSecret(
  providerId: string,
  parameterName: string,
): Promise<AdoptSecretResult> {
  if (!hasTauriInternals()) {
    throw new Error("Moving credentials is available only in the desktop app");
  }

  return invoke<AdoptSecretResult>("adopt_parameter_as_managed_secret", {
    providerId,
    parameterName,
  });
}

export async function revealManagedSecret(
  providerId: string,
  parameterName: string,
): Promise<RevealSecretResult> {
  if (!hasTauriInternals()) {
    throw new Error("Viewing credentials is available only in the desktop app");
  }

  return invoke<RevealSecretResult>("reveal_managed_secret", {
    providerId,
    parameterName,
  });
}

export async function copyManagedSecret(
  providerId: string,
  parameterName: string,
): Promise<void> {
  if (!hasTauriInternals()) {
    throw new Error("Copying credentials is available only in the desktop app");
  }

  return invoke<void>("copy_managed_secret", {
    providerId,
    parameterName,
  });
}

export async function saveProviderSetup(
  request: SaveProviderSetupRequest,
): Promise<ProviderSetupDescriptor> {
  if (!hasTauriInternals()) {
    void request;
    throw new Error("Saving Provider setup is not available in browser preview");
  }

  return invoke<ProviderSetupDescriptor>("save_provider_setup", { request });
}

export async function testProviderSetup(
  providerId: string,
): Promise<ProviderSetupTestResult> {
  if (!hasTauriInternals()) {
    return {
      success: true,
      provider: null,
    };
  }

  return invoke<ProviderSetupTestResult>("test_provider_setup", { providerId });
}

export async function removeRemoteProvider(
  id: string,
  deleteManagedSecrets = true,
): Promise<void> {
  if (!hasTauriInternals()) {
    void id;
    void deleteManagedSecrets;
    return;
  }

  return invoke<void>("remove_remote_provider", { id, deleteManagedSecrets });
}

export async function refreshRemoteProvider(id: string): Promise<UpdateInfo> {
  if (!hasTauriInternals()) {
    void id;
    return {
      id: "",
      available: false,
      newChecksum: null,
      updateManifestUrl: null,
      currentVersion: null,
      newVersion: null,
      checkedAt: null
    };
  }

  return invoke<UpdateInfo>("refresh_remote_provider", { id });
}

export async function checkRemoteUpdates(installedManifestOnly = false): Promise<UpdateInfo[]> {
  if (!hasTauriInternals()) {
    return [];
  }

  return invoke<UpdateInfo[]>(
    "check_remote_updates",
    installedManifestOnly ? { installedManifestOnly } : undefined
  );
}

export async function applyRemoteUpdate(
  id: string,
  updateManifestUrl?: string | null
): Promise<void> {
  if (!hasTauriInternals()) {
    void id;
    void updateManifestUrl;
    return;
  }

  return invoke<void>("apply_remote_update", {
    id,
    updateManifestUrl: updateManifestUrl ?? null
  });
}

export async function exportDiagnostics(outputPath: string): Promise<void> {
  if (!hasTauriInternals()) {
    void outputPath;
    return;
  }

  return invoke<void>("export_diagnostics", { outputPath });
}

export async function listenForRefreshRequests(
  onRefresh: () => void,
): Promise<() => void> {
  if (!hasTauriInternals()) {
    void onRefresh;
    return () => undefined;
  }

  return listen("refresh-requested", onRefresh);
}

export async function listenForSnapshotUpdates(
  onSnapshot: (snapshot: AppSnapshot) => void,
): Promise<() => void> {
  if (!hasTauriInternals()) {
    void onSnapshot;
    return () => undefined;
  }

  return listen<AppSnapshot>("snapshot-refreshed", (event) =>
    onSnapshot(event.payload),
  );
}

export async function listenForConfigSaved(
  onConfig: (config: AppConfig) => void,
): Promise<() => void> {
  if (!hasTauriInternals()) {
    void onConfig;
    return () => undefined;
  }

  return listen<AppConfig>("config-saved", (event) => onConfig(event.payload));
}

export interface MainWindowCloseRequest {
  token: number;
}

// Confirms that a close request reached the renderer. The backend hides the
// window by itself when a request is not acknowledged in time, which is the
// only way to close it once the renderer can no longer run.
export async function acknowledgeMainWindowClose(token: number): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  await invoke<void>("acknowledge_main_window_close", { token });
}

export async function listenForMainWindowCloseRequests(
  onCloseRequested: () => void,
): Promise<() => void> {
  if (!hasTauriInternals()) {
    void onCloseRequested;
    return () => undefined;
  }

  return listen<MainWindowCloseRequest>("main-window-close-requested", (event) => {
    // Acknowledge before anything else: resolving unsaved settings may keep
    // the window open for as long as the user needs. A failed confirmation
    // leaves the backend timeout as the fallback, so it is not an error here.
    void acknowledgeMainWindowClose(event.payload.token).catch(() => undefined);
    onCloseRequested();
  });
}

export async function listenForAppUpdateStatus(
  onStatus: (status: AppUpdateStatusEvent) => void,
): Promise<() => void> {
  if (!hasTauriInternals()) {
    void onStatus;
    return () => undefined;
  }

  return listen<AppUpdateStatusEvent>("app-update-status-changed", (event) =>
    onStatus(event.payload),
  );
}

export async function listenForTrayPopupShown(
  onShown: (presentationId: number) => void,
): Promise<() => void> {
  if (!hasTauriInternals()) {
    void onShown;
    return () => undefined;
  }

  return listen<{ presentationId: number }>("tray-popup-shown", (event) =>
    onShown(event.payload.presentationId),
  );
}

export async function getTrayPopupPresentationId(): Promise<number> {
  if (!hasTauriInternals()) {
    return 0;
  }

  return invoke<number>("get_tray_popup_presentation_id");
}

export async function listenForSingleInstance(
  onSecondInstance: (message: string) => void,
): Promise<() => void> {
  if (!hasTauriInternals()) {
    void onSecondInstance;
    return () => undefined;
  }

  return listen<string>("single-instance", (event) =>
    onSecondInstance(event.payload),
  );
}

export async function hideCurrentWindow(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  await getCurrentWindow().hide();
}

// Hides via a backend command: the JS window API would require a window
// capability this app does not grant.
export async function hideMainWindow(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  await invoke<void>("hide_main_window");
}

export async function hideTrayPopup(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  return invoke<void>("hide_tray_popup");
}

export async function showMainWindow(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  return invoke<void>("show_main_window");
}

export async function showApplicationUpdate(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  return invoke<void>("show_application_update");
}

export async function getApplicationUpdateNavigationRequest(): Promise<number> {
  if (!hasTauriInternals()) {
    return 0;
  }

  return invoke<number>("get_app_update_navigation_request");
}

export async function listenForApplicationUpdateRequests(
  onOpen: (requestId: number) => void,
): Promise<() => void> {
  if (!hasTauriInternals()) {
    void onOpen;
    return () => undefined;
  }

  return listen<number>("open-app-update", (event) => onOpen(event.payload));
}

export async function resetTrayPopupSize(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  return invoke<void>("reset_tray_popup_size");
}

export async function setTrayPopupAutoHeight(height: number): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  return invoke<void>("set_tray_popup_auto_height", { height });
}

export async function startDraggingCurrentWindow(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  return invoke<void>("start_tray_popup_dragging");
}

export async function startResizingCurrentWindow(): Promise<void> {
  if (!hasTauriInternals()) {
    return;
  }

  return invoke<void>("start_tray_popup_resizing");
}

// --- Progressive refresh (RefreshViewV1) ---------------------------------
// See docs/refresh-pipeline.md §8. `get_refresh_view` is a local, immediate
// read; `request_refresh` only registers a ticket and answers with the current
// view; progress arrives through the `refresh-view-updated` event. Every
// payload is validated by `parseRefreshView` so garbage never reaches the UI.

export type UnlistenFn = () => void;

const fallbackRefreshView: RefreshView = {
  schemaVersion: 1,
  sessionId: "browser-preview",
  contextId: "browser-preview",
  revision: 1,
  configPresentationRevision: 1,
  snapshot: fallbackSnapshot,
  instances: [
    {
      instanceId: "browser-preview",
      generation: 1,
      phase: "idle",
      stale: false,
      rowIds: ["browser-preview"],
    },
  ],
  rounds: [],
};

/** `get_refresh_view`: the authoritative view, resolved `null` on an invalid payload. */
export async function getRefreshView(): Promise<RefreshView | null> {
  if (!hasTauriInternals()) {
    return fallbackRefreshView;
  }

  return parseRefreshView(await invoke<unknown>("get_refresh_view"));
}

/**
 * `request_refresh` with a `RefreshRequestScope` as the `scope` argument.
 * Backend errors (for example `"Provider X was not found"`) reject with the
 * backend's error string; an invalid result resolves `null`.
 */
export async function requestRefresh(
  scope: RefreshRequestScope,
): Promise<RefreshView | null> {
  if (!hasTauriInternals()) {
    void scope;
    return fallbackRefreshView;
  }

  return parseRefreshView(await invoke<unknown>("request_refresh", { scope }));
}

/** Subscribes to `refresh-view-updated`; malformed payloads are dropped. */
export async function listenRefreshViewUpdated(
  onView: (view: RefreshView) => void,
): Promise<UnlistenFn> {
  if (!hasTauriInternals()) {
    void onView;
    return () => undefined;
  }

  return listen<unknown>("refresh-view-updated", (event) => {
    const view = parseRefreshView(event.payload);
    if (view !== null) {
      onView(view);
    }
  });
}
