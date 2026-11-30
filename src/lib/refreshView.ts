import type {
  AppSnapshot,
  RefreshInstance,
  RefreshInstancePhase,
  RefreshOutcome,
  RefreshRound,
  RefreshScope,
  RefreshView
} from "../types";

const REFRESH_INSTANCE_PHASES: readonly RefreshInstancePhase[] = ["idle", "queued", "running"];
const REFRESH_OUTCOMES: readonly RefreshOutcome[] = [
  "accepted",
  "failed",
  "superseded",
  "disabled",
  "canceled",
  "internal-error"
];
const REFRESH_SCOPES: readonly RefreshScope[] = ["all", "provider"];

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === "string" && value.length > 0;
}

function isCount(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function isOptionalString(value: unknown): boolean {
  return value === undefined || typeof value === "string";
}

function isOptionalCount(value: unknown): boolean {
  return value === undefined || isCount(value);
}

function oneOf<T extends string>(value: unknown, allowed: readonly T[]): value is T {
  return typeof value === "string" && allowed.includes(value as T);
}

/** Structural guard for the `AppSnapshot` embedded in a refresh view. */
export function isAppSnapshot(input: unknown): input is AppSnapshot {
  if (
    !isObject(input) ||
    input.schemaVersion !== 1 ||
    typeof input.refreshedAt !== "string" ||
    !Array.isArray(input.providers)
  ) {
    return false;
  }

  return input.providers.every(
    (provider) =>
      isObject(provider) &&
      typeof provider.id === "string" &&
      typeof provider.name === "string" &&
      typeof provider.status === "string" &&
      Array.isArray(provider.windows) &&
      provider.windows.every((window) => isObject(window) && typeof window.id === "string")
  );
}

function isRefreshInstance(input: unknown): input is RefreshInstance {
  if (
    !isObject(input) ||
    !isNonEmptyString(input.instanceId) ||
    !isCount(input.generation) ||
    !oneOf(input.phase, REFRESH_INSTANCE_PHASES) ||
    typeof input.stale !== "boolean" ||
    !Array.isArray(input.rowIds) ||
    !input.rowIds.every((rowId) => typeof rowId === "string")
  ) {
    return false;
  }

  return (
    isOptionalCount(input.flightId) &&
    isOptionalString(input.lastAttemptAt) &&
    isOptionalString(input.lastSuccessAt) &&
    isOptionalString(input.lastError) &&
    (input.outcome === undefined || oneOf(input.outcome, REFRESH_OUTCOMES))
  );
}

function isRefreshRound(input: unknown): input is RefreshRound {
  return (
    isObject(input) &&
    isCount(input.refreshId) &&
    oneOf(input.scope, REFRESH_SCOPES) &&
    isOptionalString(input.targetId) &&
    isCount(input.total) &&
    isCount(input.terminal) &&
    isCount(input.accepted) &&
    isCount(input.failed) &&
    isCount(input.superseded) &&
    isCount(input.canceled) &&
    isNonEmptyString(input.startedAt) &&
    isOptionalString(input.finishedAt)
  );
}

/**
 * Validates a `refresh-view-updated` payload or command result and returns it
 * unchanged when it is a well-formed RefreshViewV1 envelope. Nothing is coerced:
 * any violation yields `null` so the reducer can drop the garbage.
 */
export function parseRefreshView(input: unknown): RefreshView | null {
  if (
    !isObject(input) ||
    input.schemaVersion !== 1 ||
    !isNonEmptyString(input.sessionId) ||
    !isNonEmptyString(input.contextId) ||
    !isCount(input.revision) ||
    !isCount(input.configPresentationRevision) ||
    !(input.snapshot === null || isAppSnapshot(input.snapshot)) ||
    !Array.isArray(input.instances) ||
    !input.instances.every(isRefreshInstance) ||
    !Array.isArray(input.rounds) ||
    !input.rounds.every(isRefreshRound)
  ) {
    return null;
  }

  return input as unknown as RefreshView;
}

export function sameRefreshIdentity(a: RefreshView, b: RefreshView): boolean {
  return a.sessionId === b.sessionId && a.contextId === b.contextId;
}

/**
 * Ordering rule for the reducer: within the same session/context only a
 * strictly greater revision is applied (equal revision is idempotent).
 *
 * A session/context switch may only happen through an authoritative read
 * (`get_refresh_view`), which T07 implements separately. An event from a
 * foreign session/context is therefore never applied here, even with a
 * higher revision.
 */
export function isRefreshViewNewer(incoming: RefreshView, current: RefreshView | null): boolean {
  if (current === null) {
    return true;
  }

  if (!sameRefreshIdentity(incoming, current)) {
    return false;
  }

  return incoming.revision > current.revision;
}

export function instanceById(view: RefreshView, instanceId: string): RefreshInstance | undefined {
  return view.instances.find((instance) => instance.instanceId === instanceId);
}

/** Origin of a view handed to `reduceRefreshViewRead`. */
export type RefreshViewReadSource = "initial" | "revalidate" | "legacy";

/**
 * Verdict of reducing one envelope against the current view:
 *
 * - `applied`: same session/context, strictly newer revision → the incoming object wins.
 * - `switched`: an authoritative read from another session/context → the incoming object wins.
 * - `unchanged`: same revision → the current object is kept (structural sharing).
 * - `stale`: same session/context, older revision → ignored (late delivery).
 * - `foreign`: another session/context without authority → ignored.
 */
export type RefreshViewOutcome = "applied" | "switched" | "unchanged" | "stale" | "foreign";

export interface RefreshViewReduction {
  /** The view to keep next: the incoming object when `changed`, otherwise the previous one. */
  view: RefreshView | null;
  outcome: RefreshViewOutcome;
  /** True only when `view` is a different object than the current one. */
  changed: boolean;
}

/**
 * Reducer for `refresh-view-updated` events. Within the same session/context
 * only a strictly greater revision is applied; an equal revision keeps the
 * current object (idempotent), an older one is dropped, and a foreign
 * session/context is reported so the caller can schedule an authoritative
 * read instead of switching identity from an event.
 */
export function reduceRefreshViewEvent(
  current: RefreshView | null,
  incoming: RefreshView,
): RefreshViewReduction {
  if (current === null || isRefreshViewNewer(incoming, current)) {
    return { view: incoming, outcome: "applied", changed: true };
  }

  if (!sameRefreshIdentity(incoming, current)) {
    return { view: current, outcome: "foreign", changed: false };
  }

  if (incoming.revision < current.revision) {
    return { view: current, outcome: "stale", changed: false };
  }

  return { view: current, outcome: "unchanged", changed: false };
}

/**
 * Reducer for views returned by reads (`get_refresh_view`,
 * `request_refresh`). A read is authoritative: it may switch the
 * session/context, and a higher revision is applied like an event. A read of
 * the same identity that resolves with an older revision than the current
 * state is a late read that lost the race against an event and is ignored;
 * an equal revision keeps the current object. A `legacy` value (legacy command
 * return or `snapshot-refreshed`) is never authoritative, so it can only
 * advance the current session/context exactly like an event.
 */
export function reduceRefreshViewRead(
  current: RefreshView | null,
  read: RefreshView,
  source: RefreshViewReadSource,
): RefreshViewReduction {
  if (current === null) {
    return { view: read, outcome: "applied", changed: true };
  }

  if (!sameRefreshIdentity(read, current)) {
    return source === "legacy"
      ? { view: current, outcome: "foreign", changed: false }
      : { view: read, outcome: "switched", changed: true };
  }

  if (read.revision > current.revision) {
    return { view: read, outcome: "applied", changed: true };
  }

  if (read.revision < current.revision) {
    return { view: current, outcome: "stale", changed: false };
  }

  return { view: current, outcome: "unchanged", changed: false };
}

/** True while any round still has targets that have not reached a terminal state. */
export function isRefreshActive(view: RefreshView): boolean {
  return view.rounds.some((round) => round.terminal < round.total);
}

export function instancePhase(view: RefreshView, instanceId: string): RefreshInstancePhase {
  return instanceById(view, instanceId)?.phase ?? "idle";
}
