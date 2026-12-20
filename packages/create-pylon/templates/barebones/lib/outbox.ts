import type { NoteRow } from "@/lib/notes";

/** A write in the sync outbox, as `useOutbox()` returns it. */
export interface OutboxWrite {
  id: string;
  kind: string;
  rowId?: string;
  data?: Record<string, unknown>;
  error?: string;
}

/**
 * The op id of the update of note `rowId` that a call queued: the one that
 * is in `pending` and not in `before`, the op ids queued before the call.
 * `db.update` queues its write before its first await, so read `before`
 * just before the call and `pending` just after it.
 */
export function queuedBy(before: ReadonlySet<string>, pending: OutboxWrite[], rowId: string): string | undefined {
  return pending.find((write) => write.kind === "update" && write.rowId === rowId && !before.has(write.id))?.id;
}

/** Longest text `sentText` shows in full, in characters. */
const PREVIEW_LENGTH = 60;

/** The text a write sends, and its label: the body or title of an update,
 *  or the body of a note that a restore creates again. */
function sentField(write: OutboxWrite): { label: "Text" | "Title"; text: string } | null {
  const body = typeof write.data?.body === "string" ? (write.data.body as string) : null;
  const title = typeof write.data?.title === "string" ? (write.data.title as string) : null;
  if (write.kind === "insert" && body !== null && body.trim() !== "") return { label: "Text", text: body };
  if (write.kind === "update" && body !== null) return { label: "Text", text: body };
  if (write.kind === "update" && title !== null) return { label: "Title", text: title };
  return null;
}

/**
 * The text a refused change sends, so two refused changes to one note can be
 * told apart: "Title: …" or "Text: …". A longer text shows its length, its
 * start and its end; `fullText` gives all of it. Null for a write that sends
 * no text (a new empty note, a delete, a pin).
 */
export function sentText(write: OutboxWrite): string | null {
  const field = sentField(write);
  if (!field) return null;
  // Array.from splits by character, so an emoji is never cut in half.
  const chars = Array.from(field.text.replace(/\s+/g, " ").trim());
  if (chars.length <= PREVIEW_LENGTH) return `${field.label}: “${chars.join("")}”`;
  const head = chars.slice(0, PREVIEW_LENGTH / 2).join("").trimEnd();
  const tail = chars.slice(chars.length - PREVIEW_LENGTH / 2).join("").trimStart();
  return `${field.label}, ${Array.from(field.text).length} characters: “${head} … ${tail}”`;
}

/** The whole text of a refused change when `sentText` shortens it, else null. */
export function fullText(write: OutboxWrite): string | null {
  const field = sentField(write);
  if (!field) return null;
  return Array.from(field.text.replace(/\s+/g, " ").trim()).length > PREVIEW_LENGTH ? field.text : null;
}

/** A short name for a refused write: what it did, and to which note. */
export function describeWrite(write: OutboxWrite, notes: NoteRow[]): string {
  const note = notes.find((n) => n.id === write.rowId);
  const sent = typeof write.data?.title === "string" ? (write.data.title as string) : undefined;
  const name = (sent ?? note?.title ?? "").trim() || "Untitled";
  if (write.kind === "insert") return `New note “${name}”`;
  if (write.kind === "delete") return `Delete of “${name}”`;
  if (write.kind === "update" && typeof write.data?.pinned === "boolean") {
    return `${write.data.pinned ? "Pin" : "Unpin"} of “${name}”`;
  }
  if (write.kind === "update") return `Change to “${name}”`;
  return `Change to “${name}”`;
}
