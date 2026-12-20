import { afterEach, expect, mock, setSystemTime, test } from "bun:test";
import { act, cleanup, render, screen } from "@testing-library/react";

// The workspace's first step against a stubbed server: `joinTeam` and the
// replica's reconcile write to `events` in the order they run. `replicaRows`
// is what the replica holds; a reconcile adds `afterReconcile` to it, as the
// tab that syncs does once its fetch lands.
const events: string[] = [];
let joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
let replicaRows: Record<string, Array<Record<string, unknown>>> = {};
let afterReconcile: Record<string, Array<Record<string, unknown>>> = {};
let queryRows: Record<string, Array<Record<string, unknown>>> = {};
/** The reconcile does not end, as with a server that does not answer. */
let reconcileHangs = false;
/** The reconcile rejects with this error. */
let reconcileFails: Error | null = null;
/** The reconcile reports that a fetch failed. */
let reconcileReportsFailure = false;
const real = await import("@pylonsync/react");
mock.module("@pylonsync/react", () => ({
  ...real,
  callFn: async (name: string) => {
    events.push(`call:${name}`);
    return name === "joinTeam" ? joinResult : {};
  },
  getSync: () => ({
    reconcile: async (entities: string[]) => {
      events.push(`reconcile:${entities.join(",")}`);
    },
    // Resolves once the rows are in the replica, as the engine does.
    reconcileAndWait: async (entities: string[]) => {
      events.push(`reconcile:${entities.join(",")}`);
      if (reconcileHangs) return new Promise<boolean>(() => {});
      if (reconcileFails) throw reconcileFails;
      if (reconcileReportsFailure) return false;
      await new Promise((resolve) => setTimeout(resolve, 150));
      for (const [entity, rows] of Object.entries(afterReconcile)) {
        replicaRows[entity] = [...(replicaRows[entity] ?? []), ...rows];
      }
      return true;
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

const { Workspace } = await import("../app/workspace");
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
  reconcileReportsFailure = false;
  window.localStorage.clear();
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

test("an account that just joined loads the team's rows before the workspace shows", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  afterReconcile = { Member: [MINE] };
  await show();
  expect(events.slice(0, 3)).toEqual([
    "call:joinTeam",
    "reconcile:User,Member,Settings,Request,Activity",
    "render:workspace",
  ]);
});

test("an account already on the team does not fetch again", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: false };
  replicaRows = { Member: [MINE] };
  window.localStorage.setItem("__APP_NAME_KEBAB__:team-loaded:u1", "1");
  await show();
  expect(events.some((e) => e.startsWith("reconcile:"))).toBe(false);
});

test("a stored replica with no completed team load fetches the team's rows once", async () => {
  // A page load after a load that timed out once the Member row arrived.
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: false };
  replicaRows = { Member: [MINE] };
  await show();
  expect(events.slice(0, 3)).toEqual([
    "call:joinTeam",
    "reconcile:User,Member,Settings,Request,Activity",
    "render:workspace",
  ]);
  cleanup();
  events.length = 0;
  await show();
  expect(events.filter((e) => e.startsWith("reconcile:User,Member"))).toEqual([]);
});

test("a reconcile whose fetch failed shows an error even when the replica holds the account's Member row", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  replicaRows = { Member: [MINE] };
  reconcileReportsFailure = true;
  await mount();
  expect(await screen.findByText("The team data did not load.", {}, { timeout: 3000 })).toBeTruthy();
  expect(events).not.toContain("render:workspace");
});

test("an account on the team whose replica lacks the team's rows fetches them", async () => {
  // A join that an earlier visit made, in a tab whose fetch did not land.
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: false };
  afterReconcile = { Member: [MINE] };
  await show();
  expect(events.slice(0, 3)).toEqual([
    "call:joinTeam",
    "reconcile:User,Member,Settings,Request,Activity",
    "render:workspace",
  ]);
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
});

test("a reconcile that fails shows its error even when the replica holds the account's Member row", async () => {
  // Another sync delivered the Member row, but the team's other rows did not load.
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  replicaRows = { Member: [MINE] };
  reconcileFails = new Error("The server refused the fetch.");
  await mount();
  expect(await screen.findByText("The server refused the fetch.", {}, { timeout: 3000 })).toBeTruthy();
  expect(events).not.toContain("render:workspace");
});

test("after a load that timed out, a retry fetches the team's rows again", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  reconcileHangs = true;
  await mount();
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 300));
  });
  setSystemTime(new Date(Date.now() + 60_000));
  expect(await screen.findByText("The team data did not load.", {}, { timeout: 3000 })).toBeTruthy();
  setSystemTime();

  // A later sync delivered the Member row only. The retry must not take that
  // as a complete load.
  replicaRows = { Member: [MINE] };
  reconcileHangs = false;
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: false };
  events.length = 0;
  await act(async () => {
    screen.getByText("Check again").click();
  });
  await screen.findByText("workspace", {}, { timeout: 3000 });
  expect(events.slice(0, 3)).toEqual([
    "call:joinTeam",
    "reconcile:User,Member,Settings,Request,Activity",
    "render:workspace",
  ]);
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
