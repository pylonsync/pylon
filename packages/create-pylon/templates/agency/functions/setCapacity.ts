import { mutation, v } from "@pylonsync/functions";
import { withoutNulls } from "../lib/args";
import { emailMatchesOwner } from "../lib/owner";

// setCapacity — owner-only. Set the booking window label and how many project
// slots are open (e.g. at the start of a new quarter). The update syncs to
// every open landing page, so the hero counter reflects it live. Creates the
// row if it doesn't exist yet. It changes only the fields it is sent.
export default mutation<
  { label?: string; openSlots?: number },
  { ok: boolean; openSlots: number }
>({
  auth: "user",
  args: { label: v.optional(v.string()), openSlots: v.optional(v.int()) },
  async handler(ctx, sent) {
    const args = withoutNulls(sent);
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!emailMatchesOwner(me?.email as string | undefined, ctx.env.PYLON_OWNER_EMAIL)) {
      throw ctx.error("POLICY_DENIED", "Only the owner can manage capacity.");
    }
    const patch: { label?: string; openSlots?: number } = {};
    if (args.label !== undefined) patch.label = args.label.trim().slice(0, 60);
    if (args.openSlots !== undefined) patch.openSlots = Math.max(0, Math.trunc(args.openSlots));

    await ctx.db.advisoryLock("agency_capacity");
    const cap = ((await ctx.db.unsafe.list("Capacity")) as unknown as { id: string; openSlots: number }[])[0];
    const updatedAt = new Date().toISOString();
    if (cap) {
      await ctx.db.unsafe.update("Capacity", cap.id, { ...patch, updatedAt });
    } else {
      await ctx.db.unsafe.insert("Capacity", { label: "", openSlots: 0, ...patch, updatedAt });
    }
    const openSlots = patch.openSlots ?? cap?.openSlots ?? 0;
    return { ok: true, openSlots };
  },
});
