import { useEffect, useRef, useState } from "react";
import type { SeedHolds } from "./seed";

/**
 * Seed a brand-new workspace once, and report whether its rows are still on
 * the way.
 *
 * On the first load of `scope`, the hook calls `seed`. The server seeds an
 * empty workspace, and in every case answers how many companies, contacts and
 * deals the user can read (`holds`). `seeding` is true from the first load
 * until the replica holds at least that many of each. Read it as part of
 * `loading`: the rows of a seed arrive in more than one batch, and a board
 * built from part of them shows stages with no deals. The same wait covers a
 * tab that opens while another tab's seed syncs, and a replica that is behind
 * the server.
 *
 * The wait ends early at the deadline: `deadlineMs` when the replica was
 * empty, `confirmMs` when it already held rows. A failed call (offline) ends
 * it at once, and the views show what the replica holds. Once the wait ends,
 * the workspace counts as loaded for the page's lifetime: a view that mounts
 * again for the same `scope` (a route change) shows its rows at once and
 * does not call again. An empty replica, or another `scope` (another
 * signed-in user, whose replica is new), waits again.
 *
 * - `scope`: the replica the rows are in, as the signed-in user's id.
 * - `loading`: the replica has not finished its first load.
 * - `holds`: how many companies, contacts and deals the replica holds now.
 * - `seed`: the `seedWorkspace` call.
 */
export const SEED_DEADLINE_MS = 15_000;
export const SEED_CONFIRM_MS = 3_000;

type Phase = "unstarted" | "calling" | "arriving" | "done";

/** The `scope` whose wait ended on this page, or null. */
let confirmedScope: string | null = null;

/** Forget the confirmation, as a new page load does (tests). */
export function forgetSeedConfirmation(): void {
  confirmedScope = null;
}

function isEmpty(holds: SeedHolds): boolean {
  return holds.companies === 0 && holds.contacts === 0 && holds.deals === 0;
}

/** The replica holds at least `target` of each entity. */
function holdsAll(holds: SeedHolds, target: SeedHolds): boolean {
  return holds.companies >= target.companies && holds.contacts >= target.contacts && holds.deals >= target.deals;
}

export function useDemoSeed({
  scope,
  loading,
  holds,
  seed,
  deadlineMs = SEED_DEADLINE_MS,
  confirmMs = SEED_CONFIRM_MS,
}: {
  scope: string;
  loading: boolean;
  holds: SeedHolds;
  seed: () => Promise<{ seeded: boolean; holds: SeedHolds }>;
  deadlineMs?: number;
  confirmMs?: number;
}): { seeding: boolean } {
  // "calling": the request is in flight. "arriving": the server answered,
  // and the replica does not hold every row yet. "done": nothing to wait for.
  const [phase, setPhase] = useState<Phase>("unstarted");
  const [target, setTarget] = useState<SeedHolds | null>(null);
  // The replica was empty when the call started: the seed's rows take
  // longer to arrive than a check of a replica that holds rows.
  const [startedEmpty, setStartedEmpty] = useState(false);
  // The ref stops a second call when an effect runs twice before the state
  // update lands.
  const called = useRef(false);
  const seedRef = useRef(seed);
  seedRef.current = seed;

  const empty = isEmpty(holds);
  const confirmed = confirmedScope === scope && !empty;

  useEffect(() => {
    if (loading || called.current) return;
    called.current = true;
    if (confirmedScope === scope && !empty) {
      setPhase("done");
      return;
    }
    setStartedEmpty(empty);
    setPhase("calling");
    seedRef.current().then(
      // After the deadline, a late answer changes nothing.
      (answer) => {
        setTarget(answer.holds);
        setPhase((p) => (p === "calling" ? "arriving" : p));
      },
      // A failed seed leaves what the replica holds, which is usable: every
      // view has an empty state that offers to create the first record.
      () =>
        setPhase((p) => {
          if (p !== "calling") return p;
          confirmedScope = scope;
          return "done";
        }),
    );
  }, [loading, empty, scope]);

  const arrived = phase === "arriving" && target !== null && holdsAll(holds, target);
  useEffect(() => {
    if (!arrived) return;
    confirmedScope = scope;
    setPhase("done");
  }, [arrived, scope]);

  // A call that does not answer, or rows that do not sync (the connection
  // dropped), must not keep the page loading.
  const waiting = phase === "calling" || phase === "arriving";
  const limit = startedEmpty ? deadlineMs : confirmMs;
  useEffect(() => {
    if (!waiting) return;
    const timer = setTimeout(() => {
      confirmedScope = scope;
      setPhase("done");
    }, limit);
    return () => clearTimeout(timer);
  }, [waiting, limit, scope]);

  // The render where the replica first loads comes before the effect, so
  // `phase` is still "unstarted" there. Counting it as seeding keeps that
  // render from painting an empty or part-synced board.
  const seeding = (waiting && !arrived) || (phase === "unstarted" && !loading && !confirmed);
  return { seeding };
}
