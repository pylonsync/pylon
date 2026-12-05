import { afterEach, describe, expect, test } from "bun:test";

import {
  MutationRejectedError,
  SyncEngine,
  type ClientChange,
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
    await flushMicrotasks();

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

  test("outbox hides conflict serverRow snapshots when signed in as a different account", async () => {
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
    expect(engine.outbox().failed).toHaveLength(1);
    expect(engine.outbox().failed[0]!.serverRow).toBeUndefined();
  });

  test("consecutive auto-based edits to the same row advance base_seq across sequential push requests", async () => {
    const sentBatches: ClientChange[][] = [];
    let releaseFirstPush!: () => void;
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
        const c = payload.changes[0]!;
        if (pushCount === 1) {
          return new Promise<Response>((resolve) => {
            releaseFirstPush = () =>
              resolve(
                jsonResponse({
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
                }),
              );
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
              seq: 12,
            },
          ],
          cursor: { last_seq: 12 },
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

    // First edit goes in flight with base_seq=10.
    const p1 = engine.update("Note", "n1", { title: "edit-1" });
    await flushMicrotasks();
    // Second edit queued while first push is in flight ALSO captures base_seq=10.
    const p2 = engine.update("Note", "n1", { title: "edit-2" });

    releaseFirstPush();
    await Promise.all([p1, p2]);

    expect(sentBatches).toHaveLength(2);
    expect(sentBatches[0]![0]!.base_seq).toBe(10);
    // Second push automatically advanced its base_seq to 11 (first push's applied seq)!
    expect(sentBatches[1]![0]!.base_seq).toBe(11);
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
});
