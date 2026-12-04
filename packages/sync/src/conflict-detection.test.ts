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
        return jsonResponse({ userId: "u1", tenantId: null, isAdmin: false, roles: [] });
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

    await engine.update("Note", "n1", { title: "lww-edit" });
    await engine.update("Note", "n1", { title: "guarded-edit" }, { baseSeq: 5 });

    expect(sentChanges).toHaveLength(2);
    expect(sentChanges[0]!.base_seq).toBeUndefined();
    expect(sentChanges[1]!.base_seq).toBe(5);
  });

  test("conflictDetection=true stamps base_seq, converges to server_row on CONFLICT, fires onConflict, and refreshes base_seq on retryWrite", async () => {
    const sentBatches: ClientChange[][] = [];
    let pullCount = 0;
    let pushCall = 0;
    let serverSeq = 10;
    let conflictTriggered = false;
    const conflicts: SyncConflict[] = [];

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) {
        return jsonResponse({ userId: "u1", tenantId: null, isAdmin: false, roles: [] });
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
      onConflict: (c) => conflicts.push(c),
    });
    await engine.start();
    await engine.pull();

    // Insert omits base_seq even when conflictDetection is true.
    await engine.insert("Note", { title: "brand-new" });
    expect(sentBatches[0]![0]!.base_seq).toBeUndefined();
    // Advance cursor to 11.
    await engine.pull();
    const pullsBeforeConflict = pullCount;

    // Update stamps base_seq=11 and rejects with MutationRejectedError(CONFLICT at 12).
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

    // Local store converged immediately to authoritative server_row.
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

    // Outbox exposes conflict metadata on the failed item.
    const failed = engine.outbox().failed;
    expect(failed).toHaveLength(1);
    expect(failed[0]!.errorCode).toBe("CONFLICT");
    expect(failed[0]!.serverSeq).toBe(12);
    expect(failed[0]!.serverRow).toEqual({ id: "n1", title: "v2-server" });

    // Retrying with merged data automatically advances base_seq to 12.
    await engine.retryWrite(rej.opId, { title: "v3-merged" });
    expect(sentBatches[2]![0]!.base_seq).toBe(12);
    expect(sentBatches[2]![0]!.data).toEqual({ title: "v3-merged" });
    expect(engine.outbox().failed).toHaveLength(0);
    // Catch-up pull was triggered after the conflict reported server_seq=12.
    expect(pullCount).toBeGreaterThan(pullsBeforeConflict);
  });

  test("conflictDetection=true stamps base_seq on delete() and restores server_row on CONFLICT", async () => {
    const sentChanges: ClientChange[] = [];
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/api/auth/me")) {
        return jsonResponse({ userId: "u1", tenantId: null, isAdmin: false, roles: [] });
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
});
