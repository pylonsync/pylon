import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, render } from "@testing-library/react";
import { useState } from "react";
import * as realReact from "@pylonsync/react";
import * as realClient from "@pylonsync/client";
import type { WorkspaceData } from "../app/workspace";
import { SEED_COMPANIES, SEED_CONTACTS, SEED_DEALS, type SeedHolds } from "../lib/seed";
import { forgetSeedConfirmation } from "../lib/use-demo-seed";

afterEach(cleanup);

// A first load on a new account: the replica loads empty, the client calls
// seedWorkspace, the call answers with how many rows the user can read, and
// the seeded rows arrive in batches. Each step happens when the test says so.
const calls: string[] = [];
const answers: ((answer: { seeded: boolean; holds: SeedHolds } | Error) => void)[] = [];
const rows: Record<string, unknown[]> = {};
let replicaLoading = true;
let signedIn = "u1";
let rowsChanged = () => {};
mock.module("@pylonsync/react", () => ({
  ...realReact,
  callFn: (name: string) => {
    calls.push(name);
    return new Promise((resolve, reject) =>
      answers.push((answer) => (answer instanceof Error ? reject(answer) : resolve(answer))),
    );
  },
  useRouter: () => ({ push: () => {}, replace: () => {}, back: () => {} }),
  // A plain object: reading the real `db` starts a sync engine.
  db: {
    useQuery: (entity: string) => ({ data: rows[entity] ?? [], loading: replicaLoading }),
  },
}));
mock.module("@pylonsync/client", () => ({
  ...realClient,
  useAuth: () => ({ userId: signedIn, signOut: async () => {} }),
}));
const { Workspace } = await import("../app/workspace");

let seen: Pick<WorkspaceData, "loading" | "navCounts" | "deals">[] = [];

function renderWorkspace() {
  function Probe() {
    const [, setTick] = useState(0);
    rowsChanged = () => setTick((n) => n + 1);
    return (
      <Workspace pathname="/">
        {(data) => {
          seen.push({ loading: data.loading, navCounts: data.navCounts, deals: data.deals });
          return null;
        }}
      </Workspace>
    );
  }
  render(<Probe />);
}

function sync(next: { loading?: boolean; rows?: Record<string, unknown[]> }) {
  if (next.loading !== undefined) replicaLoading = next.loading;
  Object.assign(rows, next.rows ?? {});
  act(() => rowsChanged());
}

/** The whole seed, as `holds`. */
const FULL: SeedHolds = {
  companies: SEED_COMPANIES.length,
  contacts: SEED_CONTACTS.length,
  deals: SEED_DEALS.length,
};

/** The seed call answers: `seeded`, and how many rows the user can read. */
const answer = (seeded: boolean | Error, holds: SeedHolds = FULL) =>
  act(async () => {
    answers.shift()!(seeded instanceof Error ? seeded : { seeded, holds });
    await new Promise((resolve) => setTimeout(resolve, 0));
  });

function reset() {
  calls.length = 0;
  answers.length = 0;
  seen = [];
  replicaLoading = true;
  signedIn = "u1";
  for (const key of Object.keys(rows)) delete rows[key];
  forgetSeedConfirmation();
}

/** Rows for the whole seed, as the replica holds them once it has synced. */
function seededRows(): Record<string, unknown[]> {
  return {
    Company: SEED_COMPANIES.map((c, i) => ({ id: `c${i}`, name: c.name })),
    Contact: SEED_CONTACTS.map((c, i) => ({ id: `p${i}`, name: c.name, companyId: "c0" })),
    Deal: SEED_DEALS.map((d, i) => ({ id: `d${i}`, title: d.title, stage: d.stage, companyId: "c0" })),
  };
}

/** Every render that showed a loaded workspace with no deals. */
const emptyRenders = () => seen.filter((data) => !data.loading && data.deals.length === 0);

test("a new workspace stays loading until the seeded rows arrive", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  expect(calls).toEqual(["seedWorkspace"]);

  await answer(true);
  // The call has answered, but the rows are not in the replica yet.
  expect(seen.at(-1)!.loading).toBe(true);

  const all = seededRows();
  sync({ rows: { Company: all.Company! } });
  expect(seen.at(-1)!.loading).toBe(true);

  // The first batch of deals: the board would show empty stage columns.
  sync({ rows: { Contact: all.Contact!, Deal: all.Deal!.slice(0, 8) } });
  expect(seen.at(-1)!.loading).toBe(true);

  sync({ rows: { Deal: all.Deal! } });
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(all.Deal!.length);
  expect(calls).toEqual(["seedWorkspace"]);
  expect(emptyRenders()).toEqual([]);
});

// With a per-rep read policy (README), the user reads only their own rows,
// and the answer counts only those.
test("a user who can read only part of the seed stops loading when those rows arrive", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(true, { companies: 2, contacts: 0, deals: 8 });
  const all = seededRows();
  sync({ rows: { Company: all.Company!.slice(0, 2) } });
  expect(seen.at(-1)!.loading).toBe(true);
  sync({ rows: { Deal: all.Deal!.slice(0, 8) } });
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(8);
  expect(emptyRenders()).toEqual([]);
});

test("no counts show while the workspace loads", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(true);
  const loadingRenders = seen.filter((data) => data.loading);
  expect(loadingRenders.length).toBeGreaterThan(0);
  for (const data of loadingRenders) expect(data.navCounts).toEqual({});
});

test("a workspace another session seeded waits for its rows too", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(false);
  const all = seededRows();
  sync({ rows: { Company: all.Company! } });
  expect(seen.at(-1)!.loading).toBe(true);
  sync({ rows: all });
  expect(seen.at(-1)!.loading).toBe(false);
  expect(emptyRenders()).toEqual([]);
});

test("a failed seed shows the empty workspace", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(new Error("offline"));
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.navCounts["/"]).toBe(0);
});

test("a workspace with rows shows them once the call says the replica holds them all", async () => {
  reset();
  rows.Company = [{ id: "c1", name: "Acme" }];
  rows.Deal = [{ id: "d1", title: "Fleet rollout", stage: "lead" }];
  renderWorkspace();
  sync({ loading: false });
  expect(calls).toEqual(["seedWorkspace"]);
  expect(seen.at(-1)!.loading).toBe(true);
  await answer(false, { companies: 1, contacts: 0, deals: 1 });
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(1);
});

// Another tab started the seed; this tab opens while its rows sync.
test("a tab that opens on part of another tab's seed stays loading until every row arrives", async () => {
  reset();
  const all = seededRows();
  rows.Company = all.Company!;
  rows.Deal = all.Deal!.slice(0, 6);
  renderWorkspace();
  sync({ loading: false });
  expect(calls).toEqual(["seedWorkspace"]);
  expect(seen.at(-1)!.loading).toBe(true);
  await answer(false);
  expect(seen.at(-1)!.loading).toBe(true);
  sync({ rows: { Contact: all.Contact!, Deal: all.Deal! } });
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(all.Deal!.length);
  // No render showed the six deals as the loaded board.
  expect(seen.filter((data) => !data.loading && data.deals.length < all.Deal!.length)).toEqual([]);
});

test("offline, a workspace with rows shows them when the call fails", async () => {
  reset();
  rows.Deal = [{ id: "d1", title: "Fleet rollout", stage: "lead" }];
  renderWorkspace();
  sync({ loading: false });
  await answer(new Error("offline"));
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(1);
});

test("rows that arrive before the call answers show when it answers", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  expect(calls).toEqual(["seedWorkspace"]);
  sync({ rows: seededRows() });
  expect(seen.at(-1)!.loading).toBe(true);
  await answer(true);
  expect(seen.at(-1)!.loading).toBe(false);
  expect(emptyRenders()).toEqual([]);
});

// Each CRM page mounts its own Workspace: a route change mounts it again.
test("a workspace that mounts again after its rows arrived shows them at once", async () => {
  reset();
  rows.Deal = [{ id: "d1", title: "Fleet rollout", stage: "lead" }];
  replicaLoading = false;
  renderWorkspace();
  expect(calls).toEqual(["seedWorkspace"]);
  await answer(false, { companies: 0, contacts: 0, deals: 1 });
  expect(seen.at(-1)!.loading).toBe(false);

  cleanup();
  seen = [];
  renderWorkspace();
  expect(calls).toEqual(["seedWorkspace"]);
  expect(seen.filter((data) => data.loading)).toEqual([]);
  expect(seen.at(-1)!.deals.length).toBe(1);

  // Another user signs in: the rows are in a new replica, so the call runs
  // again.
  cleanup();
  seen = [];
  signedIn = "u2";
  renderWorkspace();
  expect(calls).toEqual(["seedWorkspace", "seedWorkspace"]);
  expect(seen.at(-1)!.loading).toBe(true);
  await answer(false, { companies: 0, contacts: 0, deals: 1 });
  expect(seen.at(-1)!.loading).toBe(false);
});
