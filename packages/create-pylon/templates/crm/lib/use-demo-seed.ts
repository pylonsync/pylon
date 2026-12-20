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
 * - `seed`: the call that fills the workspace. It resolves `seeded: false`
 *   when the workspace already had data.
 * - `catchUp`: a pull that resolves when the replica holds every change the
 *   server had when it started (`db.sync.pull()`). After the seed answers,
 *   the seeded rows the user can read are in the replica once it resolves.
 *   The seed syncs in more than one batch, so a count of rows cannot say
 *   that, and the read policy decides how many rows the user gets.
 * - `deadlineMs`: the longest time to wait for the call and its rows. After
 *   it, the views show what the replica holds.
 */
export const SEED_DEADLINE_MS = 15_000;

type Phase = "unstarted" | "calling" | "catching-up" | "arriving" | "done";

export function useDemoSeed({
  loading,
  empty,
  seed,
  catchUp,
  deadlineMs = SEED_DEADLINE_MS,
}: {
  loading: boolean;
  empty: boolean;
  seed: () => Promise<{ seeded: boolean }>;
  catchUp: () => Promise<void>;
  deadlineMs?: number;
}): { seeding: boolean } {
  // "calling": the request is in flight. "catching-up": the server wrote the
  // rows and the pull that brings them runs. "arriving": the pull is done
  // and no row is in the replica yet (a second tab gets its rows from the
  // tab that pulls). "done": nothing to wait for.
  const [phase, setPhase] = useState<Phase>("unstarted");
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
    // Each step moves on only from the phase it started in: after the
    // deadline, a late answer changes nothing.
    const from = (expected: Phase, next: Phase) => () =>
      setPhase((p) => (p === expected ? next : p));
    seedRef.current().then(
      (result) => {
        // `seeded: false` means another session filled the workspace first.
        // Its rows sync like any other change.
        if (!result.seeded) return from("calling", "done")();
        setPhase((p) => (p === "calling" ? "catching-up" : p));
        // A failed pull leaves the rows to the live sync, up to the deadline.
        catchUpRef.current().then(from("catching-up", "arriving"), from("catching-up", "arriving"));
      },
      // A failed seed leaves an empty workspace, which is usable: every view
      // has an empty state that offers to create the first record.
      from("calling", "done"),
    );
  }, [loading, empty]);

  useEffect(() => {
    if (phase === "arriving" && !empty) setPhase("done");
  }, [phase, empty]);

  // A call that does not answer, or rows that do not sync (the connection
  // dropped), must not keep the page loading.
  const waiting = phase === "calling" || phase === "catching-up" || phase === "arriving";
  useEffect(() => {
    if (!waiting) return;
    const timer = setTimeout(() => setPhase("done"), deadlineMs);
    return () => clearTimeout(timer);
  }, [waiting, deadlineMs]);

  // The render where the replica first loads empty comes before the effect,
  // so `phase` is still "unstarted" there. Counting it as seeding keeps that
  // render from painting the empty board.
  const seeding =
    (waiting && !(phase === "arriving" && !empty)) || (phase === "unstarted" && !loading && empty);
  return { seeding };
}
