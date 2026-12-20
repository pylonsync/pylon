import { useEffect, useRef, useState } from "react";

/**
 * Seed a brand-new workspace once, and report whether its rows are still on
 * the way.
 *
 * `seeding` is true from the moment the replica is found empty until a sync
 * confirms that the seeded rows are in the replica. Read it as part of
 * `loading`: between the seed call and that sync, the replica holds none or
 * only part of the seed, and the board in that gap shows stages with no
 * deals.
 *
 * - `loading`: the replica has not finished its first load.
 * - `empty`: the replica holds no records, so the workspace needs a seed.
 * - `seed`: the call that fills the workspace. It resolves `seeded: false`
 *   when the workspace already had data.
 * - `catchUp`: a sync that starts when it is called and resolves `true` when
 *   it succeeded (`db.sync.syncNow()`). Called after the seed answers, a
 *   `true` result means the replica holds every seeded row the user can
 *   read. The rows arrive in more than one batch, so a count of rows in the
 *   replica cannot say that. A `false` result or an error starts another
 *   sync after `retryMs`.
 * - `deadlineMs`: the longest time to wait for the call and its rows. After
 *   it, the views show what the replica holds.
 */
export const SEED_DEADLINE_MS = 15_000;
export const SEED_RETRY_MS = 1_000;

type Phase = "unstarted" | "calling" | "catching-up" | "done";

export function useDemoSeed({
  loading,
  empty,
  seed,
  catchUp,
  deadlineMs = SEED_DEADLINE_MS,
  retryMs = SEED_RETRY_MS,
}: {
  loading: boolean;
  empty: boolean;
  seed: () => Promise<{ seeded: boolean }>;
  catchUp: () => Promise<boolean>;
  deadlineMs?: number;
  retryMs?: number;
}): { seeding: boolean } {
  // "calling": the request is in flight. "catching-up": the server has the
  // rows, and a sync that brings them runs. "done": nothing to wait for.
  const [phase, setPhase] = useState<Phase>("unstarted");
  // Each failed sync adds one, which starts the next sync.
  const [attempt, setAttempt] = useState(0);
  // The ref stops a second call when an effect runs twice before the state
  // update lands.
  const called = useRef(false);
  const seedRef = useRef(seed);
  seedRef.current = seed;
  const catchUpRef = useRef(catchUp);
  catchUpRef.current = catchUp;

  useEffect(() => {
    if (loading || called.current) return;
    called.current = true;
    if (!empty) {
      setPhase("done");
      return;
    }
    setPhase("calling");
    // After the deadline, a late answer changes nothing.
    seedRef.current().then(
      // `seeded: false` means another session filled the workspace. Its
      // rows can be part-way through the sync too.
      () => setPhase((p) => (p === "calling" ? "catching-up" : p)),
      // A failed seed leaves an empty workspace, which is usable: every view
      // has an empty state that offers to create the first record.
      () => setPhase((p) => (p === "calling" ? "done" : p)),
    );
  }, [loading, empty]);

  useEffect(() => {
    if (phase !== "catching-up") return;
    let current = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const retry = () => {
      if (current) timer = setTimeout(() => setAttempt((n) => n + 1), retryMs);
    };
    catchUpRef.current().then((ok) => {
      if (!current) return;
      if (ok) setPhase((p) => (p === "catching-up" ? "done" : p));
      else retry();
    }, retry);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [phase, attempt, retryMs]);

  // A call that does not answer, or rows that do not sync (the connection
  // dropped), must not keep the page loading.
  const waiting = phase === "calling" || phase === "catching-up";
  useEffect(() => {
    if (!waiting) return;
    const timer = setTimeout(() => setPhase("done"), deadlineMs);
    return () => clearTimeout(timer);
  }, [waiting, deadlineMs]);

  // The render where the replica first loads empty comes before the effect,
  // so `phase` is still "unstarted" there. Counting it as seeding keeps that
  // render from painting the empty board.
  const seeding = waiting || (phase === "unstarted" && !loading && empty);
  return { seeding };
}
