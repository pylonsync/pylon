import { useEffect, useReducer, useRef } from "react";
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

type Phase = "calling" | "arriving" | "done";

/** One wait: a seed call for one scope and the rows it answered. */
interface Wait {
  id: number;
  scope: string;
  phase: Phase;
  target: SeedHolds | null;
  /** The replica was empty when the call started: the seed's rows take
   *  longer to arrive than a check of a replica that holds rows. */
  startedEmpty: boolean;
}

let nextWaitId = 0;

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
  // The wait lives in a ref and changes at once, so an answer, a failure
  // and the deadline each see what the others did, also before React
  // renders. `rerender` shows a change. A wait for another scope, or one
  // replaced by a newer wait, ignores its call's late results.
  const wait = useRef<Wait | null>(null);
  const [, rerender] = useReducer((n: number) => n + 1, 0);
  const seedRef = useRef(seed);
  seedRef.current = seed;

  /** Move wait `id` from one of `from` to `to`, if it is still current. */
  const step = (id: number, from: Phase[], to: Phase, target?: SeedHolds): void => {
    const now = wait.current;
    if (!now || now.id !== id || !from.includes(now.phase)) return;
    wait.current = { ...now, phase: to, target: target ?? now.target };
    if (to === "done") confirmedScope = now.scope;
    rerender();
  };

  // An unmounted view leaves no wait behind for its call to change.
  useEffect(
    () => () => {
      wait.current = null;
    },
    [],
  );

  const empty = isEmpty(holds);
  const confirmed = confirmedScope === scope && !empty;
  const current = wait.current?.scope === scope ? wait.current : null;

  useEffect(() => {
    if (loading || wait.current?.scope === scope) return;
    const id = ++nextWaitId;
    if (confirmed) {
      wait.current = { id, scope, phase: "done", target: null, startedEmpty: false };
      rerender();
      return;
    }
    wait.current = { id, scope, phase: "calling", target: null, startedEmpty: empty };
    rerender();
    seedRef.current().then(
      (answer) => step(id, ["calling"], "arriving", answer.holds),
      // A failed seed leaves what the replica holds, which is usable: every
      // view has an empty state that offers to create the first record.
      () => step(id, ["calling"], "done"),
    );
  });

  const arrived =
    current?.phase === "arriving" && current.target !== null && holdsAll(holds, current.target);
  useEffect(() => {
    if (arrived && current) step(current.id, ["arriving"], "done");
  });

  // A call that does not answer, or rows that do not sync (the connection
  // dropped), must not keep the page loading.
  const waiting = current !== null && (current.phase === "calling" || current.phase === "arriving");
  const waitId = waiting ? current.id : null;
  const limit = current?.startedEmpty ? deadlineMs : confirmMs;
  useEffect(() => {
    if (waitId === null) return;
    const timer = setTimeout(() => step(waitId, ["calling", "arriving"], "done"), limit);
    return () => clearTimeout(timer);
  }, [waitId, limit]);

  // The render where the replica first loads comes before the effect that
  // starts the wait. Counting it as seeding keeps that render from painting
  // an empty or part-synced board.
  const seeding = (waiting && !arrived) || (current === null && !loading && !confirmed);
  return { seeding };
}
