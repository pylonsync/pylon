// The time a request's history records an activity at.

import type { Ctx } from "./access";
import { nextUpdatedAt } from "./requests";

/**
 * The `createdAt` for a new activity on `requestId`: the clock, or just after
 * the request's latest activity when the clock is behind it. The history is
 * sorted by `createdAt`, so an activity never sorts before one recorded
 * earlier, also when the clock went back. The caller holds the
 * `request:<id>` advisory lock, so no other activity on the request is
 * written between this read and its insert.
 */
export async function nextActivityAt(ctx: Ctx, requestId: string): Promise<string> {
  const [latest] = await ctx.db.unsafe.query("Activity", {
    requestId,
    $order: { createdAt: "desc" },
    $limit: 1,
  });
  return nextUpdatedAt(latest?.createdAt as string | null | undefined, new Date());
}
