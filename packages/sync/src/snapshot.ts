import type { LocalStore } from "./local-store";
import type { ChangeEvent } from "./types";

/** Track membership across pages. Only the last page defines coverage. */
export class SnapshotRows {
  private readonly seen = new Map<string, Set<string>>();

  record(changes: ChangeEvent[]): void {
    for (const change of changes) {
      let ids = this.seen.get(change.entity);
      if (!ids) this.seen.set(change.entity, (ids = new Set()));
      ids.add(change.row_id);
    }
  }

  /** Complete the last batch before the store, disk or other tabs see its cursor. */
  appendDeletes(
    batch: ChangeEvent[],
    entities: string[],
    seq: number,
    store: LocalStore,
    pending: Set<string>,
  ): void {
    for (const entity of entities) {
      const ids = this.seen.get(entity);
      for (const { id } of store.rows(entity)) {
        if (typeof id !== "string" || ids?.has(id) || pending.has(`${entity}/${id}`)) continue;
        batch.push({ entity, row_id: id, seq, kind: "delete", timestamp: "" });
      }
    }
  }
}
