import { describe, expect, test } from "bun:test";
import joinTeam from "../functions/joinTeam";
import inviteTeammate from "../functions/inviteTeammate";
import withdrawInvite from "../functions/withdrawInvite";
import removeTeammate from "../functions/removeTeammate";
import setRole from "../functions/setRole";
import createRequest from "../functions/createRequest";
import addComment from "../functions/addComment";
import updateSettings from "../functions/updateSettings";
import { OWNERS } from "../lib/team";
import { fakeCtx } from "./fake-ctx";

// Who gets in, and what each role may do. The handlers run against a fake
// ctx; tests/policies.test.ts checks the policies in app.ts.

type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (fn: unknown, ctx: unknown, args: Record<string, unknown> = {}) =>
  (fn as { handler: Handler }).handler(ctx, args);

const VERIFIED = "2026-01-01T00:00:00.000Z";
const OWNER = OWNERS[0];

/** An owner (admin), a member, and the given extra rows. */
function team(extra: Record<string, Array<Record<string, unknown> & { id: string }>> = {}) {
  return {
    User: [
      { id: "admin1", email: OWNER, displayName: "Olive Owner", emailVerified: VERIFIED },
      { id: "mem1", email: "sam@team.test", displayName: "Sam Lee", emailVerified: VERIFIED },
      ...(extra.User ?? []),
    ],
    Member: [
      { id: "m-admin1", email: OWNER, userId: "admin1", role: "admin" },
      { id: "m-mem1", email: "sam@team.test", userId: "mem1", role: "member" },
      ...(extra.Member ?? []),
    ],
    Invite: extra.Invite ?? [],
    Request: extra.Request ?? [],
    Activity: [],
    Settings: [],
  };
}

describe("joinTeam", () => {
  test("refuses an account with no invite, no owner email and no team domain", async () => {
    const { ctx, tables } = fakeCtx(
      team({ User: [{ id: "x1", email: "stranger@else.test", emailVerified: VERIFIED }] }),
      { userId: "x1" },
    );
    expect(await run(joinTeam, ctx)).toMatchObject({ member: false, role: null });
    expect(tables.Member.some((m) => m.userId === "x1")).toBe(false);
  });

  test("an invited, verified account joins as a member", async () => {
    const { ctx, tables } = fakeCtx(
      team({
        User: [{ id: "new1", email: "pat@else.test", emailVerified: VERIFIED }],
        Member: [{ id: "m-pat", email: "pat@else.test", role: "member" }],
      }),
      { userId: "new1" },
    );
    expect(await run(joinTeam, ctx)).toMatchObject({ member: true, role: "member", joined: true });
    expect(tables.Member.find((m) => m.id === "m-pat")?.userId).toBe("new1");
    // A later sign-in finds the account on the team and adds nothing.
    expect(await run(joinTeam, ctx)).toMatchObject({ member: true, role: "member", joined: false });
  });

  test("an account whose email is not proven cannot take an invite", async () => {
    const { ctx, tables } = fakeCtx(
      team({
        User: [{ id: "new1", email: "pat@else.test" }],
        Member: [{ id: "m-pat", email: "pat@else.test", role: "member" }],
      }),
      { userId: "new1" },
    );
    expect(await run(joinTeam, ctx)).toMatchObject({ member: false, role: null });
    expect(tables.Member.find((m) => m.id === "m-pat")?.userId).toBeUndefined();
  });

  test("an owner joins as an admin", async () => {
    const { ctx, tables } = fakeCtx(
      { User: [{ id: "o1", email: OWNER, emailVerified: VERIFIED }], Member: [] },
      { userId: "o1" },
    );
    expect(await run(joinTeam, ctx)).toMatchObject({ member: true, role: "admin" });
    expect(tables.Member).toMatchObject([{ userId: "o1", role: "admin", email: OWNER }]);
  });

  test("an email already joined by another account stays with that account", async () => {
    const { ctx } = fakeCtx(
      team({ User: [{ id: "dup", email: "sam@team.test", emailVerified: VERIFIED }] }),
      { userId: "dup" },
    );
    expect(await run(joinTeam, ctx)).toMatchObject({ member: false, role: null });
  });

  test("locks the email before it reads the invites", async () => {
    const { ctx, calls } = fakeCtx(
      team({
        User: [{ id: "new1", email: "pat@else.test", emailVerified: VERIFIED }],
        Member: [{ id: "m-pat", email: "pat@else.test", role: "member" }],
      }),
      { userId: "new1" },
    );
    await run(joinTeam, ctx);
    const lock = calls.indexOf("lock:invite:pat@else.test");
    expect(lock).toBeGreaterThan(-1);
    expect(calls.lastIndexOf("query:Member")).toBeGreaterThan(lock);
    expect(calls.indexOf("update:Member:joinedAt,userId")).toBeGreaterThan(lock);
  });
});

describe("a signed-in account that is not on the team", () => {
  const stranger = () =>
    fakeCtx(team({ User: [{ id: "x1", email: "stranger@else.test", emailVerified: VERIFIED }] }), {
      userId: "x1",
    });

  test("cannot file a request, comment, invite, or change settings", async () => {
    for (const [fn, args] of [
      [createRequest, { title: "Laptop", category: "hardware" }],
      [addComment, { requestId: "r1", text: "Hi" }],
      [inviteTeammate, { email: "friend@else.test" }],
      [updateSettings, { workspaceName: "Mine" }],
    ] as const) {
      const { ctx, tables } = stranger();
      await expect(run(fn, ctx, args)).rejects.toMatchObject({ code: "FORBIDDEN" });
      expect(tables.Request.length + tables.Invite.length + tables.Settings.length).toBe(0);
    }
  });
});

describe("inviteTeammate", () => {
  test("a member who is not an admin cannot invite", async () => {
    const { ctx, tables } = fakeCtx(team(), { userId: "mem1" });
    await expect(run(inviteTeammate, ctx, { email: "pat@else.test" })).rejects.toMatchObject({
      code: "FORBIDDEN",
    });
    expect(tables.Invite).toEqual([]);
  });

  test("an admin's invite adds an open Member row and a sign-up Invite, under the email lock", async () => {
    const { ctx, tables, calls } = fakeCtx(team(), { userId: "admin1" });
    const result = await run(inviteTeammate, ctx, { email: " Pat@Else.test " });
    expect(result.status).toBe("invited");
    expect(tables.Member.find((m) => m.email === "pat@else.test")).toMatchObject({ role: "member" });
    expect(tables.Member.find((m) => m.email === "pat@else.test")?.userId).toBeUndefined();
    expect(tables.Invite).toMatchObject([{ email: "pat@else.test", invitedBy: "admin1" }]);
    const lock = calls.indexOf("lock:invite:pat@else.test");
    expect(calls.slice(lock)).toEqual([
      "lock:invite:pat@else.test",
      "query:Member",
      "insert:Member",
      "query:User",
      "query:Invite",
      "insert:Invite",
    ]);
  });

  test("an email on the team or already invited is reported, not added again", async () => {
    const { ctx, tables } = fakeCtx(team(), { userId: "admin1" });
    expect((await run(inviteTeammate, ctx, { email: "sam@team.test" })).status).toBe("member");
    await run(inviteTeammate, ctx, { email: "pat@else.test" });
    expect((await run(inviteTeammate, ctx, { email: "PAT@else.test" })).status).toBe("pending");
    expect(tables.Invite.length).toBe(1);
  });

  test("withdraw deletes the open Member row and the Invite", async () => {
    const { ctx, tables } = fakeCtx(team(), { userId: "admin1" });
    const { id } = await run(inviteTeammate, ctx, { email: "pat@else.test" });
    await run(withdrawInvite, ctx, { memberId: id });
    expect(tables.Member.some((m) => m.email === "pat@else.test")).toBe(false);
    expect(tables.Invite).toEqual([]);
  });

  test("withdraw refuses a member who has joined", async () => {
    const { ctx, tables } = fakeCtx(team(), { userId: "admin1" });
    await expect(run(withdrawInvite, ctx, { memberId: "m-mem1" })).rejects.toMatchObject({
      code: "NOT_FOUND",
    });
    expect(tables.Member.some((m) => m.id === "m-mem1")).toBe(true);
  });
});

describe("roles", () => {
  test("the last admin cannot be demoted", async () => {
    const { ctx, tables } = fakeCtx(team(), { userId: "admin1" });
    await expect(run(setRole, ctx, { userId: "admin1", role: "member" })).rejects.toMatchObject({
      code: "LAST_ADMIN",
    });
    expect(tables.Member.find((m) => m.id === "m-admin1")?.role).toBe("admin");
  });

  test("with two admins, one can be demoted, and the demoted one can no longer change roles", async () => {
    const { ctx, tables } = fakeCtx(team(), { userId: "admin1" });
    await run(setRole, ctx, { userId: "mem1", role: "admin" });
    expect(tables.Member.find((m) => m.id === "m-mem1")?.role).toBe("admin");
    await run(setRole, ctx, { userId: "mem1", role: "member" });
    expect(tables.Member.find((m) => m.id === "m-mem1")?.role).toBe("member");
    ctx.auth.userId = "mem1";
    await expect(run(setRole, ctx, { userId: "admin1", role: "member" })).rejects.toMatchObject({
      code: "FORBIDDEN",
    });
  });

  test("a demo teammate (no verified email) cannot become an admin", async () => {
    const { ctx, tables } = fakeCtx(
      team({
        User: [{ id: "demo1", email: "ana@demo.invalid", displayName: "Ana Demo" }],
        Member: [{ id: "m-demo1", email: "ana@demo.invalid", userId: "demo1", role: "member" }],
      }),
      { userId: "admin1" },
    );
    await expect(run(setRole, ctx, { userId: "demo1", role: "admin" })).rejects.toMatchObject({
      code: "UNVERIFIED",
    });
    expect(tables.Member.find((m) => m.id === "m-demo1")?.role).toBe("member");
    // So the owner stays the only admin and cannot step down.
    await expect(run(setRole, ctx, { userId: "admin1", role: "member" })).rejects.toMatchObject({
      code: "LAST_ADMIN",
    });
  });

  test("the role check runs under the roles lock", async () => {
    const { ctx, calls } = fakeCtx(team(), { userId: "admin1" });
    await run(setRole, ctx, { userId: "mem1", role: "admin" });
    const lock = calls.indexOf("lock:team:roles");
    expect(lock).toBeGreaterThan(-1);
    // requireAdmin reads the caller's Member row after the lock.
    expect(calls.indexOf("query:Member")).toBeGreaterThan(lock);
  });

  test("a member cannot change a role", async () => {
    const { ctx } = fakeCtx(team(), { userId: "mem1" });
    await expect(run(setRole, ctx, { userId: "mem1", role: "admin" })).rejects.toMatchObject({
      code: "FORBIDDEN",
    });
  });

  test("an unknown role is refused", async () => {
    const { ctx } = fakeCtx(team(), { userId: "admin1" });
    await expect(run(setRole, ctx, { userId: "mem1", role: "owner" })).rejects.toMatchObject({
      code: "INVALID_ARGS",
    });
  });
});

describe("removeTeammate", () => {
  test("an admin removes a member: the Member row, the User row and any invite go", async () => {
    const { ctx, tables } = fakeCtx(
      team({ Invite: [{ id: "i1", email: "sam@team.test" }] }),
      { userId: "admin1", maxLimit: 1 },
    );
    await run(removeTeammate, ctx, { userId: "mem1" });
    expect(tables.Member.map((m) => m.id)).toEqual(["m-admin1"]);
    expect(tables.User.map((u) => u.id)).toEqual(["admin1"]);
    expect(tables.Invite).toEqual([]);
  });

  test("a member cannot remove anyone, and an admin cannot remove themselves", async () => {
    const asMember = fakeCtx(team(), { userId: "mem1" });
    await expect(run(removeTeammate, asMember.ctx, { userId: "admin1" })).rejects.toMatchObject({
      code: "FORBIDDEN",
    });
    const asAdmin = fakeCtx(team(), { userId: "admin1" });
    await expect(run(removeTeammate, asAdmin.ctx, { userId: "admin1" })).rejects.toMatchObject({
      code: "INVALID_ARGS",
    });
    expect(asAdmin.tables.Member.length).toBe(2);
  });

  test("the last admin cannot be removed by a stale admin session", async () => {
    // admin2 was demoted to member; the only admin left is admin1.
    const { ctx, tables } = fakeCtx(
      team({
        User: [{ id: "admin2", email: "lee@team.test", emailVerified: VERIFIED }],
        Member: [{ id: "m-admin2", email: "lee@team.test", userId: "admin2", role: "member" }],
      }),
      { userId: "admin2" },
    );
    await expect(run(removeTeammate, ctx, { userId: "admin1" })).rejects.toMatchObject({
      code: "FORBIDDEN",
    });
    expect(tables.Member.some((m) => m.id === "m-admin1")).toBe(true);
  });
});
