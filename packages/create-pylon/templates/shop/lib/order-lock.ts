import type { MutationCtx } from "@pylonsync/functions";

type Ctx = Pick<MutationCtx, "db" | "error">;

/** Rows a server function reads at a time when it changes many. */
export const BATCH = 200;

export interface LockedOrder {
  id: string;
  orderGroupId: string;
  productSlug: string;
  qty: number;
  unitPriceCents: number;
  status: string;
}

/**
 * Lock every product in `slugs` for the rest of the transaction, in slug
 * order. Every function that changes stock takes its product locks through
 * here, so two of them cannot wait on each other.
 */
export async function lockProducts(ctx: Ctx, slugs: Iterable<string>): Promise<void> {
  for (const slug of [...new Set(slugs)].sort()) {
    await ctx.db.advisoryLock(`shop_product:${slug}`);
  }
}

/**
 * Lock one cart's order lines for the rest of the transaction. The webhook's
 * settle mutations and the owner's order actions all take this lock before
 * they read a line's status, so a line cannot be cancelled twice or marked
 * paid while it is being cancelled. Take it before any product lock.
 */
export async function lockOrderGroup(ctx: Ctx, orderGroupId: string): Promise<void> {
  await ctx.db.advisoryLock(`shop_order_group:${orderGroupId}`);
}

/** Lock the cart of one order line, then read the line again. */
export async function lockOrder(ctx: Ctx, orderId: string): Promise<LockedOrder> {
  // Order denies every client read. The caller's own checks are the gate.
  const first = (await ctx.db.unsafe.get("Order", orderId)) as LockedOrder | null;
  if (!first) throw ctx.error("NOT_FOUND", "Order not found.");
  await lockOrderGroup(ctx, first.orderGroupId);
  const order = (await ctx.db.unsafe.get("Order", orderId)) as LockedOrder | null;
  if (!order) throw ctx.error("NOT_FOUND", "Order not found.");
  return order;
}

/** Every line of a cart that is still "pending". The caller holds the cart lock. */
export async function pendingLines(ctx: Ctx, orderGroupId: string): Promise<LockedOrder[]> {
  const lines: LockedOrder[] = [];
  // Page by id. Stop on an empty answer only: the server can return fewer
  // rows than BATCH when its PYLON_QUERY_MAX_LIMIT is lower.
  for (let lastId = ""; ; ) {
    const page = (await ctx.db.unsafe.query("Order", {
      orderGroupId,
      status: "pending",
      id: { $gt: lastId },
      $order: { id: "asc" },
      $limit: BATCH,
    })) as unknown as LockedOrder[];
    if (page.length === 0) return lines;
    lines.push(...page);
    lastId = page[page.length - 1].id;
  }
}

/** Put `qty` units back on a product's shelf. The caller holds the product lock. */
export async function restoreStock(ctx: Ctx, slug: string, qty: number): Promise<void> {
  // Product denies client writes. The caller's own checks are the gate.
  const product = (await ctx.db.unsafe.lookup("Product", "slug", slug)) as
    | { id: string; stock: number }
    | null;
  if (product) await ctx.db.unsafe.update("Product", product.id, { stock: product.stock + qty });
}
