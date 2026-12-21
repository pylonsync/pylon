import { mutation, v } from "@pylonsync/functions";

/**
 * Archive or restore a product. An archived product takes no movements.
 *
 * A server function so it takes the product's lock: `recordMovement` checks
 * that the product is not archived under the same lock, so a movement cannot
 * land on a product in the moment it is archived.
 */
export default mutation<{ productId: string; archived: boolean }, { ok: true }>({
  auth: "user",
  args: { productId: v.id("Product"), archived: v.boolean() },
  async handler(ctx, args) {
    await ctx.db.advisoryLock(`product:${args.productId}`);
    const product = await ctx.db.get("Product", args.productId);
    if (!product) throw ctx.error("NOT_FOUND", "Product not found.");
    if (Boolean(product.archived) === args.archived) return { ok: true } as const;
    await ctx.db.update("Product", args.productId, { archived: args.archived });
    return { ok: true } as const;
  },
});
