import { describe, expect, test } from "vitest";
import type { RefreshView } from "../types";
import pending from "../../fixtures/expected/refresh-view/01-pending.json";
import cFirst from "../../fixtures/expected/refresh-view/02-c-first.json";
import failedStale from "../../fixtures/expected/refresh-view/03-failed-stale.json";
import staleRevision from "../../fixtures/expected/refresh-view/04-stale-revision.json";
import generationChange from "../../fixtures/expected/refresh-view/05-generation-change.json";
import {
  instanceById,
  instancePhase,
  isAppSnapshot,
  isRefreshActive,
  isRefreshViewNewer,
  parseRefreshView,
  reduceRefreshViewEvent,
  reduceRefreshViewRead,
  sameRefreshIdentity
} from "./refreshView";

// Revisions follow fixtures/expected/refresh-view/README.md.
const fixtures: ReadonlyArray<readonly [string, unknown, number]> = [
  ["01-pending", pending, 1],
  ["02-c-first", cFirst, 3],
  ["03-failed-stale", failedStale, 5],
  ["04-stale-revision", staleRevision, 2],
  ["05-generation-change", generationChange, 7]
];

function load(input: unknown): RefreshView {
  const view = parseRefreshView(input);
  if (view === null) {
    throw new Error("fixture did not parse as a RefreshView");
  }

  return view;
}

describe("parseRefreshView", () => {
  test.each(fixtures)("%s parses with the README revision", (_, input, revision) => {
    const view = parseRefreshView(input);

    expect(view).not.toBeNull();
    expect(view?.revision).toBe(revision);
    expect(view?.schemaVersion).toBe(1);
    expect(view?.sessionId).toBe("fixture-session-0001");
    expect(view?.contextId).toBe("fixturectx00000001");
  });

  test("accepts_the_optional_redacted_last_error_on_an_instance", () => {
    const withError = {
      ...pending,
      instances: pending.instances.map((instance, index) =>
        index === 1 ? { ...instance, outcome: "internal-error", rowIds: [], lastError: "worker panicked" } : instance
      )
    };
    const view = parseRefreshView(withError);
    expect(view?.instances[1]?.lastError).toBe("worker panicked");
    expect(parseRefreshView({ ...pending, instances: [{ ...pending.instances[0], lastError: 42 }] })).toBeNull();
  });

  test("returns_the_same_object_without_coercion", () => {
    const view = parseRefreshView(generationChange);

    expect(view).toBe(generationChange);
    expect(view?.configPresentationRevision).toBe(2);
    expect(view?.snapshot?.providers.map((provider) => provider.id)).toEqual([
      "fixture-b",
      "fixture-c",
      "fixture-d"
    ]);
    expect(view?.rounds[1]).toMatchObject({ refreshId: 105, scope: "provider", targetId: "fixture-a" });
  });

  test("accepts_a_null_snapshot", () => {
    const view = parseRefreshView({ ...load(pending), snapshot: null });

    expect(view?.snapshot).toBeNull();
  });

  const invalid: ReadonlyArray<readonly [string, unknown]> = [
    ["null input", null],
    ["array input", []],
    ["string input", "refresh-view"],
    ["schemaVersion 2", { ...load(pending), schemaVersion: 2 }],
    ["missing schemaVersion", (() => {
      const { schemaVersion: _ignored, ...rest } = load(pending);
      return rest;
    })()],
    ["missing sessionId", (() => {
      const { sessionId: _ignored, ...rest } = load(pending);
      return rest;
    })()],
    ["empty sessionId", { ...load(pending), sessionId: "" }],
    ["missing contextId", (() => {
      const { contextId: _ignored, ...rest } = load(pending);
      return rest;
    })()],
    ["negative revision", { ...load(pending), revision: -1 }],
    ["fractional revision", { ...load(pending), revision: 1.5 }],
    ["string revision", { ...load(pending), revision: "1" }],
    ["unsafe revision", { ...load(pending), revision: Number.MAX_SAFE_INTEGER + 1 }],
    ["negative configPresentationRevision", { ...load(pending), configPresentationRevision: -1 }],
    [
      "snapshot with non-array providers",
      { ...load(pending), snapshot: { schemaVersion: 1, refreshedAt: "2026-11-30T10:00:00.000Z", providers: {} } }
    ],
    [
      "snapshot provider without string id",
      {
        ...load(pending),
        snapshot: {
          schemaVersion: 1,
          refreshedAt: "2026-11-30T10:00:00.000Z",
          providers: [{ name: "A", status: "ok", windows: [] }]
        }
      }
    ],
    [
      "snapshot window without string id",
      {
        ...load(pending),
        snapshot: {
          schemaVersion: 1,
          refreshedAt: "2026-11-30T10:00:00.000Z",
          providers: [{ id: "fixture-a", name: "A", status: "ok", windows: [{ label: "Weekly" }] }]
        }
      }
    ],
    [
      "instance with unknown phase",
      {
        ...load(pending),
        instances: [{ ...load(pending).instances[0], phase: "paused" }]
      }
    ],
    [
      "instance with non-boolean stale",
      { ...load(pending), instances: [{ ...load(pending).instances[0], stale: "false" }] }
    ],
    [
      "instance with unknown outcome",
      { ...load(pending), instances: [{ ...load(pending).instances[0], outcome: "done" }] }
    ],
    [
      "instance with non-array rowIds",
      { ...load(pending), instances: [{ ...load(pending).instances[0], rowIds: "fixture-a" }] }
    ],
    [
      "instance with negative flightId",
      { ...load(pending), instances: [{ ...load(pending).instances[0], flightId: -1 }] }
    ],
    ["missing instances", (() => {
      const { instances: _ignored, ...rest } = load(pending);
      return rest;
    })()],
    ["round with non-integer total", { ...load(pending), rounds: [{ ...load(pending).rounds[0], total: 4.5 }] }],
    ["round with unknown scope", { ...load(pending), rounds: [{ ...load(pending).rounds[0], scope: "window" }] }],
    ["round with negative terminal", { ...load(pending), rounds: [{ ...load(pending).rounds[0], terminal: -1 }] }],
    ["round without startedAt", { ...load(pending), rounds: [{ refreshId: 100, scope: "all", total: 1, terminal: 1 }] }],
    ["missing rounds", (() => {
      const { rounds: _ignored, ...rest } = load(pending);
      return rest;
    })()]
  ];

  test.each(invalid)("returns null for %s", (_, input) => {
    expect(parseRefreshView(input)).toBeNull();
  });
});

describe("isAppSnapshot", () => {
  test("accepts_fixture_snapshots_and_rejects_garbage", () => {
    expect(isAppSnapshot(load(pending).snapshot)).toBe(true);
    expect(isAppSnapshot(null)).toBe(false);
    expect(isAppSnapshot({ schemaVersion: 1, refreshedAt: "now", providers: [] })).toBe(true);
    expect(isAppSnapshot({ schemaVersion: 1, refreshedAt: "now", providers: [{ id: 1 }] })).toBe(false);
  });
});

describe("sameRefreshIdentity", () => {
  test("compares_session_and_context", () => {
    const view = load(pending);

    expect(sameRefreshIdentity(view, load(cFirst))).toBe(true);
    expect(sameRefreshIdentity(view, { ...view, sessionId: "other-session" })).toBe(false);
    expect(sameRefreshIdentity(view, { ...view, contextId: "othercontext00001" })).toBe(false);
  });
});

describe("isRefreshViewNewer", () => {
  test("accepts_any_parsed_view_when_current_is_null", () => {
    expect(isRefreshViewNewer(load(pending), null)).toBe(true);
  });

  test("accepts_revisions_in_monotonic_order", () => {
    let current: RefreshView | null = null;

    for (const input of [pending, staleRevision, cFirst, failedStale, generationChange]) {
      const incoming = load(input);
      expect(isRefreshViewNewer(incoming, current)).toBe(true);
      current = incoming;
    }

    expect(current?.revision).toBe(7);
  });

  test("rejects_stale_revision_after_a_newer_one", () => {
    expect(isRefreshViewNewer(load(staleRevision), load(cFirst))).toBe(false);
    expect(isRefreshViewNewer(load(pending), load(generationChange))).toBe(false);
  });

  test("rejects_same_revision_idempotently", () => {
    const current = load(cFirst);

    expect(isRefreshViewNewer(current, current)).toBe(false);
    expect(isRefreshViewNewer({ ...current }, current)).toBe(false);
  });

  test("rejects_foreign_session_even_with_a_higher_revision", () => {
    const current = load(pending);
    const incoming = { ...load(generationChange), sessionId: "fixture-session-0002" };

    expect(isRefreshViewNewer(incoming, current)).toBe(false);
  });

  test("rejects_foreign_context_even_with_a_higher_revision", () => {
    const current = load(pending);
    const incoming = { ...load(generationChange), contextId: "fixturectx00000002" };

    expect(isRefreshViewNewer(incoming, current)).toBe(false);
  });
});

describe("reduceRefreshViewEvent", () => {
  test("folds_out_of_order_events_1_3_2_so_3_wins", () => {
    const revision1 = load(pending);
    const revision3 = load(cFirst);
    let view: RefreshView | null = null;

    for (const incoming of [revision1, revision3, load(staleRevision)]) {
      const result = reduceRefreshViewEvent(view, incoming);
      if (result.changed) {
        view = result.view;
      }
    }

    expect(view).toBe(revision3);
    // The full envelope carries every row: nothing from the skipped revision 2 is lost.
    expect(view?.snapshot?.providers.map((provider) => provider.windows[0].usedPercent)).toEqual([
      80, 70, 55, 45
    ]);
  });

  test("is_idempotent_for_a_duplicate_revision_and_keeps_the_same_object", () => {
    const current = load(cFirst);
    const duplicate = { ...current };

    const result = reduceRefreshViewEvent(current, duplicate);

    expect(result).toEqual({ view: current, outcome: "unchanged", changed: false });
    expect(result.view).toBe(current);
  });

  test("reports_stale_and_foreign_without_switching", () => {
    const current = load(cFirst);

    expect(reduceRefreshViewEvent(current, load(staleRevision))).toEqual({
      view: current,
      outcome: "stale",
      changed: false
    });
    expect(
      reduceRefreshViewEvent(current, { ...load(generationChange), sessionId: "fixture-session-0002" })
    ).toEqual({ view: current, outcome: "foreign", changed: false });
    expect(
      reduceRefreshViewEvent(current, { ...load(generationChange), contextId: "fixturectx00000002" })
    ).toEqual({ view: current, outcome: "foreign", changed: false });
  });
});

describe("reduceRefreshViewRead", () => {
  test.each(["initial", "revalidate"] as const)(
    "ignores_an_older_same_identity_read_with_source_%s",
    (source) => {
      const current = load(cFirst);

      const result = reduceRefreshViewRead(current, load(staleRevision), source);

      expect(result).toEqual({ view: current, outcome: "stale", changed: false });
      expect(result.view).toBe(current);
    }
  );

  test("keeps_the_current_object_when_a_read_repeats_the_current_revision", () => {
    const current = load(cFirst);

    const result = reduceRefreshViewRead(current, { ...current }, "revalidate");

    expect(result).toEqual({ view: current, outcome: "unchanged", changed: false });
    expect(result.view).toBe(current);
  });

  test("applies_a_newer_same_identity_read", () => {
    const read = load(generationChange);

    expect(reduceRefreshViewRead(load(cFirst), read, "revalidate")).toEqual({
      view: read,
      outcome: "applied",
      changed: true
    });
    expect(reduceRefreshViewRead(null, read, "initial")).toEqual({
      view: read,
      outcome: "applied",
      changed: true
    });
  });

  test("switches_session_or_context_only_from_an_authoritative_read", () => {
    const current = load(pending);
    const otherSession = { ...load(generationChange), sessionId: "fixture-session-0002" };
    const otherContext = { ...load(generationChange), contextId: "fixturectx00000002" };

    for (const source of ["initial", "revalidate"] as const) {
      expect(reduceRefreshViewRead(current, otherSession, source)).toEqual({
        view: otherSession,
        outcome: "switched",
        changed: true
      });
      expect(reduceRefreshViewRead(current, otherContext, source).outcome).toBe("switched");
    }

    // A legacy value (legacy command return or `snapshot-refreshed`) is never authoritative.
    expect(reduceRefreshViewRead(current, otherSession, "legacy")).toEqual({
      view: current,
      outcome: "foreign",
      changed: false
    });
    expect(reduceRefreshViewRead(current, otherContext, "legacy").outcome).toBe("foreign");
    expect(reduceRefreshViewRead(current, load(cFirst), "legacy")).toEqual({
      view: load(cFirst),
      outcome: "applied",
      changed: true
    });
  });
});

describe("isRefreshActive", () => {
  test.each([
    ["01-pending", pending, true],
    ["02-c-first", cFirst, true],
    ["03-failed-stale", failedStale, false],
    // Round 100 is still in flight at revision 2 (terminal 1 < total 4); the
    // README's "rejected" note for this fixture concerns revision ordering only.
    ["04-stale-revision", staleRevision, true],
    ["05-generation-change", generationChange, true]
  ] as ReadonlyArray<readonly [string, unknown, boolean]>)("%s active=%s", (_, input, active) => {
    expect(isRefreshActive(load(input))).toBe(active);
  });
});

describe("instance helpers", () => {
  test("finds_instances_by_id", () => {
    const view = load(generationChange);
    const instanceA = instanceById(view, "fixture-a");

    expect(instanceA).toMatchObject({ generation: 2, phase: "queued", outcome: "superseded", rowIds: [] });
    expect(instanceA?.flightId).toBeUndefined();
    expect(instanceById(load(failedStale), "fixture-b")).toMatchObject({
      phase: "idle",
      outcome: "failed",
      stale: true
    });
    expect(instanceById(view, "fixture-missing")).toBeUndefined();
  });

  test("returns_idle_for_unknown_instance_ids", () => {
    const view = load(pending);

    expect(instancePhase(view, "fixture-a")).toBe("running");
    expect(instancePhase(view, "fixture-missing")).toBe("idle");
  });
});
