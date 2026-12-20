import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, render, screen } from "@testing-library/react";

// The workspace's first step against a stubbed server: `joinTeam` and the
// replica's reconcile write to `events` in the order they run.
const events: string[] = [];
let joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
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
  }),
  useRouter: () => ({ push() {}, replace() {}, back() {} }),
  db: { useQuery: () => ({ data: [], loading: false }) },
}));
const realClient = await import("@pylonsync/client");
mock.module("@pylonsync/client", () => ({
  ...realClient,
  useAuth: () => ({ userId: "u1", signOut: async () => {} }),
}));

const { Workspace } = await import("../app/workspace");

afterEach(() => {
  cleanup();
  events.length = 0;
});

async function show() {
  await act(async () => {
    render(
      <Workspace pathname="/">
        {() => {
          events.push("render:workspace");
          return <p>workspace</p>;
        }}
      </Workspace>,
    );
  });
  await screen.findByText("workspace");
}

test("an account that just joined fetches the team's rows before the workspace shows", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: true };
  await show();
  expect(events.slice(0, 3)).toEqual([
    "call:joinTeam",
    "reconcile:User,Member,Settings,Request,Activity,Invite",
    "render:workspace",
  ]);
});

test("an account already on the team does not fetch again", async () => {
  joinResult = { member: true, role: "member", email: "pat@team.test", joined: false };
  await show();
  expect(events.some((e) => e.startsWith("reconcile:"))).toBe(false);
});
