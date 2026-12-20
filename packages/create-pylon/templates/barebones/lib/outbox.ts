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
