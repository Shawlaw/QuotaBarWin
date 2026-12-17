import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { remote } from "webdriverio";
import { download as downloadEdgeDriver } from "edgedriver";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const isWindows = process.platform === "win32";
const devBuild = process.argv.includes("--dev");
const npmCommand = isWindows ? "npm.cmd" : "npm";
const cargoTargetDir = devBuild
  ? path.join(root, "src-tauri", "target", "e2e-dev")
  : path.join(root, "src-tauri", "target");
const appExecutable = path.join(
  cargoTargetDir,
  devBuild ? "debug" : "release",
  isWindows ? "quotabarwin.exe" : "quotabarwin"
);
const tauriDriver = resolveTauriDriver();
const nativeDriver = process.env.MSEDGEDRIVER ?? await downloadEdgeDriver();
const port = Number(process.env.TAURI_DRIVER_PORT ?? 4444);
const portableDir = path.dirname(appExecutable);
const configPath = path.join(portableDir, "config.quotaBarWin.json");
const logPath = path.join(portableDir, "quotabarwin.log");
const portableMarkerPath = path.join(portableDir, "quotabarwin.portable");
const e2eProviderRoot = path.join(portableDir, "providers", "remote");
const e2eManagedSecretRoot = path.join(
  portableDir,
  "secrets",
  "providers",
  "e2e-remote-setup"
);
const e2eLocalManifestId = "e2e-local-manifest";
const e2eLocalManifestName = "E2E Local Manifest";
const e2eLocalManifestDir = path.join(e2eProviderRoot, "e2e-local-manifest-source");
const e2eLocalManifestPath = path.join(e2eLocalManifestDir, "provider.json");
const e2eLocalManifestUpdatedVersion = "1.1.0";
const e2eConflictingManifestVersion = "9.0.0";
const e2eConflictingRegistryDir = path.join(
  e2eProviderRoot,
  "e2e-conflicting-registry"
);
const e2eConflictingRegistryPath = path.join(
  e2eConflictingRegistryDir,
  "registry.json"
);
const e2eConflictingManifestDir = path.join(
  e2eConflictingRegistryDir,
  "conflict"
);
const e2eConflictingManifestPath = path.join(
  e2eConflictingManifestDir,
  "provider.json"
);
const trayPopupLabel = "tray-popup";

let driverProcess;
let app;

try {
  assertNoConflictingAppInstance();
  if (devBuild) {
    run(
      npmCommand,
      [
        "run",
        "tauri",
        "--",
        "build",
        "--no-bundle",
        "--debug",
        "--config",
        "src-tauri/tauri.dev.conf.json",
        "--config",
        "src-tauri/tauri.e2e.dev.conf.json"
      ],
      root,
      { CARGO_TARGET_DIR: cargoTargetDir }
    );
  } else {
    run(npmCommand, ["run", "build"], root);
    run("cargo", ["build", "--release", "--features", "tauri/custom-protocol"], path.join(root, "src-tauri"));
  }
  assertBuiltAppExists();
  writeE2eConfig();
  assertE2eConfigWritten();

  driverProcess = spawn(tauriDriver, ["--port", String(port), "--native-driver", nativeDriver], {
    env: { ...process.env, QBWIN_E2E: "1" },
    stdio: "inherit"
  });
  await waitForPort(port);

  app = await remote({
    logLevel: "error",
    hostname: "127.0.0.1",
    port,
    path: "/",
    capabilities: {
      "tauri:options": {
        application: appExecutable
      }
    }
  });

  // Tauri creates the hidden tray popup during startup. WebDriver can attach to that window
  // first, so explicitly select the main window before exercising the application UI.
  await switchToWindowWithTestId("open-overview");
  await dismissSecretEncryptionUpgradePrompt();
  await assertAppStartedAndShowsQuota();
  await assertAddProviderInstalledSectionRoundTrip();
  await assertContextMenuIsFiltered();
  await assertConfigCanBeSaved();
  await assertProviderSetupCanSaveTestAndEnable();
  await assertRemoteProviderCanRefreshAndTimeout();
  await assertTrayPopupInteractions();
  await assertProviderRemovalCleansManagedSecrets();

  console.log(`Tauri WebdriverIO E2E passed (${devBuild ? "dev" : "release"})`);
} finally {
  if (app) {
    await app.deleteSession().catch(() => undefined);
  }
  if (driverProcess && !driverProcess.killed) {
    driverProcess.kill();
    await waitForProcessExit(driverProcess, 5000);
  }
  await sleep(1000);
  cleanupE2eConfig();
}

async function assertAppStartedAndShowsQuota() {
  const title = await app.$("h1");
  await title.waitForDisplayed({ timeout: 20000 });
  assert.equal(await title.getText(), "QuotaBarWin");
  await openOverview();

  const status = await byTestId("global-status-strip");
  await status.waitForDisplayed({ timeout: 20000 });
  let statusText = await status.getText();
  await app.waitUntil(
    async () => {
      statusText = await status.getText();
      return /providers active|needs attention|refresh failed/.test(statusText);
    },
    {
      timeout: 20000,
      timeoutMsg: "Quota status did not finish loading"
    }
  ).catch(async (error) => {
    await logConfigStorageDiagnostics();
    throw error;
  });
  assert.match(statusText, /providers active|needs attention|refresh failed/);

  const fixtureProvider = await byTestId("provider-card-e2e-remote-fixture");
  await fixtureProvider.waitForDisplayed({ timeout: 20000 });
  const quotaRow = await byTestId("quota-row-e2e-remote-fixture-daily");
  assert.equal(await quotaRow.isDisplayed(), true);

  const slowProvider = await byTestId("provider-card-e2e-remote-slow");
  await slowProvider.waitForDisplayed({ timeout: 20000 });
  const slowStatus = await byTestId("provider-status-e2e-remote-slow");
  await slowStatus.waitForDisplayed({ timeout: 20000 });
  let slowStatusText = "";
  await app.waitUntil(async () => {
    slowStatusText = await slowStatus.getText();
    return /error|错误/i.test(slowStatusText);
  }, {
    timeout: 20000,
    timeoutMsg: "Slow remote provider status did not report an error"
  });
  assert.match(slowStatusText, /error|错误/i);
}

// Covers the Add Provider page's aggregated installed-Providers section end to
// end: a local manifest in the isolated portable fixture (no network, no
// credentials) installs an instance, its saved manifest is bumped while a
// conflicting local registry entry advertises the same id from another
// manifest, the Add page checks and applies the local update through the
// confirmation dialog, setup returns to the Add page, the aggregated card adds
// a second account for the same saved manifest, and both accounts are removed
// from the first-level Providers page so the seeded configuration is left
// unchanged for the checks that follow.
async function assertAddProviderInstalledSectionRoundTrip() {
  await openSettingsCategory("providers");
  const addProvider = await app.$(
    '//section[@data-testid="providers-settings-section"]//button[normalize-space(.)="Add Provider"]'
  );
  await addProvider.waitForDisplayed({ timeout: 10000 });
  await app.execute((target) => target.click(), addProvider);

  const addPage = await byTestId("add-provider-page");
  await addPage.waitForDisplayed({ timeout: 10000 });

  const manifestInput = await byTestId("remote-provider-manifest-url-input");
  await manifestInput.setValue(e2eLocalManifestPath);
  assert.equal(await manifestInput.getValue(), e2eLocalManifestPath);

  const installButton = await byTestId("install-remote-provider-manifest");
  await app.waitUntil(() => installButton.isEnabled(), {
    timeout: 5000,
    timeoutMsg: "Install manifest button did not become enabled"
  });
  await clickByTestId("install-remote-provider-manifest");
  await assertOnProviderSetupPage(e2eLocalManifestName);

  await clickProviderSetupBack();
  await assertInstalledGroupOnAddPage([e2eLocalManifestId]);

  const installed = readE2eProviderFromConfig(e2eLocalManifestId);
  assert.equal(installed?.version, "1.0.0");
  assert.equal(installed?.manifestUrl, e2eLocalManifestPath);

  // The isolated registry already advertises the same id from version 9.0.0.
  // Bumping the installed manifest to 1.1.0 proves the Add page checks and
  // applies the saved manifest address instead of the conflicting registry copy.
  // A version bump alone is not an update when the source checksum is
  // unchanged, so the new manifest also ships a changed script.
  writeLocalManifestFixture(e2eLocalManifestUpdatedVersion, `${e2eLocalManifestUpdatedVersion} snapshot ready`);
  await clickByTestId("installed-providers-check-updates");
  // Re-query the card button on every poll: loading the installed manifests
  // and the grouped cards can re-render the installed list, and a stale
  // element handle must never decide whether the update action appeared.
  await app.waitUntil(
    async () => {
      const button = await byTestId(
        `installed-provider-apply-update-${e2eLocalManifestId}`
      );
      return (await button.isExisting()) && (await button.isDisplayed());
    },
    {
      timeout: 20000,
      timeoutMsg: "Add Provider update check did not offer the local manifest update"
    }
  );
  await app.waitUntil(
    async () => {
      const button = await byTestId(
        `installed-provider-apply-update-${e2eLocalManifestId}`
      );
      return (await button.isExisting()) && (await button.isEnabled());
    },
    {
      timeout: 10000,
      timeoutMsg: "Add Provider update action did not become enabled"
    }
  );
  await clickByTestId(`installed-provider-apply-update-${e2eLocalManifestId}`);
  const applyDialog = await byTestId("apply-updates-dialog");
  await applyDialog.waitForDisplayed({
    timeout: 10000,
    timeoutMsg: "Add Provider update action did not open the confirmation dialog"
  });
  assert.ok((await applyDialog.getText()).includes(e2eLocalManifestName));
  await clickByTestId("cancel-apply-updates");
  await app.waitUntil(
    async () => !(await (await byTestId("apply-updates-dialog")).isExisting()),
    {
      timeout: 5000,
      timeoutMsg: "Cancelling the update confirmation did not close the dialog"
    }
  );
  assert.equal(readE2eProviderFromConfig(e2eLocalManifestId)?.version, "1.0.0");
  await clickByTestId(`installed-provider-apply-update-${e2eLocalManifestId}`);
  const confirmDialog = await byTestId("apply-updates-dialog");
  await confirmDialog.waitForDisplayed({ timeout: 10000 });
  await clickByTestId("confirm-apply-updates");
  await app.waitUntil(
    () => {
      const provider = readE2eProviderFromConfig(e2eLocalManifestId);
      return provider?.version === e2eLocalManifestUpdatedVersion
        && provider?.manifestUrl === e2eLocalManifestPath;
    },
    {
      timeout: 20000,
      timeoutMsg: "Add Provider update did not apply the local manifest version in place"
    }
  );
  const updated = readE2eProviderFromConfig(e2eLocalManifestId);
  assert.equal(updated?.version, e2eLocalManifestUpdatedVersion);
  assert.equal(updated?.manifestUrl, e2eLocalManifestPath);

  await waitForInstalledGroupText(
    e2eLocalManifestId,
    e2eLocalManifestUpdatedVersion,
    "Add Provider group did not show the local manifest version"
  );
  await app.waitUntil(async () => (
    await byTestId(`installed-provider-add-account-${e2eLocalManifestId}`)
  ).isEnabled(), {
    timeout: 10000,
    timeoutMsg: "Installed provider actions did not re-enable after applying the update"
  });

  await clickByTestId(`installed-provider-add-account-${e2eLocalManifestId}`);
  await assertOnProviderSetupPage(`${e2eLocalManifestName} 2`);

  await clickProviderSetupBack();
  const secondInstanceId = `${e2eLocalManifestId}-2`;
  await assertInstalledGroupOnAddPage([e2eLocalManifestId, secondInstanceId]);

  // Removal and editing moved to the first-level Providers page; the Add page
  // card only aggregates accounts for its saved manifest.
  const backToSettings = await app.$(
    '//section[@data-testid="add-provider-page"]//button[normalize-space(.)="Back to Settings"]'
  );
  await backToSettings.waitForDisplayed({ timeout: 10000 });
  await app.execute((target) => {
    target.scrollIntoView({ block: "center", inline: "nearest" });
    target.click();
  }, backToSettings);
  await byTestId("providers-settings-section").then((section) =>
    section.waitForDisplayed({ timeout: 10000 })
  );
  for (const [providerId, providerName] of [
    [e2eLocalManifestId, e2eLocalManifestName],
    [secondInstanceId, `${e2eLocalManifestName} 2`]
  ]) {
    await clickByTestId(`more-provider-${providerId}`);
    await clickByTestId(`remove-provider-${providerId}`);
    const dialog = await app.$('[role="dialog"]');
    await dialog.waitForDisplayed({ timeout: 10000 });
    assert.ok((await dialog.getText()).includes(providerName));
    await clickByTestId("confirm-remove-provider");
    await app.waitUntil(
      async () => {
        const row = await byTestId(`settings-provider-${providerId}`);
        return !(await row.isExisting());
      },
      {
        timeout: 10000,
        timeoutMsg: `Removed Provider ${providerId} is still listed on the Providers page`
      }
    );
  }

  const remainingIds = JSON.parse(fs.readFileSync(configPath, "utf8")).providers.map(({ id }) => id);
  assert.deepEqual(remainingIds, [
    "e2e-remote-fixture",
    "e2e-remote-slow",
    "e2e-remote-setup"
  ]);

  await openOverview();
  console.log("Local manifest install, saved-source update, grouped add account, and first-level removal passed");
}

async function assertOnProviderSetupPage(providerName) {
  const page = await byTestId("provider-setup-page");
  await page.waitForDisplayed({ timeout: 20000 });
  await app.waitUntil(async () => {
    const heading = await page.$("h3");
    return (await heading.isExisting())
      && (await heading.getText()).trim() === `Set up ${providerName}`;
  }, {
    timeout: 20000,
    timeoutMsg: `Provider setup page did not load for ${providerName}`
  }).catch(async (error) => {
    console.error(`Provider setup body while waiting for ${providerName}: ${await currentBodyText()}`);
    throw error;
  });
}

async function clickProviderSetupBack() {
  const back = await app.$(
    '//section[@data-testid="provider-setup-page"]//button[normalize-space(.)="Back"]'
  );
  await back.waitForDisplayed({ timeout: 10000 });
  await app.execute((target) => {
    target.scrollIntoView({ block: "center", inline: "nearest" });
    target.click();
  }, back);
}

async function assertInstalledGroupOnAddPage(providerIds) {
  const addPage = await byTestId("add-provider-page");
  await addPage.waitForDisplayed({ timeout: 10000 });
  const firstId = providerIds[0];
  const expectedCount = providerIds.length === 1 ? "1 account" : `${providerIds.length} accounts`;
  // Poll fresh handles: the installed cards are groups derived from the
  // selected manifests and source attribution, so loading that data can
  // re-render (or briefly replace) the card before its title and account
  // count settle. Reading a previously captured element would go stale.
  await app.waitUntil(
    async () => {
      try {
        const group = await byTestId(`installed-provider-${firstId}`);
        if (!(await group.isExisting())) {
          return false;
        }
        const text = await group.getText();
        return text.includes(e2eLocalManifestName) && text.includes(expectedCount);
      } catch {
        return false;
      }
    },
    {
      timeout: 10000,
      timeoutMsg: `Add Provider group did not aggregate ${expectedCount} under ${firstId}`
    }
  );
  // Accounts sharing a saved manifest collapse into the first account's card;
  // the later instances must not render their own installed rows.
  for (const providerId of providerIds.slice(1)) {
    const extraCard = await byTestId(`installed-provider-${providerId}`);
    assert.equal(
      await extraCard.isExisting(),
      false,
      `Account ${providerId} must be aggregated into the ${firstId} card on the Add Provider page`
    );
  }
}

async function waitForInstalledGroupText(firstId, expected, timeoutMsg) {
  await app.waitUntil(
    async () => {
      try {
        const group = await byTestId(`installed-provider-${firstId}`);
        if (!(await group.isExisting())) {
          return false;
        }
        return (await group.getText()).includes(expected);
      } catch {
        return false;
      }
    },
    { timeout: 10000, timeoutMsg }
  );
}

async function logConfigStorageDiagnostics() {
  try {
    await openSettingsCategory("advanced");
    const storage = await app.$('[aria-label="Configuration storage"]');
    console.error("E2E config diagnostics:");
    console.error(`  expected config: ${configPath}`);
    console.error(`  expected marker: ${portableMarkerPath}`);
    if (fs.existsSync(configPath)) {
      const config = JSON.parse(fs.readFileSync(configPath, "utf-8"));
      console.error(`  config providers: ${config.providers?.length ?? 0}`);
    }
    console.error(`  UI storage text: ${await storage.getText()}`);
  } catch (error) {
    console.error(`Unable to read config diagnostics: ${error?.message ?? error}`);
  }
}

function assertE2eConfigWritten() {
  const written = JSON.parse(fs.readFileSync(configPath, "utf8"));
  if (written.schemaVersion !== 17 || written.providers?.length !== 3) {
    throw new Error(`E2E config was not written correctly at ${configPath}`);
  }
  assert.deepEqual(
    written.providers.map((provider) => provider.kind),
    ["remote", "remote", "remote"]
  );
  assert.deepEqual(
    written.providers.map((provider) => provider.setupState),
    ["ready", "ready", "pending"]
  );
  console.log(`E2E config seeded at ${configPath}`);
}

function readE2eProviderFromConfig(providerId) {
  const config = JSON.parse(fs.readFileSync(configPath, "utf8"));
  return config.providers.find(({ id }) => id === providerId);
}

async function assertConfigCanBeSaved() {
  await openSettingsCategory("general");
  const input = await byTestId("refresh-interval-input");
  await input.setValue("120");

  const save = await byTestId("save-settings-button");
  await app.waitUntil(async () => save.isEnabled(), {
    timeout: 5000,
    timeoutMsg: "Save button did not become enabled"
  });
  await clickByTestId("save-settings-button");
  await app.waitUntil(async () => {
    const current = JSON.parse(fs.readFileSync(configPath, "utf8"));
    return current.refreshIntervalSeconds === 120;
  }, {
    timeout: 20000,
    timeoutMsg: "Config file was not saved with the updated refresh interval"
  });

  await openOverview();

  const saved = JSON.parse(fs.readFileSync(configPath, "utf8"));
  assert.equal(saved.refreshIntervalSeconds, 120);
}

async function assertProviderSetupCanSaveTestAndEnable() {
  const fixtureValue = "fixture-value";
  await openSettingsCategory("providers");
  await clickByTestId("setup-provider-e2e-remote-setup");

  const setupPage = await byTestId("provider-setup-page");
  await setupPage.waitForDisplayed({ timeout: 10000 });
  const secretInput = await app.$('input[aria-label="E2E API Key"]');
  await secretInput.setValue(fixtureValue);

  const saveAndTest = await app.$('//button[normalize-space(.)="Save and test"]');
  await app.execute((target) => target.click(), saveAndTest);
  await app.waitUntil(async () => {
    const status = await setupPage.$('[role="status"]');
    return (await status.isExisting())
      && (await status.getText()).includes("Configuration works");
  }, {
    timeout: 20000,
    timeoutMsg: "Provider setup did not save, test, and enable the Provider"
  });

  const saved = JSON.parse(fs.readFileSync(configPath, "utf8"));
  const provider = saved.providers.find(({ id }) => id === "e2e-remote-setup");
  assert.equal(provider?.enabled, true);
  assert.equal(provider?.setupState, "ready");
  assert.equal(
    provider?.envVars?.E2E_API_KEY,
    "${secret:providers/e2e-remote-setup/E2E_API_KEY}"
  );
  assert.equal(JSON.stringify(saved).includes(fixtureValue), false);

  const secretPath = path.join(e2eManagedSecretRoot, "E2E_API_KEY.txt");
  assert.equal(fs.readFileSync(secretPath, "utf8"), fixtureValue);
  assert.equal(fs.readFileSync(logPath, "utf8").includes(fixtureValue), false);

  const done = await app.$('//button[normalize-space(.)="Done"]');
  await app.execute((target) => target.click(), done);
  await byTestId("providers-settings-section").then(
    (section) => section.waitForDisplayed({ timeout: 10000 })
  );
}

async function assertRemoteProviderCanRefreshAndTimeout() {
  await openOverview();
  await clickByTestId("provider-refresh-e2e-remote-fixture");
  await app.waitUntil(async () => {
    const quotaRow = await byTestId("quota-row-e2e-remote-fixture-daily");
    return quotaRow.isDisplayed();
  }, {
    timeout: 20000,
    timeoutMsg: "Fixture remote provider did not refresh quota output"
  });

  await clickByTestId("provider-status-e2e-remote-slow");
  const slowCard = await byTestId("provider-card-e2e-remote-slow");
  await app.waitUntil(async () => {
    const text = await slowCard.getText();
    return text.includes("timed out") || text.includes("timeoutOrigin=host");
  }, {
    timeout: 10000,
    timeoutMsg: "Slow remote provider did not show timeout diagnostics"
  });
}

async function assertTrayPopupInteractions() {
  const mainHandle = await app.getWindowHandle();

  await showTrayPopupForE2e();
  const trayHandle = await switchToWindowWithTestId("tray-popup");
  await byTestId("tray-popup").then((popup) => popup.waitForDisplayed({ timeout: 10000 }));
  const refresh = await byTestId("tray-popup-refresh");
  await refresh.click();
  await app.waitUntil(
    async () => (await currentBodyText()).includes("E2E Remote Fixture"),
    {
      timeout: 20000,
      timeoutMsg: "Tray popup refresh did not render the fixture provider"
    }
  ).catch(async (error) => {
    console.error(`Tray popup body after refresh: ${await currentBodyText()}`);
    throw error;
  });
  const trayText = await currentBodyText();
  assert.match(trayText, /Daily/);
  assert.match(trayText, /Weekly limit/);

  await app.switchToWindow(mainHandle);
  await invokeInApp("e2e_set_tray_popup_size", { width: 460, height: 610 });
  await showTrayPopupForE2e();
  await app.switchToWindow(trayHandle);
  await byTestId("tray-popup-titlebar").then((titlebar) => titlebar.doubleClick());
  await app.waitUntil(() => {
    const config = JSON.parse(fs.readFileSync(configPath, "utf8"));
    return config.trayPopupSize?.width === 380 && config.trayPopupSize?.height === 520;
  }, {
    timeout: 10000,
    timeoutMsg: "Tray popup titlebar double-click did not reset the saved size"
  });

  await byTestId("tray-popup-close").then((close) => close.click());
  await app.switchToWindow(mainHandle);
  await waitForTauriWindowVisible(trayPopupLabel, false, "Tray popup close button did not hide the window");

  await showTrayPopupForE2e();
  await switchToWindowWithTestId("tray-popup");
  await app.keys("Escape");
  await app.switchToWindow(mainHandle);
  await waitForTauriWindowVisible(trayPopupLabel, false, "Tray popup Escape key did not hide the window");

  await showTrayPopupForE2e();
  await switchToWindowWithTestId("tray-popup");
  await sleep(2200);
  await app.switchToWindow(mainHandle);
  // WebDriver window switching does not guarantee a Windows focus change.
  // Move real OS focus to the main window before invoking the focus-loss hook.
  await invokeInApp("e2e_focus_main_window");
  await app.switchToWindow(trayHandle);
  await invokeInApp("e2e_simulate_tray_popup_focus_lost");
  await app.switchToWindow(mainHandle);
  await waitForTauriWindowVisible(trayPopupLabel, false, "Tray popup focus loss did not hide the window");

  assertTrayPopupLogs();
}

async function assertProviderRemovalCleansManagedSecrets() {
  await openSettingsCategory("providers");
  await clickByTestId("more-provider-e2e-remote-setup");
  await clickByTestId("remove-provider-e2e-remote-setup");

  const dialog = await app.$('[role="dialog"]');
  await dialog.waitForDisplayed({ timeout: 10000 });
  assert.match(await dialog.getText(), /E2E Remote Setup/);
  const removeManagedSecrets = await byTestId("remove-managed-secrets");
  assert.equal(await removeManagedSecrets.isSelected(), true);
  await clickByTestId("confirm-remove-provider");
  await app.waitUntil(() => {
    const config = JSON.parse(fs.readFileSync(configPath, "utf8"));
    return !config.providers.some(({ id }) => id === "e2e-remote-setup")
      && !fs.existsSync(e2eManagedSecretRoot);
  }, {
    timeout: 10000,
    timeoutMsg: "Provider removal did not clean its managed secret directory"
  });
}

async function openSettings() {
  const settingsPage = await byTestId("settings-page");
  if (await settingsPage.isExisting()) {
    return;
  }
  const settingsButton = await byTestId("open-settings");
  await settingsButton.waitForDisplayed({ timeout: 10000 });
  await app.execute((target) => target.click(), settingsButton);
  await settingsPage.waitForDisplayed({ timeout: 10000 });
}

// The settings page is category-based: only the active category's controls
// exist in the DOM, so every flow must declare which category it touches.
async function openSettingsCategory(category) {
  await openSettings();
  await clickByTestId(`settings-nav-${category}`);
}

async function openOverview() {
  const overviewPage = await byTestId("overview-page");
  if (await overviewPage.isExisting()) {
    return;
  }
  const overviewButton = await byTestId("open-overview");
  await overviewButton.waitForDisplayed({ timeout: 10000 });
  await app.execute((target) => target.click(), overviewButton);
  await overviewPage.waitForDisplayed({ timeout: 20000 });
}

async function byTestId(id) {
  return app.$(`[data-testid="${id}"]`);
}

// The app suppresses the WebView2 page context menu (reload/back entries)
// everywhere except editable fields. WebView2 only shows the native menu when
// the contextmenu event is not canceled, so asserting defaultPrevented inside
// the shipped bundle verifies the effect without reading the native UI.
async function assertContextMenuIsFiltered() {
  const result = await app.execute(() => {
    const fireContextMenu = (target) => {
      const event = new Event("contextmenu", { cancelable: true, bubbles: true });
      target.dispatchEvent(event);
      return event.defaultPrevented;
    };
    const input = document.createElement("input");
    document.body.appendChild(input);
    const menuKeptOnInput = !fireContextMenu(input);
    input.remove();
    return {
      suppressedOnPage: fireContextMenu(document.body),
      menuKeptOnInput
    };
  });
  assert.equal(
    result.suppressedOnPage,
    true,
    "context menu must be suppressed outside editable fields"
  );
  assert.equal(
    result.menuKeptOnInput,
    true,
    "context menu must stay available on editable fields"
  );
}

// Schema 22 migration marks upgraded configurations with a one-time secret
// encryption consent prompt. The E2E seeds a legacy config on purpose, so the
// dialog appears over the main window; defer it to keep testing the plaintext
// path (the encrypted path is covered by unit tests).
async function dismissSecretEncryptionUpgradePrompt() {
  const prompt = await byTestId("secret-encryption-prompt");
  if (!(await prompt.isExisting())) {
    return;
  }
  const dismiss = await byTestId("secret-encryption-dismiss");
  await dismiss.waitForDisplayed({ timeout: 10000 });
  await dismiss.click();
  await prompt.waitForDisplayed({ timeout: 10000, reverse: true });
}

async function clickByTestId(id) {
  const element = await byTestId(id);
  await element.waitForDisplayed({ timeout: 10000 });
  await app.execute((target) => {
    target.scrollIntoView({ block: "center", inline: "nearest" });
    target.click();
  }, element);
}

async function currentBodyText() {
  const body = await app.$("body");
  return body.getText();
}

async function invokeInApp(command, args = {}) {
  const result = await app.executeAsync((cmd, cmdArgs, done) => {
    window.__TAURI_INTERNALS__.invoke(cmd, cmdArgs).then(
      (value) => done({ ok: true, value }),
      (error) => done({ ok: false, error: String(error?.message ?? error) })
    );
  }, command, args);

  if (!result?.ok) {
    throw new Error(`Tauri invoke failed for ${command}: ${result?.error ?? "unknown error"}`);
  }

  return result.value;
}

async function showTrayPopupForE2e() {
  await invokeInApp("e2e_show_tray_popup");
}

async function switchToWindowWithTestId(id) {
  let foundHandle = null;
  await app.waitUntil(async () => {
    for (const handle of await app.getWindowHandles()) {
      await app.switchToWindow(handle);
      const element = await byTestId(id);
      if (await element.isExisting()) {
        foundHandle = handle;
        return true;
      }
    }
    return false;
  }, {
    timeout: 10000,
    timeoutMsg: `Unable to find a WebDriver window containing [data-testid="${id}"]`
  });

  return foundHandle;
}

async function waitForTauriWindowVisible(label, expected, timeoutMsg) {
  assert.equal(label, trayPopupLabel);
  await app.waitUntil(async () => {
    const visible = await invokeInApp("e2e_is_tray_popup_visible");
    return visible === expected;
  }, {
    timeout: 5000,
    timeoutMsg
  });
}

function assertTrayPopupLogs() {
  const logText = fs.readFileSync(logPath, "utf8");
  assert.match(logText, /"target":"tray"/);
  assert.match(logText, /hide command requested|focus lost event/);
  assert.match(logText, /reset size requested/);
}

function writeE2eConfig() {
  fs.mkdirSync(path.dirname(configPath), { recursive: true });
  fs.writeFileSync(portableMarkerPath, "QuotaBarWin E2E portable mode\n");
  removePathWithRetry(e2eProviderRoot);
  removePathWithRetry(e2eManagedSecretRoot);

  const fixtureProvider = createRemoteProviderCache({
    id: "e2e-remote-fixture",
    displayName: "E2E Remote Fixture",
    version: "1.0.0",
    source: fixtureRemoteProviderSource(),
    timeoutSeconds: 5
  });
  const slowProvider = createRemoteProviderCache({
    id: "e2e-remote-slow",
    displayName: "E2E Remote Slow",
    version: "1.0.0",
    source: slowRemoteProviderSource(),
    timeoutSeconds: 1
  });
  const setupProvider = createRemoteProviderCache({
    id: "e2e-remote-setup",
    displayName: "E2E Remote Setup",
    version: "1.0.0",
    source: setupRemoteProviderSource(),
    timeoutSeconds: 5,
    enabled: false,
    setupState: "pending",
    requiredEnvVars: ["E2E_API_KEY"],
    parameters: [{
      name: "E2E_API_KEY",
      label: "E2E API Key",
      kind: "secret",
      required: true,
      description: "Synthetic E2E credential."
    }]
  });
  writeLocalManifestFixture();
  createConflictingLocalRegistryFixture();

  fs.writeFileSync(
    configPath,
    JSON.stringify(
      {
        schemaVersion: 17,
        refreshIntervalSeconds: 300,
        displayMode: "remaining",
        lowQuotaWarningThreshold: 20,
        launchAtStartup: false,
        logLevel: "info",
        logMaxBytes: 10 * 1024 * 1024,
        language: "en",
        networkProxy: null,
        trayPopupPosition: null,
        trayPopupSize: null,
        remoteProviderRegistry: {
          // The conflicting local registry lets the installed-section update
          // check prove it follows each installed manifest address.
          registryUrl: e2eConflictingRegistryPath,
          providerProxyUrl: null,
          autoUpdate: false,
          sources: []
        },
        // The E2E suite supplies its own synthetic providers. Embedded
        // Providers are never auto-installed; startup seeding only materializes
        // the official catalog cache.
        providers: [fixtureProvider, slowProvider, setupProvider]
      },
      null,
      2
    )
  );
}

function cleanupE2eConfig() {
  if (process.env.QBWIN_E2E_KEEP_ARTIFACTS === "1") {
    console.log(`Keeping E2E artifacts under ${portableDir}`);
    return;
  }

  for (const file of [
    configPath,
    portableMarkerPath,
    path.join(portableDir, "last_snapshot.quotaBarWin.json"),
    logPath,
    path.join(portableDir, "quotabarwin.log.1")
  ]) {
    try {
      fs.rmSync(file, { force: true });
    } catch {
      // best-effort cleanup only
    }
  }
  removePathBestEffort(e2eProviderRoot);
  removePathBestEffort(e2eManagedSecretRoot);
  // Startup seeding materializes the embedded catalog cache beside the config.
  removePathBestEffort(path.join(portableDir, "providers", "catalog"));
}

function removePathWithRetry(targetPath) {
  fs.rmSync(targetPath, {
    recursive: true,
    force: true,
    maxRetries: 20,
    retryDelay: 250
  });
}

function removePathBestEffort(targetPath) {
  try {
    removePathWithRetry(targetPath);
  } catch (error) {
    console.warn(`Unable to remove E2E artifact ${targetPath}: ${error?.message ?? error}`);
  }
}

function createRemoteProviderCache({
  id,
  displayName,
  version,
  source,
  timeoutSeconds,
  enabled = true,
  setupState = "ready",
  requiredEnvVars = [],
  parameters = []
}) {
  const providerDir = path.join(e2eProviderRoot, id);
  const manifestPath = path.join(providerDir, "provider.json");
  const sourcePath = path.join(providerDir, "provider.cjs");
  const sourceUrl = sourcePath;
  const checksum = sourceChecksum(source);
  const now = new Date().toISOString();
  const manifest = {
    schemaVersion: 1,
    id,
    displayName,
    version,
    description: `${displayName} generated by the E2E runner.`,
    runtime: "node",
    entry: "provider.cjs",
    requiredEnvVars,
    output: "provider-snapshot-v1",
    permissions: requiredEnvVars.map((name) => `env:${name}`),
    parameters,
    checksums: {
      source: checksum
    }
  };

  fs.mkdirSync(providerDir, { recursive: true });
  fs.writeFileSync(manifestPath, JSON.stringify(manifest, null, 2));
  fs.writeFileSync(sourcePath, source);
  fs.writeFileSync(
    path.join(providerDir, ".meta.json"),
    JSON.stringify(
      {
        etag: null,
        lastCheckAt: now,
        checksum,
        version,
        installedAt: now,
        updatedAt: now,
        sourceUrl,
        resolvedRuntime: process.execPath
      },
      null,
      2
    )
  );

  return {
    kind: "remote",
    id,
    name: displayName,
    enabled,
    version,
    manifestUrl: manifestPath,
    sourceUrl,
    providerDir,
    runtime: "node",
    resolvedRuntime: process.execPath,
    proxyUrl: null,
    autoUpdate: false,
    updateIntervalSeconds: 3600,
    timeoutSeconds,
    trustedChecksum: checksum,
    installedAt: now,
    updatedAt: now,
    lastCheckedAt: now,
    windowLabelOverrides: {},
    visibleWindowIds: [],
    showInTray: true,
    setupState,
    setupLastTestedAt: setupState === "ready" ? now : null,
    envVars: {}
  };
}

// A schema-2 builtin-js provider, installed through the Add Provider page
// instead of being seeded into the config. It lives only beside the isolated
// portable config and produces static output without credentials or network.
function writeLocalManifestFixture(version = "1.0.0", message = "local fixture snapshot ready") {
  const source = localManifestProviderSource(message);
  fs.mkdirSync(e2eLocalManifestDir, { recursive: true });
  fs.writeFileSync(path.join(e2eLocalManifestDir, "provider.js"), source);
  fs.writeFileSync(
    e2eLocalManifestPath,
    JSON.stringify(
      {
        schemaVersion: 2,
        id: e2eLocalManifestId,
        displayName: e2eLocalManifestName,
        version,
        minAppVersion: "1.0.0",
        description: `${e2eLocalManifestName} generated by the E2E runner.`,
        runtime: "builtin-js",
        entry: "provider.js",
        requiredEnvVars: [],
        output: "provider-snapshot-v1",
        permissions: [],
        checksums: {
          source: sourceChecksum(source)
        }
      },
      null,
      2
    )
  );
}

// A local registry entry that reuses the local provider's id but points at a
// separate manifest. It is prepared offline so the Add page can only reach the
// conflicting manifest through the registry, never the installed manifest URL.
function createConflictingLocalRegistryFixture() {
  const source = localManifestProviderSource();
  fs.mkdirSync(e2eConflictingManifestDir, { recursive: true });
  fs.writeFileSync(path.join(e2eConflictingManifestDir, "provider.js"), source);
  fs.writeFileSync(
    e2eConflictingManifestPath,
    JSON.stringify(
      {
        schemaVersion: 2,
        id: e2eLocalManifestId,
        displayName: e2eLocalManifestName,
        version: e2eConflictingManifestVersion,
        minAppVersion: "1.0.0",
        description: `${e2eLocalManifestName} conflicting registry copy generated by the E2E runner.`,
        runtime: "builtin-js",
        entry: "provider.js",
        requiredEnvVars: [],
        output: "provider-snapshot-v1",
        permissions: [],
        checksums: {
          source: sourceChecksum(source)
        }
      },
      null,
      2
    )
  );
  fs.writeFileSync(
    e2eConflictingRegistryPath,
    JSON.stringify(
      {
        schemaVersion: 1,
        providers: [
          {
            id: e2eLocalManifestId,
            providerUrl: "conflict/provider.json"
          }
        ]
      },
      null,
      2
    )
  );
}

function sourceChecksum(source) {
  return `sha256:${createHash("sha256").update(source).digest("hex")}`;
}

function fixtureRemoteProviderSource() {
  return `process.stderr.write(JSON.stringify({level:"info",stage:"e2e.start",message:"fixture remote provider started"}) + "\\n");
console.log(JSON.stringify({
  status: "ok",
  updatedAt: new Date().toISOString(),
  windows: [
    {
      id: "daily",
      label: "Daily",
      used: 28,
      limit: 100,
      unit: "percent",
      usedPercent: 28,
      resetAt: null,
      resetText: "resets tomorrow",
      confidence: "exact"
    },
    {
      id: "weekly",
      label: "Weekly limit",
      remaining: 64,
      limit: 100,
      unit: "percent",
      remainingPercent: 64,
      resetAt: null,
      resetText: "resets Friday",
      confidence: "estimated"
    }
  ],
  metadata: {
    fixture: true
  }
}));
`;
}

function slowRemoteProviderSource() {
  return `process.stderr.write(JSON.stringify({level:"info",stage:"e2e.slow",message:"slow remote provider started"}) + "\\n");
setTimeout(() => {
  console.log(JSON.stringify({
    status: "ok",
    updatedAt: new Date().toISOString(),
    windows: []
  }));
}, 5000);
`;
}

function setupRemoteProviderSource() {
  return `if (!process.env.E2E_API_KEY) {
  process.stderr.write(JSON.stringify({level:"error",stage:"e2e.setup",message:"fixture credential is required"}) + "\\n");
  process.exit(1);
}
console.log(JSON.stringify({
  status: "ok",
  updatedAt: new Date().toISOString(),
  windows: [{
    id: "setup",
    label: "Setup",
    used: 1,
    limit: 1,
    unit: "check",
    usedPercent: 100,
    resetAt: null,
    resetText: null,
    confidence: "exact"
  }]
}));
`;
}

function localManifestProviderSource(message = "local fixture snapshot ready") {
  return `function main(qb) {
  qb.log({ level: "info", stage: "e2e.localManifest", message: "${message}" });
  return {
    status: "ok",
    updatedAt: qb.now(),
    windows: [{
      id: "daily",
      label: "Daily",
      used: 18,
      limit: 100,
      unit: "percent",
      usedPercent: 18,
      resetAt: null,
      resetText: null,
      confidence: "exact"
    }]
  };
}
`;
}

function resolveTauriDriver() {
  const candidates = [
    process.env.TAURI_DRIVER,
    path.join(os.homedir(), ".cargo", "bin", isWindows ? "tauri-driver.exe" : "tauri-driver"),
    "tauri-driver"
  ].filter(Boolean);

  for (const candidate of candidates) {
    if (candidate.includes(path.sep) && fs.existsSync(candidate)) {
      return candidate;
    }
    const check = spawnSync(isWindows ? "where.exe" : "which", [candidate], { encoding: "utf8" });
    if (check.status === 0) {
      return check.stdout.trim().split(/\r?\n/)[0];
    }
  }

  throw new Error("tauri-driver was not found. Install it with: cargo install tauri-driver --locked");
}

function assertNoConflictingAppInstance() {
  if (!isWindows) {
    return;
  }

  const command =
    "$ErrorActionPreference = 'SilentlyContinue'; " +
    "Get-Process | " +
    "Where-Object { $_.ProcessName -ieq 'QuotaBarWin' -or $_.ProcessName -ieq 'quotabarwin' } | " +
    "ForEach-Object { $_.Path }";
  const result = spawnSync("powershell.exe", ["-NoProfile", "-Command", command], {
    encoding: "utf8"
  });
  if (result.status !== 0) {
    console.warn("Unable to check for conflicting QuotaBarWin instances before E2E.");
    return;
  }

  const target = normalizePath(appExecutable);
  const processPaths = result.stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);

  if (devBuild) {
    // The dedicated com.quotabarwin.app.dev.e2e identity has its own mutex, so
    // release and normal dev instances can stay open. Only the previous E2E
    // executable itself would conflict with this run and its temporary files.
    if (processPaths.some((processPath) => normalizePath(processPath) === target)) {
      throw new Error(`The Dev E2E executable is already running. Quit it before rerunning E2E: ${appExecutable}`);
    }
    return;
  }

  const conflicts = processPaths.filter((processPath) => normalizePath(processPath) !== target);

  if (conflicts.length > 0) {
    throw new Error(
      `A different QuotaBarWin instance is already running. Quit it before E2E so Tauri single-instance does not redirect startup: ${conflicts.join(", ")}`
    );
  }
}

function normalizePath(value) {
  return path.resolve(value).toLowerCase();
}

function run(command, args, cwd, extraEnv = {}) {
  const env = { ...process.env, ...extraEnv };
  const result =
    isWindows && command === npmCommand
      ? spawnSync([command, ...args].join(" "), { cwd, shell: true, stdio: "inherit", env })
      : spawnSync(command, args, { cwd, stdio: "inherit", env });
  if (result.status !== 0) {
    throw new Error(`${command} ${args.join(" ")} failed`);
  }
}

async function waitForPort(targetPort) {
  const deadline = Date.now() + 20000;
  while (Date.now() < deadline) {
    if (await canConnect(targetPort)) {
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  throw new Error(`tauri-driver did not open port ${targetPort}`);
}

function assertBuiltAppExists() {
  if (!fs.existsSync(appExecutable)) {
    throw new Error(`Built app was not found at ${appExecutable}`);
  }
}

function canConnect(targetPort) {
  return new Promise((resolve) => {
    const socket = net.createConnection({ host: "127.0.0.1", port: targetPort });
    socket.once("connect", () => {
      socket.destroy();
      resolve(true);
    });
    socket.once("error", () => {
      socket.destroy();
      resolve(false);
    });
  });
}

function waitForProcessExit(childProcess, timeoutMs) {
  if (childProcess.exitCode !== null || childProcess.signalCode !== null) {
    return Promise.resolve();
  }

  return new Promise((resolve) => {
    const timeout = setTimeout(resolve, timeoutMs);
    childProcess.once("exit", () => {
      clearTimeout(timeout);
      resolve();
    });
  });
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}
