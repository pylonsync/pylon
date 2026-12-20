import type { NoteRow } from "@/lib/notes";

/** A write in the sync outbox, as `useOutbox()` returns it. */
export interface OutboxWrite {
  id: string;
  kind: string;
  rowId?: string;
  data?: Record<string, unknown>;
  error?: string;
}

/** Fields that every note write sets. They do not decide which write replaces another. */
const STAMPS = ["updatedAt"];

/** The fields an update sets, without the edit time. */
function fieldsOf(write: OutboxWrite): string[] {
  return Object.keys(write.data ?? {}).filter((key) => !STAMPS.includes(key));
}

/**
 * Per op id, the fields that later writes of the same note set over that
 * write. The app keeps it on the device (`replacedStore`), so it holds after
 * a reload and in every tab. "Later" never comes from a clock: the sync
 * engine's `createdAt` is the device time, which can repeat or go back.
 */
export type Replaced = Record<string, string[]>;

/** The writes grouped by note. */
export function byNote(writes: OutboxWrite[]): Map<string, OutboxWrite[]> {
  const map = new Map<string, OutboxWrite[]>();
  for (const write of writes) {
    if (!write.rowId) continue;
    const list = map.get(write.rowId);
    if (list) list.push(write);
    else map.set(write.rowId, [write]);
  }
  return map;
}

/**
 * Records that a write of `fields` replaces those fields of each update in
 * `earlier`, the writes of the same note that were in the outbox before it.
 * Returns true when `record` changed.
 */
export function recordLaterWrite(record: Replaced, earlier: OutboxWrite[], fields: string[]): boolean {
  const set = fields.filter((field) => !STAMPS.includes(field));
  let changed = false;
  for (const write of earlier) {
    if (write.kind !== "update") continue;
    const overlap = fieldsOf(write).filter((field) => set.includes(field));
    if (overlap.length === 0) continue;
    const known = record[write.id] ?? [];
    const added = overlap.filter((field) => !known.includes(field));
    if (added.length === 0) continue;
    record[write.id] = [...known, ...added];
    changed = true;
  }
  return changed;
}

/**
 * The refused updates whose every field a later write set. A Retry of one
 * would put older text over the later write, because the sync engine sends
 * a retried write after the writes that are queued. A refused write of two
 * fields (an outbox from an older version of the app) goes once later
 * writes set both fields, in one write or in two.
 */
export function replacedFailures(failed: OutboxWrite[], record: Replaced): string[] {
  return failed
    .filter((write) => {
      const fields = fieldsOf(write);
      const later = record[write.id];
      return write.kind === "update" && fields.length > 0 && !!later && fields.every((f) => later.includes(f));
    })
    .map((write) => write.id);
}

/**
 * Arrival order of outbox writes in this tab. A write that shows up after
 * another write of the same note is later than it. Writes from other tabs
 * reach the outbox this way, and their order needs no clock.
 */
export class ArrivalOrder {
  private seen = new Set<string>();
  private started = false;

  /**
   * Records, for each write that this call sees for the first time, the
   * fields it replaces in the writes seen before. The first call only notes
   * the writes: their order is not known. Returns true when `record` changed.
   */
  observe(writes: OutboxWrite[], record: Replaced): boolean {
    const fresh = writes.filter((write) => !this.seen.has(write.id));
    let changed = false;
    if (this.started && fresh.length > 0) {
      const known = byNote(writes.filter((write) => this.seen.has(write.id)));
      for (const write of fresh) {
        if (write.kind !== "update" || !write.rowId) continue;
        const earlier = known.get(write.rowId);
        if (earlier && recordLaterWrite(record, earlier, Object.keys(write.data ?? {}))) changed = true;
      }
    }
    for (const write of fresh) this.seen.add(write.id);
    this.started = true;
    return changed;
  }
}

/** The most op ids the record keeps. Older ones go first. */
export const REPLACED_LIMIT = 500;
const REPLACED_KEY = "notes:replaced-writes";

/**
 * The record in `storage` (localStorage in the app). It reads the stored
 * value before each change, so the tabs add to the same record. Without
 * storage (private mode, a full quota) the record lasts until the tab
 * closes.
 */
export function replacedStore(storage: Pick<Storage, "getItem" | "setItem"> | null) {
  let memory: Replaced = {};
  const load = (): Replaced => {
    if (!storage) return memory;
    try {
      const value = JSON.parse(storage.getItem(REPLACED_KEY) ?? "{}") as unknown;
      return value && typeof value === "object" && !Array.isArray(value) ? (value as Replaced) : {};
    } catch {
      return memory;
    }
  };
  const save = (record: Replaced) => {
    const ids = Object.keys(record);
    const kept = ids.length > REPLACED_LIMIT ? ids.slice(ids.length - REPLACED_LIMIT) : ids;
    memory = Object.fromEntries(kept.map((id) => [id, record[id]]));
    try {
      storage?.setItem(REPLACED_KEY, JSON.stringify(memory));
    } catch {
      // The record stays in memory.
    }
  };
  return {
    load,
    /** Applies `change` to the stored record and saves it when it changed. */
    update(change: (record: Replaced) => boolean): Replaced {
      const record = load();
      if (change(record)) save(record);
      return record;
    },
  };
}

/** The queued update of `field` on `rowId` that carries the edit time `stamp`. */
export function findQueuedUpdate(
  pending: OutboxWrite[],
  rowId: string,
  field: string,
  stamp: string,
): OutboxWrite | undefined {
  return pending.find(
    (write) =>
      write.kind === "update" && write.rowId === rowId && write.data?.updatedAt === stamp && field in (write.data ?? {}),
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
