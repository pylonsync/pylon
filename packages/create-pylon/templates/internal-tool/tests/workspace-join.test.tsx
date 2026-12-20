import { afterEach, expect, mock, setSystemTime, test } from "bun:test";
import { act, cleanup, render, screen } from "@testing-library/react";

// The workspace's first step against a stubbed server: `joinTeam` and the
// replica's reconcile write to `events` in the order they run. `replicaRows`
// is what the replica holds; a reconcile adds `afterReconcile` to it, as the
// leader tab does once its fetch lands.
const events: string[] = [];
let joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
let replicaRows: Record<string, Array<Record<string, unknown>>> = {};
let afterReconcile: Record<string, Array<Record<string, unknown>>> = {};
let queryRows: Record<string, Array<Record<string, unknown>>> = {};
/** The reconcile does not end, as with a server that does not answer. */
let reconcileHangs = false;
/** The reconcile rejects with this error. */
let reconcileFails: Error | null = null;
/** Reconciles that bring no rows before `afterReconcile` lands, as in a
 *  tab that is not the leader until it comes to the front. */
let emptyReconciles = 0;
/** Rows the replica gets as the fetch starts, before it ends, as when a
 *  change event delivers the Member row first. */
let atReconcileStart: Record<string, Array<Record<string, unknown>>> = {};
/** When set, the fetch ends only once this promise resolves. */
let reconcileGate: Promise<void> | null = null;
const real = await import("@pylonsync/react");
mock.module("@pylonsync/react", () => ({
  ...real,
  callFn: async (name: string) => {
    events.push(`call:${name}`);
    return name === "joinTeam" ? joinResult : {};
  },
  getSync: () => ({
    // Resolves once the fetched rows are in the replica, as in the leader tab.
    reconcile: async (entities: string[]) => {
      events.push(`reconcile:${entities.join(",")}`);
      if (reconcileHangs) return new Promise<void>(() => {});
      if (reconcileFails) throw reconcileFails;
      for (const [entity, rows] of Object.entries(atReconcileStart)) {
        replicaRows[entity] = [...(replicaRows[entity] ?? []), ...rows];
      }
      atReconcileStart = {};
      if (reconcileGate) await reconcileGate;
      await new Promise((resolve) => setTimeout(resolve, 50));
      if (entities.length === 1) return;
      if (emptyReconciles > 0) {
        emptyReconciles -= 1;
        return;
      }
      for (const [entity, rows] of Object.entries(afterReconcile)) {
        replicaRows[entity] = [...(replicaRows[entity] ?? []), ...rows];
      }
    },
    store: { list: (entity: string) => replicaRows[entity] ?? [] },
  }),
  useRouter: () => ({ push() {}, replace() {}, back() {} }),
  db: { useQuery: (entity: string) => ({ data: queryRows[entity] ?? [], loading: false }) },
}));
const realClient = await import("@pylonsync/client");
mock.module("@pylonsync/client", () => ({
  ...realClient,
  useAuth: () => ({ userId: "u1", signOut: async () => {} }),
}));

const { Workspace, forgetTeamLoad } = await import("../app/workspace");
type Data = Parameters<Parameters<typeof Workspace>[0]["children"]>[0];

const MINE = { id: "m1", email: "pat@team.test", userId: "u1", role: "member" };
let shown: Data | null = null;

afterEach(() => {
  cleanup();
  events.length = 0;
  replicaRows = {};
  afterReconcile = {};
  queryRows = {};
  reconcileHangs = false;
  reconcileFails = null;
  emptyReconciles = 0;
  atReconcileStart = {};
  reconcileGate = null;
  forgetTeamLoad();
  shown = null;
  setSystemTime();
});

async function mount() {
  await act(async () => {
    render(
      <Workspace pathname="/">
        {(data) => {
          shown = data;
          events.push("render:workspace");
          return <p>workspace</p>;
        }}
      </Workspace>,
    );
  });
}

async function show() {
  await mount();
  await screen.findByText("workspace", {}, { timeout: 3000 });
}

const TEAM = "reconcile:User,Member,Settings,Request,Activity";

test("an account that just joined loads the team's rows before the workspace shows", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  afterReconcile = { Member: [MINE] };
  await show();
  expect(events.slice(0, 3)).toEqual(["call:joinTeam", TEAM, "render:workspace"]);
});

test("an account already on the team does not fetch again", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: false };
  replicaRows = { Member: [MINE] };
  await show();
  expect(events.some((e) => e === TEAM)).toBe(false);
});

test("after a join, the team's rows are fetched also when the replica holds the account's Member row", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  replicaRows = { Member: [MINE] };
  await show();
  expect(events.slice(0, 3)).toEqual(["call:joinTeam", TEAM, "render:workspace"]);
});

test("an account on the team whose replica lacks the team's rows fetches them", async () => {
  // A join that an earlier visit made, in a tab whose fetch did not land.
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: false };
  afterReconcile = { Member: [MINE] };
  await show();
  expect(events.slice(0, 3)).toEqual(["call:joinTeam", TEAM, "render:workspace"]);
});

test("a fetch that brings no rows is asked again until the rows arrive", async () => {
  // This tab is not the leader at first: its reconcile fetches nothing.
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  afterReconcile = { Member: [MINE] };
  emptyReconciles = 1;
  await mount();
  await screen.findByText("workspace", {}, { timeout: 3000 });
  expect(events.filter((e) => e === TEAM)).toHaveLength(2);
});

test("the workspace does not show while the team's rows have not loaded", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  await mount();
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 300));
  });
  expect(screen.queryByText("workspace")).toBeNull();
  setSystemTime(new Date(Date.now() + 60_000));
  expect(await screen.findByText("The team data did not load.", {}, { timeout: 3000 })).toBeTruthy();
  expect(events).not.toContain("render:workspace");
});

test("the workspace waits for the fetch to end when the Member row arrives first", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  atReconcileStart = { Member: [MINE] };
  let release: () => void = () => {};
  reconcileGate = new Promise<void>((resolve) => {
    release = resolve;
  });
  await mount();
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 1_300));
  });
  expect(screen.queryByText("workspace")).toBeNull();
  expect(events.filter((e) => e === TEAM)).toHaveLength(1);
  await act(async () => {
    release();
  });
  await screen.findByText("workspace", {}, { timeout: 3000 });
});

test("a fetch that ends just after a retry pause starts is not sent again", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  afterReconcile = { Member: [MINE] };
  let release: () => void = () => {};
  reconcileGate = new Promise<void>((resolve) => {
    release = resolve;
  });
  await mount();
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 1_020));
    release();
  });
  await screen.findByText("workspace", {}, { timeout: 3000 });
  expect(events.filter((e) => e === TEAM)).toHaveLength(1);
});

test("a fetch that ends after the deadline lets Check again open the workspace", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  afterReconcile = { Member: [MINE] };
  let release: () => void = () => {};
  reconcileGate = new Promise<void>((resolve) => {
    release = resolve;
  });
  await mount();
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 300));
  });
  setSystemTime(new Date(Date.now() + 60_000));
  expect(await screen.findByText("The team data did not load.", {}, { timeout: 3000 })).toBeTruthy();
  setSystemTime();
  await act(async () => {
    release();
    await new Promise((resolve) => setTimeout(resolve, 100));
  });

  reconcileHangs = true;
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: false };
  events.length = 0;
  await act(async () => {
    screen.getByText("Check again").click();
  });
  await screen.findByText("workspace", {}, { timeout: 3000 });
  expect(events.filter((e) => e === TEAM)).toHaveLength(0);
});

test("a reconcile that does not end counts toward the load timeout", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  reconcileHangs = true;
  await mount();
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 300));
  });
  setSystemTime(new Date(Date.now() + 60_000));
  expect(await screen.findByText("The team data did not load.", {}, { timeout: 3000 })).toBeTruthy();
  expect(events).not.toContain("render:workspace");
  // The fetch that does not answer is not sent again.
  expect(events.filter((e) => e === TEAM)).toHaveLength(1);
});

test("a reconcile that fails shows its error", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  reconcileFails = new Error("The server refused the fetch.");
  await mount();
  expect(await screen.findByText("The server refused the fetch.", {}, { timeout: 3000 })).toBeTruthy();
  expect(events).not.toContain("render:workspace");
});

test("after a load that timed out, Check again fetches the team's rows also when the Member row is in the replica", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  await mount();
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 300));
  });
  setSystemTime(new Date(Date.now() + 60_000));
  expect(await screen.findByText("The team data did not load.", {}, { timeout: 3000 })).toBeTruthy();
  setSystemTime();

  // A later sync delivered only the Member row. Check again still fetches.
  replicaRows = { Member: [MINE] };
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: false };
  events.length = 0;
  await act(async () => {
    screen.getByText("Check again").click();
  });
  await screen.findByText("workspace", {}, { timeout: 3000 });
  expect(events.slice(0, 3)).toEqual(["call:joinTeam", TEAM, "render:workspace"]);
});

test("a teammate whose account row is not loaded is unknown, and the accounts load again", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: false };
  replicaRows = { Member: [MINE] };
  queryRows = {
    Member: [MINE, { id: "m2", email: "kai@team.test", userId: "u2", role: "member" }],
    User: [{ id: "u1", email: "pat@team.test", emailVerified: "2026-03-01T00:00:00.000Z" }],
  };
  await show();
  const kai = shown?.team.find((m) => m.userId === "u2");
  expect(kai?.verified).toBeNull();
  expect(shown?.team.find((m) => m.userId === "u1")?.verified).toBe(true);
  expect(events).toContain("reconcile:User");
});
