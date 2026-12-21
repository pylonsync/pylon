import { mutation } from "@pylonsync/functions";
import { SETTINGS_LOCK, requireMember } from "../lib/access";
import { ensureDemoUser } from "../lib/demo-team";
import { BRAND } from "../lib/brand";
import { SEED_TEAM, shapeSeed } from "../lib/seed";

/**
 * Fill a brand-new workspace with a realistic request queue, once.
 *
 * The app calls this after an admin signs in. It returns at once if any
 * request exists, so it is safe on every load and never duplicates the
 * demo rows or touches real data. A lock stops two first loads from seeding
 * twice.
 *
 * Requests are spread across the admin who signed in and four demo
 * teammates (SEED_TEAM, lib/demo-team.ts), who join as members. Delete this
 * function, lib/seed.ts, and the `seedWorkspace` call in app/workspace.tsx
 * once the team works for real, then remove the demo people on the Team page.
 */
export default mutation<Record<string, never>, { seeded: boolean }>({
  auth: "user",
  args: {},
  async handler(ctx) {
    const caller = await requireMember(ctx);
    // Only an admin seeds: a member's first load must not fill the queue.
    if (caller.role !== "admin") return { seeded: false };
    // The guard is "has any request", not "has the seed", so a workspace
    // whose demo rows were deleted on purpose stays empty.
    if ((await ctx.db.unsafe.query("Request", { $limit: 1 })).length > 0) return { seeded: false };
    await ctx.db.advisoryLock("seed_workspace");
    if ((await ctx.db.unsafe.query("Request", { $limit: 1 })).length > 0) return { seeded: false };

    // Every write below is demo data from the server. Member, Settings,
    // Request and Activity deny client writes; the admin check is the gate.
    const now = new Date().toISOString();
    // Position 0 is the admin who signed in; SEED_TEAM follows.
    const team: Array<{ id: string; name: string }> = [{ id: caller.userId, name: caller.name }];
    for (const person of SEED_TEAM) {
      const id = await ensureDemoUser(ctx.db, person);
      team.push({ id, name: person.name });
      const [member] = await ctx.db.unsafe.query("Member", { userId: id, $limit: 1 });
      if (!member) {
        const user = await ctx.db.unsafe.get("User", id);
        await ctx.db.unsafe.insert("Member", {
          email: String(user?.email ?? person.email),
          userId: id,
          role: "member",
          invitedBy: caller.userId,
          invitedAt: now,
          joinedAt: now,
        });
      }
    }

    await ctx.db.advisoryLock(SETTINGS_LOCK);
    if ((await ctx.db.unsafe.query("Settings", { $limit: 1 })).length === 0) {
      await ctx.db.unsafe.insert("Settings", {
        workspaceName: BRAND.name,
        updatedById: caller.userId,
        updatedAt: now,
      });
    }

    const decider = team[0];
    for (const request of shapeSeed()) {
      const requester = team[request.requester] ?? decider;
      const decided = request.row.status !== "pending";
      const id = await ctx.db.unsafe.insert("Request", {
        ...request.row,
        requesterId: requester.id,
        requesterName: requester.name,
        decidedById: decided ? decider.id : null,
        decidedByName: decided ? decider.name : null,
      });
      await ctx.db.unsafe.insert("Activity", {
        requestId: id,
        actorId: requester.id,
        actorName: requester.name,
        kind: "created",
        createdAt: request.row.createdAt,
      });
      if (request.comment) {
        const commenter = team[request.commenter] ?? decider;
        await ctx.db.unsafe.insert("Activity", {
          requestId: id,
          actorId: commenter.id,
          actorName: commenter.name,
          kind: "commented",
          text: request.comment,
          createdAt: request.commentedAt,
        });
      }
      if (decided) {
        await ctx.db.unsafe.insert("Activity", {
          requestId: id,
          actorId: decider.id,
          actorName: decider.name,
          kind: request.row.status,
          text: request.row.decisionNote,
          createdAt: request.row.decidedAt,
        });
      }
    }
    return { seeded: true };
  },
});
