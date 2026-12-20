import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, render } from "@testing-library/react";
import { useState } from "react";
import * as realReact from "@pylonsync/react";
import * as realClient from "@pylonsync/client";
import type { WorkspaceData } from "../app/workspace";
import { SEED_COMPANIES, SEED_CONTACTS, SEED_DEALS } from "../lib/seed";
import { forgetSeedConfirmation } from "../lib/use-demo-seed";

afterEach(cleanup);

// A first load on a new account: the replica loads empty, the client calls
// seedWorkspace, the call answers, a sync starts, and the seeded rows arrive
// before it ends. Each step happens when the test says so.
const calls: string[] = [];
const answers: ((seeded: boolean | Error) => void)[] = [];
const syncs: ((ok: boolean) => void)[] = [];
const rows: Record<string, unknown[]> = {};
let replicaLoading = true;
let signedIn = "u1";
let rowsChanged = () => {};
mock.module("@pylonsync/react", () => ({
  ...realReact,
  callFn: (name: string) => {
    calls.push(name);
    return new Promise((resolve, reject) =>
      answers.push((seeded) => (seeded instanceof Error ? reject(seeded) : resolve({ seeded }))),
    );
  },
  useRouter: () => ({ push: () => {}, replace: () => {}, back: () => {} }),
  // A plain object: reading the real `db` starts a sync engine.
  db: {
    useQuery: (entity: string) => ({ data: rows[entity] ?? [], loading: replicaLoading }),
    sync: {
      syncNow: () => {
        calls.push("syncNow");
        return new Promise<boolean>((resolve) => syncs.push(resolve));
      },
    },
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

const answer = (seeded: boolean | Error) =>
  act(async () => {
    answers.shift()!(seeded);
    await new Promise((resolve) => setTimeout(resolve, 0));
  });

/** The sync in flight ends: `ok` is false when it failed, or when it
 *  reached the server and a write is still waiting. */
const endSync = (ok = true) =>
  act(async () => {
    syncs.shift()!(ok);
    await new Promise((resolve) => setTimeout(resolve, 0));
  });

function reset() {
  calls.length = 0;
  answers.length = 0;
  syncs.length = 0;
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

test("a new workspace stays loading until the seeded rows sync", async () => {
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
  expect(seen.at(-1)!.loading).toBe(true);

  // The sync has brought every row.
  await endSync();
  expect(calls).toEqual(["seedWorkspace", "syncNow"]);
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(all.Deal!.length);
  expect(emptyRenders()).toEqual([]);
});

// With a per-rep read policy (README), the user gets only their own rows.
test("a user who can read only part of the seed stops loading when the sync ends", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(true);
  const all = seededRows();
  sync({ rows: { Company: all.Company!.slice(0, 2), Deal: all.Deal!.slice(0, 8) } });
  await endSync();
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(8);
  expect(emptyRenders()).toEqual([]);
});

// In a second tab, the leader tab syncs and sends the rows in batches:
// companies first, then deals.
test("a second tab stays loading through partial batches until its sync ends", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(true);
  const all = seededRows();
  sync({ rows: { Company: all.Company! } });
  expect(seen.at(-1)!.loading).toBe(true);
  sync({ rows: { Contact: all.Contact!, Deal: all.Deal!.slice(0, 8) } });
  expect(seen.at(-1)!.loading).toBe(true);
  sync({ rows: { Deal: all.Deal! } });
  await endSync();
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(all.Deal!.length);
  expect(emptyRenders()).toEqual([]);
});

test("a failed sync keeps the page loading and starts another sync", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(true);
  const all = seededRows();
  sync({ rows: { Company: all.Company! } });
  await endSync(false);
  expect(seen.at(-1)!.loading).toBe(true);
  // The next sync starts after the retry delay.
  await act(() => new Promise((resolve) => setTimeout(resolve, 1_100)));
  expect(calls).toEqual(["seedWorkspace", "syncNow", "syncNow"]);
  sync({ rows: { Contact: all.Contact!, Deal: all.Deal! } });
  await endSync();
  expect(seen.at(-1)!.loading).toBe(false);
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

test("a workspace another session seeded waits for a sync too", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(false);
  const all = seededRows();
  sync({ rows: { Company: all.Company! } });
  expect(seen.at(-1)!.loading).toBe(true);
  sync({ rows: all });
  await endSync();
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

test("a workspace with rows does not call the seed, and shows its rows after one sync", async () => {
  reset();
  rows.Company = [{ id: "c1", name: "Acme" }];
  rows.Deal = [{ id: "d1", title: "Fleet rollout", stage: "lead" }];
  renderWorkspace();
  sync({ loading: false });
  expect(calls).toEqual(["syncNow"]);
  expect(seen.at(-1)!.loading).toBe(true);
  await endSync();
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(1);
});

// Another tab started the seed; this tab opens while its rows sync.
test("a tab that opens on part of another tab's seed stays loading until its sync ends", async () => {
  reset();
  const all = seededRows();
  rows.Company = all.Company!;
  rows.Deal = all.Deal!.slice(0, 6);
  renderWorkspace();
  sync({ loading: false });
  expect(calls).toEqual(["syncNow"]);
  expect(seen.at(-1)!.loading).toBe(true);
  sync({ rows: { Contact: all.Contact!, Deal: all.Deal! } });
  await endSync();
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(all.Deal!.length);
  // No render showed the six deals as the loaded board.
  expect(seen.filter((data) => !data.loading && data.deals.length < all.Deal!.length)).toEqual([]);
});

test("offline, a workspace with rows shows them when the sync fails", async () => {
  reset();
  rows.Deal = [{ id: "d1", title: "Fleet rollout", stage: "lead" }];
  renderWorkspace();
  sync({ loading: false });
  await endSync(false);
  expect(seen.at(-1)!.loading).toBe(false);
  expect(calls).toEqual(["syncNow"]);
});

test("rows that sync before the call answers wait for the sync that follows it", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  expect(calls).toEqual(["seedWorkspace"]);
  sync({ rows: seededRows() });
  expect(seen.at(-1)!.loading).toBe(true);
  await answer(true);
  await endSync();
  expect(seen.at(-1)!.loading).toBe(false);
});

test("a workspace with deals and no companies shows its deals and does not call the seed", async () => {
  reset();
  rows.Deal = [{ id: "d1", title: "Fleet rollout", stage: "lead" }];
  renderWorkspace();
  sync({ loading: false });
  await endSync();
  expect(calls).toEqual(["syncNow"]);
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(1);
});

// Each CRM page mounts its own Workspace: a route change mounts it again.
test("a workspace that mounts again after a confirmed sync shows its rows at once", async () => {
  reset();
  rows.Deal = [{ id: "d1", title: "Fleet rollout", stage: "lead" }];
  replicaLoading = false;
  renderWorkspace();
  expect(calls).toEqual(["syncNow"]);
  await endSync();
  expect(seen.at(-1)!.loading).toBe(false);

  cleanup();
  seen = [];
  renderWorkspace();
  expect(calls).toEqual(["syncNow"]);
  expect(seen.filter((data) => data.loading)).toEqual([]);
  expect(seen.at(-1)!.deals.length).toBe(1);

  // Another user signs in: the rows are in a new replica, so they are
  // confirmed again.
  cleanup();
  seen = [];
  signedIn = "u2";
  renderWorkspace();
  expect(calls).toEqual(["syncNow", "syncNow"]);
  expect(seen.at(-1)!.loading).toBe(true);
  await endSync();
  expect(seen.at(-1)!.loading).toBe(false);
});
