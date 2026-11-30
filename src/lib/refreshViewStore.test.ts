import { createElement, StrictMode, type ReactNode } from "react";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { RefreshRequestScope, RefreshView } from "../types";
import type { UnlistenFn } from "./api";
import { parseRefreshView } from "./refreshView";
import {
  createRefreshViewStore,
  refreshViewStore,
  useRefreshView,
  useRefreshViewState,
} from "./refreshViewStore";
import type { RefreshViewStoreDependencies } from "./refreshViewStore";
import pending from "../../fixtures/expected/refresh-view/01-pending.json";
import cFirst from "../../fixtures/expected/refresh-view/02-c-first.json";
import failedStale from "../../fixtures/expected/refresh-view/03-failed-stale.json";
import staleRevision from "../../fixtures/expected/refresh-view/04-stale-revision.json";
import generationChange from "../../fixtures/expected/refresh-view/05-generation-change.json";

function load(input: unknown): RefreshView {
  const view = parseRefreshView(input);
  if (view === null) {
    throw new Error("fixture did not parse as a RefreshView");
  }
  return view;
}

const revision1 = load(pending);
const revision2 = load(staleRevision);
const revision3 = load(cFirst);
const revision5 = load(failedStale);
const revision7 = load(generationChange);
const otherSession: RefreshView = { ...revision7, sessionId: "fixture-session-0002" };
const otherContext: RefreshView = { ...revision7, contextId: "fixturectx00000002" };

const RECONNECT_DELAYS_MS = [250, 500, 1000, 2000, 4000];

interface Deferred<T> {
  promise: Promise<T>;
  resolve(value: T): void;
  reject(error: unknown): void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** Lets every pending promise chain run without touching real or fake timers. */
async function flush(): Promise<void> {
  for (let index = 0; index < 20; index += 1) {
    await Promise.resolve();
  }
}

type Listener = (view: RefreshView) => void;
type UnlistenSpy = ReturnType<typeof vi.fn<() => void>>;

interface Harness {
  deps: RefreshViewStoreDependencies;
  listen: ReturnType<typeof vi.fn<(handler: Listener) => Promise<UnlistenFn>>>;
  read: ReturnType<typeof vi.fn<() => Promise<RefreshView | null>>>;
  request: ReturnType<typeof vi.fn<(scope: RefreshRequestScope) => Promise<RefreshView | null>>>;
  /** Resolves the oldest pending `listen()` with an active listener. */
  registerListener(): Promise<UnlistenSpy>;
  resolveRead(view: RefreshView | null): Promise<void>;
  resolveRequest(view: RefreshView | null): Promise<void>;
  /** Delivers an event to every listener that has not been unlistened. */
  emit(view: RefreshView): void;
  activeListeners(): number;
}

/** Injectable fakes: every IPC call stays pending until a test resolves it. */
function createHarness(): Harness {
  const pendingListen: Array<{ deferred: Deferred<UnlistenFn>; entry: ListenerEntry }> = [];
  const pendingRead: Array<Deferred<RefreshView | null>> = [];
  const pendingRequest: Array<Deferred<RefreshView | null>> = [];
  const entries: ListenerEntry[] = [];

  interface ListenerEntry {
    handler: Listener;
    active: boolean;
    unlisten: UnlistenSpy;
  }

  const read = vi.fn<() => Promise<RefreshView | null>>();
  read.mockImplementation(() => {
    const next = deferred<RefreshView | null>();
    pendingRead.push(next);
    return next.promise;
  });

  const request = vi.fn<(scope: RefreshRequestScope) => Promise<RefreshView | null>>();
  request.mockImplementation(() => {
    const next = deferred<RefreshView | null>();
    pendingRequest.push(next);
    return next.promise;
  });

  const listen = vi.fn<(handler: Listener) => Promise<UnlistenFn>>();
  listen.mockImplementation((handler) => {
    const entry: ListenerEntry = { handler, active: true, unlisten: vi.fn<() => void>() };
    entry.unlisten.mockImplementation(() => {
      entry.active = false;
    });
    entries.push(entry);
    const next = { deferred: deferred<UnlistenFn>(), entry };
    pendingListen.push(next);
    return next.deferred.promise;
  });

  return {
    deps: { read, request, listen },
    listen,
    read,
    request,
    async registerListener() {
      const next = pendingListen.shift();
      if (next === undefined) {
        throw new Error("no pending listen() call");
      }
      next.deferred.resolve(next.entry.unlisten);
      await flush();
      return next.entry.unlisten;
    },
    async resolveRead(view) {
      const next = pendingRead.shift();
      if (next === undefined) {
        throw new Error("no pending read() call");
      }
      next.resolve(view);
      await flush();
    },
    async resolveRequest(view) {
      const next = pendingRequest.shift();
      if (next === undefined) {
        throw new Error("no pending request() call");
      }
      next.resolve(view);
      await flush();
    },
    emit(view) {
      for (const entry of [...entries]) {
        if (entry.active) {
          entry.handler(view);
        }
      }
    },
    activeListeners() {
      return entries.filter((entry) => entry.active).length;
    },
  };
}

/** A store whose listener is registered and whose handshake read returned `initialView`. */
async function startedStore(harness: Harness, initialView: RefreshView) {
  const store = createRefreshViewStore(harness.deps);
  const started = store.start();
  await harness.registerListener();
  await harness.resolveRead(initialView);
  await started;
  expect(store.getState()).toEqual({ view: initialView, status: "ready", lastError: null });
  return store;
}

/** Records every IPC command name issued through the `mockIPC` bridge. */
function trackInvoke(): string[] {
  const commands: string[] = [];
  const internals = (
    window as unknown as {
      __TAURI_INTERNALS__: { invoke: (cmd: string, args?: unknown) => Promise<unknown> };
    }
  ).__TAURI_INTERNALS__;
  const original = internals.invoke;
  internals.invoke = (cmd, args) => {
    commands.push(cmd);
    return original(cmd, args);
  };
  return commands;
}

afterEach(() => {
  cleanup();
  refreshViewStore.dispose();
  clearMocks();
  vi.useRealTimers();
});

describe("refresh view store lifecycle", () => {
  test("start_registers_the_listener_before_the_first_read", async () => {
    const harness = createHarness();
    const store = createRefreshViewStore(harness.deps);
    expect(store.getState()).toEqual({ view: null, status: "idle", lastError: null });

    const started = store.start();
    expect(harness.listen).toHaveBeenCalledTimes(1);
    expect(harness.read).not.toHaveBeenCalled();
    expect(store.getState().status).toBe("subscribing");

    const unlisten = await harness.registerListener();
    expect(harness.read).toHaveBeenCalledTimes(1);
    expect(unlisten).not.toHaveBeenCalled();

    await harness.resolveRead(revision1);
    await started;

    expect(store.getState()).toEqual({ view: revision1, status: "ready", lastError: null });
    store.stop();
    expect(unlisten).toHaveBeenCalledTimes(1);
  });

  test("an_event_between_registration_and_read_resolution_wins_over_the_late_read", async () => {
    const harness = createHarness();
    const store = createRefreshViewStore(harness.deps);
    const started = store.start();
    await harness.registerListener();
    expect(harness.read).toHaveBeenCalledTimes(1);

    harness.emit(revision3);
    expect(store.getState().view).toBe(revision3);

    await harness.resolveRead(revision2);
    await started;

    expect(store.getState()).toEqual({ view: revision3, status: "ready", lastError: null });
    expect(harness.read).toHaveBeenCalledTimes(1);
  });

  test("stop_before_listen_resolves_unlistens_once_the_promise_resolves", async () => {
    const harness = createHarness();
    const store = createRefreshViewStore(harness.deps);
    const started = store.start();
    store.stop();
    expect(store.getState().status).toBe("idle");

    const unlisten = await harness.registerListener();
    await started;

    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(harness.activeListeners()).toBe(0);
    expect(harness.read).not.toHaveBeenCalled();
    harness.emit(revision3);
    expect(store.getState()).toEqual({ view: null, status: "idle", lastError: null });
  });

  test("strict_mode_double_mount_re_adopts_the_pending_registration", async () => {
    vi.useFakeTimers();
    const harness = createHarness();
    const store = createRefreshViewStore(harness.deps);
    const first = store.start();
    store.stop();
    const second = store.start();

    const unlisten = await harness.registerListener();
    await harness.resolveRead(revision1);
    await Promise.all([first, second]);

    expect(harness.listen).toHaveBeenCalledTimes(1);
    expect(harness.read).toHaveBeenCalledTimes(1);
    expect(unlisten).not.toHaveBeenCalled();
    expect(store.getState()).toEqual({ view: revision1, status: "ready", lastError: null });

    store.stop();
    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(harness.activeListeners()).toBe(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  test("stop_start_sequences_end_with_zero_listeners_and_zero_timers", async () => {
    vi.useFakeTimers();
    for (const starts of [3, 4]) {
      const harness = createHarness();
      const store = createRefreshViewStore(harness.deps);
      const pending: Array<Promise<void>> = [];
      for (let index = 0; index < starts; index += 1) {
        pending.push(store.start());
        store.stop();
      }

      expect(harness.listen).toHaveBeenCalledTimes(1);
      const unlisten = await harness.registerListener();
      await Promise.all(pending);

      expect(unlisten).toHaveBeenCalledTimes(1);
      expect(harness.activeListeners()).toBe(0);
      expect(harness.read).not.toHaveBeenCalled();
      harness.emit(revision3);
      expect(store.getState()).toEqual({ view: null, status: "idle", lastError: null });
      expect(vi.getTimerCount()).toBe(0);
      store.dispose();
    }
  });

  test("remounting_after_a_full_stop_registers_exactly_one_new_listener", async () => {
    const harness = createHarness();
    const store = createRefreshViewStore(harness.deps);
    const first = store.start();
    const firstUnlisten = await harness.registerListener();
    await harness.resolveRead(revision1);
    await first;

    store.stop();
    store.stop();
    expect(firstUnlisten).toHaveBeenCalledTimes(1);
    expect(store.getState()).toEqual({ view: revision1, status: "idle", lastError: null });

    const second = store.start();
    expect(harness.listen).toHaveBeenCalledTimes(2);
    const secondUnlisten = await harness.registerListener();
    await harness.resolveRead(revision3);
    await second;
    expect(store.getState()).toEqual({ view: revision3, status: "ready", lastError: null });

    store.stop();
    expect(secondUnlisten).toHaveBeenCalledTimes(1);
    expect(harness.activeListeners()).toBe(0);
  });

  test("the_listener_is_torn_down_only_when_the_last_subscriber_leaves", async () => {
    const harness = createHarness();
    const store = createRefreshViewStore(harness.deps);
    store.start();
    store.start();
    const unlisten = await harness.registerListener();
    await harness.resolveRead(revision1);

    store.stop();
    expect(unlisten).not.toHaveBeenCalled();
    expect(store.getState().status).toBe("ready");
    harness.emit(revision3);
    expect(store.getState().view).toBe(revision3);

    store.stop();
    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(store.getState().status).toBe("idle");
  });

  test("stop_does_not_cancel_in_flight_reads", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    const revalidating = store.revalidate();

    store.stop();
    await harness.resolveRead(revision3);

    expect(await revalidating).toBe(revision3);
    expect(store.getState()).toEqual({ view: revision3, status: "idle", lastError: null });
  });

  test("dispose_releases_a_late_listener_and_resets_the_state", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    store.stop();
    const restarted = store.start();

    store.dispose();
    expect(store.getState()).toEqual({ view: null, status: "idle", lastError: null });

    const unlisten = await harness.registerListener();
    await restarted;
    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(harness.read).toHaveBeenCalledTimes(1);
    harness.emit(revision3);
    expect(store.getState().view).toBeNull();
  });

  test("a_failed_read_degrades_but_keeps_the_last_view", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);

    harness.read.mockRejectedValueOnce("boom");
    expect(await store.revalidate()).toBe(revision1);
    expect(store.getState()).toEqual({ view: revision1, status: "degraded", lastError: "boom" });

    // Events keep flowing while degraded.
    harness.emit(revision3);
    expect(store.getState().view).toBe(revision3);

    harness.read.mockResolvedValueOnce(revision5);
    expect(await store.revalidate()).toBe(revision5);
    expect(store.getState()).toEqual({ view: revision5, status: "ready", lastError: null });
  });

  test("an_invalid_read_payload_degrades_without_replacing_the_view", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);

    harness.read.mockResolvedValueOnce(null);
    await store.revalidate();

    expect(store.getState()).toEqual({
      view: revision1,
      status: "degraded",
      lastError: "Invalid refresh view payload",
    });
  });

  test("listen_rejection_degrades_and_reconnects_within_a_bounded_budget", async () => {
    vi.useFakeTimers();
    const harness = createHarness();
    harness.listen.mockRejectedValueOnce("event plugin unavailable");
    const store = createRefreshViewStore(harness.deps);

    const started = store.start();
    await started;

    expect(store.getState()).toEqual({
      view: null,
      status: "degraded",
      lastError: "event plugin unavailable",
    });
    // Degrades to a bounded local read so the cached view is still shown.
    expect(harness.read).toHaveBeenCalledTimes(1);
    await harness.resolveRead(revision1);
    expect(store.getState()).toEqual({
      view: revision1,
      status: "degraded",
      lastError: "event plugin unavailable",
    });
    expect(harness.listen).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(1);

    harness.listen.mockRejectedValue("still down");
    for (const [attempt, delayMs] of RECONNECT_DELAYS_MS.entries()) {
      await vi.advanceTimersByTimeAsync(delayMs - 1);
      expect(harness.listen).toHaveBeenCalledTimes(attempt + 1);
      await vi.advanceTimersByTimeAsync(1);
      expect(harness.listen).toHaveBeenCalledTimes(attempt + 2);
      expect(store.getState()).toMatchObject({ status: "degraded", lastError: "still down" });
    }

    // Budget exhausted: no further attempts, no polling of reads, no pending timers.
    expect(vi.getTimerCount()).toBe(0);
    await vi.advanceTimersByTimeAsync(60 * 60 * 1000);
    expect(harness.listen).toHaveBeenCalledTimes(RECONNECT_DELAYS_MS.length + 1);
    expect(harness.read).toHaveBeenCalledTimes(harness.listen.mock.calls.length);
    expect(store.getState()).toMatchObject({ view: revision1, status: "degraded" });

    // A fresh cycle after stop()/start() gets a new budget.
    store.stop();
    expect(store.getState().status).toBe("idle");
    store.start();
    expect(harness.listen).toHaveBeenCalledTimes(RECONNECT_DELAYS_MS.length + 2);
    store.dispose();
    expect(vi.getTimerCount()).toBe(0);
  });

  test("a_successful_reconnect_restores_ready_and_rereads_the_view", async () => {
    vi.useFakeTimers();
    const harness = createHarness();
    harness.listen.mockRejectedValueOnce("down");
    const store = createRefreshViewStore(harness.deps);

    await store.start();
    await harness.resolveRead(revision1);
    expect(store.getState()).toMatchObject({ view: revision1, status: "degraded" });

    await vi.advanceTimersByTimeAsync(RECONNECT_DELAYS_MS[0]);
    expect(harness.listen).toHaveBeenCalledTimes(2);
    await harness.registerListener();
    expect(harness.read).toHaveBeenCalledTimes(2);
    await harness.resolveRead(revision3);

    expect(store.getState()).toEqual({ view: revision3, status: "ready", lastError: null });
    expect(vi.getTimerCount()).toBe(0);
    harness.emit(revision5);
    expect(store.getState().view).toBe(revision5);

    store.stop();
    expect(harness.activeListeners()).toBe(0);
  });
});

describe("refresh view store reducer", () => {
  test("events_apply_newer_revisions_idempotently_and_skip_missed_ones", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    const listener = vi.fn();
    const unsubscribe = store.subscribe(listener);

    expect(store.applyEvent(revision3)).toBe(true);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.applyEvent({ ...revision3 })).toBe(false);
    expect(store.applyEvent(revision2)).toBe(false);
    expect(store.getState().view).toBe(revision3);
    expect(listener).toHaveBeenCalledTimes(1);
    // The full envelope self-heals the skipped revision 2: C and D are current.
    expect(
      store.getState().view?.snapshot?.providers.map((provider) => provider.windows[0].usedPercent),
    ).toEqual([80, 70, 55, 45]);

    unsubscribe();
    store.applyEvent(revision5);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.getState().view).toBe(revision5);
  });

  test("an_older_read_resolving_after_a_newer_event_is_ignored", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    harness.emit(revision3);

    const revalidating = store.revalidate();
    await harness.resolveRead(revision2);

    expect(await revalidating).toBe(revision3);
    expect(store.getState().view).toBe(revision3);
  });

  test("a_repeated_read_keeps_the_current_object", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    const listener = vi.fn();
    store.subscribe(listener);

    harness.read.mockResolvedValueOnce({ ...revision1 });
    expect(await store.revalidate()).toBe(revision1);
    expect(store.getState().view).toBe(revision1);
    expect(listener).not.toHaveBeenCalled();
  });

  test("a_foreign_session_event_is_dropped_and_triggers_exactly_one_revalidate", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    const readsBefore = harness.read.mock.calls.length;

    expect(store.applyEvent(otherSession)).toBe(false);
    expect(store.getState().view).toBe(revision1);
    expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1);
    expect(harness.request).not.toHaveBeenCalled();

    await harness.resolveRead(otherSession);
    expect(store.getState()).toEqual({ view: otherSession, status: "ready", lastError: null });

    // That session is now current: its events apply directly without another read.
    expect(store.applyEvent({ ...otherSession, revision: 8 })).toBe(true);
    expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1);
  });

  test("a_foreign_context_event_is_dropped_and_triggers_exactly_one_revalidate", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    const readsBefore = harness.read.mock.calls.length;

    expect(store.applyEvent(otherContext)).toBe(false);
    expect(store.getState().view).toBe(revision1);
    expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1);

    await harness.resolveRead(otherContext);
    expect(store.getState()).toEqual({ view: otherContext, status: "ready", lastError: null });
    expect(store.applyEvent({ ...otherContext, revision: 8 })).toBe(true);
    expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1);
  });

  test("foreign_events_during_an_in_flight_read_coalesce_into_one_trailing_read", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    const readsBefore = harness.read.mock.calls.length;

    store.applyEvent(otherSession);
    store.applyEvent({ ...otherSession, revision: 8 });
    store.applyEvent(otherContext);
    expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1);

    // The in-flight read predates the switch, so the dropped events still need a catch-up.
    await harness.resolveRead(revision1);
    expect(harness.read).toHaveBeenCalledTimes(readsBefore + 2);
    expect(store.getState().view).toBe(revision1);

    await harness.resolveRead(otherSession);
    expect(store.getState().view).toBe(otherSession);
    expect(harness.read).toHaveBeenCalledTimes(readsBefore + 2);
  });

  test("a_legacy_signal_only_revalidates_and_never_sets_a_foreign_view", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    const readsBefore = harness.read.mock.calls.length;

    const signalling = store.onLegacySignal();
    expect(harness.read).toHaveBeenCalledTimes(readsBefore + 1);
    expect(harness.request).not.toHaveBeenCalled();
    await harness.resolveRead(revision3);

    expect(await signalling).toBe(revision3);
    expect(store.getState().view).toBe(revision3);

    // A legacy value is never authoritative: no session/context switch, no rewinding.
    expect(store.adoptRead(otherSession, "legacy")).toBe(false);
    expect(store.adoptRead(revision2, "legacy")).toBe(false);
    expect(store.getState().view).toBe(revision3);
    expect(store.adoptRead(revision5, "legacy")).toBe(true);
    expect(store.getState().view).toBe(revision5);
  });

  test("request_refresh_all_returns_and_applies_the_view", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);

    const requesting = store.requestRefresh({ scope: "all" });
    expect(harness.request).toHaveBeenCalledWith({ scope: "all" });
    await harness.resolveRequest(revision3);

    expect(await requesting).toBe(revision3);
    expect(store.getState().view).toBe(revision3);
    expect(harness.request).toHaveBeenCalledTimes(1);
  });

  test("request_refresh_provider_rejects_with_the_backend_error_string", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    harness.request.mockRejectedValueOnce("Provider fixture-x was not found");

    await expect(
      store.requestRefresh({ scope: "provider", providerId: "fixture-x" }),
    ).rejects.toThrow("Provider fixture-x was not found");
    expect(harness.request).toHaveBeenCalledWith({
      scope: "provider",
      providerId: "fixture-x",
    });
    // The caller decides what to show; the subscription and view are untouched.
    expect(store.getState()).toEqual({ view: revision1, status: "ready", lastError: null });
  });

  test("an_invalid_request_refresh_payload_rejects", async () => {
    const harness = createHarness();
    const store = await startedStore(harness, revision1);
    harness.request.mockResolvedValueOnce(null);

    await expect(store.requestRefresh({ scope: "all" })).rejects.toThrow(
      "Invalid refresh view payload",
    );
    expect(store.getState()).toEqual({ view: revision1, status: "ready", lastError: null });
  });

  test("subscribe_follows_the_useSyncExternalStore_contract", () => {
    const harness = createHarness();
    const store = createRefreshViewStore(harness.deps);
    expect(store.getState()).toBe(store.getState());

    const listener = vi.fn();
    const unsubscribe = store.subscribe(listener);
    const initial = store.getState();

    store.applyEvent(revision1);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.getState()).not.toBe(initial);

    store.applyEvent(revision1);
    expect(listener).toHaveBeenCalledTimes(1);

    unsubscribe();
    unsubscribe();
    store.applyEvent(revision3);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.getState().view).toBe(revision3);
  });
});

describe("useRefreshView", () => {
  test("returns_the_view_after_the_read_and_re_renders_only_when_the_view_changes", async () => {
    mockIPC(
      (cmd) => {
        if (cmd === "get_refresh_view") {
          return revision3;
        }
        throw new Error(`unexpected command ${cmd}`);
      },
      { shouldMockEvents: true },
    );
    const commands = trackInvoke();
    let renders = 0;
    const { result, unmount } = renderHook(() => {
      renders += 1;
      return useRefreshView();
    });

    expect(result.current).toBeNull();
    await waitFor(() => expect(result.current).toBe(revision3));
    expect(refreshViewStore.getState()).toEqual({ view: revision3, status: "ready", lastError: null });
    // §8: the listener is registered before the authoritative read.
    expect(commands.indexOf("plugin:event|listen")).toBeLessThan(
      commands.indexOf("get_refresh_view"),
    );
    const rendersAfterMount = renders;

    await act(async () => {
      await emit("refresh-view-updated", { ...revision3 });
    });
    expect(renders).toBe(rendersAfterMount);
    expect(result.current).toBe(revision3);

    await act(async () => {
      await emit("refresh-view-updated", revision5);
    });
    expect(renders).toBe(rendersAfterMount + 1);
    expect(result.current).toBe(revision5);

    await act(async () => {
      await emit("refresh-view-updated", "garbage");
    });
    expect(renders).toBe(rendersAfterMount + 1);
    expect(result.current).toBe(revision5);

    unmount();
    expect(commands.filter((cmd) => cmd === "plugin:event|unlisten")).toHaveLength(1);
  });

  test("useRefreshViewState_exposes_the_subscription_status", async () => {
    const harness = createHarness();
    const store = createRefreshViewStore(harness.deps);
    const { result } = renderHook(() => useRefreshViewState(store));

    expect(result.current).toEqual({ view: null, status: "subscribing", lastError: null });
    await act(async () => {
      await harness.registerListener();
    });
    expect(result.current.status).toBe("subscribing");

    await act(async () => {
      await harness.resolveRead(revision1);
    });
    expect(result.current).toEqual({ view: revision1, status: "ready", lastError: null });

    harness.read.mockRejectedValueOnce("boom");
    await act(async () => {
      await store.revalidate();
    });
    expect(result.current).toEqual({ view: revision1, status: "degraded", lastError: "boom" });
  });

  test("strict_mode_double_mount_registers_the_listener_once", async () => {
    vi.useFakeTimers();
    const harness = createHarness();
    const store = createRefreshViewStore(harness.deps);
    const wrapper = ({ children }: { children?: ReactNode }) =>
      createElement(StrictMode, null, children);
    const { result, unmount } = renderHook(() => useRefreshView(store), { wrapper });

    expect(harness.listen).toHaveBeenCalledTimes(1);
    await act(async () => {
      await harness.registerListener();
    });
    expect(harness.read).toHaveBeenCalledTimes(1);
    await act(async () => {
      await harness.resolveRead(revision3);
    });
    expect(result.current).toBe(revision3);

    unmount();
    expect(harness.activeListeners()).toBe(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  test("two_mounted_hooks_share_one_listener", async () => {
    const harness = createHarness();
    const store = createRefreshViewStore(harness.deps);
    const { result, unmount } = renderHook(() => ({
      view: useRefreshView(store),
      state: useRefreshViewState(store),
    }));

    expect(harness.listen).toHaveBeenCalledTimes(1);
    await act(async () => {
      await harness.registerListener();
    });
    await act(async () => {
      await harness.resolveRead(revision1);
    });
    expect(result.current.view).toBe(revision1);
    expect(result.current.state).toEqual({ view: revision1, status: "ready", lastError: null });

    unmount();
    expect(harness.activeListeners()).toBe(0);
  });
});
