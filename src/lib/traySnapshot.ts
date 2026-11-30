import type { ResolvedLanguage } from "../i18n/catalog";
import { copyImageToClipboard } from "./api";
import { visibleAppVersion } from "./appVersion";
import { instanceById } from "./refreshView";
import type {
  AppConfig,
  ProviderSnapshot,
  RefreshInstancePhase,
  RefreshOutcome,
  RefreshView,
} from "../types";

const APP_ICON_URL = new URL("../../src-tauri/icons/128x128.png", import.meta.url).href;
const CAPTURE_SCALE = 2;
const OUTER_PADDING = 16;
const HEADER_HEIGHT = 72;
const ICON_SIZE = 42;
const BASE64_CHUNK_SIZE = 0x8000;
// Tray cards cast `0 5px 14px` drop shadows; the stage padding keeps the
// shadow fully inside the html2canvas bounds, which otherwise clip to the
// target's border box.
const CAPTURE_STAGE_PADDING = 24;
const CAPTURE_STAGE_CLASS = "tray-capture-stage";

export type StagedTrayCapture = {
  element: HTMLElement;
  dispose: () => void;
};

function stageCaptureTree(inner: HTMLElement, width: number): StagedTrayCapture {
  inner.style.width = `${width}px`;
  const stage = document.createElement("div");
  stage.className = CAPTURE_STAGE_CLASS;
  stage.style.position = "fixed";
  stage.style.left = "-200vw";
  stage.style.top = "0";
  stage.style.padding = `${CAPTURE_STAGE_PADDING}px`;
  stage.appendChild(inner);
  document.body.appendChild(stage);
  return { element: stage, dispose: () => stage.remove() };
}

/**
 * Stages a clone of a single tray card off-screen for capture. Rendering a
 * clone (instead of the live element) lets html2canvas bounds include the
 * card's drop shadow without pulling neighboring popup content into the
 * image.
 */
export function stageTrayElementCapture(source: HTMLElement): StagedTrayCapture {
  const clone = source.cloneNode(true) as HTMLElement;
  return stageCaptureTree(clone, source.getBoundingClientRect().width);
}

/**
 * Stages a fresh grid of tray-card clones off-screen for the copy-all
 * capture. Providers excluded from screenshots are simply not added, so the
 * grid reflows without gaps, and every rendered shadow stays in bounds.
 */
export function stageTrayGroupCapture(
  sources: HTMLElement[],
  groupClassName: string,
  width: number
): StagedTrayCapture {
  const group = document.createElement("section");
  group.className = groupClassName;
  group.setAttribute("aria-hidden", "true");
  for (const source of sources) {
    group.appendChild(source.cloneNode(true));
  }
  return stageCaptureTree(group, width);
}

type CaptureTrayImageOptions = {
  target: HTMLElement;
  appVersion: string;
  capturedAt: Date;
  capturedAtLabel: (time: string) => string;
  language: ResolvedLanguage;
};

export function formatCaptureTime(date: Date, language: ResolvedLanguage): string {
  return new Intl.DateTimeFormat(language, {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  }).format(date);
}

function encodeBase64(bytes: Uint8ClampedArray): string {
  const chunks: string[] = [];
  for (let offset = 0; offset < bytes.length; offset += BASE64_CHUNK_SIZE) {
    chunks.push(String.fromCharCode(...bytes.subarray(offset, offset + BASE64_CHUNK_SIZE)));
  }
  return window.btoa(chunks.join(""));
}

function cssColor(variable: string, fallback: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(variable).trim() || fallback;
}

async function loadAppIcon(): Promise<HTMLImageElement> {
  const image = new Image();
  image.src = APP_ICON_URL;
  await image.decode();
  return image;
}

export async function captureTrayImageToClipboard({
  target,
  appVersion,
  capturedAt,
  capturedAtLabel,
  language,
}: CaptureTrayImageOptions): Promise<void> {
  const [content, icon] = await Promise.all([
    import("html2canvas").then(({ default: html2canvas }) => html2canvas(target, {
      backgroundColor: null,
      logging: false,
      scale: CAPTURE_SCALE,
      useCORS: true,
    })),
    loadAppIcon(),
  ]);

  const canvas = document.createElement("canvas");
  canvas.width = content.width + OUTER_PADDING * CAPTURE_SCALE * 2;
  canvas.height = content.height + HEADER_HEIGHT * CAPTURE_SCALE + OUTER_PADDING * CAPTURE_SCALE;
  const context = canvas.getContext("2d");
  if (!context) {
    throw new Error("Canvas rendering is unavailable");
  }

  context.fillStyle = cssColor("--qb-canvas", "#f6f8fb");
  context.fillRect(0, 0, canvas.width, canvas.height);

  const padding = OUTER_PADDING * CAPTURE_SCALE;
  const iconSize = ICON_SIZE * CAPTURE_SCALE;
  const textLeft = padding + iconSize + 12 * CAPTURE_SCALE;
  context.drawImage(icon, padding, padding, iconSize, iconSize);

  context.textBaseline = "middle";
  context.fillStyle = cssColor("--qb-text-heading", "#0f172a");
  context.font = `700 ${18 * CAPTURE_SCALE}px "Segoe UI", "Microsoft YaHei", sans-serif`;
  const appName = "QuotaBarWin";
  const titleY = padding + 13 * CAPTURE_SCALE;
  context.fillText(appName, textLeft, titleY);

  const version = visibleAppVersion(appVersion);
  if (version) {
    const nameWidth = context.measureText(appName).width;
    context.fillStyle = cssColor("--qb-text-subtle", "#64748b");
    context.font = `500 ${12 * CAPTURE_SCALE}px "Segoe UI", "Microsoft YaHei", sans-serif`;
    context.fillText(version, textLeft + nameWidth + 10 * CAPTURE_SCALE, titleY);
  }

  context.fillStyle = cssColor("--qb-text-subtle", "#64748b");
  context.font = `400 ${12 * CAPTURE_SCALE}px "Segoe UI", "Microsoft YaHei", sans-serif`;
  context.fillText(
    capturedAtLabel(formatCaptureTime(capturedAt, language)),
    textLeft,
    padding + 34 * CAPTURE_SCALE,
  );

  context.drawImage(content, padding, HEADER_HEIGHT * CAPTURE_SCALE);
  const pixels = context.getImageData(0, 0, canvas.width, canvas.height);
  await copyImageToClipboard({
    width: canvas.width,
    height: canvas.height,
    rgbaBase64: encodeBase64(pixels.data),
  });
}

// --- Tray projection (progressive refresh) -----------------------------------
//
// The tray popup draws `RefreshView.snapshot` as it arrives: every accepted
// group updates only its own card, instances without an accepted row get a
// local placeholder, and nothing waits for the whole round.

/** One Provider card of the tray popup. */
export type TrayProviderEntry = {
  /**
   * The row to draw (or a local placeholder row for an instance that has no
   * accepted row yet). Keeps its object identity across views while its
   * content is unchanged, so a memoized card can skip re-rendering.
   */
  provider: ProviderSnapshot;
  /** Progress of the owning instance; drives the small "Queued"/"Refreshing" hint. */
  phase: RefreshInstancePhase;
  /** No accepted row exists for this instance: the card draws a "—" placeholder. */
  pending: boolean;
};

/** Terminal outcomes that leave an instance without data in an error state. */
const ERROR_OUTCOMES: readonly RefreshOutcome[] = ["failed", "internal-error"];

/** Drawn instead of quota values while an instance has no accepted row. Never 0%, never a full bar. */
export const TRAY_PENDING_PLACEHOLDER = "—";

/** Structural equality for JSON-like payload values (they never contain cycles). */
function sameJsonValue(left: unknown, right: unknown): boolean {
  if (left === right) {
    return true;
  }
  if (typeof left !== "object" || typeof right !== "object" || left === null || right === null) {
    return false;
  }
  if (Array.isArray(left) || Array.isArray(right)) {
    return (
      Array.isArray(left) &&
      Array.isArray(right) &&
      left.length === right.length &&
      left.every((item, index) => sameJsonValue(item, right[index]))
    );
  }

  const leftRecord = left as Record<string, unknown>;
  const rightRecord = right as Record<string, unknown>;
  const leftKeys = Object.keys(leftRecord);
  return (
    leftKeys.length === Object.keys(rightRecord).length &&
    leftKeys.every(
      (key) => key in rightRecord && sameJsonValue(leftRecord[key], rightRecord[key]),
    )
  );
}

/** True when two `ProviderSnapshot` rows have the same content, whatever their object identity. */
export function sameProviderSnapshot(left: ProviderSnapshot, right: ProviderSnapshot): boolean {
  return sameJsonValue(left, right);
}

function placeholderFor(instanceId: string, name: string, failed: boolean): ProviderSnapshot {
  return {
    id: instanceId,
    name,
    status: failed ? "error" : "unknown",
    source: "remote",
    updatedAt: null,
    windows: [],
    error: null,
    diagnostics: null,
    metadata: null,
  };
}

function shareIdentity(
  previous: ReadonlyMap<string, ProviderSnapshot> | null,
  row: ProviderSnapshot,
): ProviderSnapshot {
  const before = previous?.get(row.id);
  return before !== undefined && sameProviderSnapshot(before, row) ? before : row;
}

/**
 * Projects the authoritative view onto the tray cards, in the snapshot's
 * order (the backend already filters, names and sorts it by the config).
 *
 * - Rows of the snapshot become cards; a row without windows draws a "—"
 *   placeholder instead of values.
 * - An instance that has no row is drawn as a placeholder card whatever its
 *   phase (idle after an identity change, queued/running on a first fetch,
 *   or ended in an error without cache): the UI contract says an instance
 *   without data shows unknown ("—"), never 0%, never a permanent loading
 *   state, and never a hidden card that the main window still shows.
 * - `previous` restores the identity of unchanged rows: IPC deserialization
 *   yields fresh objects per event, and this is what lets a memoized card
 *   skip re-rendering when only another Provider committed.
 */
export function projectTrayEntries(
  view: RefreshView | null,
  config: AppConfig | null,
  previous: ReadonlyMap<string, ProviderSnapshot> | null = null,
): TrayProviderEntry[] {
  if (view === null) {
    return [];
  }

  const configured = config?.providers ?? [];
  const configIndexOf = (providerId: string) => {
    const index = configured.findIndex((provider) => provider.id === providerId);
    return index === -1 ? undefined : index;
  };
  // Unknown ids sort after every configured Provider.
  const orderOf = (providerId: string) => configIndexOf(providerId) ?? Number.MAX_SAFE_INTEGER;
  const rows = view.snapshot?.providers ?? [];
  const rowIds = new Set(rows.map((row) => row.id));

  const placeholders: Array<{ instanceId: string; index: number; failed: boolean }> = [];
  for (const instance of view.instances) {
    if (rowIds.has(instance.instanceId)) {
      continue;
    }
    const settings = configured[configIndexOf(instance.instanceId) ?? -1];
    if (settings?.enabled === false || settings?.showInTray === false) {
      continue;
    }
    const failed = instance.outcome !== undefined && ERROR_OUTCOMES.includes(instance.outcome);
    placeholders.push({ instanceId: instance.instanceId, index: orderOf(instance.instanceId), failed });
  }
  placeholders.sort((left, right) => left.index - right.index);

  const entries: TrayProviderEntry[] = [];
  const push = (row: ProviderSnapshot, pending: boolean) => {
    entries.push({
      provider: shareIdentity(previous, row),
      phase: instanceById(view, row.id)?.phase ?? "idle",
      pending,
    });
  };
  let nextPlaceholder = 0;
  const flushPlaceholdersBefore = (index: number) => {
    while (nextPlaceholder < placeholders.length && placeholders[nextPlaceholder].index < index) {
      const { instanceId, failed } = placeholders[nextPlaceholder];
      nextPlaceholder += 1;
      const name = configured[configIndexOf(instanceId) ?? -1]?.name ?? instanceId;
      push(shareIdentity(previous, placeholderFor(instanceId, name, failed)), true);
    }
  };

  for (const row of rows) {
    if (configured[configIndexOf(row.id) ?? -1]?.showInTray === false) {
      continue;
    }
    flushPlaceholdersBefore(orderOf(row.id));
    push(row, row.windows.length === 0);
  }
  flushPlaceholdersBefore(Infinity);

  return entries;
}
