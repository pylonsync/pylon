import { mutation, v } from "@pylonsync/functions";
import { hashClaimCode } from "../lib/claim";
import { isGuestId } from "../lib/chat";

const BATCH = 200;

// Move a guest's conversations to the signed-in account. The code comes from
// `prepareGuestClaim`, which only the guest session could call, so holding it
// proves the caller was that guest. Each code works once.
export default mutation({
  auth: "user",
  args: { code: v.string() },
  async handler(ctx, args) {
    const userId = ctx.auth.userId;
    if (!/^[0-9a-f]{64}$/.test(args.code)) return { moved: 0 };

    // GuestClaim is server-only; the row is looked up by the code's hash.
    const [claim] = (await ctx.db.unsafe.query("GuestClaim", {
      codeHash: await hashClaimCode(args.code),
      $limit: 1,
    })) as { id: string; guestId: string; expiresAt: string }[];
    if (!claim) return { moved: 0 };
    await ctx.db.unsafe.delete("GuestClaim", claim.id);
    if (Date.parse(claim.expiresAt) < Date.now() || !isGuestId(claim.guestId)) return { moved: 0 };

    // Reassigns rows owned by the guest id the claim proved. Owner fields are
    // readonly to clients; this server-side update is the one path that
    // changes them. Each update moves the row off the guest id, so the next
    // batch starts after it. A query without $limit stops at the default limit.
    let moved = 0;
    for (;;) {
      const convos = (await ctx.db.unsafe.query("Conversation", {
        userId: claim.guestId,
        $limit: BATCH,
      })) as { id: string }[];
      for (const found of convos) {
        // Serializes with the guest's own writes to the conversation
        // (_beginTurn, deleteConversation), which check the owner after the
        // same lock.
        await ctx.db.advisoryLock(`conversation:${found.id}`);
        const convo = (await ctx.db.unsafe.get("Conversation", found.id)) as { userId: string } | null;
        if (convo?.userId !== claim.guestId) continue;
        await ctx.db.unsafe.update("Conversation", found.id, { userId });
        moved += 1;
        for (;;) {
          const rows = (await ctx.db.unsafe.query("Message", {
            conversationId: found.id,
            userId: claim.guestId,
            $limit: BATCH,
          })) as { id: string }[];
          for (const row of rows) await ctx.db.unsafe.update("Message", row.id, { userId });
          if (rows.length < BATCH) break;
        }
      }
      if (convos.length < BATCH) break;
    }
    return { moved };
  },
});
