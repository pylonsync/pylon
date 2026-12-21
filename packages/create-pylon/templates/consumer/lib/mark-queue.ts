/** A like or a save. */
export type MarkKind = "Like" | "Save";

/** The state the person asked for, keyed `Like:<postId>` or `Save:<postId>`. */
export type PendingMarks = ReadonlyMap<string, boolean>;

/**
 * What the server answered: the row that holds the mark (likePost,
 * savePost), or the rows it deleted (unlikePost, unsavePost).
 */
export type MarkResult = { id: string } | { deleted: string[] };

/** How long a done request holds its state while the rows catch up. */
export const HOLD_MS = 10_000;

interface Entry {
  owner: string;
  kind: MarkKind;
  postId: string;
  on: boolean;
  /** The last request's answer, once it succeeded. */
  result: MarkResult | null;
  /** The ids of the matching rows the replica held while this was pending. */
  seen: Set<string>;
}

/**
 * Like/unlike and save/unsave requests, one at a time for each user, post and
 * kind. A request starts after the one before it ends, so the server applies
 * the taps in order and the last tap sets the final state.
 *
 * `pending(owner)` gives the states that user's last taps asked for. The
 * screens show them in place of the synced rows, and the next tap toggles
 * from them. Another user's states are not in it. A state stays pending:
 *
 * - while its requests run;
 * - after they succeed, until `release` sees the replica apply the last
 *   request, or `HOLD_MS` passes.
 *
 * Matching rows do not show that the replica applied the last request: after
 * an unsave and a save, the first save row still shows until the unsave
 * syncs. The replica applies changes in server order, so:
 *
 * - an "on" request is applied when the row it returned is in the replica;
 * - an "off" request is applied when no matching row is in the replica and
 *   each row it deleted was seen there first. A row created and deleted in
 *   one sync is never seen, and its state is held until `HOLD_MS`.
 *
 * A failed last request removes the pending state, so the screens show the
 * synced rows again.
 *
 * `send` gets the user the tap was made by. A request can start after
 * another user signed in, so the server must refuse it when the signed-in
 * user is not that user.
 *
 * `subscribe` and `version` let React read the pending states with
 * `useSyncExternalStore`.
 */
export function createMarkQueue(
  send: (owner: string, kind: MarkKind, postId: string, on: boolean) => Promise<MarkResult>,
  { holdMs = HOLD_MS }: { holdMs?: number } = {},
) {
  const tails = new Map<string, Promise<MarkResult>>();
  const entries = new Map<string, Entry>();
  const timers = new Map<string, ReturnType<typeof setTimeout>>();
  const listeners = new Set<() => void>();
  let version = 0;

  function changed() {
    version += 1;
    for (const listener of listeners) listener();
  }

  function stopTimer(key: string) {
    clearTimeout(timers.get(key));
    timers.delete(key);
  }

  function drop(key: string) {
    stopTimer(key);
    if (entries.delete(key)) changed();
  }

  function applied(entry: Entry, ids: string[]): boolean {
    const { result } = entry;
    if (!result) return false;
    if ("id" in result) return ids.includes(result.id);
    return ids.length === 0 && result.deleted.every((id) => entry.seen.has(id));
  }

  return {
    pending(owner: string | null): PendingMarks {
      const out = new Map<string, boolean>();
      for (const entry of entries.values()) {
        if (entry.owner === owner) out.set(`${entry.kind}:${entry.postId}`, entry.on);
      }
      return out;
    },
    subscribe(listener: () => void): () => void {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    version(): number {
      return version;
    },
    /**
     * Remove each of `owner`'s pending states that the replica has applied.
     * `rowIds` gives the ids of `owner`'s synced rows for a post.
     */
    release(owner: string | null, rowIds: (kind: MarkKind, postId: string) => string[]) {
      for (const [key, entry] of entries) {
        if (entry.owner !== owner) continue;
        const ids = rowIds(entry.kind, entry.postId);
        for (const id of ids) entry.seen.add(id);
        if (!tails.has(key) && applied(entry, ids)) drop(key);
      }
    },
    /** Rejects if this request fails. A failure does not stop the next one. */
    set(owner: string, kind: MarkKind, postId: string, on: boolean): Promise<MarkResult> {
      const key = `${owner}\n${kind}:${postId}`;
      stopTimer(key);
      const seen = entries.get(key)?.seen ?? new Set<string>();
      const entry: Entry = { owner, kind, postId, on, result: null, seen };
      entries.set(key, entry);
      changed();
      const previous = tails.get(key) ?? Promise.resolve();
      const run = previous.catch(() => {}).then(() => send(owner, kind, postId, on));
      tails.set(key, run);
      const last = () => tails.get(key) === run;
      return run.then(
        (value) => {
          if (last()) {
            tails.delete(key);
            entry.result = value;
            timers.set(key, setTimeout(() => drop(key), holdMs));
            // The replica may already hold the change: tell the readers, so
            // they release it.
            changed();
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
