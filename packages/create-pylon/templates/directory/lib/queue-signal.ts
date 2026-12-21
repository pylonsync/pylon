// The review queue's change signal. Submission rows are private, so the
// dashboard cannot watch them live. Every function that adds or decides a
// submission calls touchQueue in the same transaction. The dashboard watches
// the one QueueSignal row and loads the queue again when `version` changes.
// The row holds no PII: only a number and a time.

export interface QueueSignalDb {
  advisoryLock(key: string): Promise<void>;
  list(entity: string): Promise<unknown[]>;
  insert(entity: string, data: Record<string, unknown>): Promise<unknown>;
  update(entity: string, id: string, data: Record<string, unknown>): Promise<unknown>;
}

export async function touchQueue(db: QueueSignalDb): Promise<void> {
  // One writer at a time, so two first writes do not make two rows.
  await db.advisoryLock("directory_queue_signal");
  const row = (await db.list("QueueSignal"))[0] as { id: string; version: number } | undefined;
  const updatedAt = new Date().toISOString();
  if (row) await db.update("QueueSignal", row.id, { version: row.version + 1, updatedAt });
  else await db.insert("QueueSignal", { version: 1, updatedAt });
}
