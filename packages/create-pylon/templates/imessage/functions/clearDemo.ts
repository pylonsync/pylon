import { mutation } from "@pylonsync/functions";
import { lockContact } from "../lib/store";

const BATCH = 200;
const CHILDREN = ["Message", "Note", "Reminder", "Conversation"] as const;

// Delete every sample contact (demo: true) with all of its rows, including
// texts, notes and reminders added after the samples were seeded. Owner only.
export default mutation({
  auth: "admin",
  args: {},
  async handler(ctx) {
    let removed = 0;
    // Read in batches. Each pass deletes the rows it read, so the next pass
    // starts after them. The server can return fewer rows than $limit (it
    // caps it at PYLON_QUERY_MAX_LIMIT), so only an empty batch ends a loop.
    for (;;) {
      const contacts = await ctx.db.query("Contact", { demo: true, $limit: BATCH });
      for (const found of contacts) {
        const contactId = String(found.id);
        // A send or a new note for this contact waits until the delete commits.
        await lockContact(ctx, contactId);
        if (!(await ctx.db.get("Contact", contactId))) continue;
        for (const entity of CHILDREN) {
          for (;;) {
            const rows = await ctx.db.query(entity, { contactId, $limit: BATCH });
            for (const row of rows) await ctx.db.delete(entity, String(row.id));
            removed += rows.length;
            if (rows.length === 0) break;
          }
        }
        await ctx.db.delete("Contact", contactId);
        removed += 1;
      }
      if (contacts.length === 0) break;
    }
    return { removed };
  },
});
