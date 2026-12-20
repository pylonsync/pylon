import { mutation } from "@pylonsync/functions";
import { TURN_STALE_MS } from "../lib/store";

// Every five minutes (app.ts crons):
//   - schedule releaseTurn for each turn whose worker died, so the
//     conversation can answer again and the turn's texts are marked failed;
//   - restart Sendblue delivery for conversations with messages still queued
//     or leased past expiry (the delivery job died). Relay leases need no
//     sweep: the relay's next sync picks expired ones up.
// The sweep takes no contact lock. Each release runs in its own transaction
// with one contact's lock, so it cannot deadlock with a relayApply batch that
// locks several contacts.
// Internal.
export default mutation({
  internal: true,
  args: {},
  async handler(ctx) {
    await ctx.auth.elevate({ admin: true, reason: "scheduled sweep of stuck agent turns" });
    const cutoff = new Date(Date.now() - TURN_STALE_MS).toISOString();
    const running = await ctx.db.query("Conversation", { turnState: "running", $limit: 100 });
    let releasing = 0;
    for (const conversation of running) {
      if (String(conversation.turnStartedAt ?? "") > cutoff || !conversation.turnId) continue;
      await ctx.scheduler.runAfter(0, "releaseTurn", {
        conversationId: String(conversation.id),
        turnId: String(conversation.turnId),
      });
      releasing += 1;
    }
    const stale = new Date(Date.now() - 60_000).toISOString();
    const pending = await ctx.db.query("Message", {
      status: { $in: ["queued", "leased"] },
      createdAt: { $lt: stale },
      $limit: 500,
    });
    const restart = new Set<string>();
    const nowIso = new Date().toISOString();
    for (const m of pending) {
      if (m.transport !== "sendblue" || m.direction !== "out") continue;
      if (m.status === "leased" && String(m.leaseUntil ?? "") > nowIso) continue;
      restart.add(String(m.conversationId));
    }
    for (const conversationId of restart) {
      await ctx.scheduler.runAfter(0, "deliverOutbound", { conversationId });
    }
    return { releasing, deliveriesRestarted: restart.size };
  },
});
