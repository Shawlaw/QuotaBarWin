import { useEffect, useSyncExternalStore } from "react";
import { getRefreshView, listenRefreshViewUpdated, requestRefresh } from "./api";
import type { UnlistenFn } from "./api";
import { reduceRefreshViewEvent, reduceRefreshViewRead } from "./refreshView";
import type { RefreshViewReadSource } from "./refreshView";
import type { RefreshRequestScope, RefreshView } from "../types";

/**
 * Shared RefreshViewV1 store (one per webview). It owns the subscription
 * handshake required by docs/refresh-pipeline.md §8: register the listener
 * first, then read the authoritative view; events and reads all pass through
 * the same reducer, so the newest revision always wins and a session/context
 * switch is only ever adopted from an authoritative read.
 *
 * - `idle`: no subscriber.
 * - `subscribing`: the listener is being (re)registered or the handshake read is in flight.
 * - `ready`: the listener is registered and the view was read.
 * - `degraded`: the listener or the read failed; the last view is kept.
 */
export type RefreshViewStoreStatus = "idle" | "subscribing" | "ready" | "degraded";

export interface RefreshViewStoreState {
  /** Latest accepted view. Kept across stop/start so a remount renders immediately. */
  view: RefreshView | null;
  status: RefreshViewStoreStatus;
  lastError: string | null;
}

export interface RefreshViewStoreDependencies {
  /** `get_refresh_view`: authoritative, local, no network. */
  read: () => Promise<RefreshView | null>;
  /** `request_refresh`: registers a ticket and answers with the current view. */
  request: (scope: RefreshRequestScope) => Promise<RefreshView | null>;
  /** `refresh-view-updated` listener. */
  listen: (handler: (view: RefreshView) => void) => Promise<UnlistenFn>;
}

export interface RefreshViewStore {
  getState(): RefreshViewStoreState;
  /** `useSyncExternalStore` compatible. */
  subscribe(listener: () => void): () => void;
  /** Reducer for `refresh-view-updated`. Returns whether the view changed. */
  applyEvent(view: RefreshView): boolean;
  /** Reducer for an authoritative read. Returns whether the view changed. */
  adoptRead(view: RefreshView, source: RefreshViewReadSource): boolean;
  /**
   * Reads the authoritative view now. Never rejects: resolves with the view
   * the store holds once the read settled (the previous one is kept on
   * failure, which sets `status: "degraded"`).
   */
  revalidate(): Promise<RefreshView | null>;
  /**
   * Reaction to a legacy `snapshot-refreshed` signal. The legacy payload is
   * never set directly; this only performs one `revalidate()`.
   */
  onLegacySignal(): Promise<RefreshView | null>;
  /**
   * Registers a refresh ticket and adopts the returned view. Resolves with the
   * view the store holds afterwards; rejects with the backend's error string
   * (as an `Error`) so the caller decides what to show.
   */
  requestRefresh(scope: RefreshRequestScope): Promise<RefreshView | null>;
  /**
   * Idempotent and reference counted: the listener is registered first
   * (awaited), then the view is read once. Resolves once that handshake
   * settled; never rejects.
   */
  start(): Promise<void>;
  /** Releases one `start()`; the listener is torn down at zero. In-flight reads are not cancelled. */
  stop(): void;
  /** Tests: full teardown and reset to the initial state. */
  dispose(): void;
}

/** Backoff before each listener reconnect attempt; the budget is bounded and never polled. */
const RECONNECT_DELAYS_MS: readonly number[] = [250, 500, 1000, 2000, 4000];

const INVALID_VIEW_MESSAGE = "Invalid refresh view payload";

type TimerHandle = ReturnType<typeof setTimeout>;

interface Registration {
  /** Subscription cycle this registration belongs to; stale cycles release themselves. */
  generation: number;
  /** A `listen()` call is in flight. */
  listening: boolean;
  unlisten: UnlistenFn | null;
  /** `stop()` reached zero while `listen()` was still pending. */
  teardownRequested: boolean;
  reconnectAttempts: number;
  reconnectTimer: TimerHandle | null;
  /** Settles once the first registration attempt was handled. */
  done: Promise<void>;
}

type StatePatch = {
  view?: RefreshView | null;
  status?: RefreshViewStoreStatus;
  lastError?: string | null;
};

function describeError(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }
  if (typeof error === "string") {
    return error;
  }
  return String(error);
}

function toError(error: unknown): Error {
  return error instanceof Error ? error : new Error(describeError(error));
}

function releaseUnlisten(unlisten: UnlistenFn): void {
  try {
    const result: unknown = unlisten();
    if (result instanceof Promise) {
      void result.catch(() => undefined);
    }
  } catch {
    // Unlistening is best effort; the listener dies with the webview anyway.
  }
}

function scheduleTimer(callback: () => void, delayMs: number): TimerHandle {
  const handle = setTimeout(callback, delayMs);
  // Node-style timers keep the process alive; a webview returns a numeric id.
  const unref = (handle as unknown as { unref?: () => void } | null)?.unref;
  if (typeof unref === "function") {
    unref.call(handle);
  }
  return handle;
}

export function createRefreshViewStore(
  dependencies: RefreshViewStoreDependencies,
): RefreshViewStore {
  let state: RefreshViewStoreState = { view: null, status: "idle", lastError: null };
  const listeners = new Set<() => void>();
  let refCount = 0;
  /** Bumped on every subscription cycle so stale listeners, timers and reads self-release. */
  let generation = 0;
  let registration: Registration | null = null;
  let readsInFlight = 0;
  let revalidateQueued = false;

  function notify(): void {
    for (const listener of [...listeners]) {
      listener();
    }
  }

  function setState(patch: StatePatch): void {
    const view = patch.view === undefined ? state.view : patch.view;
    const status = patch.status === undefined ? state.status : patch.status;
    const lastError = patch.lastError === undefined ? state.lastError : patch.lastError;
    if (view === state.view && status === state.status && lastError === state.lastError) {
      return;
    }
    state = { view, status, lastError };
    notify();
  }

  function isReady(): boolean {
    return registration !== null && registration.unlisten !== null;
  }

  function applyEvent(view: RefreshView): boolean {
    const result = reduceRefreshViewEvent(state.view, view);
    if (result.changed) {
      setState({ view: result.view });
      return true;
    }
    if (result.outcome === "foreign") {
      // A session/context switch is adopted only through an authoritative read.
      scheduleForeignRevalidate();
    }
    return false;
  }

  function adoptRead(view: RefreshView, source: RefreshViewReadSource): boolean {
    const result = reduceRefreshViewRead(state.view, view, source);
    if (result.changed) {
      setState({ view: result.view });
      return true;
    }
    return false;
  }

  function scheduleForeignRevalidate(): void {
    if (refCount === 0) {
      return;
    }
    if (readsInFlight > 0) {
      // The in-flight read may have been served before the switch; queue one
      // trailing read instead of issuing a parallel one.
      revalidateQueued = true;
      return;
    }
    void revalidate();
  }

  function drainQueuedRevalidate(): void {
    if (!revalidateQueued || readsInFlight > 0 || refCount === 0) {
      return;
    }
    revalidateQueued = false;
    void revalidate();
  }

  async function performRead(
    source: RefreshViewReadSource,
    operation: () => Promise<RefreshView | null>,
    propagate: boolean,
  ): Promise<RefreshView | null> {
    readsInFlight += 1;
    try {
      let view: RefreshView | null = null;
      try {
        view = await operation();
      } catch (error) {
        if (propagate) {
          // A rejected request is the caller's business (for example an
          // unknown provider id); the subscription itself is unaffected.
          throw toError(error);
        }
        setState({ status: "degraded", lastError: describeError(error) });
        return state.view;
      }

      if (view === null) {
        if (propagate) {
          throw new Error(INVALID_VIEW_MESSAGE);
        }
        setState({ status: "degraded", lastError: INVALID_VIEW_MESSAGE });
        return state.view;
      }

      const result = reduceRefreshViewRead(state.view, view, source);
      if (isReady()) {
        setState({
          view: result.changed ? result.view : undefined,
          status: "ready",
          lastError: null,
        });
      } else if (registration === null) {
        setState({
          view: result.changed ? result.view : undefined,
          status: "idle",
          lastError: null,
        });
      } else if (result.changed) {
        setState({ view: result.view });
      }
      return state.view;
    } finally {
      readsInFlight -= 1;
      drainQueuedRevalidate();
    }
  }

  function revalidate(): Promise<RefreshView | null> {
    return performRead("revalidate", () => dependencies.read(), false);
  }

  function onLegacySignal(): Promise<RefreshView | null> {
    return revalidate();
  }

  function requestRefresh(scope: RefreshRequestScope): Promise<RefreshView | null> {
    return performRead("revalidate", () => dependencies.request(scope), true);
  }

  /** Ends the current cycle once nobody subscribes anymore. */
  function retireRegistration(reg: Registration): void {
    if (reg.generation !== generation) {
      return;
    }
    registration = null;
    generation += 1;
    setState({ status: "idle", lastError: null });
  }

  function handleListenFailure(reg: Registration, error: unknown): void {
    if (reg.generation !== generation || reg.teardownRequested) {
      retireRegistration(reg);
      return;
    }
    setState({ status: "degraded", lastError: describeError(error) });
    // Degrade to a bounded local read so the cached view is still shown (§8: no polling).
    void performRead("initial", () => dependencies.read(), false);
    if (reg.reconnectAttempts >= RECONNECT_DELAYS_MS.length) {
      return; // Budget exhausted: stay degraded until the next stop()/start() cycle.
    }
    const delayMs = RECONNECT_DELAYS_MS[reg.reconnectAttempts];
    reg.reconnectAttempts += 1;
    reg.reconnectTimer = scheduleTimer(() => {
      reg.reconnectTimer = null;
      if (reg.generation !== generation || reg.teardownRequested) {
        return;
      }
      void registerListener(reg);
    }, delayMs);
  }

  async function registerListener(reg: Registration): Promise<void> {
    let unlisten: UnlistenFn;
    reg.listening = true;
    try {
      unlisten = await dependencies.listen((view) => {
        applyEvent(view);
      });
    } catch (error) {
      reg.listening = false;
      handleListenFailure(reg, error);
      return;
    }
    reg.listening = false;
    if (reg.generation !== generation || reg.teardownRequested) {
      // `stop()` reached zero (or the cycle was replaced) before `listen()`
      // settled: release immediately so no listener outlives its subscribers.
      releaseUnlisten(unlisten);
      retireRegistration(reg);
      return;
    }
    reg.unlisten = unlisten;
    reg.reconnectAttempts = 0;
    setState({ status: "subscribing", lastError: null });
    // Handshake: the listener is in place, so this read cannot miss an event.
    await performRead("initial", () => dependencies.read(), false);
  }

  function start(): Promise<void> {
    refCount += 1;
    const existing = registration;
    if (existing !== null) {
      if (existing.teardownRequested) {
        // StrictMode's stop()/start() dance re-adopts a registration that is
        // still pending teardown: the listener is never registered twice.
        existing.teardownRequested = false;
        setState({ status: "subscribing", lastError: null });
      }
      return existing.done;
    }

    const reg: Registration = {
      generation: generation + 1,
      listening: false,
      unlisten: null,
      teardownRequested: false,
      reconnectAttempts: 0,
      reconnectTimer: null,
      done: Promise.resolve(),
    };
    generation += 1;
    registration = reg;
    revalidateQueued = false;
    setState({ status: "subscribing", lastError: null });
    reg.done = registerListener(reg);
    return reg.done;
  }

  function stop(): void {
    if (refCount === 0) {
      return;
    }
    refCount -= 1;
    if (refCount > 0) {
      return;
    }
    revalidateQueued = false;
    const reg = registration;
    if (reg === null) {
      return;
    }
    if (reg.reconnectTimer !== null) {
      clearTimeout(reg.reconnectTimer);
      reg.reconnectTimer = null;
    }
    if (reg.unlisten !== null) {
      const unlisten = reg.unlisten;
      reg.unlisten = null;
      retireRegistration(reg);
      releaseUnlisten(unlisten);
      return;
    }
    if (reg.listening) {
      // Pending: released as soon as `listen()` resolves (no leaked listener).
      reg.teardownRequested = true;
      setState({ status: "idle", lastError: null });
      return;
    }
    retireRegistration(reg);
  }

  function dispose(): void {
    refCount = 0;
    revalidateQueued = false;
    const reg = registration;
    registration = null;
    generation += 1;
    if (reg !== null) {
      if (reg.reconnectTimer !== null) {
        clearTimeout(reg.reconnectTimer);
        reg.reconnectTimer = null;
      }
      if (reg.unlisten !== null) {
        const unlisten = reg.unlisten;
        reg.unlisten = null;
        releaseUnlisten(unlisten);
      }
      // A pending `listen()` releases itself on resolve: its generation is stale.
    }
    state = { view: null, status: "idle", lastError: null };
    notify();
  }

  return {
    getState: () => state,
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    applyEvent,
    adoptRead,
    revalidate,
    onLegacySignal,
    requestRefresh,
    start,
    stop,
    dispose,
  };
}

export const refreshViewStore: RefreshViewStore = createRefreshViewStore({
  read: getRefreshView,
  request: requestRefresh,
  listen: listenRefreshViewUpdated,
});

/** Subscribes the shared store on mount and releases it on unmount. */
function useStoreSubscription(store: RefreshViewStore): void {
  useEffect(() => {
    void store.start();
    return () => {
      store.stop();
    };
  }, [store]);
}

function selectView(store: RefreshViewStore): RefreshView | null {
  return store.getState().view;
}

function selectState(store: RefreshViewStore): RefreshViewStoreState {
  return store.getState();
}

/**
 * The latest `RefreshView` (or `null` before the first read). Subscribes the
 * shared store on mount and releases it on unmount; re-renders only when the
 * view object changes.
 */
export function useRefreshView(store: RefreshViewStore = refreshViewStore): RefreshView | null {
  const view = useSyncExternalStore(
    store.subscribe,
    () => selectView(store),
    () => selectView(store),
  );
  useStoreSubscription(store);
  return view;
}

/** The whole store state, including the subscription `status`. */
export function useRefreshViewState(
  store: RefreshViewStore = refreshViewStore,
): RefreshViewStoreState {
  const state = useSyncExternalStore(
    store.subscribe,
    () => selectState(store),
    () => selectState(store),
  );
  useStoreSubscription(store);
  return state;
}
