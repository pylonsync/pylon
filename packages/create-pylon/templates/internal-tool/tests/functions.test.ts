import { describe, expect, setSystemTime, test } from "bun:test";
import addComment from "../functions/addComment";
import createRequest from "../functions/createRequest";
import decideRequest from "../functions/decideRequest";
import editRequest from "../functions/editRequest";
import seedWorkspace from "../functions/seedWorkspace";
import updateSettings from "../functions/updateSettings";
import { fakeCtx } from "./fake-ctx";

// The request functions against a fake ctx. Who may call what is in
// tests/access.test.ts; this file checks what each call writes.

type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (fn: unknown, ctx: unknown, args: Record<string, unknown> = {}) =>
  (fn as { handler: Handler }).handler(ctx, args);

function tables() {
  return {
    User: [
      { id: "admin1", email: "olive@team.test", displayName: "Olive Owner" },
      { id: "mem1", email: "sam@team.test", displayName: "Sam Lee" },
      { id: "mem2", email: "kai@team.test", displayName: "Kai Park" },
    ],
    Member: [
      { id: "m1", email: "olive@team.test", userId: "admin1", role: "admin" },
      { id: "m2", email: "sam@team.test", userId: "mem1", role: "member" },
      { id: "m3", email: "kai@team.test", userId: "mem2", role: "member" },
    ],
    Request: [
      {
        id: "r1",
        title: "Monitor",
        details: "27 inch",
        amountCents: 32900,
        category: "hardware",
        status: "pending",
        requesterId: "mem1",
        requesterName: "Sam Lee",
      },
      {
        id: "r2",
        title: "Flights",
        category: "travel",
        status: "approved",
        requesterId: "mem1",
        requesterName: "Sam Lee",
      },
    ],
    Activity: [] as Array<Record<string, unknown> & { id: string }>,
    Settings: [] as Array<Record<string, unknown> & { id: string }>,
  };
}

describe("createRequest", () => {
  test("the server sets the status, the requester and the name, and logs the filing", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "mem2" });
    const { id } = await run(createRequest, ctx, {
      title: "  Keyboard ",
      category: "hardware",
      amountCents: 12900,
      // A client cannot choose these. The handler ignores them.
      status: "approved",
      requesterId: "admin1",
    });
    expect(t.Request.find((r) => r.id === id)).toMatchObject({
      title: "Keyboard",
      status: "pending",
      requesterId: "mem2",
      requesterName: "Kai Park",
      amountCents: 12900,
    });
    expect(t.Activity).toMatchObject([{ requestId: id, kind: "created", actorName: "Kai Park" }]);
  });

  test("refuses an unknown category and a bad amount", async () => {
    for (const args of [
      { title: "Lunch", category: "food" },
      { title: "Lunch", category: "other", amountCents: -5 },
      { title: "Lunch", category: "other", amountCents: 10.5 },
      { title: "   ", category: "other" },
    ]) {
      const { ctx, tables: t } = fakeCtx(tables(), { userId: "mem2" });
      await expect(run(createRequest, ctx, args)).rejects.toMatchObject({ code: "INVALID_ARGS" });
      expect(t.Request.length).toBe(2);
    }
  });
});

describe("decideRequest", () => {
  test("an admin approves a pending request; the decision and the activity are stored", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "admin1" });
    await run(decideRequest, ctx, { requestId: "r1", decision: "approved", seenUpdatedAt: null });
    expect(t.Request.find((r) => r.id === "r1")).toMatchObject({
      status: "approved",
      decidedById: "admin1",
      decidedByName: "Olive Owner",
    });
    expect(t.Activity).toMatchObject([{ requestId: "r1", kind: "approved" }]);
  });

  test("takes the request lock before it reads the request", async () => {
    const { ctx, calls } = fakeCtx(tables(), { userId: "admin1" });
    await run(decideRequest, ctx, { requestId: "r1", decision: "approved", seenUpdatedAt: null });
    const lock = calls.indexOf("lock:request:r1");
    expect(lock).toBeGreaterThan(-1);
    expect(calls.indexOf("get:Request")).toBeGreaterThan(lock);
    expect(calls.findIndex((c) => c.startsWith("update:Request"))).toBeGreaterThan(lock);
  });

  test("refuses a request that is not pending, and changes nothing", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "admin1" });
    await expect(
      run(decideRequest, ctx, { requestId: "r2", decision: "rejected", note: "No", seenUpdatedAt: null }),
    ).rejects.toMatchObject({ code: "NOT_PENDING" });
    expect(t.Request.find((r) => r.id === "r2")?.status).toBe("approved");
    expect(t.Activity).toEqual([]);
  });

  test("the second of two decisions on one request is refused", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "admin1" });
    await run(decideRequest, ctx, { requestId: "r1", decision: "approved", seenUpdatedAt: null });
    await expect(
      run(decideRequest, ctx, { requestId: "r1", decision: "rejected", note: "Too much", seenUpdatedAt: null }),
    ).rejects.toMatchObject({ code: "NOT_PENDING" });
    expect(t.Request.find((r) => r.id === "r1")?.status).toBe("approved");
  });

  test("a decision on a request that changed after the admin read it is refused", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "mem1" });
    await run(editRequest, ctx, { requestId: "r1", amountCents: 329000 });
    const edited = t.Request.find((r) => r.id === "r1")?.updatedAt;
    expect(typeof edited).toBe("string");
    ctx.auth.userId = "admin1";
    await expect(
      run(decideRequest, ctx, { requestId: "r1", decision: "approved", seenUpdatedAt: null }),
    ).rejects.toMatchObject({ code: "CHANGED" });
    expect(t.Request.find((r) => r.id === "r1")?.status).toBe("pending");
    // After reading the request again, the admin decides on what it says now.
    await run(decideRequest, ctx, { requestId: "r1", decision: "approved", seenUpdatedAt: edited });
    expect(t.Request.find((r) => r.id === "r1")?.status).toBe("approved");
  });

  test("after the clock went back, the history still shows activities in the order they happened", async () => {
    setSystemTime(new Date("2026-03-10T12:00:00.000Z"));
    try {
      const rows = tables();
      // The request was filed by a clock five minutes ahead.
      Object.assign(rows.Request.find((r) => r.id === "r1")!, { updatedAt: "2026-03-10T12:05:00.000Z" });
      rows.Activity.push({ id: "a0", requestId: "r1", kind: "created", actorName: "Sam Lee", createdAt: "2026-03-10T12:05:00.000Z" });
      const { ctx, tables: t } = fakeCtx(rows, { userId: "mem1" });
      await run(editRequest, ctx, { requestId: "r1", amountCents: 32900 });
      const revision = t.Request.find((r) => r.id === "r1")?.updatedAt as string;
      setSystemTime(new Date("2026-03-10T12:00:00.500Z"));
      ctx.auth.userId = "mem2";
      await run(addComment, ctx, { requestId: "r1", text: "Same model as mine?" });
      setSystemTime(new Date("2026-03-10T12:00:01.000Z"));
      ctx.auth.userId = "admin1";
      await run(decideRequest, ctx, { requestId: "r1", decision: "approved", seenUpdatedAt: revision });
      // Sorted the way the request's history shows them.
      const history = t.Activity.filter((a) => a.requestId === "r1")
        .sort((a, b) => String(a.createdAt ?? "").localeCompare(String(b.createdAt ?? "")))
        .map((a) => a.kind);
      expect(history).toEqual(["created", "edited", "commented", "approved"]);
    } finally {
      setSystemTime();
    }
  });

  test("two edits in the same millisecond give the request different revisions", async () => {
    setSystemTime(new Date("2026-03-10T12:00:00.000Z"));
    try {
      const { ctx, tables: t } = fakeCtx(tables(), { userId: "mem1" });
      await run(editRequest, ctx, { requestId: "r1", amountCents: 32900 });
      const first = t.Request.find((r) => r.id === "r1")?.updatedAt;
      await run(editRequest, ctx, { requestId: "r1", amountCents: 329000 });
      const second = t.Request.find((r) => r.id === "r1")?.updatedAt;
      expect(second).not.toBe(first);
      ctx.auth.userId = "admin1";
      // The admin read the request after the first edit only.
      await expect(
        run(decideRequest, ctx, { requestId: "r1", decision: "approved", seenUpdatedAt: first }),
      ).rejects.toMatchObject({ code: "CHANGED" });
      expect(t.Request.find((r) => r.id === "r1")?.status).toBe("pending");
    } finally {
      setSystemTime();
    }
  });

  test("a member cannot decide, not even their own request", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "mem1" });
    await expect(
      run(decideRequest, ctx, { requestId: "r1", decision: "approved", seenUpdatedAt: null }),
    ).rejects.toMatchObject({ code: "FORBIDDEN" });
    expect(t.Request.find((r) => r.id === "r1")?.status).toBe("pending");
  });

  test("a rejection needs a note", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "admin1" });
    await expect(
      run(decideRequest, ctx, { requestId: "r1", decision: "rejected", note: "  ", seenUpdatedAt: null }),
    ).rejects.toMatchObject({ code: "INVALID_ARGS" });
    await run(decideRequest, ctx, { requestId: "r1", decision: "rejected", note: "Use the spare one.", seenUpdatedAt: null });
    expect(t.Request.find((r) => r.id === "r1")).toMatchObject({
      status: "rejected",
      decisionNote: "Use the spare one.",
    });
  });

  test("an unknown decision is refused", async () => {
    const { ctx } = fakeCtx(tables(), { userId: "admin1" });
    await expect(
      run(decideRequest, ctx, { requestId: "r1", decision: "pending", seenUpdatedAt: null }),
    ).rejects.toMatchObject({ code: "INVALID_ARGS" });
  });
});

describe("editRequest", () => {
  test("writes only the fields it receives", async () => {
    const { ctx, tables: t, calls } = fakeCtx(tables(), { userId: "mem1" });
    const result = await run(editRequest, ctx, { requestId: "r1", title: "Two monitors" });
    expect(result.changed).toBe(1);
    expect(calls).toContain("update:Request:title,updatedAt");
    expect(t.Request.find((r) => r.id === "r1")).toMatchObject({
      title: "Two monitors",
      details: "27 inch",
      amountCents: 32900,
      category: "hardware",
    });
  });

  test("can clear an optional field", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "mem1" });
    await run(editRequest, ctx, { requestId: "r1", amountCents: null });
    expect(t.Request.find((r) => r.id === "r1")?.amountCents).toBeNull();
  });

  test("only the requester can edit, and only while the request is pending", async () => {
    const other = fakeCtx(tables(), { userId: "mem2" });
    await expect(run(editRequest, other.ctx, { requestId: "r1", title: "Mine now" })).rejects.toMatchObject({
      code: "FORBIDDEN",
    });
    const admin = fakeCtx(tables(), { userId: "admin1" });
    await expect(run(editRequest, admin.ctx, { requestId: "r1", title: "Edited" })).rejects.toMatchObject({
      code: "FORBIDDEN",
    });
    const decided = fakeCtx(tables(), { userId: "mem1" });
    await expect(run(editRequest, decided.ctx, { requestId: "r2", title: "Cheaper flights" })).rejects.toMatchObject({
      code: "NOT_PENDING",
    });
    expect(decided.tables.Request.find((r) => r.id === "r2")?.title).toBe("Flights");
  });

  test("takes the same lock as decideRequest before it reads the request", async () => {
    const { ctx, calls } = fakeCtx(tables(), { userId: "mem1" });
    await run(editRequest, ctx, { requestId: "r1", title: "Two monitors" });
    const lock = calls.indexOf("lock:request:r1");
    expect(lock).toBeGreaterThan(-1);
    expect(calls.indexOf("get:Request")).toBeGreaterThan(lock);
  });
});

describe("addComment", () => {
  test("a member comments on any request", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "mem2" });
    await run(addComment, ctx, { requestId: "r2", text: " Booked. " });
    expect(t.Activity).toMatchObject([
      { requestId: "r2", kind: "commented", text: "Booked.", actorName: "Kai Park" },
    ]);
  });

  test("takes the request lock before it reads the latest activity", async () => {
    const { ctx, calls } = fakeCtx(tables(), { userId: "mem2" });
    await run(addComment, ctx, { requestId: "r1", text: "Same model as mine?" });
    const lock = calls.indexOf("lock:request:r1");
    expect(lock).toBeGreaterThan(-1);
    expect(calls.indexOf("query:Activity")).toBeGreaterThan(lock);
  });

  test("refuses an empty comment and a missing request", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "mem2" });
    await expect(run(addComment, ctx, { requestId: "r1", text: "  " })).rejects.toMatchObject({
      code: "INVALID_ARGS",
    });
    await expect(run(addComment, ctx, { requestId: "nope", text: "Hi" })).rejects.toMatchObject({
      code: "NOT_FOUND",
    });
    expect(t.Activity).toEqual([]);
  });
});

describe("updateSettings", () => {
  test("an admin renames the workspace; a second save updates the same row", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "admin1" });
    await run(updateSettings, ctx, { workspaceName: "Ops" });
    await run(updateSettings, ctx, { workspaceName: "Operations" });
    expect(t.Settings).toMatchObject([{ workspaceName: "Operations" }]);
  });

  test("a member cannot rename the workspace", async () => {
    const { ctx, tables: t } = fakeCtx(tables(), { userId: "mem1" });
    await expect(run(updateSettings, ctx, { workspaceName: "Mine" })).rejects.toMatchObject({
      code: "FORBIDDEN",
    });
    expect(t.Settings).toEqual([]);
  });
});

describe("seedWorkspace", () => {
  test("an admin seeds once; a member's first load seeds nothing", async () => {
    const empty = { ...tables(), Request: [] };
    const asMember = fakeCtx(structuredClone(empty), { userId: "mem1" });
    expect(await run(seedWorkspace, asMember.ctx)).toEqual({ seeded: false });
    expect(asMember.tables.Request).toEqual([]);

    const { ctx, tables: t, calls } = fakeCtx(structuredClone(empty), { userId: "admin1" });
    expect(await run(seedWorkspace, ctx)).toEqual({ seeded: true });
    const count = t.Request.length;
    expect(count).toBeGreaterThanOrEqual(20);
    expect(await run(seedWorkspace, ctx)).toEqual({ seeded: false });
    expect(t.Request.length).toBe(count);
    // The demo people join as members, never as admins.
    const demo = t.Member.filter((m) => String(m.email).endsWith("@demo.invalid"));
    expect(demo.length).toBe(4);
    expect(demo.every((m) => m.role === "member" && m.userId)).toBe(true);
    // The Settings row is written under the lock updateSettings takes.
    const settingsLock = calls.indexOf("lock:settings");
    expect(settingsLock).toBeGreaterThan(-1);
    expect(calls.indexOf("query:Settings")).toBeGreaterThan(settingsLock);
    // Every decided request has its decision in the activity.
    const decided = t.Request.filter((r) => r.status !== "pending");
    for (const r of decided) {
      expect(t.Activity.some((a) => a.requestId === r.id && a.kind === r.status)).toBe(true);
    }
  });
});
