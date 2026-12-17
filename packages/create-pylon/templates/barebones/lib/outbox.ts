import type { NoteRow } from "@/lib/notes";

/** A write in the sync outbox, as `useOutbox()` returns it. */
export interface OutboxWrite {
  id: string;
  kind: string;
  rowId?: string;
  data?: Record<string, unknown>;
  error?: string;
}

/** Fields that every note write sets. They do not decide which write is newer. */
const STAMPS = ["updatedAt"];

/**
 * The failed updates of a note that a later write replaces: each one sets
 * only `fields` (and the edit time). A Retry of one of them would put older
 * text over the later write.
 */
export function supersededWrites(failed: OutboxWrite[], rowId: string, fields: string[]): string[] {
  return failed
    .filter((write) => write.kind === "update" && write.rowId === rowId)
    .filter((write) => {
      const keys = Object.keys(write.data ?? {}).filter((key) => !STAMPS.includes(key));
      return keys.length > 0 && keys.every((key) => fields.includes(key));
    })
    .map((write) => write.id);
}

/** The queued update of `rowId` that carries the edit time `stamp`, or undefined. */
export function findQueuedUpdate(pending: OutboxWrite[], rowId: string, stamp: string): OutboxWrite | undefined {
  return pending.find(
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
