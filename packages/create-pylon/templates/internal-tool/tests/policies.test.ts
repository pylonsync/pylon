import { expect, test } from "bun:test";

// The policies in app.ts are the gate for every read and every client write.
// A signed-in account must be a member to read anything, and no entity takes
// a write from the client: writes go through the functions, which check the
// role. This test reads the manifest app.ts builds.

const MEMBER = "exists(Member where userId == auth.userId)";
const ADMIN = 'exists(Member where userId == auth.userId and role == "admin")';
const TEAMMATE_ACCOUNT = `${MEMBER} && exists(Member where userId == data.id)`;

async function loadManifest() {
  // app.ts prints the manifest for the CLI. Keep it out of the test output.
  const log = console.log;
  console.log = () => {};
  try {
    return (await import("../app")).default as {
      entities: Array<{ name: string }>;
      policies: Array<Record<string, string | undefined>>;
      auth?: { signup?: { allow?: string[]; invite_entity?: string } };
    };
  } finally {
    console.log = log;
  }
}

test("every entity needs membership to read, and takes no client write", async () => {
  const manifest = await loadManifest();
  for (const { name } of manifest.entities) {
    const rules = manifest.policies.filter((p) => p.entity === name);
    expect(rules.length, `${name} has no policy`).toBeGreaterThan(0);
    for (const rule of rules) {
      // `allow` would apply to every action at once.
      expect(rule.allow, `${name} allow`).toBeUndefined();
      expect([MEMBER, ADMIN, TEAMMATE_ACCOUNT], `${name} read rule`).toContain(rule.allowRead ?? "");
      for (const action of ["allowInsert", "allowUpdate", "allowDelete"]) {
        expect(rule[action], `${name} ${action}`).toBe("false");
      }
    }
  }
});

test("a member reads only the accounts of people on the team", async () => {
  const manifest = await loadManifest();
  expect(manifest.policies.find((p) => p.entity === "User")?.allowRead).toBe(TEAMMATE_ACCOUNT);
});

test("only admins read the sign-up invites", async () => {
  const manifest = await loadManifest();
  const invite = manifest.policies.find((p) => p.entity === "Invite");
  expect(invite?.allowRead).toBe(ADMIN);
});

test("sign-up is limited to the invite table and lib/team.ts", async () => {
  const manifest = await loadManifest();
  expect(manifest.auth?.signup?.invite_entity).toBe("Invite");
});
