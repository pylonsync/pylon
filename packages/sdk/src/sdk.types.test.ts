import { describe, expect, test } from "bun:test";
import { auth, buildManifest, entity, field, requireEnv } from "./index";

/**
 * The shape callers actually hit.
 *
 * `EntityDefinition.sync` and the `entity(name, fields, options)` options
 * parameter declare the same field twice, and they drifted the moment
 * `SyncScope` was added: the interface accepted a scope, the function did not,
 * so `sync: { limit: 2000 }` was a type error in every real app while the
 * feature looked shipped. These assert through `entity()` — the public door —
 * so the two can't diverge again unnoticed.
 */
describe("entity() sync option", () => {
  const fields = { orgId: field.string(), views: field.int() };

  const manifestFor = (e: ReturnType<typeof entity>) =>
    buildManifest({
      name: "t",
      version: "1",
      entities: [e],
      policies: [],
      queries: [],
      actions: [],
      routes: [],
    }) as unknown as {
      entities: Array<{
        name: string;
        sync?: boolean;
        sync_scope?: string;
        sync_limit?: number;
      }>;
    };

  test("accepts a scope object, not just a boolean", () => {
    const e = entity("Snap", fields, {
      sync: { where: "data.orgId == auth.tenantId", limit: 2000 },
    });
    expect(e.sync).toEqual({
      where: "data.orgId == auth.tenantId",
      limit: 2000,
    });
  });

  test("a scope reaches the manifest as flat sibling keys", () => {
    // Flattened so `sync` stays a bool on the wire — an older binary reading a
    // newer manifest replicates everything instead of failing to parse.
    const snap = manifestFor(
      entity("Snap", fields, {
        sync: { where: "data.orgId == auth.tenantId", limit: 2000 },
      }),
    ).entities[0];
    expect(snap.sync).toBeUndefined(); // still the default: true
    expect(snap.sync_scope).toBe("data.orgId == auth.tenantId");
    expect(snap.sync_limit).toBe(2000);
  });

  test("a limit with no predicate emits no scope expression", () => {
    const snap = manifestFor(entity("Snap", fields, { sync: { limit: 500 } }))
      .entities[0];
    expect(snap.sync_scope).toBeUndefined();
    expect(snap.sync_limit).toBe(500);
  });

  test("sync: false still opts out entirely", () => {
    expect(manifestFor(entity("Snap", fields, { sync: false })).entities[0].sync)
      .toBe(false);
  });
});

describe("custom organization roles", () => {
  const base = {
    name: "roles",
    version: "1",
    entities: [],
    policies: [],
    routes: [],
  };

  test("buildManifest accepts the concise auth.orgRoles form", () => {
    const manifest = buildManifest({
      ...base,
      auth: { orgRoles: ["reviewer", "speaker_manager"] },
    });
    expect(manifest.auth?.org_roles).toEqual([
      "reviewer",
      "speaker_manager",
    ]);
  });

  test("the auth() helper emits the same role allowlist", () => {
    expect(auth({ orgRoles: ["billing"] }).org_roles).toEqual(["billing"]);
  });

  test("invalid, duplicate, and redeclared built-in roles fail clearly", () => {
    expect(() => auth({ orgRoles: ["Reviewer"] })).toThrow(
      "Invalid organization role",
    );
    expect(() => auth({ orgRoles: ["reviewer", "reviewer"] })).toThrow(
      "Duplicate organization role",
    );
    expect(() => auth({ orgRoles: ["member"] })).toThrow("is built in");
  });
});

describe("auth() password sign-up", () => {
  test("is in the manifest only when it is off", () => {
    expect(auth({ password: { signUp: false } }).password).toEqual({ sign_up_disabled: true });
    expect("password" in auth({ password: { signUp: true } })).toBe(false);
    expect("password" in auth({})).toBe(false);
  });
});

describe("auth() account deletion hook", () => {
  test("names the function in the manifest only when configured", () => {
    expect(auth({ onDeleteAccount: "purgeMyData" }).on_delete_account).toBe("purgeMyData");
    expect("on_delete_account" in auth({})).toBe(false);
  });
});

// ---------------------------------------------------------------------------
// requiredEnv
// ---------------------------------------------------------------------------

test("requiredEnv only appears in the manifest when something is declared", () => {
  const bare = buildManifest({
    name: "app",
    version: "1.0.0",
    entities: [],
    routes: [],
  });
  // An empty key in every manifest is noise the Rust side then has to ignore.
  expect("requiredEnv" in bare).toBe(false);

  const declared = buildManifest({
    name: "app",
    version: "1.0.0",
    entities: [],
    routes: [],
    requiredEnv: [requireEnv("SITE_URL", "the public origin")],
  });
  expect(declared.requiredEnv).toEqual([
    { name: "SITE_URL", description: "the public origin" },
  ]);
});

test("requireEnv keeps the description, because that is what the failure prints", () => {
  const v = requireEnv("STRIPE_WEBHOOK_SECRET", "payments post here and are dropped without it");
  expect(v.name).toBe("STRIPE_WEBHOOK_SECRET");
  expect(v.description).toContain("dropped");
});
