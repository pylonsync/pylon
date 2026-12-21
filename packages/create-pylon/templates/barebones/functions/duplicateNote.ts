import { mutation, v } from "@pylonsync/functions";
import { copyTitle, type NoteRow } from "../lib/notes";

// Copies one of the caller's notes and returns the id of the copy.
//
// The editor sends the text on screen (`title`, `body`), because the server
// can have an older version: a save can still be on its way, queued, or
// refused. Without them the copy gets the stored text.
//
// `ctx.db` (not `ctx.db.unsafe`) runs the reads and writes with the
// caller's access, so the read policy in app.ts applies. The owner check
// below refuses another user's note also when policies are not strict.
export default mutation({
  // Guests use this app, so a guest session may call it.
  auth: "guest",
  args: { id: v.string(), title: v.optional(v.string()), body: v.optional(v.string()) },
  async handler(ctx, args) {
    const userId = ctx.auth.userId;
    if (!userId) throw ctx.error("UNAUTHENTICATED", "Sign in to copy a note.");
    let note: NoteRow | null;
    try {
      note = (await ctx.db.get("Note", args.id)) as NoteRow | null;
    } catch (err) {
      // With strict policies, the read of another user's note fails here.
      if ((err as { code?: string }).code !== "POLICY_DENIED") throw err;
      note = null;
    }
    // The same answer for a missing note and another user's note, so the
    // error does not tell which ids exist.
    if (!note || note.userId !== userId) throw ctx.error("NOT_FOUND", "The note does not exist.");
    const title = args.title ?? note.title ?? "";
    const now = new Date().toISOString();
    const id = await ctx.db.insert("Note", {
      userId,
      title: copyTitle(title),
      body: args.body ?? note.body ?? "",
      pinned: false,
      createdAt: now,
      updatedAt: now,
    });
    return { id };
  },
});
