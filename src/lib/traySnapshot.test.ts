import {
  captureTrayImageToClipboard,
  formatCaptureTime,
  projectTrayEntries,
  sameProviderSnapshot,
  stageTrayElementCapture,
  stageTrayGroupCapture,
  TRAY_PENDING_PLACEHOLDER,
  type TrayProviderEntry,
} from "./traySnapshot";
import { parseRefreshView } from "./refreshView";
import type { AppConfig, ProviderSnapshot, RefreshView } from "../types";
import pending from "../../fixtures/expected/refresh-view/01-pending.json";
import cFirst from "../../fixtures/expected/refresh-view/02-c-first.json";
import generationChange from "../../fixtures/expected/refresh-view/05-generation-change.json";

const mocks = vi.hoisted(() => ({
  copyImageToClipboard: vi.fn(async () => undefined),
  html2canvas: vi.fn(),
}));

vi.mock("html2canvas", () => ({ default: mocks.html2canvas }));
vi.mock("./api", () => ({ copyImageToClipboard: mocks.copyImageToClipboard }));

afterEach(() => {
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

test("capture_composes_branding_and_copies_rgba_pixels_without_a_file", async () => {
  const target = document.createElement("section");
  const content = document.createElement("canvas");
  content.width = 200;
  content.height = 100;
  mocks.html2canvas.mockResolvedValue(content);

  const context = {
    drawImage: vi.fn(),
    fillRect: vi.fn(),
    fillStyle: "",
    fillText: vi.fn(),
    font: "",
    getImageData: vi.fn(() => ({ data: new Uint8ClampedArray([1, 2, 3, 4]) })),
    measureText: vi.fn(() => ({ width: 200 })),
    textBaseline: "",
  };
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(
    () => context as unknown as CanvasRenderingContext2D,
  );
  const decode = vi.fn(async () => undefined);
  vi.stubGlobal("Image", class {
    src = "";
    decode = decode;
  });

  await captureTrayImageToClipboard({
    target,
    appVersion: "1.6.3(abc1234)",
    capturedAt: new Date("2026-11-03T09:30:00+08:00"),
    capturedAtLabel: (time) => `Captured at ${time}`,
    language: "en",
  });

  expect(mocks.html2canvas).toHaveBeenCalledWith(target, expect.objectContaining({
    backgroundColor: null,
    logging: false,
    scale: 2,
  }));
  expect(decode).toHaveBeenCalledTimes(1);
  expect(context.fillText).toHaveBeenCalledWith("QuotaBarWin", expect.any(Number), expect.any(Number));
  expect(context.fillText).toHaveBeenCalledWith("v1.6.3", expect.any(Number), expect.any(Number));
  expect(context.fillText).toHaveBeenCalledWith(
    expect.stringMatching(/^Captured at /),
    expect.any(Number),
    expect.any(Number),
  );
  expect(context.drawImage).toHaveBeenLastCalledWith(content, 32, 144);
  expect(context.getImageData).toHaveBeenCalledWith(0, 0, 264, 276);
  expect(mocks.copyImageToClipboard).toHaveBeenCalledWith({
    width: 264,
    height: 276,
    rgbaBase64: "AQIDBA==",
  });
});

test("capture_time_uses_seconds_and_the_resolved_language", () => {
  const date = new Date("2026-11-03T09:30:05+08:00");
  const expected = new Intl.DateTimeFormat("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  }).format(date);

  expect(formatCaptureTime(date, "zh-CN")).toBe(expected);
});

test("staged_single_element_capture_clones_offscreen_and_disposes", () => {
  const card = document.createElement("article");
  card.className = "tray-popup__provider-group";
  card.dataset.testid = "tray-popup-provider-a";
  document.body.appendChild(card);

  const staged = stageTrayElementCapture(card);

  try {
    expect(staged.element.className).toContain("tray-capture-stage");
    expect(staged.element.style.padding).toBe("24px");
    // The stage renders a clone, not the live card, so capture bounds can
    // extend past the card without pulling in neighboring popup content.
    const clone = staged.element.querySelector('[data-testid="tray-popup-provider-a"]');
    expect(clone).not.toBeNull();
    expect(clone).not.toBe(card);
    expect(card.parentElement).not.toBe(staged.element);
  } finally {
    card.remove();
    staged.dispose();
  }
  expect(staged.element.parentElement).toBeNull();
});

test("staged_group_capture_only_contains_the_requested_cards", () => {
  const first = document.createElement("article");
  first.dataset.testid = "tray-popup-provider-a";
  const second = document.createElement("article");
  second.dataset.testid = "tray-popup-provider-b";
  const excluded = document.createElement("article");
  excluded.dataset.testid = "tray-popup-provider-c";

  const staged = stageTrayGroupCapture([first, second], "tray-popup__provider-groups", 320);

  try {
    const group = staged.element.querySelector<HTMLElement>(".tray-popup__provider-groups");
    expect(group).not.toBeNull();
    expect(group?.getAttribute("aria-hidden")).toBe("true");
    expect(group?.style.width).toBe("320px");
    expect(group?.children).toHaveLength(2);
    expect(group?.querySelector('[data-testid="tray-popup-provider-a"]')).not.toBeNull();
    expect(group?.querySelector('[data-testid="tray-popup-provider-b"]')).not.toBeNull();
    expect(group?.querySelector('[data-testid="tray-popup-provider-c"]')).toBeNull();
  } finally {
    staged.dispose();
  }
  expect(staged.element.parentElement).toBeNull();
});

// --- Tray projection (progressive refresh) -----------------------------------

function loadFixture(input: unknown): RefreshView {
  const view = parseRefreshView(input);
  if (view === null) {
    throw new Error("fixture did not parse as a RefreshView");
  }
  return view;
}

function remoteProvider(id: string, name: string, extra: Record<string, unknown> = {}): AppConfig["providers"][number] {
  return {
    id,
    name,
    enabled: true,
    kind: "remote",
    manifestUrl: `https://example.test/${id}/provider.json`,
    sourceUrl: `https://example.test/${id}/provider.cjs`,
    runtime: "node",
    autoUpdate: false,
    updateIntervalSeconds: 3600,
    timeoutSeconds: 30,
    ...extra,
  };
}

function configWith(...providers: Array<AppConfig["providers"][number]>): AppConfig {
  return {
    schemaVersion: 29,
    refreshIntervalSeconds: 300,
    displayMode: "remaining",
    lowQuotaWarningThreshold: 20,
    language: "system",
    providers,
  };
}

const fixtureConfig = configWith(
  remoteProvider("fixture-a", "Fixture A"),
  remoteProvider("fixture-b", "Fixture B"),
  remoteProvider("fixture-c", "Fixture C"),
  remoteProvider("fixture-d", "Fixture D"),
);
const revision1 = loadFixture(pending);
const revision3 = loadFixture(cFirst);
const revision7 = loadFixture(generationChange);

function identitiesOf(entries: TrayProviderEntry[]): Map<string, ProviderSnapshot> {
  return new Map(entries.map((entry) => [entry.provider.id, entry.provider]));
}

test("project_keeps_the_snapshot_order_and_restores_unchanged_row_identity", () => {
  const first = projectTrayEntries(revision1, fixtureConfig);
  expect(first.map((entry) => entry.provider.id)).toEqual(["fixture-a", "fixture-b", "fixture-c", "fixture-d"]);
  expect(first.map((entry) => entry.phase)).toEqual(["running", "running", "running", "running"]);
  expect(first.every((entry) => !entry.pending)).toBe(true);

  // The fixtures are separate JSON documents, so A and B arrive as fresh
  // objects even though their content did not change between the revisions.
  const second = projectTrayEntries(revision3, fixtureConfig, identitiesOf(first));
  expect(second.map((entry) => entry.provider.id)).toEqual(["fixture-a", "fixture-b", "fixture-c", "fixture-d"]);
  expect(second[0].provider).toBe(first[0].provider);
  expect(second[1].provider).toBe(first[1].provider);
  expect(second[2].provider).not.toBe(first[2].provider);
  expect(second[2].provider.windows[0].remainingPercent).toBe(45);
  expect(second.map((entry) => entry.phase)).toEqual(["running", "running", "idle", "idle"]);
});

test("project_draws_a_placeholder_for_an_instance_whose_rows_were_dropped", () => {
  const entries = projectTrayEntries(revision7, fixtureConfig);

  // A sits at its config position as a placeholder; the old rows never come
  // back as the new account, and B's new name applies immediately.
  expect(entries.map((entry) => entry.provider.id)).toEqual(["fixture-a", "fixture-b", "fixture-c", "fixture-d"]);
  expect(entries[0]).toMatchObject({ pending: true, phase: "queued" });
  expect(entries[0].provider).toMatchObject({ name: "Fixture A", status: "unknown", windows: [], updatedAt: null });
  expect(entries[1].provider.name).toBe("Fixture B renamed");
  expect(entries.slice(1).every((entry) => !entry.pending)).toBe(true);
  expect(TRAY_PENDING_PLACEHOLDER).toBe("—");
});

test("project_marks_a_failed_instance_without_rows_as_an_error_not_as_loading", () => {
  const failed: RefreshView = {
    ...revision7,
    revision: 8,
    instances: [
      { instanceId: "fixture-a", generation: 2, phase: "idle", outcome: "failed", stale: false, rowIds: [] },
      ...revision7.instances.slice(1),
    ],
  };

  const [placeholder] = projectTrayEntries(failed, fixtureConfig);

  expect(placeholder.pending).toBe(true);
  expect(placeholder.phase).toBe("idle");
  expect(placeholder.provider.status).toBe("error");
});

test("project_draws_idle_instances_without_rows_as_placeholders_but_hides_tray_hidden_providers", () => {
  // An enabled instance whose rows were dropped (identity change) or that
  // was never fetched shows "—" whatever its phase: the main window does the
  // same, so both windows agree on one revision (UI contract: unknown, never
  // 0%, never hidden).
  const idle: RefreshView = {
    ...revision7,
    instances: revision7.instances.map((instance) =>
      instance.instanceId === "fixture-a"
        ? { instanceId: "fixture-a", generation: 2, phase: "idle", outcome: "superseded", stale: false, rowIds: [] }
        : instance,
    ),
  };
  const entries = projectTrayEntries(idle, fixtureConfig);
  expect(entries.map((entry) => entry.provider.id)).toEqual(["fixture-a", "fixture-b", "fixture-c", "fixture-d"]);
  expect(entries[0].pending).toBe(true);

  const hidden = configWith(
    remoteProvider("fixture-a", "Fixture A", { showInTray: false }),
    remoteProvider("fixture-b", "Fixture B", { showInTray: false }),
    remoteProvider("fixture-c", "Fixture C"),
    remoteProvider("fixture-d", "Fixture D"),
  );
  expect(projectTrayEntries(revision7, hidden).map((entry) => entry.provider.id)).toEqual(["fixture-c", "fixture-d"]);

  const disabled = configWith(
    remoteProvider("fixture-a", "Fixture A", { enabled: false }),
    remoteProvider("fixture-b", "Fixture B"),
    remoteProvider("fixture-c", "Fixture C"),
    remoteProvider("fixture-d", "Fixture D"),
  );
  expect(projectTrayEntries(revision7, disabled).map((entry) => entry.provider.id)).toEqual([
    "fixture-b",
    "fixture-c",
    "fixture-d",
  ]);
});

test("project_places_a_placeholder_by_config_order_and_never_sorts_by_arrival", () => {
  const config = configWith(
    remoteProvider("fixture-a", "Fixture A"),
    remoteProvider("fixture-e", "Fixture E"),
    remoteProvider("fixture-b", "Fixture B"),
    remoteProvider("fixture-c", "Fixture C"),
    remoteProvider("fixture-d", "Fixture D"),
  );
  const view: RefreshView = {
    ...revision1,
    // E is listed last in `instances` but second in the config.
    instances: [
      ...revision1.instances,
      { instanceId: "fixture-e", generation: 1, phase: "running", stale: false, rowIds: [] },
    ],
  };

  const entries = projectTrayEntries(view, config);

  expect(entries.map((entry) => entry.provider.id)).toEqual([
    "fixture-a",
    "fixture-e",
    "fixture-b",
    "fixture-c",
    "fixture-d",
  ]);
  expect(entries[1].provider.name).toBe("Fixture E");
});

test("project_returns_nothing_without_a_view", () => {
  expect(projectTrayEntries(null, fixtureConfig)).toEqual([]);
  expect(projectTrayEntries(null, null)).toEqual([]);
});

test("same_provider_snapshot_compares_content_not_identity", () => {
  const row = revision1.snapshot?.providers[0] as ProviderSnapshot;
  const copy = JSON.parse(JSON.stringify(row)) as ProviderSnapshot;

  expect(copy).not.toBe(row);
  expect(sameProviderSnapshot(row, copy)).toBe(true);
  expect(sameProviderSnapshot(row, { ...copy, updatedAt: "2026-12-01T00:00:00.000Z" })).toBe(false);
  expect(
    sameProviderSnapshot(row, {
      ...copy,
      windows: [{ ...copy.windows[0], remainingPercent: 19 }],
    }),
  ).toBe(false);
});
