import { describe, expect, test } from "bun:test";
import recordMovement from "../functions/recordMovement";
import removeTeammate from "../functions/removeTeammate";
import { OWNERS } from "../lib/team";
import { fakeCtx } from "./fake-ctx";

// Server functions, called with a fake ctx. `maxLimit` stands in for
// PYLON_QUERY_MAX_LIMIT, which clamps every `$limit`.

function ledger(count: number) {
  return Array.from({ length: count }, (_, index) => ({
    id: `m${String(index).padStart(5, "0")}`,
    productId: "p1",
    delta: 1,
    reason: "received",
  }));
}

describe("recordMovement", () => {
  test("sums the whole ledger when the server clamps each page", async () => {
    const { ctx } = fakeCtx(
      { Product: [{ id: "p1", name: "Lids", archived: false }], Movement: ledger(600) },
      { maxLimit: 500 },
    );
    const result = await recordMovement.handler(ctx, { productId: "p1", delta: -550, reason: "sold" });
    expect(result).toEqual({ ok: true, onHand: 50 });
  });

  test("refuses a sale past the whole ledger's level", async () => {
    const { ctx } = fakeCtx(
      { Product: [{ id: "p1", name: "Lids", archived: false }], Movement: ledger(600) },
      { maxLimit: 500 },
    );
    await expect(
      recordMovement.handler(ctx, { productId: "p1", delta: -601, reason: "sold" }),
    ).rejects.toThrow("Only 600 in stock");
  });

  test("stores the name of the person who recorded it", async () => {
    // The name stays on the movement when the person is removed from the team.
    const { ctx, tables } = fakeCtx({
      Product: [{ id: "p1", name: "Lids", archived: false }],
      User: [{ id: "u1", email: "dana@team.test", displayName: "Dana Lee" }],
    });
    await recordMovement.handler(ctx, { productId: "p1", delta: 4, reason: "received" });
    expect(tables.Movement[0]).toMatchObject({ actorId: "u1", actorName: "Dana Lee" });
  });

  test("refuses an archived product", async () => {
    const { ctx } = fakeCtx({ Product: [{ id: "p1", name: "Lids", archived: true }] });
    await expect(
      recordMovement.handler(ctx, { productId: "p1", delta: 2, reason: "received" }),
    ).rejects.toThrow("archived");
  });
});

describe("removeTeammate", () => {
  test("deletes every invite for the email when the server clamps each page", async () => {
    const invites = Array.from({ length: 7 }, (_, index) => ({ id: `i${index}`, email: "sam@team.test" }));
    const { ctx, tables } = fakeCtx(
      { User: [{ id: "u2", email: "sam@team.test" }], Invite: invites },
      { maxLimit: 3, userId: "u1" },
    );
    tables.User.push({ id: "u1", email: "owner@fixture.test" });
    // A fixed owner list, so the test does not depend on the app's own owners.
    await withOwners(["owner@fixture.test"], () => removeTeammate.handler(ctx, { userId: "u2" }));
    expect(tables.Invite).toEqual([]);
  });
});

/** Run `action` with OWNERS set to `owners`, then put the app's list back. */
async function withOwners<T>(owners: string[], action: () => Promise<T>): Promise<T> {
  const saved = [...OWNERS];
  OWNERS.splice(0, OWNERS.length, ...owners);
  try {
    return await action();
  } finally {
    OWNERS.splice(0, OWNERS.length, ...saved);
  }
}
