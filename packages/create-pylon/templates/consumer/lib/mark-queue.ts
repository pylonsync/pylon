/** A like or a save. */
export type MarkKind = "Like" | "Save";

/**
 * Like/unlike and save/unsave requests, one at a time for each post and kind.
 * A request starts after the one before it ends, so the server applies the
 * taps in order and the last tap sets the final state.
 *
 * While requests run, `wanted` gives the state the last tap asked for. The
 * synced rows do not show it yet, so the next tap toggles from `wanted`.
 */
export function createMarkQueue(send: (kind: MarkKind, postId: string, on: boolean) => Promise<unknown>) {
  const tails = new Map<string, Promise<unknown>>();
  const wanted = new Map<string, boolean>();
  return {
    wanted(kind: MarkKind, postId: string): boolean | undefined {
      return wanted.get(`${kind}:${postId}`);
    },
    /** Rejects if this request fails. A failure does not stop the next one. */
    set(kind: MarkKind, postId: string, on: boolean): Promise<unknown> {
      const key = `${kind}:${postId}`;
      wanted.set(key, on);
      const previous = tails.get(key) ?? Promise.resolve();
      const run = previous.catch(() => {}).then(() => send(kind, postId, on));
      tails.set(key, run);
      const forget = () => {
        if (tails.get(key) !== run) return;
        tails.delete(key);
        wanted.delete(key);
      };
      return run.then(
        (value) => {
          forget();
          return value;
        },
        (err) => {
          forget();
          throw err;
        },
      );
    },
  };
}
