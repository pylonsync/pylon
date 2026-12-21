// Replica storage for tests: an in-memory `ReplicaPersistence` with the
// same tag rule as the IndexedDB backend, and a helper that seeds an
// IndexedDB replica.

import type { ChangeEvent, Row, SyncCursor } from "../index";
import {
  replicaOf,
  type IndexedDBPersistence,
  type ReplicaPersistence,
  type ReplicaSnapshot,
  type ReplicaTag,
  type StoredIdentity,
} from "../persistence";

export class MemoryReplica implements ReplicaPersistence {
  entities = new Map<string, Map<string, Row>>();
  cursor: SyncCursor | null = null;
  /** The stored tag. A string or `null` is a tag an older client wrote
   *  (the user only). */
  identity: StoredIdentity | string | null | undefined = undefined;
  /** Every row a commit wrote, in order. */
  savedRows: Array<[string, string]> = [];
  /** Every tag saved, in order. */
  tagSaves: ReplicaTag[] = [];
  /** Tag saves that deleted the rows. */
  clears = 0;

  /** The stored tag as `loadIdentity` returns it. */
  get tag(): StoredIdentity | undefined {
    const raw = this.identity;
    if (raw === undefined) return undefined;
    if (raw === null || typeof raw === "string") return { userId: raw };
    return { ...raw };
  }

  async open(): Promise<void> {}

  async loadSnapshot(): Promise<ReplicaSnapshot> {
    const entities: Record<string, Row[]> = {};
    for (const [entity, rows] of this.entities) entities[entity] = [...rows.values()].map((r) => ({ ...r }));
    return {
      entities,
      cursor: this.cursor && { ...this.cursor },
      hadCache: this.entities.size > 0 || this.cursor != null,
      identity: this.tag,
    };
  }

  async loadIdentity(): Promise<StoredIdentity | undefined> {
    return this.tag;
  }

  async saveTag(tag: ReplicaTag, expected: string | null, clearRows: boolean): Promise<boolean> {
    if (replicaOf(this.tag) !== expected) return false;
    if (clearRows) {
      this.entities.clear();
      this.cursor = null;
      this.clears += 1;
    }
    this.identity = { ...tag };
    this.tagSaves.push({ ...tag });
    return true;
  }

  async commit(replica: string, changes: ChangeEvent[], cursor: SyncCursor | null): Promise<boolean> {
    if (replicaOf(this.tag) !== replica) return false;
    for (const change of changes) {
      let rows = this.entities.get(change.entity);
      if (!rows) this.entities.set(change.entity, (rows = new Map()));
      if (change.kind === "delete") rows.delete(change.row_id);
      else if (change.data) {
        rows.set(change.row_id, { ...change.data });
        this.savedRows.push([change.entity, change.row_id]);
      }
    }
    if (cursor) this.cursor = { ...cursor };
    return true;
  }

  /** The stored rows of `entity`. */
  rows(entity: string): Row[] {
    return [...(this.entities.get(entity)?.values() ?? [])];
  }
}

/** Store a replica in `p` as one read for `userId` and `tenantId`. */
export async function seedReplica(
  p: IndexedDBPersistence,
  opts: {
    userId: string | null;
    tenantId?: string | null;
    rows?: Record<string, Row[]>;
    cursor?: SyncCursor | null;
  },
): Promise<void> {
  const replica = "seeded";
  const tag: ReplicaTag = { userId: opts.userId, tenantId: opts.tenantId ?? null, replica };
  if (!(await p.saveTag(tag, replicaOf(await p.loadIdentity()), true))) throw new Error("seed: tag not saved");
  const changes: ChangeEvent[] = [];
  for (const [entity, rows] of Object.entries(opts.rows ?? {})) {
    for (const row of rows) {
      changes.push({ seq: 0, entity, row_id: row.id as string, kind: "insert", data: row, timestamp: "" });
    }
  }
  if (!(await p.commit(replica, changes, opts.cursor ?? null))) throw new Error("seed: rows not saved");
}
