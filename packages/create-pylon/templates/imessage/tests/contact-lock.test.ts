// clearDemo deletes a contact with all of its rows. Every mutation that
// writes for one contact takes that contact's advisory lock before it reads
// the contact, so on Postgres it waits for a delete or a STOP in progress.
import { expect, test } from "bun:test";
import clearDemo from "../functions/clearDemo";
import fireReminder from "../functions/fireReminder";
import sendOwnerMessage from "../functions/sendOwnerMessage";
import setContactStatus from "../functions/setContactStatus";
import toolSaveNote from "../functions/toolSaveNote";
import toolSetReminder from "../functions/toolSetReminder";
import { ingestInbound } from "../lib/store";
import { fakeCtx } from "./fake-ctx";

type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown, args: Record<string, unknown> = {}) =>
  (def as { handler: Handler }).handler(ctx, args);

async function seed(demo: boolean, handle: string) {
  const f = fakeCtx({ IMESSAGE_TRANSPORT: "relay" });
  const db = (f.ctx as any).db;
  const contactId = await db.insert("Contact", { handle, status: "allowed", optedOut: false, demo });
  const conversationId = await db.insert("Conversation", { contactId, handle, turnState: "idle", demo });
  return { ...f, db, contactId, conversationId };
}

test("clearDemo removes a sample contact with rows added after seeding", async () => {
  const f = await seed(true, "+15125550101");
  await f.db.insert("Message", { contactId: f.contactId, conversationId: f.conversationId, demo: true });
  // Rows the owner and the assistant added later have demo: false.
  await f.db.insert("Message", { contactId: f.contactId, conversationId: f.conversationId, demo: false });
  await f.db.insert("Note", { contactId: f.contactId, text: "likes tea" });
  await f.db.insert("Reminder", { contactId: f.contactId, conversationId: f.conversationId, status: "scheduled" });
  const realContact = await f.db.insert("Contact", { handle: "+15125550102", demo: false });
  await f.db.insert("Message", { contactId: realContact, demo: false });

  const result = await run(clearDemo, f.ctx);

  expect(result.removed).toBe(6);
  expect(f.log).toContain(`lock contact:${f.contactId}`);
  for (const entity of ["Message", "Note", "Reminder", "Conversation", "Contact"]) {
    expect(f.table(entity).filter((r) => r.contactId === f.contactId || r.id === f.contactId)).toHaveLength(0);
  }
  expect(f.table("Contact").map((r) => r.id)).toEqual([realContact]);
  expect(f.table("Message")).toHaveLength(1);
});

// The lock comes before the first read of the contact row.
function lockedBeforeRead(log: string[], contactId: string) {
  const lock = log.indexOf(`lock contact:${contactId}`);
  const read = log.indexOf(`get Contact ${contactId}`);
  expect(lock).toBeGreaterThanOrEqual(0);
  expect(read).toBeGreaterThan(lock);
}

test("sendOwnerMessage locks the contact before the STOP check", async () => {
  const f = await seed(false, "+15125550103");
  await run(sendOwnerMessage, f.ctx, { conversationId: f.conversationId, text: "hello" });
  lockedBeforeRead(f.log, f.contactId);
});

test("setContactStatus locks the contact before it reads it", async () => {
  const f = await seed(false, "+15125550104");
  await run(setContactStatus, f.ctx, { contactId: f.contactId, status: "blocked" });
  lockedBeforeRead(f.log, f.contactId);
});

test("fireReminder locks the contact, then reads the reminder again", async () => {
  const f = await seed(false, "+15125550105");
  const reminderId = await f.db.insert("Reminder", {
    contactId: f.contactId,
    conversationId: f.conversationId,
    text: "call mom",
    status: "scheduled",
  });
  await run(fireReminder, f.ctx, { reminderId });
  lockedBeforeRead(f.log, f.contactId);
  const lock = f.log.indexOf(`lock contact:${f.contactId}`);
  expect(f.log.indexOf(`get Reminder ${reminderId}`, lock)).toBeGreaterThan(lock);
});

test("a note or reminder for a deleted contact is refused", async () => {
  const f = await seed(false, "+15125550106");
  await f.db.delete("Contact", f.contactId);
  const note = await run(toolSaveNote, f.ctx, { contactId: f.contactId, text: "likes tea" });
  expect(note.saved).toBe(false);
  const reminder = await run(toolSetReminder, f.ctx, {
    contactId: f.contactId,
    conversationId: f.conversationId,
    when: new Date(Date.now() + 60 * 60 * 1000).toISOString(),
    text: "call",
  });
  expect(reminder.scheduled).toBe(false);
  expect(f.table("Note")).toHaveLength(0);
  expect(f.table("Reminder")).toHaveLength(0);
});

test("an inbound text locks the existing contact before the gate reads it", async () => {
  const f = await seed(false, "+15125550107");
  await ingestInbound(
    f.ctx,
    { externalId: "relay:1", handle: "+15125550107", text: "hi", sentAt: new Date().toISOString(), service: "iMessage" },
    "relay",
  );
  lockedBeforeRead(f.log, f.contactId);
});
