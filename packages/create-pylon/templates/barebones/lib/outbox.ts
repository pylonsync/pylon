import type { NoteRow } from "@/lib/notes";

/** A write in the sync outbox, as `useOutbox()` returns it. */
export interface OutboxWrite {
  id: string;
  kind: string;
  rowId?: string;
  data?: Record<string, unknown>;
  /** When the write was made, in ms. A Retry keeps the time of the first write. */
  createdAt?: number;
  error?: string;
}

/** Fields that every note write sets. They do not decide which write is newer. */
const STAMPS = ["updatedAt"];

/** The fields an update sets, without the edit time. */
function fieldsOf(write: OutboxWrite): string[] {
  return Object.keys(write.data ?? {}).filter((key) => !STAMPS.includes(key));
}

/** True when `later` sets every field that the update `earlier` sets, on the same note. */
function covers(later: { rowId?: string; kind: string; fields: string[] }, earlier: OutboxWrite): boolean {
  if (later.kind !== "update" || earlier.kind !== "update" || later.rowId !== earlier.rowId) return false;
  const fields = fieldsOf(earlier);
  return fields.length > 0 && fields.every((field) => later.fields.includes(field));
}

/**
 * The failed updates that a later write in the outbox replaces: a write of
 * the same note, made later, that sets every field the failed one set. The
 * later write can be queued or failed. A Retry of a replaced write would put
 * older text over the later write, because the sync engine sends a retried
 * write after the writes that are queued.
 *
 * It reads only the outbox, which the sync engine keeps on the device, so
 * the result is the same after a reload.
 */
export function replacedFailures(outbox: { pending: OutboxWrite[]; failed: OutboxWrite[] }): string[] {
  const all = [...outbox.pending, ...outbox.failed];
  return outbox.failed
    .filter((write) =>
      all.some(
        (later) =>
          later.id !== write.id &&
          (later.createdAt ?? 0) > (write.createdAt ?? 0) &&
          covers({ rowId: later.rowId, kind: later.kind, fields: fieldsOf(later) }, write),
      ),
    )
    .map((write) => write.id);
}

/**
 * The queued updates in `pending` that a new write of `fields` on `rowId`
 * replaces. `pending` is the queue as it was before the new write was made.
 * The server can refuse one of them after it applied the new write, when the
 * new write is no longer in the outbox; the caller dismisses such a failure.
 */
export function replacedQueued(pending: OutboxWrite[], rowId: string, fields: string[]): string[] {
  return pending.filter((write) => covers({ rowId, kind: "update", fields }, write)).map((write) => write.id);
}

/**
 * The writes for one save: one per changed field, each with the edit time
 * `stamp`. A later save of one field then replaces a refused write of that
 * field and leaves a refused write of the other field.
 */
export function saveWrites(patch: Record<string, unknown>, stamp: string): Record<string, unknown>[] {
  return Object.entries(patch).map(([field, value]) => ({ [field]: value, updatedAt: stamp }));
}

/** The queued updates of `rowId` that carry the edit time `stamp`. */
export function findQueuedUpdates(pending: OutboxWrite[], rowId: string, stamp: string): OutboxWrite[] {
  return pending.filter(
    (write) => write.kind === "update" && write.rowId === rowId && write.data?.updatedAt === stamp,
  );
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
