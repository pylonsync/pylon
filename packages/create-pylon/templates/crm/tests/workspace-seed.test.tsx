import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, render } from "@testing-library/react";
import { useState } from "react";
import * as realReact from "@pylonsync/react";
import * as realClient from "@pylonsync/client";
import type { WorkspaceData } from "../app/workspace";
import { SEED_COMPANIES, SEED_CONTACTS, SEED_DEALS } from "../lib/seed";

afterEach(cleanup);

// A first load on a new account: the replica loads empty, the client calls
// seedWorkspace, the call answers, a pull starts, and the seeded rows sync
// before it ends. Each step happens when the test says so.
const calls: string[] = [];
const answers: ((seeded: boolean | Error) => void)[] = [];
const pulls: (() => void)[] = [];
const rows: Record<string, unknown[]> = {};
let replicaLoading = true;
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
      pull: () => {
        calls.push("pull");
        return new Promise<void>((resolve) => pulls.push(resolve));
      },
    },
  },
}));
mock.module("@pylonsync/client", () => ({
  ...realClient,
  useAuth: () => ({ userId: "u1", signOut: async () => {} }),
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

const endPull = () =>
  act(async () => {
    pulls.shift()!();
    await new Promise((resolve) => setTimeout(resolve, 0));
  });

function reset() {
  calls.length = 0;
  answers.length = 0;
  pulls.length = 0;
  seen = [];
  replicaLoading = true;
  for (const key of Object.keys(rows)) delete rows[key];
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

  // The pull has brought every row.
  await endPull();
  expect(calls).toEqual(["seedWorkspace", "pull"]);
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(all.Deal!.length);
  expect(emptyRenders()).toEqual([]);
});

// With a per-rep read policy (README), the user gets only their own rows.
test("a user who can read only part of the seed stops loading when the pull ends", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(true);
  const all = seededRows();
  sync({ rows: { Company: all.Company!.slice(0, 2), Deal: all.Deal!.slice(0, 8) } });
  await endPull();
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(8);
  expect(emptyRenders()).toEqual([]);
});

test("a second tab, whose pull brings nothing, waits for the first rows", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(true);
  await endPull();
  expect(seen.at(-1)!.loading).toBe(true);
  sync({ rows: seededRows() });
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

test("a workspace another session seeded does not wait", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(false);
  expect(seen.at(-1)!.loading).toBe(false);
});

test("a failed seed shows the empty workspace", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  await answer(new Error("offline"));
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.navCounts["/"]).toBe(0);
});

test("a workspace with rows does not call the seed", () => {
  reset();
  rows.Company = [{ id: "c1", name: "Acme" }];
  rows.Deal = [{ id: "d1", title: "Fleet rollout", stage: "lead" }];
  renderWorkspace();
  sync({ loading: false });
  expect(calls).toEqual([]);
  expect(seen.at(-1)!.loading).toBe(false);
});

test("rows that sync before the call answers wait for the pull that follows it", async () => {
  reset();
  renderWorkspace();
  sync({ loading: false });
  expect(calls).toEqual(["seedWorkspace"]);
  sync({ rows: seededRows() });
  expect(seen.at(-1)!.loading).toBe(true);
  await answer(true);
  await endPull();
  expect(seen.at(-1)!.loading).toBe(false);
});

test("a workspace with deals and no companies shows its deals and does not call the seed", () => {
  reset();
  rows.Deal = [{ id: "d1", title: "Fleet rollout", stage: "lead" }];
  renderWorkspace();
  sync({ loading: false });
  expect(calls).toEqual([]);
  expect(seen.at(-1)!.loading).toBe(false);
  expect(seen.at(-1)!.deals.length).toBe(1);
});
