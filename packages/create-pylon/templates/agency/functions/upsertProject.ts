import { mutation, v } from "@pylonsync/functions";
import { withoutNulls } from "../lib/args";
import { emailMatchesOwner } from "../lib/owner";
import { slugify, type ProjectRow } from "../lib/agency";

// upsertProject — owner-only. Create a new case study, or edit one (pass `id`).
// An edit changes only the fields it sends, so a field another tab changed
// stays as it is. Projects are public-read, so the change shows on the
// dashboard's live `db.useQuery("Project")` at once, and on the marketing site
// on its next render. The slug comes from the title (or an explicit slug) and
// is made unique here, because a unique index backs it.
type Args = {
  id?: string;
  title?: string;
  slug?: string;
  client?: string;
  summary?: string;
  year?: string;
  tags?: string;
  selected?: boolean;
  published?: boolean;
  order?: number;
  challenge?: string;
  approach?: string;
  outcome?: string;
  liveUrl?: string;
};

const clip = (s: string | undefined, max: number): string | null =>
  s != null && s.trim().length > 0 ? s.trim().slice(0, max) : null;

export default mutation<Args, { ok: boolean; id: string; slug: string }>({
  auth: "user",
  args: {
    id: v.optional(v.string()),
    title: v.optional(v.string()),
    slug: v.optional(v.string()),
    client: v.optional(v.string()),
    summary: v.optional(v.string()),
    year: v.optional(v.string()),
    tags: v.optional(v.string()),
    selected: v.optional(v.boolean()),
    published: v.optional(v.boolean()),
    order: v.optional(v.int()),
    challenge: v.optional(v.string()),
    approach: v.optional(v.string()),
    outcome: v.optional(v.string()),
    liveUrl: v.optional(v.string()),
  },
  async handler(ctx, sent) {
    const args = withoutNulls(sent);
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!emailMatchesOwner(me?.email as string | undefined, ctx.env.PYLON_OWNER_EMAIL)) {
      throw ctx.error("POLICY_DENIED", "Only the owner can manage projects.");
    }
    const title = args.title?.trim();
    if (title !== undefined && (title.length < 1 || title.length > 120)) {
      throw ctx.error("INVALID_ARGS", "A project title is required (up to 120 chars).");
    }
    if (!args.id && title === undefined) {
      throw ctx.error("INVALID_ARGS", "A project title is required (up to 120 chars).");
    }

    await ctx.db.advisoryLock("agency_projects");
    const all = (await ctx.db.unsafe.list("Project")) as unknown as ProjectRow[];
    const existing = args.id ? all.find((p) => p.id === args.id) : undefined;
    if (args.id && !existing) throw ctx.error("NOT_FOUND", "Project not found.");

    // Only the fields the caller sent. A new project gets defaults for the rest.
    const patch: Record<string, unknown> = {};
    if (title !== undefined || args.slug !== undefined) {
      // Resolve a unique slug, skipping the row being edited.
      const base = slugify(args.slug || title || existing?.title || "") || "project";
      let slug = base;
      let n = 2;
      while (all.some((p) => p.slug === slug && p.id !== args.id)) slug = `${base}-${n++}`;
      patch.slug = slug;
    }
    if (title !== undefined) patch.title = title;
    if (args.client !== undefined) patch.client = clip(args.client, 120) ?? "";
    if (args.summary !== undefined) patch.summary = clip(args.summary, 300) ?? "";
    if (args.year !== undefined) patch.year = clip(args.year, 12);
    if (args.tags !== undefined) patch.tags = clip(args.tags, 200);
    if (args.selected !== undefined) patch.selected = args.selected;
    if (args.published !== undefined) patch.published = args.published;
    if (args.order !== undefined) patch.order = Math.trunc(args.order);
    if (args.challenge !== undefined) patch.challenge = clip(args.challenge, 2000);
    if (args.approach !== undefined) patch.approach = clip(args.approach, 2000);
    if (args.outcome !== undefined) patch.outcome = clip(args.outcome, 2000);
    if (args.liveUrl !== undefined) patch.liveUrl = clip(args.liveUrl, 400);

    if (existing) {
      if (Object.keys(patch).length > 0) await ctx.db.unsafe.update("Project", existing.id, patch);
      return { ok: true, id: existing.id, slug: (patch.slug as string | undefined) ?? existing.slug };
    }

    const id = await ctx.db.unsafe.insert("Project", {
      client: "",
      summary: "",
      selected: false,
      published: true,
      order: 0,
      ...patch,
      createdAt: new Date().toISOString(),
    });
    return { ok: true, id, slug: patch.slug as string };
  },
});
