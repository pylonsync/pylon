import { mutation, type DbReader } from "@pylonsync/functions";
import { SEED_COUNT_CAP, SEED_TEAM, shapeSeed, type SeedHolds } from "../lib/seed";
import { ensureDemoUser } from "../lib/demo-team";

/** Whether the workspace holds any company, contact or deal, whoever owns
 *  it. */
async function hasRecords(db: DbReader): Promise<boolean> {
  for (const entity of ["Company", "Contact", "Deal"]) {
    // Server read: under strict function policies `ctx.db` sees only the
    // caller's rows, and a per-rep policy would then seed the workspace again.
    if ((await db.unsafe.query(entity, { $limit: 1 })).length > 0) return true;
  }
  return false;
}

/**
 * The companies, contacts and deals the caller's replica gets, up to
 * SEED_COUNT_CAP of each. `READABLE` is the same rule as `allowRead` in
 * app.ts: every row. Function reads do not apply read policies, so a
 * stricter `allowRead` must change `READABLE` too (see the README).
 */
const READABLE = (_userId: string): Record<string, unknown> => ({});

async function readableHolds(db: DbReader, userId: string): Promise<SeedHolds> {
  const count = async (entity: string) =>
    (await db.query(entity, { ...READABLE(userId), $limit: SEED_COUNT_CAP })).length;
  return { companies: await count("Company"), contacts: await count("Contact"), deals: await count("Deal") };
}

/**
 * Fill a brand-new workspace with a realistic pipeline, once.
 *
 * The client calls this after sign-in. It writes nothing if any company,
 * contact or deal already exists, so it is safe to call on every load and
 * never duplicates the fixtures or touches real data. An advisory lock stops
 * two first loads from seeding twice. The answer says how many rows the
 * caller can read (`holds`): the client waits until its replica has them.
 *
 * Deals are spread across the person who signed in and four demo teammates
 * (see SEED_TEAM and lib/demo-team.ts). Delete this function,
 * lib/seed.ts, and the `seedWorkspace` call in app/workspace.tsx once the
 * workspace has real customers, then delete the demo users.
 */
export default mutation<Record<string, never>, { seeded: boolean; holds: SeedHolds }>({
  auth: "user",
  args: {},
  async handler(ctx) {
    // The guard is "has anything at all", not "has the seed", so a workspace
    // whose demo rows were deleted on purpose stays deleted.
    if (await hasRecords(ctx.db)) return { seeded: false, holds: await readableHolds(ctx.db, ctx.auth.userId) };
    await ctx.db.advisoryLock("crm_seed_workspace");
    if (await hasRecords(ctx.db)) return { seeded: false, holds: await readableHolds(ctx.db, ctx.auth.userId) };

    const seed = shapeSeed();
    const me = ctx.auth.userId;

    // Position 0 is the person who signed in; SEED_TEAM follows.
    const owners: Array<string | null> = [me];
    for (const person of SEED_TEAM) owners.push(await ensureDemoUser(ctx.db, person));

    const companyIds = new Map<string, string>();
    for (const [index, company] of seed.companies.entries()) {
      const id = await ctx.db.insert("Company", {
        ...company.row,
        ownerId: owners[index % owners.length],
      });
      companyIds.set(company.key, id as string);
    }

    const contactIds = new Map<string, string>();
    for (const [index, contact] of seed.contacts.entries()) {
      const id = await ctx.db.insert("Contact", {
        ...contact.row,
        companyId: companyIds.get(contact.company) ?? null,
        ownerId: owners[index % owners.length],
      });
      contactIds.set(String(contact.row.name), id as string);
    }

    const dealIds = new Map<string, { id: string; owner: string | null }>();
    for (const deal of seed.deals) {
      const owner = owners[deal.owner] ?? me;
      const id = await ctx.db.insert("Deal", {
        ...deal.row,
        companyId: companyIds.get(deal.company) ?? null,
        contactId: contactIds.get(deal.contact) ?? null,
        ownerId: owner,
      });
      dealIds.set(deal.title, { id: id as string, owner });
    }

    // Activity on a deal is logged by the deal's owner.
    for (const activity of seed.activities) {
      const deal = dealIds.get(activity.deal);
      await ctx.db.insert("Activity", {
        ...activity.row,
        dealId: deal?.id ?? null,
        ownerId: deal?.owner ?? me,
      });
    }

    return { seeded: true, holds: await readableHolds(ctx.db, ctx.auth.userId) };
  },
});
