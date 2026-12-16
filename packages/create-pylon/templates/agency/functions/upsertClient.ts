import { mutation, v } from "@pylonsync/functions";
import { withoutNulls } from "../lib/args";
import { emailMatchesOwner } from "../lib/owner";
import { isEmailAddress, type ClientRow } from "../lib/agency";

// upsertClient — owner-only. Create a CRM contact or edit one (pass `id`). An
// edit changes only the fields it sends. When
// a client's name or company changes, any invoice that referenced it keeps its
// denormalized `clientName` from when it was issued — invoices are a financial
// record and shouldn't silently rewrite themselves; the link by `clientId`
// still resolves for navigation.
type Args = {
  id?: string;
  name?: string;
  company?: string;
  email?: string;
  phone?: string;
  status?: string;
  notes?: string;
};

const STATUSES = new Set(["prospect", "active", "past"]);
const clip = (s: string | undefined, max: number): string | null =>
  s != null && s.trim().length > 0 ? s.trim().slice(0, max) : null;

export default mutation<Args, { ok: boolean; id: string }>({
  auth: "user",
  args: {
    id: v.optional(v.string()),
    name: v.optional(v.string()),
    company: v.optional(v.string()),
    email: v.optional(v.string()),
    phone: v.optional(v.string()),
    status: v.optional(v.string()),
    notes: v.optional(v.string()),
  },
  async handler(ctx, sent) {
    const args = withoutNulls(sent);
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!emailMatchesOwner(me?.email as string | undefined, ctx.env.PYLON_OWNER_EMAIL)) {
      throw ctx.error("POLICY_DENIED", "Only the owner can manage clients.");
    }
    const name = args.name?.trim();
    if ((name === undefined && !args.id) || (name !== undefined && (name.length < 1 || name.length > 120))) {
      throw ctx.error("INVALID_ARGS", "A client name is required (up to 120 chars).");
    }
    const email = args.email === undefined ? undefined : clip(args.email, 254);
    if (email && !isEmailAddress(email)) {
      throw ctx.error("INVALID_ARGS", "Enter a valid email address.");
    }
    if (args.status !== undefined && !STATUSES.has(args.status.trim())) {
      throw ctx.error("INVALID_ARGS", "Status must be prospect, active, or past.");
    }

    // Only the fields the caller sent. A new client gets defaults for the rest.
    const patch: Record<string, unknown> = {};
    if (name !== undefined) patch.name = name;
    if (args.company !== undefined) patch.company = clip(args.company, 160);
    if (email !== undefined) patch.email = email;
    if (args.phone !== undefined) patch.phone = clip(args.phone, 40);
    if (args.status !== undefined) patch.status = args.status.trim();
    if (args.notes !== undefined) patch.notes = clip(args.notes, 2000);

    if (args.id) {
      // The owner check above is the gate. The policy denies client reads.
      const existing = (await ctx.db.unsafe.get("Client", args.id)) as ClientRow | null;
      if (!existing) throw ctx.error("NOT_FOUND", "Client not found.");
      if (Object.keys(patch).length > 0) await ctx.db.unsafe.update("Client", args.id, patch);
      return { ok: true, id: args.id };
    }

    const id = await ctx.db.unsafe.insert("Client", {
      status: "prospect",
      ...patch,
      createdAt: new Date().toISOString(),
    });
    return { ok: true, id };
  },
});
