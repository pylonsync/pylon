import { mutation, v } from "@pylonsync/functions";
import { ABANDONED_TURN_DETAIL, failTurnTexts, lockContact, toConversation, TURN_STALE_MS } from "../lib/store";

// Release one abandoned turn: fail its texts and set the conversation idle so
// it can answer again. Scheduled by the sweep, one conversation per call, so
// each transaction holds one contact lock. Internal.
export default mutation({
  internal: true,
  auth: "admin",
  args: { conversationId: v.string(), turnId: v.string() },
  async handler(ctx, args) {
    const found = await ctx.db.get("Conversation", args.conversationId);
    if (!found) return { released: false };
    // beginTurn and finishTurn take the same lock, so the turn cannot change
    // while this releases it. Read the conversation again under it.
    await lockContact(ctx, String(found.contactId));
    const row = await ctx.db.get("Conversation", args.conversationId);
    if (!row) return { released: false };
    const conversation = toConversation(row);
    const cutoff = new Date(Date.now() - TURN_STALE_MS).toISOString();
    // A newer claim replaced the turn, or a finisher closed it.
    if (conversation.turnState !== "running" || conversation.turnId !== args.turnId) {
      return { released: false };
    }
    if ((conversation.turnStartedAt ?? "") > cutoff) return { released: false };
    await failTurnTexts(ctx, conversation.id, args.turnId, ABANDONED_TURN_DETAIL);
    await ctx.db.update("Conversation", conversation.id, {
      turnState: "idle",
      turnId: null,
      turnStartedAt: null,
      lastError: "A reply timed out",
      lastErrorAt: new Date().toISOString(),
    });
    return { released: true };
  },
});
