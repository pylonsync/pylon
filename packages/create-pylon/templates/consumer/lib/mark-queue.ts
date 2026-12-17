/** A like or a save. */
export type MarkKind = "Like" | "Save";

/** The state the person asked for, keyed `Like:<postId>` or `Save:<postId>`. */
export type PendingMarks = ReadonlyMap<string, boolean>;

/** How long a done request holds its state while the rows catch up. */
export const HOLD_MS = 10_000;

/**
 * Like/unlike and save/unsave requests, one at a time for each post and kind.
 * A request starts after the one before it ends, so the server applies the
 * taps in order and the last tap sets the final state.
 *
 * `pending()` gives the state the last tap asked for. The screens show it in
 * place of the synced rows, and the next tap toggles from it. A state stays
 * pending:
 *
 * - while its requests run;
 * - after they succeed, until `release` sees the synced rows agree, or
 *   `HOLD_MS` passes. The rows can arrive after the response.
 *
 * A failed last request removes the pending state, so the screens show the
 * synced rows again.
 *
 * `subscribe` and `version` let React read the pending states with
 * `useSyncExternalStore`.
 */
export function createMarkQueue(
  send: (kind: MarkKind, postId: string, on: boolean) => Promise<unknown>,
  { holdMs = HOLD_MS }: { holdMs?: number } = {},
) {
  const tails = new Map<string, Promise<unknown>>();
  let pending = new Map<string, boolean>();
  const timers = new Map<string, ReturnType<typeof setTimeout>>();
  const listeners = new Set<() => void>();
  let version = 0;

  function changed(next: Map<string, boolean>) {
    pending = next;
    version += 1;
    for (const listener of listeners) listener();
  }

  function stopTimer(key: string) {
    clearTimeout(timers.get(key));
    timers.delete(key);
  }

  function drop(key: string) {
    stopTimer(key);
    if (!pending.has(key)) return;
    const next = new Map(pending);
    next.delete(key);
    changed(next);
  }

  return {
    pending(): PendingMarks {
      return pending;
    },
    subscribe(listener: () => void): () => void {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    version(): number {
      return version;
    },
    /**
     * Remove each pending state whose requests are done and whose synced
     * value now matches. `isOn` reads the synced rows.
     */
    release(isOn: (kind: MarkKind, postId: string) => boolean) {
      for (const [key, on] of pending) {
        if (tails.has(key)) continue;
        const [kind, postId] = key.split(":") as [MarkKind, string];
        if (isOn(kind, postId) === on) drop(key);
      }
    },
    /** Rejects if this request fails. A failure does not stop the next one. */
    set(kind: MarkKind, postId: string, on: boolean): Promise<unknown> {
      const key = `${kind}:${postId}`;
      stopTimer(key);
      changed(new Map(pending).set(key, on));
      const previous = tails.get(key) ?? Promise.resolve();
      const run = previous.catch(() => {}).then(() => send(kind, postId, on));
      tails.set(key, run);
      const last = () => tails.get(key) === run;
      return run.then(
        (value) => {
          if (last()) {
            tails.delete(key);
            timers.set(key, setTimeout(() => drop(key), holdMs));
            // The rows may already agree: tell the readers, so they release it.
            changed(pending);
          }
          return value;
        },
        (err) => {
          if (last()) {
            tails.delete(key);
            drop(key);
          }
          throw err;
        },
      );
    },
  };
}
