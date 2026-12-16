// The server clamps $limit to PYLON_QUERY_MAX_LIMIT, so a read can return
// fewer rows than asked for while more rows match. waitlistStats must still
// read every signup.
import { expect, test } from "bun:test";
import waitlistStats from "../functions/waitlistStats";
import { isEmail, normalizeEmail } from "../lib/email";
import { requestDemoSignups } from "../lib/seed-demo";

type Row = Record<string, unknown> & { id: string };
type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown) => (def as { handler: Handler }).handler(ctx, {});

const MAX_LIMIT = 50;

function fakeCtx(signups: number) {
  const rows: Row[] = Array.from({ length: signups }, (_, i) => ({
    id: `s${String(i).padStart(5, "0")}`,
    email: `p${i}@example.com`,
    createdAt: new Date(Date.UTC(2026, 0, 1) + i * 60_000).toISOString(),
  }));
  const query = async (_entity: string, filter: Record<string, unknown>) => {
    const after = (filter.id as { $gt?: string } | undefined)?.$gt;
    const matching = rows.filter((r) => after === undefined || r.id > after).sort((a, b) => a.id.localeCompare(b.id));
    const offset = typeof filter.$offset === "number" ? filter.$offset : 0;
    const asked = typeof filter.$limit === "number" ? filter.$limit : MAX_LIMIT;
    return matching.slice(offset, offset + Math.min(asked, MAX_LIMIT));
  };
  return {
    auth: { userId: "owner" },
    env: { PYLON_OWNER_EMAIL: "owner@example.com" },
    db: {
      get: async () => ({ id: "owner", email: "owner@example.com" }),
      unsafe: {
        query,
        list: async () => rows.slice(0, MAX_LIMIT),
      },
    },
  };
}

test("waitlistStats returns every signup when the server caps the page", async () => {
  const result = await run(waitlistStats, fakeCtx(1200));
  expect(result.authorized).toBe(true);
  expect(result.total).toBe(1200);
  expect(result.signups).toHaveLength(1200);
});

test("the email check refuses what the server's sign-up check refuses", () => {
  expect(normalizeEmail("  Ana@Example.COM ")).toBe("ana@example.com");
  for (const bad of ["", "ana", "a@b..com", "a@.com", "a@b.", "a b@c.com", "a@b@c.com", `${"x".repeat(65)}@b.com`]) {
    expect(isEmail(bad)).toBe(false);
  }
});

test("the demo seed request is quiet once seedDemo is deleted, and reports other failures", async () => {
  const missing = Object.assign(new Error("Function seedDemo is not registered"), { code: "FN_NOT_FOUND" });
  await expect(requestDemoSignups((async () => Promise.reject(missing)) as never)).resolves.toBeUndefined();
  const down = Object.assign(new Error("Server error"), { code: "INTERNAL" });
  await expect(requestDemoSignups((async () => Promise.reject(down)) as never)).rejects.toThrow("Server error");
});
