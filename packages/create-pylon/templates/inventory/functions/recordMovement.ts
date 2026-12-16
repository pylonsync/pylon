import { mutation, v } from "@pylonsync/functions";
import { reasonAllows } from "../lib/stock";

const PAGE = 1000;

/**
 * Append a stock movement.
 *
 * This is the ONLY way stock changes. There is no quantity column to update —
 * on-hand is the sum of these rows — so two people receiving the same delivery
 * produce two rows and the correct total, instead of racing on a counter and
 * losing units.
 *
 * The reason has to agree with the direction: a "Sold" that ADDS stock is a
 * mis-click, and letting it through makes the ledger untrustworthy, which is
 * the only thing the ledger has going for it.
 *
 * Issuing more than you hold is refused. Negative stock is always either a
 * miscount or a mistake, and silently recording it turns one error into a
 * valuation that quietly lies. Correct with a "Stock count" movement instead.
 *
 * The product's lock makes two movements on one product run one after the
 * other, so two sales cannot both pass the stock check on the same units.
 */
export default mutation<
  { productId: string; delta: number; reason: string; note?: string },
  { ok: true; onHand: number }
>({
  auth: "user",
  args: {
    productId: v.id("Product"),
    delta: v.number(),
    reason: v.string(),
    note: v.optional(v.string()),
  },
  async handler(ctx, args) {
    // Whole units only — half a physical thing is a unit-of-measure mistake.
    const delta = Math.trunc(Number(args.delta) || 0);
    if (delta === 0) {
      throw ctx.error("INVALID_ARGS", "A movement has to change the count.");
    }
    if (!reasonAllows(args.reason, delta)) {
      throw ctx.error(
        "INVALID_ARGS",
        `"${args.reason}" can't move stock in that direction.`,
      );
    }

    await ctx.db.advisoryLock(`product:${args.productId}`);
    const product = await ctx.db.get("Product", args.productId);
    if (!product) throw ctx.error("NOT_FOUND", "Product not found.");
    if (product.archived) {
      throw ctx.error("INVALID_ARGS", "The product is archived. Restore it to record a movement.");
    }

    // On-hand is the sum of every movement. A query without $limit stops at
    // the default limit, so read the ledger in pages.
    let current = 0;
    for (let offset = 0; ; offset += PAGE) {
      const rows = await ctx.db.query("Movement", {
        productId: args.productId,
        $order: { id: "asc" },
        $limit: PAGE,
        $offset: offset,
      });
      for (const row of rows) {
        const value = Number(row.delta);
        if (Number.isFinite(value)) current += Math.trunc(value);
      }
      if (rows.length < PAGE) break;
    }

    // A "count" movement is the correction mechanism, so it's allowed to go
    // wherever the shelf actually is.
    if (args.reason !== "count" && current + delta < 0) {
      throw ctx.error(
        "INSUFFICIENT_STOCK",
        `Only ${current} in stock — record a stock count if the shelf disagrees.`,
      );
    }

    // The Movement policy denies client inserts, so this uses the server-trust
    // surface. The checks above are the gate.
    await ctx.db.unsafe.insert("Movement", {
      productId: args.productId,
      delta,
      reason: args.reason,
      note: args.note?.trim() || null,
      actorId: ctx.auth.userId,
      createdAt: new Date().toISOString(),
    });

    return { ok: true, onHand: current + delta } as const;
  },
});
