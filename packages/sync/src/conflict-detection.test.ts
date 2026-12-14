import { afterEach, describe, expect, spyOn, test } from "bun:test";

import {
  LocalStore,
  MutationQueue,
  MutationRejectedError,
  SyncEngine,
  type ClientChange,
  type MutationQueuePersistence,
  type PendingMutation,
  type SyncConflict,
} from "./index";

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

const sessionPayload = (userId: string | null) => ({
  user_id: userId,
  tenant_id: null,
  is_admin: false,
  roles: [],
});

async function flushMicrotasks(): Promise<void> {
  await new Promise((r) => setTimeout(r, 10));
}

describe("optimistic-concurrency conflict detection (base_seq)", () => {
  const realFetch = globalThis.fetch;
  let engine: SyncEngine | null = null;

  afterEach(() => {
    engine?.stop();
    engine = null;
    globalThis.fetch = realFetch;
  });

  test("default conflictDetection=false omits base_seq, while per-call opts.baseSeq sends it", async () => {
    const sentChanges: ClientChange[] = [];
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) {
        return jsonResponse(sessionPayload("u1"));
      }
      if (url.includes("/api/sync/pull")) {
        return jsonResponse({
          changes: [
            {
              seq: 5,
              entity: "Note",
              row_id: "n1",
              kind: "insert",
              data: { id: "n1", title: "v1" },
              timestamp: "2026-01-01T00:00:00Z",
            },
          ],
          cursor: { last_seq: 5 },
          has_more: false,
        });
      }
      if (url.includes("/api/sync/push")) {
        const payload = JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] };
        sentChanges.push(...payload.changes);
        return jsonResponse({
          applied: payload.changes.length,
          deduped: 0,
          errors: [],
          results: payload.changes.map((c, idx) => ({
            op_id: c.op_id,
            entity: c.entity,
            row_id: c.row_id,
            kind: c.kind,
            status: "applied",
            seq: 6 + idx,
          })),
          cursor: { last_seq: 6 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;

    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
    });
    await engine.start();
    await engine.pull();
    expect(engine.session.resolved()?.userId).toBe("u1");

    await engine.update("Note", "n1", { title: "lww-edit" });
    await engine.update("Note", "n1", { title: "guarded-edit" }, { baseSeq: 5 });

    expect(sentChanges).toHaveLength(2);
    expect(sentChanges[0]!.base_seq).toBeUndefined();
    expect(sentChanges[1]!.base_seq).toBe(5);
  });

  test("conflictDetection=true stamps base_seq, triggers catch-up pull before retry, converges to server_row, fires onConflict, and refreshes base_seq on retryWrite", async () => {
    const sentBatches: ClientChange[][] = [];
    let pullCount = 0;
    let pushCall = 0;
    let serverSeq = 10;
    let conflictTriggered = false;
    const conflicts: SyncConflict[] = [];
    const rowsInsideOnConflict: Array<Record<string, unknown> | null> = [];

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) {
        return jsonResponse(sessionPayload("u1"));
      }
      if (url.includes("/api/sync/pull")) {
        pullCount++;
        if (!conflictTriggered) {
          return jsonResponse({
            changes:
              pullCount === 1
                ? [
                    {
                      seq: 10,
                      entity: "Note",
                      row_id: "n1",
                      kind: "insert",
                      data: { id: "n1", title: "v1" },
                      timestamp: "2026-01-01T00:00:00Z",
                    },
                  ]
                : [],
            cursor: { last_seq: serverSeq },
            has_more: false,
            log_epoch: "ep_boot_1",
          });
        }
        return jsonResponse({
          changes: [
            {
              seq: 12,
              entity: "Note",
              row_id: "n1",
              kind: "update",
              data: { id: "n1", title: "v2-server" },
              timestamp: "2026-01-01T00:00:05Z",
            },
          ],
          cursor: { last_seq: 12 },
          has_more: false,
          log_epoch: "ep_boot_1",
        });
      }
      if (url.includes("/api/sync/push")) {
        pushCall++;
        const payload = JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] };
        sentBatches.push(payload.changes);
        const c = payload.changes[0]!;
        if (pushCall === 1) {
          serverSeq = 11;
          return jsonResponse({
            applied: 1,
            deduped: 0,
            errors: [],
            results: [
              {
                op_id: c.op_id,
                entity: c.entity,
                row_id: c.row_id,
                kind: c.kind,
                status: "applied",
                seq: 11,
              },
            ],
            cursor: { last_seq: 11 },
          });
        }
        if (pushCall === 2) {
          conflictTriggered = true;
          serverSeq = 12;
          return jsonResponse({
            applied: 0,
            deduped: 0,
            errors: ["update Note/n1: Row Note/n1 was modified at seq 12 (base_seq 11)"],
            results: [
              {
                op_id: c.op_id,
                entity: c.entity,
                row_id: c.row_id,
                kind: c.kind,
                status: "error",
                server_seq: 12,
                server_row: { id: "n1", title: "v2-server" },
                error: {
                  code: "CONFLICT",
                  message: "Row Note/n1 was modified at seq 12 (base_seq 11)",
                },
              },
            ],
            cursor: { last_seq: 12 },
          });
        }
        serverSeq = 13;
        return jsonResponse({
          applied: 1,
          deduped: 0,
          errors: [],
          results: [
            {
              op_id: c.op_id,
              entity: c.entity,
              row_id: c.row_id,
              kind: c.kind,
              status: "applied",
              seq: 13,
            },
          ],
          cursor: { last_seq: 13 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;

    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
      conflictDetection: true,
      onConflict: (c) => {
        conflicts.push(c);
        rowsInsideOnConflict.push(engine?.store.get("Note", "n1") ?? null);
      },
    });
    await engine.start();
    await engine.pull();
    expect(engine.session.resolved()?.userId).toBe("u1");

    // Insert omits base_seq even when conflictDetection is true.
    await engine.insert("Note", { title: "brand-new" });
    expect(sentBatches[0]![0]!.base_seq).toBeUndefined();
    await engine.pull();
    const pullsBeforeConflict = pullCount;

    // Update stamps base_seq=11 and base_epoch="ep_boot_1" and rejects with CONFLICT.
    let caught: unknown = null;
    try {
      await engine.update("Note", "n1", { title: "v2-local" });
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(MutationRejectedError);
    const rej = caught as MutationRejectedError;
    expect(rej.code).toBe("CONFLICT");
    expect(rej.serverSeq).toBe(12);
    expect(rej.serverRow).toEqual({ id: "n1", title: "v2-server" });
    expect(sentBatches[1]![0]!.base_seq).toBe(11);
    expect(sentBatches[1]![0]!.base_epoch).toBe("ep_boot_1");

    // Assert direct conflict snapshot convergence synchronously inside
    // onConflict — BEFORE the async catch-up pull runs!
    expect(rowsInsideOnConflict).toEqual([{ id: "n1", title: "v2-server" }]);

    // Assert conflict itself triggered the catch-up pull BEFORE calling retryWrite.
    await flushMicrotasks();
    expect(pullCount).toBeGreaterThan(pullsBeforeConflict);

    // Local store holds authoritative server_row.
    expect(engine.store.get("Note", "n1")).toEqual({ id: "n1", title: "v2-server" });

    // onConflict received the full conflict context.
    expect(conflicts).toHaveLength(1);
    expect(conflicts[0]).toMatchObject({
      opId: rej.opId,
      entity: "Note",
      rowId: "n1",
      kind: "update",
      localData: { title: "v2-local" },
      prevRow: { id: "n1", title: "v1" },
      baseSeq: 11,
      serverSeq: 12,
      serverRow: { id: "n1", title: "v2-server" },
    });

    // Outbox exposes conflict metadata to the owning user ("u1").
    const failed = engine.outbox().failed;
    expect(failed).toHaveLength(1);
    expect(failed[0]!.errorCode).toBe("CONFLICT");
    expect(failed[0]!.serverSeq).toBe(12);
    expect(failed[0]!.serverRow).toEqual({ id: "n1", title: "v2-server" });

    // Retrying with merged data automatically advances base_seq to 12.
    await engine.retryWrite(rej.opId, { title: "v3-merged" });
    expect(sentBatches[2]![0]!.base_seq).toBe(12);
    expect(sentBatches[2]![0]!.base_epoch).toBe("ep_boot_1");
    expect(sentBatches[2]![0]!.data).toEqual({ title: "v3-merged" });
    expect(engine.outbox().failed).toHaveLength(0);
  });

  test("conflictDetection=true stamps base_seq on delete() and restores server_row on CONFLICT", async () => {
    const sentChanges: ClientChange[] = [];
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) {
        return jsonResponse(sessionPayload("u1"));
      }
      if (url.includes("/api/sync/pull")) {
        return jsonResponse({
          changes: [
            {
              seq: 7,
              entity: "Note",
              row_id: "n1",
              kind: "insert",
              data: { id: "n1", title: "v1" },
              timestamp: "2026-01-01T00:00:00Z",
            },
          ],
          cursor: { last_seq: 7 },
          has_more: false,
        });
      }
      if (url.includes("/api/sync/push")) {
        const payload = JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] };
        sentChanges.push(...payload.changes);
        const c = payload.changes[0]!;
        return jsonResponse({
          applied: 0,
          deduped: 0,
          errors: ["delete Note/n1: conflict"],
          results: [
            {
              op_id: c.op_id,
              entity: c.entity,
              row_id: c.row_id,
              kind: c.kind,
              status: "error",
              server_seq: 9,
              server_row: { id: "n1", title: "edited-before-delete" },
              error: { code: "CONFLICT", message: "modified at seq 9" },
            },
          ],
          cursor: { last_seq: 9 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;

    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
      conflictDetection: true,
    });
    await engine.start();
    await engine.pull();

    await expect(engine.delete("Note", "n1")).rejects.toMatchObject({
      code: "CONFLICT",
      serverSeq: 9,
      serverRow: { id: "n1", title: "edited-before-delete" },
    });
    expect(sentChanges[0]!.base_seq).toBe(7);
    expect(engine.store.get("Note", "n1")).toEqual({
      id: "n1",
      title: "edited-before-delete",
    });
  });

  test("delayed conflict snapshot at seq 12 does not overwrite a live row already at seq 13", async () => {
    let resolvePush!: (r: Response) => void;
    let markPushStarted!: () => void;
    const pushStarted = new Promise<void>((resolve) => {
      markPushStarted = resolve;
    });
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) {
        return jsonResponse({
          changes: [
            {
              seq: 10,
              entity: "Note",
              row_id: "n1",
              kind: "insert",
              data: { id: "n1", title: "v1" },
              timestamp: "2026-01-01T00:00:00Z",
            },
          ],
          cursor: { last_seq: 10 },
          has_more: false,
        });
      }
      if (url.includes("/api/sync/push")) {
        const payload = JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] };
        const c = payload.changes[0]!;
        return new Promise<Response>((resolve) => {
          resolvePush = () =>
            resolve(
              jsonResponse({
                applied: 0,
                deduped: 0,
                errors: ["conflict"],
                results: [
                  {
                    op_id: c.op_id,
                    entity: c.entity,
                    row_id: c.row_id,
                    kind: c.kind,
                    status: "error",
                    server_seq: 12,
                    server_row: { id: "n1", title: "stale-seq-12" },
                    error: { code: "CONFLICT", message: "modified at seq 12" },
                  },
                ],
                cursor: { last_seq: 12 },
              }),
            );
          markPushStarted();
        });
      }
      return jsonResponse({});
    }) as typeof fetch;

    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
      conflictDetection: true,
    });
    await engine.start();
    await engine.pull();

    const pendingUpdate = engine.update("Note", "n1", { title: "local-edit" });
    await pushStarted;

    // While the push is in flight, a live WS event at seq 13 lands!
    engine.store.applyChange({
      seq: 13,
      entity: "Note",
      row_id: "n1",
      kind: "update",
      data: { id: "n1", title: "newer-seq-13" },
      timestamp: "2026-01-01T00:00:10Z",
    });

    resolvePush(new Response());
    await expect(pendingUpdate).rejects.toMatchObject({ code: "CONFLICT" });
    // Delayed seq-12 snapshot must NOT clobber seq-13 row.
    expect(engine.store.get("Note", "n1")).toEqual({ id: "n1", title: "newer-seq-13" });
  });

  test("a guest's failed write can be retried after the guest signs in", async () => {
    let currentUser = "guest_1";
    let pushes = 0;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload(currentUser));
      if (url.includes("/api/sync/pull")) {
        return jsonResponse({ changes: [], cursor: { last_seq: 0 }, has_more: false });
      }
      if (url.includes("/api/sync/push")) {
        pushes += 1;
        const c = (JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] }).changes[0]!;
        if (pushes === 1) {
          return jsonResponse({
            applied: 0,
            deduped: 0,
            errors: ["invalid"],
            results: [
              {
                op_id: c.op_id,
                entity: c.entity,
                row_id: c.row_id,
                kind: c.kind,
                status: "error",
                error: { code: "VALIDATION", message: "title is required" },
              },
            ],
            cursor: { last_seq: 0 },
          });
        }
        return jsonResponse({
          applied: 1,
          deduped: 0,
          errors: [],
          results: [{ op_id: c.op_id, entity: c.entity, row_id: c.row_id, kind: c.kind, status: "applied", seq: 1 }],
          cursor: { last_seq: 1 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;

    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
    });
    await engine.start();
    await engine.insert("Note", { title: "" }).catch(() => {});
    const [failed] = engine.outbox().failed;
    expect(failed).toBeDefined();

    currentUser = "rep1";
    await engine.notifySessionChanged();
    expect(engine.outbox().failed.map((f) => f.id)).toEqual([failed!.id]);
    await expect(engine.retryWrite(failed!.id, { title: "Fixed" })).resolves.toBeString();
  });

  test("a guest's write retried after sign-in belongs to the account", async () => {
    let currentUser = "guest_1";
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload(currentUser));
      if (url.includes("/api/sync/pull")) {
        return jsonResponse({ changes: [], cursor: { last_seq: 0 }, has_more: false });
      }
      if (url.includes("/api/sync/push")) {
        if (currentUser === "rep1" && init?.body && String(init.body).includes("Fixed")) {
          return Promise.reject(new TypeError("network down"));
        }
        const c = (JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] }).changes[0]!;
        return jsonResponse({
          applied: 0,
          deduped: 0,
          errors: ["invalid"],
          results: [
            {
              op_id: c.op_id, entity: c.entity, row_id: c.row_id, kind: c.kind, status: "error",
              error: { code: "VALIDATION", message: "title is required" },
            },
          ],
          cursor: { last_seq: 0 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;
    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
    });
    await engine.start();
    await engine.insert("Note", { title: "" }).catch(() => {});
    const [failed] = engine.outbox().failed;
    currentUser = "rep1";
    await engine.notifySessionChanged();
    const retried = await engine.retryWrite(failed!.id, { title: "Fixed" });
    const queue = (engine as unknown as { mutations: { get(id: string): { owner?: string | null } | undefined } })
      .mutations;
    expect(queue.get(retried)?.owner).toBe("rep1");
  });

  test("a delete the server confirms as replayed does not block a later insert of the id", async () => {
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) {
        return jsonResponse({ changes: [], cursor: { last_seq: 0 }, has_more: false });
      }
      if (url.includes("/api/sync/push")) {
        const c = (JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] }).changes[0]!;
        return jsonResponse({
          applied: 0,
          deduped: 1,
          errors: [],
          results: [{ op_id: c.op_id, entity: c.entity, row_id: c.row_id, kind: c.kind, status: "replayed", seq: 5 }],
          cursor: { last_seq: 5 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;
    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
    });
    await engine.start();
    engine.store.applyChange({
      seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a" }, timestamp: "",
    });
    await engine.delete("Note", "n1");
    expect(engine.outbox().pending).toHaveLength(0);
    engine.store.applyChange({
      seq: 6, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "again" }, timestamp: "",
    });
    expect(engine.store.get("Note", "n1")).toMatchObject({ title: "again" });
  });

  test("an acknowledged delete keeps a row the server wrote after the delete", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" }, timestamp: "" });
    store.applyPendingWrite({ id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" } });
    store.applyChange({ seq: 5, entity: "Note", row_id: "n1", kind: "delete", timestamp: "" });
    store.applyChange({ seq: 6, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "new" }, timestamp: "" });
    expect(store.get("Note", "n1")).toBeFalsy();
    store.ackWrite("Note", "n1", "op_d", 5);
    expect(store.get("Note", "n1")).toMatchObject({ title: "new" });
  });

  test("a rejected edit leaves a row the server re-created meanwhile", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "old" }, timestamp: "" });
    store.applyPendingWrite({ id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "mine" } } });
    store.applyChange({ seq: 5, entity: "Note", row_id: "n1", kind: "delete", timestamp: "" });
    store.applyChange({ seq: 6, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "re-created" }, timestamp: "" });
    store.dropWrite("Note", "n1", "op_u");
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "re-created" });
  });

  test("a rejected edit rolls back on a row a reconcile wrote at a later cursor", async () => {
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) return jsonResponse({ changes: [], cursor: { last_seq: 0 }, has_more: false });
      if (url.includes("/api/sync/push")) {
        const c = (JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] }).changes[0]!;
        return jsonResponse({
          applied: 0, deduped: 0,
          results: [{
            op_id: c.op_id, entity: "Note", row_id: "n1", kind: "update", status: "error",
            server_seq: 7, server_row: { id: "n1", title: "server" },
            error: { code: "CONFLICT", message: "Row Note/n1 was modified at seq 7 (base_seq 5)" },
          }],
          errors: ["update Note/n1: Row Note/n1 was modified at seq 7 (base_seq 5)"],
          cursor: { last_seq: 10 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;
    engine = new SyncEngine({
      baseUrl: "http://test.invalid", transport: "poll", pollInterval: 60_000,
      persist: false, multiTab: false, conflictDetection: true,
    });
    await engine.start();
    engine.store.applyChange({ seq: 5, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a" }, timestamp: "" });
    engine.store.applyReconcileInMemory("Note", [{ id: "n1", title: "a" }], [], 10);
    await engine.update("Note", "n1", { title: "mine" }, { baseSeq: 5 }).catch(() => {});
    expect(engine.store.get("Note", "n1")).toMatchObject({ title: "server" });
  });

  test("a conflict snapshot newer than the row's last server write replaces it", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyChange({ seq: 6, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "new" }, timestamp: "" });
    expect(store.applyConflictSnapshot("Note", "n1", { id: "n1", title: "server" }, 7)).toBe(true);
    expect(store.get("Note", "n1")).toMatchObject({ title: "server" });
  });

  test("an acknowledged delete keeps a row a reconcile brought back", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyPendingWrite({ id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" } });
    store.applyChange({ seq: 5, entity: "Note", row_id: "n1", kind: "delete", timestamp: "" });
    store.applyReconcileInMemory("Note", [{ id: "n1", title: "re-created" }], [], 6);
    store.ackWrite("Note", "n1", "op_d", 5);
    expect(store.get("Note", "n1")).toMatchObject({ title: "re-created" });
  });

  /** An engine whose push waits for `release()` and then rejects every
   *  write with `code`. Returns the pushed changes. */
  async function rejectingEngine(code: string, opts: { conflictDetection?: boolean } = {}) {
    let release!: () => void;
    const pushed: ClientChange[] = [];
    let hold = true;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) return jsonResponse({ changes: [], cursor: { last_seq: 0 }, has_more: false });
      if (url.includes("/api/sync/push")) {
        const c = (JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] }).changes[0]!;
        pushed.push(c);
        if (hold) await new Promise<void>((r) => (release = r));
        return jsonResponse({
          applied: 0, deduped: 0, errors: [`${c.kind} ${c.entity}/${c.row_id}: rejected`],
          results: [{
            op_id: c.op_id, entity: c.entity, row_id: c.row_id, kind: c.kind, status: "error",
            error: { code, message: "rejected" },
          }],
          cursor: { last_seq: 0 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;
    const e = new SyncEngine({
      baseUrl: "http://test.invalid", transport: "poll", pollInterval: 60_000,
      persist: false, multiTab: false, conflictDetection: opts.conflictDetection ?? false,
    });
    await e.start();
    return {
      e,
      pushed,
      noHold: () => { hold = false; },
      release: async () => {
        for (let i = 0; i < 100 && !release; i++) await flushMicrotasks();
        release();
      },
    };
  }

  test("a rejected edit leaves the fields the server changed while it was in flight", async () => {
    const r = await rejectingEngine("FORBIDDEN");
    engine = r.e;
    engine.store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a", done: false }, timestamp: "" });
    const updating = engine.update("Note", "n1", { title: "mine" }).catch(() => {});
    engine.store.applyChange({ seq: 2, entity: "Note", row_id: "n1", kind: "update", data: { done: true }, timestamp: "" });
    await r.release();
    await updating;
    expect(engine.store.get("Note", "n1")).toEqual({ id: "n1", title: "a", done: true });
  });

  test("a rejected delete brings back the row as the server changed it while the delete was in flight", async () => {
    const r = await rejectingEngine("FORBIDDEN");
    engine = r.e;
    engine.store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a" }, timestamp: "" });
    const deleting = engine.delete("Note", "n1").catch(() => {});
    engine.store.applyChange({ seq: 2, entity: "Note", row_id: "n1", kind: "update", data: { title: "b" }, timestamp: "" });
    expect(engine.store.get("Note", "n1")).toBeFalsy();
    await r.release();
    await deleting;
    expect(engine.store.get("Note", "n1")).toEqual({ id: "n1", title: "b" });
  });

  test("a rejected edit keeps the other edits on the row still pending", async () => {
    const r = await rejectingEngine("FORBIDDEN");
    engine = r.e;
    engine.store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a", body: "x" }, timestamp: "" });
    const first = engine.update("Note", "n1", { title: "mine" }).catch(() => {});
    for (let i = 0; i < 100 && r.pushed.length === 0; i++) await flushMicrotasks();
    const second = engine.update("Note", "n1", { body: "y" }).catch(() => {});
    expect(engine.store.get("Note", "n1")).toEqual({ id: "n1", title: "mine", body: "y" });
    r.noHold();
    await r.release();
    await first;
    expect(engine.store.get("Note", "n1")).toMatchObject({ title: "a" });
    await second;
  });

  test("a conflict snapshot at the seq of a server delete does not bring the row back", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" }, timestamp: "" });
    store.applyChange({ seq: 5, entity: "Note", row_id: "n1", kind: "delete", timestamp: "" });
    expect(store.applyConflictSnapshot("Note", "n1", { id: "n1", title: "stale" }, 5)).toBe(false);
    expect(store.get("Note", "n1")).toBeFalsy();
  });

  test("subscribers see a conflict snapshot's seq when they are notified", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" }, timestamp: "" });
    let seen: number | undefined;
    store.subscribe(() => { seen = store.serverSeq("Note", "n1"); }, "Note");
    store.applyConflictSnapshot("Note", "n1", { id: "n1", title: "server" }, 7);
    expect(seen).toBe(7);
  });

  test("a retry after a rejection uses the seq of the last reconcile as its base", async () => {
    const r = await rejectingEngine("VALIDATION", { conflictDetection: true });
    engine = r.e;
    r.noHold();
    engine.store.applyChange({ seq: 5, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a" }, timestamp: "" });
    engine.store.applyReconcileInMemory("Note", [{ id: "n1", title: "a" }], [], 10);
    await engine.update("Note", "n1", { title: "" }).catch(() => {});
    const failed = engine.outbox().failed[0]!;
    await engine.retryWrite(failed.id, { title: "fixed" }).catch(() => {});
    expect(r.pushed.at(-1)!.base_seq).toBe(10);
  });

  test("an accepted edit stays shown until its change event arrives, even when a later edit on the row is rejected", async () => {
    let pushes = 0;
    let releaseFirst!: () => void;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) return jsonResponse({ changes: [], cursor: { last_seq: 0 }, has_more: false });
      if (url.includes("/api/sync/push")) {
        pushes += 1;
        const c = (JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] }).changes[0]!;
        if (pushes === 1) {
          await new Promise<void>((r) => (releaseFirst = r));
          return jsonResponse({
            applied: 1, deduped: 0, errors: [],
            results: [{ op_id: c.op_id, entity: "Note", row_id: "n1", kind: "update", status: "applied", seq: 2 }],
            cursor: { last_seq: 0 },
          });
        }
        return jsonResponse({
          applied: 0, deduped: 0, errors: ["update Note/n1: no"],
          results: [{ op_id: c.op_id, entity: "Note", row_id: "n1", kind: "update", status: "error", error: { code: "FORBIDDEN", message: "no" } }],
          cursor: { last_seq: 0 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;
    engine = new SyncEngine({
      baseUrl: "http://test.invalid", transport: "poll", pollInterval: 60_000, persist: false, multiTab: false,
    });
    await engine.start();
    engine.store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a", body: "x" }, timestamp: "" });
    const first = engine.update("Note", "n1", { title: "accepted" });
    for (let i = 0; i < 100 && !releaseFirst; i++) await flushMicrotasks();
    const second = engine.update("Note", "n1", { body: "rejected" }).catch(() => {});
    releaseFirst();
    await first;
    await second;
    for (let i = 0; i < 50 && engine.outbox().pending.length > 0; i++) await flushMicrotasks();
    expect(engine.store.get("Note", "n1")).toEqual({ id: "n1", title: "accepted", body: "x" });
    engine.store.applyChange({ seq: 2, entity: "Note", row_id: "n1", kind: "update", data: { title: "accepted" }, timestamp: "" });
    expect(engine.store.get("Note", "n1")).toEqual({ id: "n1", title: "accepted", body: "x" });
  });

  test("a server change hidden by a pending delete still sets the row's seq", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a" }, timestamp: "" });
    store.applyPendingWrite({ id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" } });
    store.applyChange({ seq: 3, entity: "Note", row_id: "n1", kind: "update", data: { title: "c" }, timestamp: "" });
    expect(store.applyConflictSnapshot("Note", "n1", { id: "n1", title: "b" }, 2)).toBe(false);
    store.dropWrite("Note", "n1", "op_d");
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "c" });
  });

  test("rows written to disk hold no local edits", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a", done: false }, timestamp: "" });
    store.applyPendingWrite({ id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "mine" } } });
    const [saved] = store.applyInMemory([
      { seq: 2, entity: "Note", row_id: "n1", kind: "update", data: { done: true }, timestamp: "" },
    ]);
    expect(saved!.data).toEqual({ id: "n1", title: "a", done: true });
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "mine", done: true });
  });

  test("a conflict in a batch is not undone by an earlier op of the batch on the same row", async () => {
    let calls = 0;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) return jsonResponse({ changes: [], cursor: { last_seq: 0 }, has_more: false });
      if (url.includes("/api/sync/push")) {
        calls += 1;
        const cs = (JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] }).changes;
        if (cs.length < 2) return jsonResponse({ error: "offline" }, 503);
        return jsonResponse({
          applied: 0, deduped: 1, errors: ["update Note/n1: conflict"],
          results: [
            { op_id: cs[0]!.op_id, entity: "Note", row_id: "n1", kind: "update", status: "replayed", seq: 2 },
            {
              op_id: cs[1]!.op_id, entity: "Note", row_id: "n1", kind: "update", status: "error",
              server_seq: 3, server_row: { id: "n1", title: "external" },
              error: { code: "CONFLICT", message: "Row Note/n1 was modified at seq 3 (base_seq 2)" },
            },
          ],
          cursor: { last_seq: 0 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;
    engine = new SyncEngine({
      baseUrl: "http://test.invalid", transport: "poll", pollInterval: 60_000, persist: false, multiTab: false,
    });
    await engine.start();
    engine.store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a" }, timestamp: "" });
    await engine.update("Note", "n1", { title: "first" });
    await engine.update("Note", "n1", { title: "second" });
    await engine.push();
    for (let i = 0; i < 50 && engine.outbox().pending.length > 0; i++) await flushMicrotasks();
    expect(calls).toBeGreaterThan(0);
    expect(engine.store.get("Note", "n1")).toEqual({ id: "n1", title: "external" });
  });

  test("an optimistic row from a server call goes when the server's row arrives", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.optimisticInsertWithId("Note", "n1", { title: "ghost" });
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "server" }, timestamp: "" });
    store.applyChange({ seq: 2, entity: "Note", row_id: "n1", kind: "update", data: { title: "edited" }, timestamp: "" });
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "edited" });
  });

  test("a conflict snapshot releases accepted writes it already holds", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a", body: "x" }, timestamp: "" });
    store.applyPendingWrite({ id: "op_a", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "accepted" } }, queuedAt: 1 });
    store.ackWrite("Note", "n1", "op_a", 2);
    store.applyPendingWrite({ id: "op_b", change: { entity: "Note", row_id: "n1", kind: "update", data: { body: "rejected" } }, queuedAt: 2 });
    expect(store.applyConflictSnapshot("Note", "n1", { id: "n1", title: "server", body: "x" }, 3)).toBe(true);
    store.dropWrite("Note", "n1", "op_b");
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "server", body: "x" });
  });

  test("an accepted write at or below the cursor is not kept over the row", async () => {
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) return jsonResponse({ changes: [], cursor: { last_seq: 10 }, has_more: false });
      if (url.includes("/api/sync/push")) {
        const c = (JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] }).changes[0]!;
        return jsonResponse({
          applied: 0, deduped: 1, errors: [],
          results: [{ op_id: c.op_id, entity: "Note", row_id: "n1", kind: "update", status: "replayed", seq: 5 }],
          cursor: { last_seq: 10 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;
    engine = new SyncEngine({
      baseUrl: "http://test.invalid", transport: "poll", pollInterval: 60_000, persist: false, multiTab: false,
    });
    await engine.start();
    // A row read from disk carries no seq; the cursor is past the write.
    engine.store.applyChange({ seq: 0, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "newer" }, timestamp: "" });
    await engine.update("Note", "n1", { title: "old edit" });
    expect(engine.store.get("Note", "n1")).toEqual({ id: "n1", title: "newer" });
  });

  test("a revocation under a pending delete reports the server row it removed", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" }, timestamp: "" });
    store.applyPendingWrite({ id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" } });
    expect(store.revokeRow("Note", "n1", 2)).toBe(true);
    store.dropWrite("Note", "n1", "op_d");
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("a reconcile ends an optimistic row from a server call", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.optimisticInsertWithId("Note", "n1", { title: "draft", extra: 1 });
    store.applyReconcileInMemory("Note", [{ id: "n1", title: "server" }], [], 5);
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "server" });
  });

  test("queued writes after an optimistic row apply over it", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.optimisticInsertWithId("Note", "n1", { title: "draft" });
    store.applyPendingWrite({ id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "edited" } }, queuedAt: 1 });
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "edited" });
    store.applyPendingWrite({ id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" }, queuedAt: 2 });
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("writes outside the queue apply over a queued write applied before them", () => {
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "queued" } } });
    store.optimisticUpdate("Note", "n1", { title: "later" });
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "later" });
    store.optimisticDelete("Note", "n1");
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("writes outside the queue apply over queued writes restored after them", () => {
    const store = new LocalStore();
    store.optimisticDelete("Note", "n1");
    store.applyPendingWrite(
      { id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "stored" } }, queuedAt: 1 },
      true,
    );
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("a batch marks only the writes from the stored queue as restored", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "base" } }, queuedAt: 1 });
    store.optimisticUpdate("Note", "n1", { title: "optimistic" });
    const stored = { id: "op_s", change: { entity: "Note", row_id: "n1", kind: "update" as const, data: { title: "stored" } }, queuedAt: 2 };
    const forwarded = { id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update" as const, data: { title: "forwarded" } }, queuedAt: 3 };
    store.applyPendingWrites([stored, forwarded], (m) => m.id === "op_s");
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "forwarded" });
  });

  test("untimed queued writes order by when the store first applied them", () => {
    const store = new LocalStore();
    const insert = { id: "z_insert", change: { entity: "Note", row_id: "n1", kind: "insert" as const, data: { id: "n1" } } };
    const del = { id: "a_delete", change: { entity: "Note", row_id: "n1", kind: "delete" as const } };
    store.applyPendingWrites([insert, del], true);
    expect(store.get("Note", "n1")).toBeNull();
    // Applied again, in any batch and next to a timed write, they keep
    // their times.
    const timed = { id: "op_t", change: { entity: "Note", row_id: "o", kind: "insert" as const, data: { id: "o" } }, queuedAt: 1 };
    store.applyPendingWrites([timed, del, insert], true);
    store.applyPendingWrite(insert, true);
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("clearing the replica resets the store's queue clock", () => {
    const store = new LocalStore();
    const batch = [
      { id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert" as const, data: { id: "n1" } } },
      { id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" as const }, queuedAt: 10 },
    ];
    store.applyPendingWrites(batch, true);
    expect(store.get("Note", "n1")).toBeNull();
    store.clearAll();
    store.applyPendingWrites(batch, true);
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("untimed writes keep first-apply order after the largest finite time", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_max", change: { entity: "Note", row_id: "o", kind: "insert", data: { id: "o" } }, queuedAt: Number.MAX_VALUE }, true);
    store.applyPendingWrite({ id: "z_insert", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" } } }, true);
    store.applyPendingWrite({ id: "a_delete", change: { entity: "Note", row_id: "n1", kind: "delete" } }, true);
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("a timed write applied again without a time keeps its place", () => {
    const store = new LocalStore();
    const insert = { id: "a_insert", change: { entity: "Note", row_id: "n1", kind: "insert" as const, data: { id: "n1" } }, queuedAt: 7 };
    store.applyPendingWrite(insert, true);
    store.applyPendingWrite({ id: "b_delete", change: { entity: "Note", row_id: "n1", kind: "delete" }, queuedAt: 7 }, true);
    store.applyPendingWrite({ id: "a_insert", change: insert.change }, true);
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("untimed writes follow every earlier queued write at any finite time", () => {
    for (const top of [2 ** 52, 2 ** 52 + 1, Number.MAX_VALUE]) {
      const store = new LocalStore();
      store.applyPendingWrite({ id: "op_top", change: { entity: "Note", row_id: "o", kind: "insert", data: { id: "o" } }, queuedAt: top }, true);
      store.applyPendingWrite({ id: "z_insert", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" } } }, true);
      store.applyPendingWrite({ id: "a_delete", change: { entity: "Note", row_id: "n1", kind: "delete" } }, true);
      expect(store.get("Note", "n1")).toBeNull();
      const row = new LocalStore();
      row.applyPendingWrite({ id: "z_insert", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" } }, queuedAt: top }, true);
      row.applyPendingWrite({ id: "a_delete", change: { entity: "Note", row_id: "n1", kind: "delete" } }, true);
      expect(row.get("Note", "n1")).toBeNull();
    }
  });

  test("the store orders any finite queue time", () => {
    const store = new LocalStore();
    store.applyPendingWrites(
      [
        { id: "z_insert", change: { entity: "Note", row_id: "n1", kind: "insert" as const, data: { id: "n1" } }, queuedAt: -(2 ** 52) - 1 },
        { id: "a_delete", change: { entity: "Note", row_id: "n1", kind: "delete" as const }, queuedAt: -(2 ** 52) },
      ],
      true,
    );
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("a batch works out restored flags before it changes the store", () => {
    const store = new LocalStore();
    const seen: Array<unknown> = [];
    const first = { id: "op_1", change: { entity: "Note", row_id: "n1", kind: "insert" as const, data: { id: "n1" } }, queuedAt: 1 };
    const second = { id: "op_2", change: { entity: "Note", row_id: "n2", kind: "insert" as const, data: { id: "n2" } }, queuedAt: 2 };
    store.applyPendingWrites([first, second], () => {
      seen.push(store.get("Note", "n1"));
      return true;
    });
    expect(seen).toEqual([null, null]);
    expect(() =>
      store.applyPendingWrites([{ ...first, id: "op_3", change: { ...first.change, row_id: "n3", data: { id: "n3" } } }, second], (m) => {
        if (m.id === "op_2") throw new Error("boom");
        return true;
      }),
    ).toThrow("boom");
    expect(store.get("Note", "n3")).toBeNull();
  });

  test("a read of the stored queue applies its writes in queue order", async () => {
    const stored = new Map<string, PendingMutation>();
    const persistence: MutationQueuePersistence = {
      loadAll: async () => [...stored.values()],
      saveAll: async (all) => {
        stored.clear();
        for (const m of all) stored.set(m.id, m);
      },
    };
    const store = new LocalStore();
    const queue = new MutationQueue(persistence);
    const show = (m: PendingMutation, restored = false) => store.applyPendingWrite(m, restored);
    // A delete made before the read, shown at once.
    const del = queue.add({ entity: "Note", row_id: "n1", kind: "delete" });
    show(queue.get(del)!);
    // The stored queue holds an insert before it, at the same time.
    const insert: PendingMutation = {
      ...queue.get(del)!,
      id: "mut_0_insert",
      change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "stored" } },
      queuedAt: 7,
    };
    // Read back by key, as IndexedDB returns them.
    stored.delete(del);
    stored.set(insert.id, insert);
    stored.set(del, { ...queue.get(del)!, queuedAt: 7 });
    await queue.hydrate();
    expect(queue.pending().map((m) => m.id)).toEqual([insert.id, del]);
    for (const m of queue.pending()) show(m, true);
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("a queued delete after the clock moves back hides an optimistic row", async () => {
    globalThis.fetch = (async (_input: RequestInfo | URL) => jsonResponse({ error: "offline" }, 503)) as typeof fetch;
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    const now = Date.now();
    const clock = spyOn(Date, "now").mockReturnValue(now);
    try {
      store.optimisticInsertWithId("Note", "a", { title: "a" });
      clock.mockReturnValue(now - 60_000);
      store.optimisticInsertWithId("Note", "b", { title: "b" });
      void engine.delete("Note", "b").catch(() => {});
      await flushMicrotasks();
      expect(store.get("Note", "b")).toBeNull();
    } finally {
      clock.mockRestore();
    }
  });

  test("readers see the stored queue applied all at once", async () => {
    const stored = new Map<string, PendingMutation>();
    const persistence: MutationQueuePersistence = {
      loadAll: async () => [...stored.values()],
      saveAll: async (all) => {
        stored.clear();
        for (const m of all) stored.set(m.id, m);
      },
    };
    engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const store = engine.store;
    const queue = new MutationQueue(persistence);
    const del = queue.add({ entity: "Note", row_id: "n1", kind: "delete" });
    store.applyPendingWrite(queue.get(del)!);
    stored.set("mut_0_insert", {
      ...queue.get(del)!,
      id: "mut_0_insert",
      change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "stored" } },
      queuedAt: 7,
    });
    await queue.hydrate();
    const seen: unknown[] = [];
    store.subscribe(() => seen.push(store.get("Note", "n1")));
    store.applyPendingWrites(queue.pending(), true);
    expect(seen.every((row) => row === null)).toBe(true);
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("a store and a queue used without the engine apply a write timed before others in queue order", () => {
    const store = new LocalStore();
    const queue = new MutationQueue();
    const del = queue.add({ entity: "Note", row_id: "n1", kind: "delete" }, undefined, undefined, undefined, undefined, undefined, 9);
    store.applyPendingWrite(queue.get(del)!);
    const insert = queue.add(
      { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "older" }, op_id: "mut_older" },
      undefined, undefined, undefined, undefined, undefined, 7,
    );
    store.applyPendingWrite(queue.get(insert)!);
    expect(queue.pending().map((m) => m.id)).toEqual([insert, del]);
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("an accepted write keeps its place over an earlier pending write", () => {
    const store = new LocalStore();
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "a" }, timestamp: "" });
    store.applyPendingWrite({ id: "op_1", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "first" } }, queuedAt: 1 });
    store.applyPendingWrite({ id: "op_2", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "second" } }, queuedAt: 2 });
    store.ackWrite("Note", "n1", "op_2", 5);
    // A write on another entity, timed before both.
    store.applyPendingWrites([{ id: "op_0", change: { entity: "Task", row_id: "t1", kind: "insert", data: { id: "t1" } }, queuedAt: 0.5 }]);
    store.applyPendingWrite({ id: "op_1", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "first" } }, queuedAt: 1 });
    expect(store.get("Note", "n1")?.title).toBe("second");
  });

  test("a restored write does not move an optimistic row past a later queued delete", () => {
    const store = new LocalStore();
    store.optimisticInsertWithId("Note", "n1", { title: "draft" });
    store.applyPendingWrite({ id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" }, queuedAt: 5 });
    store.applyPendingWrite(
      { id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "other tab" } }, queuedAt: 9 },
      true,
    );
    expect(store.get("Note", "n1")).toBeNull();
    // The delete fails: the optimistic row goes after the restored update.
    store.dropWrite("Note", "n1", "op_d");
    const shown = store.get("Note", "n1");
    store.applyPendingWrite(
      { id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "other tab" } }, queuedAt: 9 },
      true,
    );
    expect(store.get("Note", "n1")).toEqual(shown);
    expect(shown).toEqual({ id: "n1", title: "draft" });
  });

  test("removing many queued writes from a row with many optimistic writes stays fast", () => {
    const store = new LocalStore();
    store.optimisticInsertWithId("Note", "n1", { u: -1 });
    for (let i = 0; i < 1000; i++) store.optimisticUpdate("Note", "n1", { u: i });
    for (let i = 0; i < 1000; i++) {
      store.applyPendingWrite(
        { id: `op_${i}`, change: { entity: "Note", row_id: "n1", kind: "update", data: { q: i } }, queuedAt: i },
        true,
      );
    }
    const started = performance.now();
    for (let i = 0; i < 1000; i++) store.dropWrite("Note", "n1", `op_${i}`);
    expect(performance.now() - started).toBeLessThan(400);
  });

  test("a queued write without a queue time goes after stored writes timed before now", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" } });
    store.applyPendingWrite(
      { id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" } }, queuedAt: Date.now() - 60_000 },
      true,
    );
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("a restored write without a queue time keeps its place in the batch", () => {
    const store = new LocalStore();
    store.applyPendingWrites(
      [
        { id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" } } },
        { id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" }, queuedAt: Date.now() - 60_000 },
      ],
      true,
    );
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("an invalid queue time does not move the store's clock", () => {
    const store = new LocalStore();
    store.applyPendingWrites(
      [{ id: "op_inf", change: { entity: "Note", row_id: "other", kind: "insert", data: { id: "other" } }, queuedAt: Infinity }],
      true,
    );
    store.applyPendingWrite({ id: "z_insert", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" } } });
    store.applyPendingWrite({ id: "a_delete", change: { entity: "Note", row_id: "n1", kind: "delete" } });
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("a restored batch applied twice keeps the times it gave untimed writes", () => {
    const store = new LocalStore();
    const batch = [
      { id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert" as const, data: { id: "n1" } } },
      { id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" as const }, queuedAt: 10 },
    ];
    store.applyPendingWrites(batch, true);
    expect(store.get("Note", "n1")).toBeNull();
    store.applyPendingWrites(batch, true);
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("an older forwarded write does not move an optimistic edit before queued writes made before it", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "base" } }, queuedAt: 1 });
    store.applyPendingWrite({ id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "queued" } }, queuedAt: 5 });
    store.optimisticUpdate("Note", "n1", { title: "optimistic" });
    store.applyPendingWrites([
      { id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update", data: { flag: true } }, queuedAt: 3 },
    ]);
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "optimistic", flag: true });
  });

  test("an older forwarded write keeps an optimistic edit over restored writes applied before it", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "base" } }, queuedAt: 1 }, true);
    store.applyPendingWrite({ id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "queued" } }, queuedAt: 5 }, true);
    store.optimisticUpdate("Note", "n1", { title: "optimistic" });
    store.applyPendingWrites([
      { id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update", data: { flag: true } }, queuedAt: 3 },
    ]);
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "optimistic", flag: true });
  });

  test("a forwarded write does not move an optimistic edit under stored writes", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "base" } }, queuedAt: 1 });
    store.optimisticUpdate("Note", "n1", { title: "optimistic" });
    const forwarded = { id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update" as const, data: { title: "forwarded" } }, queuedAt: 3 };
    const stored = { id: "op_s", change: { entity: "Note", row_id: "n1", kind: "update" as const, data: { title: "stored" } }, queuedAt: 5 };
    store.applyPendingWrites([forwarded, stored], (m) => (m.id === "op_s" ? "stored" : "forwarded"));
    expect(store.get("Note", "n1")?.title).toBe("optimistic");
  });

  test("an optimistic edit keeps its place when a queued write under it leaves", () => {
    for (const leave of ["drop", "ack"] as const) {
      const store = new LocalStore();
      store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "base" } }, queuedAt: 1 });
      store.applyPendingWrite({ id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update", data: { flag: true } }, queuedAt: 5 });
      store.optimisticUpdate("Note", "n1", { title: "optimistic" });
      store.applyPendingWrites(
        [{ id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "forwarded" } }, queuedAt: 3 }],
        "forwarded",
      );
      expect(store.get("Note", "n1")?.title).toBe("optimistic");
      if (leave === "drop") store.dropWrite("Note", "n1", "op_u");
      else store.ackWrite("Note", "n1", "op_u");
      expect(store.get("Note", "n1")?.title).toBe("optimistic");
    }
  });

  test("a forwarded write that arrives after a write under an optimistic edit left goes under the edit", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "base" } }, queuedAt: 1 });
    store.applyPendingWrite({ id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update", data: { flag: true } }, queuedAt: 5 });
    store.optimisticUpdate("Note", "n1", { title: "optimistic" });
    store.dropWrite("Note", "n1", "op_u");
    store.applyPendingWrites(
      [{ id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "forwarded" } }, queuedAt: 3 }],
      "forwarded",
    );
    expect(store.get("Note", "n1")?.title).toBe("optimistic");
  });

  test("a batch of queued writes gives the rows and write order that one write at a time gives, and changes each row once", () => {
    let seed = 99;
    const random = () => {
      seed = (seed * 1103515245 + 12345) % 2 ** 31;
      return seed / 2 ** 31;
    };
    const sources = ["local", "stored", "forwarded"] as const;
    const kinds = ["update", "update", "update", "insert", "delete"] as const;
    const rowIds = ["n1", "n2", "n3", "n4"];
    const order = (store: LocalStore, id: string) =>
      (store as unknown as { writesOn(e: string, id: string): Array<{ opId: string; at: number }> | undefined })
        .writesOn("Note", id)
        ?.map((w) => (w.opId.startsWith("local_") ? "edit" : `${w.opId}@${w.at}`));
    for (let round = 0; round < 500; round++) {
      const one = new LocalStore();
      const batch = new LocalStore();
      for (const store of [one, batch]) {
        store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", v: 0 }, timestamp: "2026-01-01T00:00:00Z" });
        store.applyChange({ seq: 2, entity: "Note", row_id: "n3", kind: "insert", data: { id: "n3", v: 0 }, timestamp: "2026-01-01T00:00:00Z" });
        store.applyPendingWrite({ id: "op_pre", change: { entity: "Note", row_id: "n1", kind: "update", data: { pre: 1 } }, queuedAt: 50 });
        store.optimisticUpdate("Note", "n1", { edit: 1 });
      }
      const writes: Array<{
        m: { id: string; change: { entity: string; row_id: string; kind: (typeof kinds)[number]; data?: Record<string, unknown> }; queuedAt?: number };
        source: (typeof sources)[number];
      }> = [];
      const n = 2 + Math.floor(random() * 10);
      for (let k = 0; k < n; k++) {
        const source = sources[Math.floor(random() * 3)]!;
        const kind = kinds[Math.floor(random() * kinds.length)]!;
        const rowId = rowIds[Math.floor(random() * rowIds.length)]!;
        // An op id seen before in the batch, sometimes (on the same row);
        // an untimed write only from the stored queue.
        const earlier = writes.filter((w) => w.m.change.row_id === rowId);
        const id = earlier.length > 0 && random() < 0.2 ? earlier[Math.floor(random() * earlier.length)]!.m.id : `op_${k}`;
        const untimed = source === "stored" && random() < 0.3;
        writes.push({
          m: {
            id,
            change: { entity: "Note", row_id: rowId, kind, ...(kind === "delete" ? {} : { data: { [`f${k % 4}`]: k } }) },
            ...(untimed ? {} : { queuedAt: Math.floor(random() * 100) }),
          },
          source,
        });
      }
      const before = batch.list("Note").map((r) => r.id as string);
      for (const { m, source } of writes) one.applyPendingWrite(m, source);
      const sourceOf = new Map(writes.map(({ m, source }) => [m, source]));
      batch.applyPendingWrites(
        writes.map(({ m }) => m),
        (m) => sourceOf.get(m)!,
      );
      for (const id of rowIds) {
        expect(batch.get("Note", id)).toEqual(one.get("Note", id));
        expect(order(batch, id)).toEqual(order(one, id));
      }
      // Rows shown before and after keep their places; added rows follow
      // in the order of their first write.
      const shown = new Set(batch.list("Note").map((r) => r.id as string));
      const firstWrite = [...new Set(writes.map(({ m }) => m.change.row_id))];
      expect(batch.list("Note").map((r) => r.id)).toEqual([
        ...before.filter((id) => shown.has(id)),
        ...firstWrite.filter((id) => shown.has(id) && !before.includes(id)),
      ]);
    }
  });


  test("a batch matches the first write with an op id, as one write at a time does", () => {
    const one = new LocalStore();
    const batch = new LocalStore();
    for (const store of [one, batch]) {
      // A queued write whose op id the store also gives its first optimistic edit.
      store.applyPendingWrite({ id: "local_1", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", v: 0 } }, queuedAt: 1 });
      store.optimisticUpdate("Note", "n1", { edit: 1 });
    }
    const writes = [
      { id: "local_1", change: { entity: "Note", row_id: "n1", kind: "insert" as const, data: { id: "n1", v: 1 } }, queuedAt: 1 },
      { id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update" as const, data: { u: 1 } }, queuedAt: 2 },
    ];
    for (const m of writes) one.applyPendingWrite(m, "stored");
    batch.applyPendingWrites(writes, "stored");
    expect(batch.get("Note", "n1")).toEqual(one.get("Note", "n1"));
    const ids = (store: LocalStore) =>
      (store as unknown as { writesOn(e: string, id: string): Array<{ opId: string; queued: boolean }> }).writesOn("Note", "n1").map((w) => `${w.opId}:${w.queued}`);
    expect(ids(batch)).toEqual(ids(one));
  });

  test("dropping or acking a queued write keeps an optimistic edit with the same op id", () => {
    for (const end of ["drop", "ack"] as const) {
      const store = new LocalStore();
      store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", v: 0 }, timestamp: "2026-01-01T00:00:00Z" });
      // The store gives its first optimistic edit the op id `local_1`.
      store.optimisticUpdate("Note", "n1", { edit: 1 });
      store.applyPendingWrite({ id: "local_1", change: { entity: "Note", row_id: "n1", kind: "update", data: { q: 1 } }, queuedAt: 1 });
      if (end === "drop") store.dropWrite("Note", "n1", "local_1");
      else store.ackWrite("Note", "n1", "local_1");
      expect(store.get("Note", "n1")).toEqual({ id: "n1", v: 0, edit: 1 });
    }
  });

  test("rolling back an optimistic insert leaves the order a later replay gives", () => {
    const clock = spyOn(Date, "now").mockReturnValue(1_000);
    try {
      const store = new LocalStore();
      store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", v: 0 }, timestamp: "2026-01-01T00:00:00Z" });
      store.applyPendingWrite({ id: "z", change: { entity: "Note", row_id: "n1", kind: "update", data: { v: "z" } }, queuedAt: 1_000 }, "stored");
      store.optimisticInsertWithId("Note", "n1", { v: "insert" });
      store.dropWrite("Note", "n1", "z");
      store.optimisticUpdate("Note", "n1", { v: "edit" });
      const a = { id: "a", change: { entity: "Note", row_id: "n1", kind: "update" as const, data: { v: "a" } }, queuedAt: 1_000 };
      store.applyPendingWrite(a, "forwarded");
      store.rollbackOptimisticInsert("Note", "n1");
      const shown = store.get("Note", "n1");
      // Applying `a` again arranges the row's writes again.
      store.applyPendingWrite(a, "forwarded");
      expect(store.get("Note", "n1")).toEqual(shown);
    } finally {
      clock.mockRestore();
    }
  });

  test("replaying many stored writes on one row stays fast", () => {
    const store = new LocalStore();
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" }, timestamp: "2026-01-01T00:00:00Z" });
    store.optimisticUpdate("Note", "n1", { edit: 1 });
    const writes = Array.from({ length: 5000 }, (_, i) => ({
      id: `op_${i}`,
      change: { entity: "Note", row_id: "n1", kind: "update" as const, data: { v: i } },
      queuedAt: i + 1,
    }));
    const started = performance.now();
    store.applyPendingWrites(writes, "stored");
    expect(performance.now() - started).toBeLessThan(200);
    expect(store.get("Note", "n1")).toEqual({ id: "n1", v: 4999, edit: 1 });
    // A row inserted offline, then updated many times.
    const offline = [
      { id: "op_ins", change: { entity: "Note", row_id: "n2", kind: "insert" as const, data: { id: "n2" } }, queuedAt: 0 },
      ...writes.map((m) => ({ ...m, id: `${m.id}_2`, change: { ...m.change, row_id: "n2" } })),
    ];
    const again = performance.now();
    store.applyPendingWrites(offline, "stored");
    expect(performance.now() - again).toBeLessThan(200);
    expect(store.get("Note", "n2")).toEqual({ id: "n2", v: 4999 });
  });

  test("a forwarded write queued before an optimistic edit was made goes under it", () => {
    const store = new LocalStore();
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "server" }, timestamp: "2026-01-01T00:00:00Z" });
    store.optimisticUpdate("Note", "n1", { title: "optimistic" });
    store.applyPendingWrites(
      [{ id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "older", flag: true } }, queuedAt: Date.now() - 10_000 }],
      "forwarded",
    );
    expect(store.get("Note", "n1")).toEqual({ id: "n1", title: "optimistic", flag: true });
  });

  test("a forwarded write queued after an optimistic edit was made goes over it", () => {
    const store = new LocalStore();
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "server" }, timestamp: "2026-01-01T00:00:00Z" });
    store.optimisticUpdate("Note", "n1", { title: "optimistic" });
    store.applyPendingWrites(
      [{ id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "newer" } }, queuedAt: Date.now() + 10_000 }],
      "forwarded",
    );
    expect(store.get("Note", "n1")?.title).toBe("newer");
  });

  test("a local write made after an optimistic edit stays over it when a forwarded write is queued earlier", () => {
    const store = new LocalStore();
    store.applyChange({ seq: 1, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "server" }, timestamp: "2026-01-01T00:00:00Z" });
    store.optimisticUpdate("Note", "n1", { title: "optimistic" });
    const now = Date.now();
    store.applyPendingWrite({ id: "op_l", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "local" } }, queuedAt: now - 20_000 });
    store.applyPendingWrites(
      [{ id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "older" } }, queuedAt: now - 10_000 }],
      "forwarded",
    );
    // The local write was made after the edit and sorts before the
    // forwarded one, so both go over the edit.
    expect(store.get("Note", "n1")?.title).toBe("older");
  });

  test("an optimistic edit keeps its place when a stored write applied after it leaves", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "base" } }, queuedAt: 1 });
    store.optimisticUpdate("Note", "n1", { title: "optimistic" });
    store.applyPendingWrites(
      [
        { id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "forwarded" } }, queuedAt: 3 },
        { id: "op_s", change: { entity: "Note", row_id: "n1", kind: "update", data: { flag: true } }, queuedAt: 5 },
      ],
      (m) => (m.id === "op_s" ? "stored" : "forwarded"),
    );
    expect(store.get("Note", "n1")?.title).toBe("optimistic");
    store.dropWrite("Note", "n1", "op_s");
    expect(store.get("Note", "n1")?.title).toBe("optimistic");
  });

  test("a local write made after a stored write left still goes over an optimistic row", () => {
    const store = new LocalStore();
    store.optimisticInsertWithId("Note", "n1", { title: "draft" });
    store.applyPendingWrite({ id: "op_s", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "stored" } }, queuedAt: 9 }, "stored");
    store.dropWrite("Note", "n1", "op_s");
    store.applyPendingWrite({ id: "op_d", change: { entity: "Note", row_id: "n1", kind: "delete" }, queuedAt: 5 });
    expect(store.get("Note", "n1")).toBeNull();
  });

  test("releasing many acknowledged writes under many optimistic writes stays fast", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", n: 0 } }, queuedAt: 1 });
    for (let i = 0; i < 5000; i++) {
      store.applyPendingWrite({ id: `op_${String(i).padStart(5, "0")}`, change: { entity: "Note", row_id: "n1", kind: "update", data: { n: i } }, queuedAt: 2 + i });
    }
    for (let i = 0; i < 5000; i++) store.optimisticUpdate("Note", "n1", { o: i });
    for (let i = 0; i < 5000; i++) store.ackWrite("Note", "n1", `op_${String(i).padStart(5, "0")}`, 10);
    const started = performance.now();
    store.releaseAcked(10);
    expect(performance.now() - started).toBeLessThan(20);
    expect(store.get("Note", "n1")).toEqual({ id: "n1", n: 0, o: 4999 });
  });

  test("a stored write kept over an optimistic edit by a local write still holds when it leaves", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "base" } }, queuedAt: 1 });
    store.optimisticUpdate("Note", "n1", { title: "optimistic" });
    store.applyPendingWrite({ id: "op_u", change: { entity: "Note", row_id: "n1", kind: "update", data: { flag: 1 } }, queuedAt: 5 });
    store.applyPendingWrites(
      [
        { id: "op_f", change: { entity: "Note", row_id: "n1", kind: "update", data: { title: "forwarded" } }, queuedAt: 3 },
        { id: "op_s", change: { entity: "Note", row_id: "n1", kind: "update", data: { flag: 2 } }, queuedAt: 9 },
      ],
      (m) => (m.id === "op_s" ? "stored" : "forwarded"),
    );
    expect(store.get("Note", "n1")?.title).toBe("optimistic");
    store.dropWrite("Note", "n1", "op_s");
    expect(store.get("Note", "n1")?.title).toBe("optimistic");
  });

  test("an anchor left by a dropped write does not keep its data", () => {
    const store = new LocalStore();
    store.applyPendingWrite({ id: "op_i", change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", big: "x".repeat(1000) } }, queuedAt: 1 });
    store.optimisticDelete("Note", "n1");
    store.dropWrite("Note", "n1", "op_i");
    const held = (store as unknown as { writesOn(e: string, id: string): Array<{ departed?: object }> }).writesOn("Note", "n1");
    expect(held.length).toBe(1);
    expect(held[0]!.departed).toBeDefined();
    expect("data" in held[0]!.departed!).toBe(false);
  });

  test("many optimistic updates to one row stay fast", () => {
    const store = new LocalStore();
    store.optimisticInsertWithId("Note", "n1", { n: 0 });
    const started = performance.now();
    for (let i = 1; i <= 3000; i++) store.optimisticUpdate("Note", "n1", { n: i });
    expect(performance.now() - started).toBeLessThan(1500);
    expect(store.get("Note", "n1")).toEqual({ id: "n1", n: 3000 });
  });

  test("a store and a queue built separately keep the order writes were made in", () => {
    const store = new LocalStore();
    const queue = new MutationQueue();
    const now = Date.now();
    const clock = spyOn(Date, "now").mockReturnValue(now);
    try {
      store.optimisticInsertWithId("Note", "b", { title: "b" });
      const change = { entity: "Note", row_id: "b", kind: "delete" as const };
      const id = queue.add(change);
      store.applyPendingWrite({ id, change, queuedAt: queue.get(id)!.queuedAt });
      expect(store.get("Note", "b")).toBeNull();
    } finally {
      clock.mockRestore();
    }
  });

  test("outbox hides another account's failed writes", async () => {
    let currentUser = "alice";
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload(currentUser));
      if (url.includes("/api/sync/pull")) {
        return jsonResponse({
          changes: [
            {
              seq: 5,
              entity: "Note",
              row_id: "n1",
              kind: "insert",
              data: { id: "n1", title: "alice-v1" },
              timestamp: "2026-01-01T00:00:00Z",
            },
          ],
          cursor: { last_seq: 5 },
          has_more: false,
        });
      }
      if (url.includes("/api/sync/push")) {
        const payload = JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] };
        const c = payload.changes[0]!;
        return jsonResponse({
          applied: 0,
          deduped: 0,
          errors: ["conflict"],
          results: [
            {
              op_id: c.op_id,
              entity: c.entity,
              row_id: c.row_id,
              kind: c.kind,
              status: "error",
              server_seq: 6,
              server_row: { id: "n1", title: "alice-secret-v2" },
              error: { code: "CONFLICT", message: "conflict" },
            },
          ],
          cursor: { last_seq: 6 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;

    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
      conflictDetection: true,
    });
    await engine.start();
    await engine.pull();

    await expect(engine.update("Note", "n1", { title: "alice-local" })).rejects.toMatchObject({
      code: "CONFLICT",
    });
    expect(engine.outbox().failed[0]!.serverRow).toEqual({
      id: "n1",
      title: "alice-secret-v2",
    });

    // Account switches to bob while failed entry stays in queue.
    currentUser = "bob";
    await engine.notifySessionChanged();
    expect(engine.session.resolved()?.userId).toBe("bob");
    // Alice's write stays queued but is not shown to bob.
    expect(engine.outbox().failed).toHaveLength(0);
  });

  test("consecutive auto-based edits to the same row advance base_seq across sequential push requests", async () => {
    const sentBatches: ClientChange[][] = [];
    let releaseFirstPush!: () => void;
    let markFirstPushStarted!: () => void;
    const firstPushStarted = new Promise<void>((resolve) => {
      markFirstPushStarted = resolve;
    });
    let pushCount = 0;

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) {
        return jsonResponse({
          changes: [
            {
              seq: 10,
              entity: "Note",
              row_id: "n1",
              kind: "insert",
              data: { id: "n1", title: "v1" },
              timestamp: "2026-01-01T00:00:00Z",
            },
          ],
          cursor: { last_seq: 10 },
          has_more: false,
        });
      }
      if (url.includes("/api/sync/push")) {
        pushCount++;
        const payload = JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] };
        sentBatches.push(payload.changes);
        if (pushCount === 1) {
          return new Promise<Response>((resolve) => {
            releaseFirstPush = () =>
              resolve(
                jsonResponse({
                  applied: payload.changes.length,
                  deduped: 0,
                  errors: [],
                  results: payload.changes.map((c, idx) => ({
                    op_id: c.op_id,
                    entity: c.entity,
                    row_id: c.row_id,
                    kind: c.kind,
                    status: "applied",
                    seq: 11 + idx,
                  })),
                  cursor: { last_seq: 10 + payload.changes.length },
                }),
              );
            markFirstPushStarted();
          });
        }
        return jsonResponse({
          applied: payload.changes.length,
          deduped: 0,
          errors: [],
          results: payload.changes.map((c, idx) => ({
            op_id: c.op_id,
            entity: c.entity,
            row_id: c.row_id,
            kind: c.kind,
            status: "applied",
            seq: 20 + idx,
          })),
          cursor: { last_seq: 19 + payload.changes.length },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;

    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
      conflictDetection: true,
    });
    await engine.start();
    await engine.pull();

    // Two edits queued synchronously go in one push batch at base_seq=10 → seq 11 & 12.
    const p1 = engine.update("Note", "n1", { title: "edit-1" });
    const p2 = engine.update("Note", "n1", { title: "edit-2" });
    await firstPushStarted;
    // Third edit (auto) + fourth edit (explicit baseSeq=10) queued while push 1 is in flight.
    const p3 = engine.update("Note", "n1", { title: "edit-3" });
    const p4 = engine.update("Note", "n1", { title: "edit-4-explicit" }, { baseSeq: 10 });

    releaseFirstPush();
    await Promise.all([p1, p2, p3, p4]);

    expect(sentBatches).toHaveLength(2);
    expect(sentBatches[0]!.map((c) => c.base_seq)).toEqual([10, 10]);
    // Composed acknowledgement chain advances auto-based edit-3 from 10 → 12
    // while leaving explicit baseSeq edit-4 untouched at 10!
    expect(sentBatches[1]![0]!.base_seq).toBe(12);
    expect(sentBatches[1]![1]!.base_seq).toBe(10);
  });

  test("resync_required conflict with lower server_seq resets replica and retries cleanly against new log lifetime", async () => {
    const sentBatches: ClientChange[][] = [];
    let restarted = false;
    let pushCall = 0;

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) {
        if (!restarted) {
          return jsonResponse({
            changes: [
              {
                seq: 50,
                entity: "Note",
                row_id: "n1",
                kind: "insert",
                data: { id: "n1", title: "old-lifetime" },
                timestamp: "2026-01-01T00:00:00Z",
              },
            ],
            cursor: { last_seq: 50 },
            has_more: false,
            log_epoch: "ep_old",
          });
        }
        return jsonResponse({
          changes: [
            {
              seq: 5,
              entity: "Note",
              row_id: "n1",
              kind: "insert",
              data: { id: "n1", title: "restarted-state" },
              timestamp: "2026-01-01T00:01:00Z",
            },
          ],
          cursor: { last_seq: 5 },
          has_more: false,
          snapshot: true,
          snapshot_entities: ["Note"],
          log_epoch: "ep_new",
        });
      }
      if (url.includes("/api/sync/push")) {
        pushCall++;
        const payload = JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] };
        sentBatches.push(payload.changes);
        const c = payload.changes[0]!;
        if (pushCall === 1) {
          restarted = true;
          return jsonResponse({
            applied: 0,
            deduped: 0,
            errors: ["history unavailable"],
            results: [
              {
                op_id: c.op_id,
                entity: c.entity,
                row_id: c.row_id,
                kind: c.kind,
                status: "error",
                server_seq: 5,
                resync_required: true,
                error: { code: "CONFLICT", message: "history unavailable; resync" },
              },
            ],
            cursor: { last_seq: 5 },
          });
        }
        return jsonResponse({
          applied: 1,
          deduped: 0,
          errors: [],
          results: [
            {
              op_id: c.op_id,
              entity: c.entity,
              row_id: c.row_id,
              kind: c.kind,
              status: "applied",
              seq: 6,
            },
          ],
          cursor: { last_seq: 6 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;

    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
      conflictDetection: true,
    });
    await engine.start();
    await engine.pull();

    let rej: MutationRejectedError | null = null;
    try {
      await engine.update("Note", "n1", { title: "after-restart" });
    } catch (err) {
      rej = err as MutationRejectedError;
    }
    expect(rej?.code).toBe("CONFLICT");
    expect(rej?.resyncRequired).toBe(true);
    expect(rej?.serverSeq).toBe(5);

    // Retry resets replica to new lifetime (seq 5, ep_new) instead of sending stale base_seq 50.
    await engine.retryWrite(rej!.opId, { title: "after-restart-resolved" });
    expect(sentBatches[1]![0]!.base_seq).toBe(5);
    expect(sentBatches[1]![0]!.base_epoch).toBe("ep_new");
  });

  test("SYNC_LOG_UNAVAILABLE keeps optimistic edit pending instead of rolling back", async () => {
    let pushCall = 0;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) {
        return jsonResponse({
          changes: [
            {
              seq: 10,
              entity: "Note",
              row_id: "n1",
              kind: "insert",
              data: { id: "n1", title: "v1" },
              timestamp: "2026-01-01T00:00:00Z",
            },
          ],
          cursor: { last_seq: 10 },
          has_more: false,
          log_epoch: "ep_1",
        });
      }
      if (url.includes("/api/sync/push")) {
        pushCall++;
        const payload = JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] };
        const c = payload.changes[0]!;
        if (pushCall === 1) {
          return jsonResponse({
            applied: 0,
            deduped: 0,
            errors: ["sync history unavailable"],
            results: [
              {
                op_id: c.op_id,
                entity: c.entity,
                row_id: c.row_id,
                kind: c.kind,
                status: "error",
                error: {
                  code: "SYNC_LOG_UNAVAILABLE",
                  message: "transient history store outage",
                },
              },
            ],
            cursor: { last_seq: 10 },
          });
        }
        return jsonResponse({
          applied: 1,
          deduped: 0,
          errors: [],
          results: [
            {
              op_id: c.op_id,
              entity: c.entity,
              row_id: c.row_id,
              kind: c.kind,
              status: "applied",
              seq: 11,
            },
          ],
          cursor: { last_seq: 11 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;

    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
      conflictDetection: true,
    });
    await engine.start();
    await engine.pull();

    // First push hits transient SYNC_LOG_UNAVAILABLE → settles as queued, does NOT fail or roll back.
    await engine.update("Note", "n1", { title: "survives-outage" });
    expect(engine.store.get("Note", "n1")).toEqual({ id: "n1", title: "survives-outage" });
    expect(engine.outbox().pending).toHaveLength(1);
    expect(engine.outbox().failed).toHaveLength(0);

    // Explicit push once history store recovers commits the pending edit cleanly.
    await engine.push();
    expect(engine.outbox().pending).toHaveLength(0);
    expect(engine.outbox().failed).toHaveLength(0);
    expect(pushCall).toBe(2);
  });

  test("ordinary conflict retry defaults to conflict serverSeq (not a newer live cursor) and preserves seq 0 on lifetime reset", async () => {
    const sentBatches: ClientChange[][] = [];
    let pushCall = 0;
    let conflictHappened = false;
    let emptyRestart = false;

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) return jsonResponse(sessionPayload("u1"));
      if (url.includes("/api/sync/pull")) {
        if (emptyRestart) {
          return jsonResponse({
            changes: [
              {
                seq: 0,
                entity: "Note",
                row_id: "n1",
                kind: "insert",
                data: { id: "n1", title: "restarted-at-seq-0" },
                timestamp: "2026-01-01T00:02:00Z",
              },
            ],
            cursor: { last_seq: 0 },
            has_more: false,
            snapshot: true,
            snapshot_entities: ["Note"],
            log_epoch: "ep_zero",
          });
        }
        if (!conflictHappened) {
          return jsonResponse({
            changes: [
              {
                seq: 10,
                entity: "Note",
                row_id: "n1",
                kind: "insert",
                data: { id: "n1", title: "v1" },
                timestamp: "2026-01-01T00:00:00Z",
              },
            ],
            cursor: { last_seq: 10 },
            has_more: false,
            log_epoch: "ep_1",
          });
        }
        // Catch-up pull advances cursor to 13 while user is resolving the seq-12 conflict!
        return jsonResponse({
          changes: [
            {
              seq: 13,
              entity: "Note",
              row_id: "n1",
              kind: "update",
              data: { id: "n1", title: "v3-live" },
              timestamp: "2026-01-01T00:00:10Z",
            },
          ],
          cursor: { last_seq: 13 },
          has_more: false,
          log_epoch: "ep_1",
        });
      }
      if (url.includes("/api/sync/push")) {
        pushCall++;
        const payload = JSON.parse(String(init?.body ?? "{}")) as { changes: ClientChange[] };
        sentBatches.push(payload.changes);
        const c = payload.changes[0]!;
        if (pushCall === 1) {
          conflictHappened = true;
          return jsonResponse({
            applied: 0,
            deduped: 0,
            errors: ["conflict"],
            results: [
              {
                op_id: c.op_id,
                entity: c.entity,
                row_id: c.row_id,
                kind: c.kind,
                status: "error",
                server_seq: 12,
                server_row: { id: "n1", title: "v2-conflict" },
                error: { code: "CONFLICT", message: "modified at 12" },
              },
            ],
            cursor: { last_seq: 12 },
          });
        }
        if (pushCall === 2) {
          // Retry sent base_seq=12; now trigger a lifetime reset to seq 0!
          emptyRestart = true;
          return jsonResponse({
            applied: 0,
            deduped: 0,
            errors: ["resync"],
            results: [
              {
                op_id: c.op_id,
                entity: c.entity,
                row_id: c.row_id,
                kind: c.kind,
                status: "error",
                server_seq: 0,
                resync_required: true,
                error: { code: "CONFLICT", message: "epoch changed" },
              },
            ],
            cursor: { last_seq: 0 },
          });
        }
        return jsonResponse({
          applied: 1,
          deduped: 0,
          errors: [],
          results: [
            {
              op_id: c.op_id,
              entity: c.entity,
              row_id: c.row_id,
              kind: c.kind,
              status: "applied",
              seq: 1,
            },
          ],
          cursor: { last_seq: 1 },
        });
      }
      return jsonResponse({});
    }) as typeof fetch;

    engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      transport: "poll",
      pollInterval: 60_000,
      persist: false,
      multiTab: false,
      conflictDetection: true,
    });
    await engine.start();
    await engine.pull();

    let rej1: MutationRejectedError | null = null;
    try {
      await engine.update("Note", "n1", { title: "local-1" });
    } catch (err) {
      rej1 = err as MutationRejectedError;
    }
    expect(rej1?.code).toBe("CONFLICT");
    // Wait for catch-up pull that advances cursor to 13.
    await engine.pull();

    // Default retry MUST use conflict serverSeq=12 (the version resolved against), NOT live cursor 13!
    let rej2: MutationRejectedError | null = null;
    try {
      await engine.retryWrite(rej1!.opId, { title: "merged-from-12" });
    } catch (err) {
      rej2 = err as MutationRejectedError;
    }
    expect(sentBatches[1]![0]!.base_seq).toBe(12);
    expect(rej2?.resyncRequired).toBe(true);

    // Retrying after a lifetime reset to seq 0 MUST keep guarded base_seq=0 + base_epoch="ep_zero"!
    await engine.retryWrite(rej2!.opId, { title: "after-zero-reset" });
    expect(sentBatches[2]![0]!.base_seq).toBe(0);
    expect(sentBatches[2]![0]!.base_epoch).toBe("ep_zero");
  });
});
