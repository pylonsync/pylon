import { mutation, v } from "@pylonsync/functions";
import { nextNumber } from "../lib/billing";

const BATCH = 200;

/**
 * Open a draft invoice with the next number in the series.
 *
 * The number is allocated SERVER-side from the existing rows rather than by a
 * stored counter or by the client: a counter in a synced replica is a race, and
 * two drafts sharing a number is the kind of thing an accountant finds later.
 * `number` is unique in the schema, so a genuine collision fails loudly instead
 * of producing duplicate paperwork.
 */
export default mutation<
  { clientId?: string; taxRateBps?: number; dueInDays?: number },
  { ok: true; id: string; number: string }
>({
  auth: "user",
  args: {
    clientId: v.optional(v.id("Client")),
    taxRateBps: v.optional(v.number()),
    dueInDays: v.optional(v.number()),
  },
  async handler(ctx, args) {
    // Two drafts made at the same moment would read the same highest number.
    await ctx.db.advisoryLock("invoice-number");
    const now = new Date();
    const year = now.getUTCFullYear();
    const numbers: string[] = [];
    // deleteDraft takes the same lock, so no row moves between pages. The
    // server can return fewer rows than $limit, so only an empty page ends.
    for (let offset = 0; ; ) {
      const rows = (await ctx.db.query("Invoice", {
        number: { $like: `INV-${year}-` },
        $order: { number: "asc" },
        $limit: BATCH,
        $offset: offset,
      })) as Array<{ number?: string }>;
      if (rows.length === 0) break;
      for (const row of rows) numbers.push(String(row.number ?? ""));
      offset += rows.length;
    }
    const number = nextNumber(numbers, year);

    const dueInDays = Number.isFinite(args.dueInDays) ? Number(args.dueInDays) : 30;
    const due = new Date(now.getTime() + dueInDays * 86_400_000);

    // The Invoice policy denies client inserts, so every invoice starts here
    // as a draft with a server-allocated number.
    const id = await ctx.db.unsafe.insert("Invoice", {
      number,
      clientId: args.clientId ?? null,
      status: "draft",
      // Basis points, integer — a percentage typed as 8.75 becomes 875 upstream.
      taxRateBps: Math.max(0, Math.round(Number(args.taxRateBps) || 0)),
      issueDate: now.toISOString(),
      dueDate: due.toISOString(),
      ownerId: ctx.auth.userId,
      createdAt: now.toISOString(),
      updatedAt: now.toISOString(),
    });

    return { ok: true, id: id as string, number } as const;
  },
});
