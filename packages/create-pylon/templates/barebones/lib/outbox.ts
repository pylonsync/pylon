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

/** Longest text `sentText` shows in full. */
const PREVIEW_LENGTH = 60;

/**
 * The text a refused change sends, so two refused changes to one note can be
 * told apart: "Title: …" or "Text: …" for an update, and the text of a note
 * that a restore creates again. A longer text shows its length, its start and
 * its end. Null for a write that sends no text (a new empty note, a delete, a
 * pin).
 */
export function sentText(write: OutboxWrite): string | null {
  const body = typeof write.data?.body === "string" ? (write.data.body as string) : null;
  const title = typeof write.data?.title === "string" ? (write.data.title as string) : null;
  let label: string;
  let raw: string;
  if (write.kind === "insert" && body !== null && body.trim() !== "") {
    label = "Text";
    raw = body;
  } else if (write.kind === "update" && body !== null) {
    label = "Text";
    raw = body;
  } else if (write.kind === "update" && title !== null) {
    label = "Title";
    raw = title;
  } else {
    return null;
  }
  const text = raw.replace(/\s+/g, " ").trim();
  if (text.length <= PREVIEW_LENGTH) return `${label}: “${text}”`;
  const head = text.slice(0, PREVIEW_LENGTH / 2).trimEnd();
  const tail = text.slice(text.length - PREVIEW_LENGTH / 2).trimStart();
  return `${label}, ${text.length} characters: “${head} … ${tail}”`;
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
