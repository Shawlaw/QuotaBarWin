import { afterEach, expect, test, vi } from "vitest";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import {
  acknowledgeMainWindowClose,
  applyAppUpdate,
  applyRemoteUpdate,
  cancelProviderSignIn,
  checkRemoteUpdates,
  checkAppUpdate,
  copyImageToClipboard,
  disconnectProviderSignIn,
  dismissAppUpdateNotice,
  downloadAppUpdate,
  getApplicationUpdateNavigationRequest,
  getAppUpdateStatus,
  getCachedSnapshot,
  getProviderSetup,
  getInstalledRemoteProviderManifest,
  getRefreshView,
  installRemoteProviderManifest,
  installRemoteProviderRegistry,
  listenForMainWindowCloseRequests,
  listenRefreshViewUpdated,
  migrateRemoteProvidersToRegistry,
  getConfig,
  getNetworkProxy,
  openAppUpdateNotes,
  openProjectGithub,
  pollProviderSignIn,
  previewRemoteProviderRegistry,
  getTrayPopupPresentationId,
  refreshProvider,
  refreshRemoteProvider,
  refreshSnapshot,
  removeRemoteProvider,
  requestRefresh,
  resetTrayPopupSize,
  saveConfig,
  saveProviderSetup,
  setNetworkProxy,
  setTrayPopupAutoHeight,
  showMainWindow,
  showApplicationUpdate,
  testNetworkProxy,
  testProviderSetup,
  startProviderSignIn,
  startResizingCurrentWindow,
} from "./api";
import type { AppConfig, AppSnapshot, RefreshView } from "../types";
import refreshViewFixture from "../../fixtures/expected/refresh-view/02-c-first.json";

afterEach(() => {
  clearMocks();
});

const config: AppConfig = {
  schemaVersion: 17,
  refreshIntervalSeconds: 300,
  displayMode: "remaining",
  lowQuotaWarningThreshold: 20,
  language: "system",
  networkProxy: null,
  remoteProviderRegistry: {
    registryUrl: null,
    providerProxyUrl: null,
    autoUpdate: true,
  },
  providers: [],
};

const snapshot: AppSnapshot = {
  schemaVersion: 1,
  refreshedAt: "2026-06-09T10:00:00+08:00",
  providers: [],
};

test("api_invokes_core_snapshot_and_config_commands", async () => {
  const calls: Array<{ cmd: string; payload?: unknown }> = [];
  mockIPC((cmd, payload) => {
    calls.push({ cmd, payload });
    if (cmd === "refresh_snapshot") {
      return snapshot;
    }
    if (cmd === "get_cached_snapshot") {
      return null;
    }
    if (cmd === "get_config") {
      return config;
    }
    throw new Error(`unexpected command ${cmd}`);
  });

  await expect(refreshSnapshot()).resolves.toEqual(snapshot);
  await expect(getCachedSnapshot()).resolves.toBeNull();
  await expect(getConfig()).resolves.toEqual(config);
  expect(calls.map((call) => call.cmd)).toEqual([
    "refresh_snapshot",
    "get_cached_snapshot",
    "get_config",
  ]);
});

test("api_passes_refresh_provider_and_config_payloads_to_ipc", async () => {
  const payloads: Record<string, unknown> = {};
  mockIPC((cmd, payload) => {
    payloads[cmd] = payload;
    if (cmd === "refresh_provider") {
      return snapshot;
    }
    if (cmd === "save_config") {
      return { config, warnings: [] };
    }
    throw new Error(`unexpected command ${cmd}`);
  });

  await expect(refreshProvider("mock-codex")).resolves.toEqual(snapshot);
  await expect(saveConfig(null, config)).resolves.toEqual({
    config,
    warnings: [],
  });

  expect(payloads.refresh_provider).toEqual({ providerId: "mock-codex" });
  expect(payloads.save_config).toEqual({ base: null, next: config });
});

test("api_invokes_network_proxy_commands", async () => {
  const payloads: Record<string, unknown> = {};
  mockIPC((cmd, payload) => {
    payloads[cmd] = payload;
    if (cmd === "get_network_proxy") {
      return { kind: "http", url: "http://proxy.example.com:8080" };
    }
    if (cmd === "set_network_proxy") {
      return null;
    }
    if (cmd === "test_network_proxy") {
      return { success: true, statusCode: 200, elapsedMs: 120 };
    }
    throw new Error(`unexpected command ${cmd}`);
  });

  const proxy = await getNetworkProxy();
  await setNetworkProxy({
    kind: "socks5",
    url: "socks5://proxy.example.com:1080",
  });
  const result = await testNetworkProxy(
    { kind: "http", url: "http://proxy.example.com:8080" },
    "https://github.com/",
  );

  expect(proxy).toEqual({ kind: "http", url: "http://proxy.example.com:8080" });
  expect(result).toEqual({ success: true, statusCode: 200, elapsedMs: 120 });
  expect(payloads.set_network_proxy).toEqual({
    proxy: { kind: "socks5", url: "socks5://proxy.example.com:1080" },
  });
  expect(payloads.test_network_proxy).toEqual({
    proxy: { kind: "http", url: "http://proxy.example.com:8080" },
    targetUrl: "https://github.com/",
  });
});

test("api_invokes_application_update_commands", async () => {
  const calls: Array<{ cmd: string; payload?: unknown }> = [];
  const update = {
    configured: true,
    currentVersion: "1.0.3",
    available: true,
    version: "1.0.4",
    notesUrl: "https://example.com/releases/v1.0.4",
    downloaded: false,
  };
  mockIPC((cmd, payload) => {
    calls.push({ cmd, payload });
    if (cmd === "check_app_update") {
      return update;
    }
    if (cmd === "get_app_update_status") {
      return update;
    }
    if (cmd === "dismiss_app_update_notice") {
      return { ...update, dismissed: true };
    }
    if (cmd === "download_app_update") {
      return { ...update, downloaded: true };
    }
    if (cmd === "apply_app_update") {
      return null;
    }
    if (cmd === "open_project_github") {
      return null;
    }
    if (cmd === "open_app_update_notes") {
      return null;
    }
    if (cmd === "get_app_update_navigation_request") {
      return 7;
    }
    throw new Error(`unexpected command ${cmd}`);
  });

  await expect(getAppUpdateStatus()).resolves.toEqual(update);
  await expect(checkAppUpdate()).resolves.toEqual(update);
  await expect(dismissAppUpdateNotice()).resolves.toEqual({ ...update, dismissed: true });
  await expect(downloadAppUpdate()).resolves.toEqual({ ...update, downloaded: true });
  await expect(applyAppUpdate()).resolves.toBeNull();
  await expect(openProjectGithub()).resolves.toBeNull();
  await expect(openAppUpdateNotes(update.notesUrl)).resolves.toBeNull();
  await expect(getApplicationUpdateNavigationRequest()).resolves.toBe(7);
  expect(calls.map((call) => call.cmd)).toEqual([
    "get_app_update_status",
    "check_app_update",
    "dismiss_app_update_notice",
    "download_app_update",
    "apply_app_update",
    "open_project_github",
    "open_app_update_notes",
    "get_app_update_navigation_request",
  ]);
  expect(calls.find((call) => call.cmd === "open_app_update_notes")?.payload).toEqual({
    notesUrl: update.notesUrl,
  });
});

test("api_passes_rgba_pixels_to_the_image_clipboard_command", async () => {
  const calls: Array<{ cmd: string; payload?: unknown }> = [];
  mockIPC((cmd, payload) => {
    calls.push({ cmd, payload });
    if (cmd === "copy_image_to_clipboard") {
      return null;
    }
    throw new Error(`unexpected command ${cmd}`);
  });
  const image = { width: 2, height: 1, rgbaBase64: "AQIDBAUGBwg=" };

  await expect(copyImageToClipboard(image)).resolves.toBeNull();
  expect(calls).toEqual([{ cmd: "copy_image_to_clipboard", payload: { image } }]);
});

test("api_invokes_tray_popup_commands", async () => {
  const calls: Array<{ cmd: string; payload?: unknown }> = [];
  mockIPC((cmd, payload) => {
    calls.push({ cmd, payload });
    if (cmd === "get_tray_popup_presentation_id") {
      return 42;
    }
    if (cmd === "reset_tray_popup_size") {
      return null;
    }
    if (cmd === "show_main_window") {
      return null;
    }
    if (cmd === "show_application_update") {
      return null;
    }
    if (cmd === "start_tray_popup_resizing") {
      return null;
    }
    if (cmd === "set_tray_popup_auto_height") {
      return null;
    }
    throw new Error(`unexpected command ${cmd}`);
  });

  await expect(getTrayPopupPresentationId()).resolves.toBe(42);
  await expect(resetTrayPopupSize()).resolves.toBeNull();
  await expect(showMainWindow()).resolves.toBeNull();
  await expect(showApplicationUpdate()).resolves.toBeNull();
  await expect(startResizingCurrentWindow()).resolves.toBeNull();
  await expect(setTrayPopupAutoHeight(420)).resolves.toBeNull();
  expect(calls.map((call) => call.cmd)).toEqual([
    "get_tray_popup_presentation_id",
    "reset_tray_popup_size",
    "show_main_window",
    "show_application_update",
    "start_tray_popup_resizing",
    "set_tray_popup_auto_height",
  ]);
  expect(calls.at(-1)?.payload).toEqual({ height: 420 });
});

test("api_invokes_remote_provider_commands", async () => {
  const payloads: Record<string, unknown> = {};
  const registryResult = {
    installed: [
      {
        kind: "remote" as const,
        id: "remote-kimi",
        name: "Remote Kimi",
        enabled: true,
        manifestUrl: "https://example.com/provider.json",
        sourceUrl: "https://example.com/provider.cjs",
        runtime: "node",
        autoUpdate: true,
        updateIntervalSeconds: 3600,
        timeoutSeconds: 30,
      },
    ],
    skipped: [],
    failed: [],
  };
  const catalogResult = {
    entries: [
      {
        id: "remote-kimi",
        displayName: "Remote Kimi",
        version: "1.0.0",
        description: "Kimi usage",
        providerUrl: "https://example.com/provider.json",
        checksum: "sha256:manifest",
        installed: false,
        error: null,
      },
    ],
    fromCache: true,
    cachedAt: "2026-11-03T08:00:00Z",
    refreshError: null,
  };
  const manifestResult = registryResult.installed[0];
  const migrationResult = {
    migrated: ["remote-kimi"],
    skipped: [],
    failed: [],
  };
  mockIPC((cmd, payload) => {
    payloads[cmd] = payload;
    if (cmd === "preview_remote_provider_registry") {
      return catalogResult;
    }
    if (cmd === "install_remote_provider_manifest") {
      return manifestResult;
    }
    if (cmd === "install_remote_provider_registry") {
      return registryResult;
    }
    if (cmd === "migrate_remote_providers_to_registry") {
      return migrationResult;
    }
    if (cmd === "get_installed_remote_provider_manifest") {
      return {
        schemaVersion: 1,
        id: "remote-kimi",
        displayName: "Remote Kimi",
        runtime: "node",
        entry: "provider.cjs",
        requiredEnvVars: ["KIMI_API_KEY"],
        output: "provider-snapshot-v1",
        parameters: [{ name: "KIMI_API_KEY", kind: "secret", required: true }],
      };
    }
    if (cmd === "get_provider_setup") {
      return {
        providerId: "remote-kimi",
        providerType: "kimi-coding",
        displayName: "Remote Kimi",
        setupState: "pending",
        fields: [],
        hasUnknownEnvVars: false,
        canAutoDetect: false,
      };
    }
    if (cmd === "save_provider_setup") {
      return {
        providerId: "remote-kimi",
        providerType: "kimi-coding",
        displayName: "Work Kimi",
        setupState: "unverified",
        fields: [],
        hasUnknownEnvVars: false,
        canAutoDetect: false,
      };
    }
    if (cmd === "test_provider_setup") {
      return { success: true, provider: null };
    }
    if (cmd === "remove_remote_provider") {
      return null;
    }
    if (cmd === "apply_remote_update") {
      return null;
    }
    if (cmd === "refresh_remote_provider") {
      return { id: "remote-kimi", available: true, newChecksum: "sha256:abc" };
    }
    if (cmd === "check_remote_updates") {
      return [
        { id: "remote-kimi", available: true, newChecksum: "sha256:abc" },
      ];
    }
    throw new Error(`unexpected command ${cmd}`);
  });

  await expect(
    previewRemoteProviderRegistry(
      "https://example.com/registry.json",
      "http://proxy.example.com:8080",
      true,
    ),
  ).resolves.toEqual(catalogResult);
  await expect(
    installRemoteProviderManifest(
      "https://example.com/provider.json",
      "sha256:manifest",
      "http://proxy.example.com:8080",
      true,
      "https://example.com/registry.json",
      "2026-11-03T08:00:00Z",
    ),
  ).resolves.toEqual(manifestResult);
  await expect(
    installRemoteProviderRegistry(
      "https://example.com/registry.json",
      "http://proxy.example.com:8080",
      true,
    ),
  ).resolves.toEqual(registryResult);
  const targets = [{
    id: "remote-kimi",
    fromManifestUrl: "https://old.example.com/provider.json",
    manifestUrl: "https://example.com/provider.json",
    checksum: "sha256:manifest",
  }];
  await expect(
    migrateRemoteProvidersToRegistry(
      "https://example.com/registry.json",
      "http://proxy.example.com:8080",
      targets,
    ),
  ).resolves.toEqual(migrationResult);
  await expect(getInstalledRemoteProviderManifest("remote-kimi")).resolves.toMatchObject({
    id: "remote-kimi",
    parameters: [{ name: "KIMI_API_KEY", kind: "secret", required: true }],
  });
  await expect(getProviderSetup("remote-kimi")).resolves.toMatchObject({
    providerId: "remote-kimi",
    setupState: "pending",
  });
  await expect(saveProviderSetup({
    providerId: "remote-kimi",
    displayName: "Work Kimi",
    values: { REGION: "US" },
    secretUpdates: { KIMI_API_KEY: "test-only-secret" },
  })).resolves.toMatchObject({ setupState: "unverified" });
  await expect(testProviderSetup("remote-kimi")).resolves.toEqual({
    success: true,
    provider: null,
  });
  await expect(removeRemoteProvider("remote-kimi")).resolves.toBeNull();
  await expect(
    applyRemoteUpdate("remote-kimi", "https://example.com/kimi/provider.json"),
  ).resolves.toBeNull();
  await expect(refreshRemoteProvider("remote-kimi")).resolves.toEqual({
    id: "remote-kimi",
    available: true,
    newChecksum: "sha256:abc",
  });
  await expect(checkRemoteUpdates()).resolves.toEqual([
    { id: "remote-kimi", available: true, newChecksum: "sha256:abc" },
  ]);
  await expect(checkRemoteUpdates(true)).resolves.toEqual([
    { id: "remote-kimi", available: true, newChecksum: "sha256:abc" },
  ]);
  expect(payloads.check_remote_updates).toEqual({ installedManifestOnly: true });

  expect(payloads.install_remote_provider_registry).toEqual({
    url: "https://example.com/registry.json",
    proxyUrl: "http://proxy.example.com:8080",
    autoUpdate: true,
  });
  expect(payloads.migrate_remote_providers_to_registry).toEqual({
    url: "https://example.com/registry.json",
    proxyUrl: "http://proxy.example.com:8080",
    targets,
  });
  expect(payloads.preview_remote_provider_registry).toEqual({
    url: "https://example.com/registry.json",
    proxyUrl: "http://proxy.example.com:8080",
    forceRefresh: true,
  });
  expect(payloads.install_remote_provider_manifest).toEqual({
    url: "https://example.com/provider.json",
    checksum: "sha256:manifest",
    proxyUrl: "http://proxy.example.com:8080",
    autoUpdate: true,
    registryUrl: "https://example.com/registry.json",
    catalogCachedAt: "2026-11-03T08:00:00Z",
  });
  expect(payloads.get_installed_remote_provider_manifest).toEqual({ id: "remote-kimi" });
  expect(payloads.get_provider_setup).toEqual({ providerId: "remote-kimi" });
  expect(payloads.save_provider_setup).toEqual({
    request: {
      providerId: "remote-kimi",
      displayName: "Work Kimi",
      values: { REGION: "US" },
      secretUpdates: { KIMI_API_KEY: "test-only-secret" },
    },
  });
  expect(payloads.test_provider_setup).toEqual({ providerId: "remote-kimi" });
  expect(payloads.remove_remote_provider).toEqual({ id: "remote-kimi", deleteManagedSecrets: true });
  expect(payloads.apply_remote_update).toEqual({
    id: "remote-kimi",
    updateManifestUrl: "https://example.com/kimi/provider.json",
  });
  expect(payloads.refresh_remote_provider).toEqual({ id: "remote-kimi" });
});

test("api_invokes_provider_sign_in_commands_with_exact_names_and_args", async () => {
  const payloads: Record<string, unknown> = {};
  const attempt = {
    attemptId: "attempt-1",
    userCode: "TEST-CODE",
    verificationUrl: "https://example.com/device",
    intervalMs: 5000,
  };
  mockIPC((cmd, payload) => {
    payloads[cmd] = payload;
    if (cmd === "start_provider_sign_in") {
      return attempt;
    }
    if (cmd === "poll_provider_sign_in") {
      return true;
    }
    if (cmd === "cancel_provider_sign_in" || cmd === "disconnect_provider_sign_in") {
      return undefined;
    }
    throw new Error(`unexpected command ${cmd}`);
  });

  await expect(startProviderSignIn("acme-work")).resolves.toEqual(attempt);
  await expect(pollProviderSignIn("acme-work", "attempt-1")).resolves.toBe(true);
  await expect(cancelProviderSignIn("acme-work", "attempt-1")).resolves.toBeUndefined();
  await expect(disconnectProviderSignIn("acme-work")).resolves.toBeUndefined();

  expect(payloads.start_provider_sign_in).toEqual({ providerId: "acme-work" });
  expect(payloads.poll_provider_sign_in).toEqual({ providerId: "acme-work", attemptId: "attempt-1" });
  expect(payloads.cancel_provider_sign_in).toEqual({ providerId: "acme-work", attemptId: "attempt-1" });
  expect(payloads.disconnect_provider_sign_in).toEqual({ providerId: "acme-work" });
});

test("api_invokes_refresh_view_commands_with_exact_names_and_args", async () => {
  const calls: Array<{ cmd: string; payload?: unknown }> = [];
  mockIPC((cmd, payload) => {
    calls.push({ cmd, payload });
    if (cmd === "get_refresh_view" || cmd === "request_refresh") {
      return refreshViewFixture;
    }
    throw new Error(`unexpected command ${cmd}`);
  });

  await expect(getRefreshView()).resolves.toBe(refreshViewFixture);
  await expect(requestRefresh({ scope: "all" })).resolves.toBe(refreshViewFixture);
  await expect(
    requestRefresh({ scope: "provider", providerId: "fixture-a" }),
  ).resolves.toBe(refreshViewFixture);

  expect(calls).toEqual([
    { cmd: "get_refresh_view", payload: {} },
    { cmd: "request_refresh", payload: { scope: { scope: "all" } } },
    {
      cmd: "request_refresh",
      payload: { scope: { scope: "provider", providerId: "fixture-a" } },
    },
  ]);
});

test("api_returns_null_for_invalid_refresh_view_payloads", async () => {
  mockIPC((cmd) => {
    if (cmd === "get_refresh_view") {
      return { schemaVersion: 2, sessionId: "s", revision: 1 };
    }
    if (cmd === "request_refresh") {
      return "not-a-view";
    }
    throw new Error(`unexpected command ${cmd}`);
  });

  await expect(getRefreshView()).resolves.toBeNull();
  await expect(requestRefresh({ scope: "all" })).resolves.toBeNull();
});

test("api_propagates_request_refresh_backend_errors", async () => {
  mockIPC((cmd) => {
    if (cmd === "request_refresh") {
      throw "Provider fixture-x was not found";
    }
    throw new Error(`unexpected command ${cmd}`);
  });

  await expect(
    requestRefresh({ scope: "provider", providerId: "fixture-x" }),
  ).rejects.toBe("Provider fixture-x was not found");
});

test("api_listens_to_refresh_view_updated_and_drops_malformed_payloads", async () => {
  mockIPC(
    (cmd) => {
      throw new Error(`unexpected command ${cmd}`);
    },
    { shouldMockEvents: true },
  );
  const onView = vi.fn<(view: RefreshView) => void>();
  const unlisten = await listenRefreshViewUpdated(onView);

  await emit("refresh-view-updated", refreshViewFixture);
  await emit("refresh-view-updated", { schemaVersion: 1, sessionId: "garbage" });
  expect(onView).toHaveBeenCalledTimes(1);
  expect(onView).toHaveBeenCalledWith(refreshViewFixture);

  await unlisten();
  await emit("refresh-view-updated", refreshViewFixture);
  expect(onView).toHaveBeenCalledTimes(1);
});

test("api_acknowledges_main_window_close_requests_before_handling_them", async () => {
  const order: string[] = [];
  const calls: Array<{ cmd: string; payload?: unknown }> = [];
  mockIPC(
    (cmd, payload) => {
      calls.push({ cmd, payload });
      order.push(`invoked:${cmd}`);
      return true;
    },
    { shouldMockEvents: true },
  );
  const onCloseRequested = vi.fn(() => order.push("handled"));
  const unlisten = await listenForMainWindowCloseRequests(onCloseRequested);

  await emit("main-window-close-requested", { token: 7 });
  await vi.waitFor(() => expect(order).toContain("handled"));

  expect(calls).toEqual([
    { cmd: "acknowledge_main_window_close", payload: { token: 7 } },
  ]);
  expect(order).toEqual(["invoked:acknowledge_main_window_close", "handled"]);

  await unlisten();
});

test("api_handles_the_close_request_even_when_the_acknowledgement_fails", async () => {
  mockIPC(
    (cmd) => {
      if (cmd === "acknowledge_main_window_close") {
        throw new Error("ipc unavailable");
      }
      return null;
    },
    { shouldMockEvents: true },
  );
  const onCloseRequested = vi.fn<() => void>();
  const unlisten = await listenForMainWindowCloseRequests(onCloseRequested);

  await emit("main-window-close-requested", { token: 8 });
  await vi.waitFor(() => expect(onCloseRequested).toHaveBeenCalledTimes(1));

  await unlisten();
});

test("api_invokes_the_close_acknowledgement_with_its_token", async () => {
  const calls: Array<{ cmd: string; payload?: unknown }> = [];
  mockIPC((cmd, payload) => {
    calls.push({ cmd, payload });
    return true;
  });

  await expect(acknowledgeMainWindowClose(9)).resolves.toBeUndefined();
  expect(calls).toEqual([{ cmd: "acknowledge_main_window_close", payload: { token: 9 } }]);
});
