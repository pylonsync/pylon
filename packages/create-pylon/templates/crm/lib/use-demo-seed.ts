import { useEffect, useRef, useState } from "react";

/**
 * Seed a brand-new workspace once, and report whether its rows are still on
 * the way.
 *
 * `seeding` is true from the moment the replica is found empty until the
 * seeded rows reach it. Read it as part of `loading`: between the seed call
 * and the sync that delivers its rows, the replica is empty, and an empty
 * board in that gap reads as "you have no deals".
 *
 * - `loading`: the replica has not finished its first load.
 * - `empty`: the replica holds no records, so the workspace needs a seed.
 * - `arrived`: the replica holds the seeded rows the views show.
 * - `seed`: the call that fills the workspace. It resolves `seeded: false`
 *   when the workspace already had data.
 * - `deadlineMs`: the longest time to wait for the call and its rows. After
 *   it, the views show what the replica holds.
 */
export const SEED_DEADLINE_MS = 15_000;

export function useDemoSeed({
  loading,
  empty,
  arrived,
  seed,
  deadlineMs = SEED_DEADLINE_MS,
}: {
  loading: boolean;
  empty: boolean;
  arrived: boolean;
  seed: () => Promise<{ seeded: boolean }>;
  deadlineMs?: number;
}): { seeding: boolean } {
  // "calling": the request is in flight. "arriving": the server wrote the
  // rows and the replica does not hold them yet. "done": nothing to wait for.
  const [phase, setPhase] = useState<"unstarted" | "calling" | "arriving" | "done">(
    "unstarted",
  );
  // The ref stops a second call when an effect runs twice before the state
  // update lands.
  const called = useRef(false);
  const seedRef = useRef(seed);
  seedRef.current = seed;

  useEffect(() => {
    if (loading || called.current) return;
    called.current = true;
    if (!empty) {
      setPhase("done");
      return;
    }
    setPhase("calling");
    // An answer after the deadline (or after the rows arrived) changes
    // nothing: only a call still in flight moves on.
    seedRef.current().then(
      // `seeded: false` means another session filled the workspace first.
      // Its rows sync like any other change.
      (result) => setPhase((p) => (p === "calling" ? (result.seeded ? "arriving" : "done") : p)),
      // A failed seed leaves an empty workspace, which is usable: every view
      // has an empty state that offers to create the first record.
      () => setPhase((p) => (p === "calling" ? "done" : p)),
    );
  }, [loading, empty]);

  // The rows can arrive before the call answers.
  useEffect(() => {
    if ((phase === "calling" || phase === "arriving") && arrived) setPhase("done");
  }, [phase, arrived]);

  // A call that does not answer, or rows that do not sync (the connection
  // dropped), must not keep the page loading.
  const waiting = phase === "calling" || phase === "arriving";
  useEffect(() => {
    if (!waiting) return;
    const timer = setTimeout(() => setPhase("done"), deadlineMs);
    return () => clearTimeout(timer);
  }, [waiting, deadlineMs]);

  // The render where the replica first loads empty comes before the effect,
  // so `phase` is still "unstarted" there. Counting it as seeding keeps that
  // render from painting the empty board.
  const seeding =
    (waiting && !arrived) || (phase === "unstarted" && !loading && empty);
  return { seeding };
}
