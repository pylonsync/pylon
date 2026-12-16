// The server clamps $limit to PYLON_QUERY_MAX_LIMIT, so a read can return
// fewer rows than asked for while more rows match. These tests run the
// functions that read or delete many rows against a fake with a small cap.
import { afterEach, expect, test } from "bun:test";
import deleteProject from "../functions/deleteProject";
import createProject from "../functions/createProject";
import createTask from "../functions/createTask";
import deleteWorkspace from "../functions/deleteWorkspace";
import seedWorkspace from "../functions/seedWorkspace";
import deleteWorkspaceData from "../functions/_deleteWorkspaceData";
import workspaceBilling from "../functions/_workspaceBilling";
import updateProfile from "../functions/updateProfile";
import { createAndOpenWorkspace } from "../lib/workspace";

type Row = Record<string, unknown> & { id: string };
type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown, args: Record<string, unknown>) =>
  (def as { handler: Handler }).handler(ctx, args);

const MAX_LIMIT = 30;

function matches(row: Row, filter: Record<string, unknown>): boolean {
  return Object.entries(filter).every(([key, want]) => {
    if (key.startsWith("$")) return true;
    if (want && typeof want === "object" && "$gt" in want) {
      return String(row[key]) > String((want as { $gt: unknown }).$gt);
    }
    return row[key] === want;
  });
}

function fakeCtx() {
  const tables = new Map<string, Row[]>();
  const locks: string[] = [];
  // Locks and deletes in call order.
  const ops: string[] = [];
  let seq = 0;
  const table = (name: string) => {
    if (!tables.has(name)) tables.set(name, []);
    return tables.get(name)!;
  };
  const db = {
    async insert(entity: string, data: Record<string, unknown>) {
      const id = `${entity}_${String(++seq).padStart(5, "0")}`;
      table(entity).push({ ...data, id });
      return id;
    },
    async update(entity: string, id: string, data: Record<string, unknown>) {
      const row = table(entity).find((r) => r.id === id);
      if (row) Object.assign(row, data);
      return !!row;
    },
    async delete(entity: string, id: string) {
      ops.push(`delete ${entity} ${id}`);
      const rows = table(entity);
      const i = rows.findIndex((r) => r.id === id);
      if (i === -1) return false;
      rows.splice(i, 1);
      return true;
    },
    async get(entity: string, id: string) {
      return table(entity).find((r) => r.id === id) ?? null;
    },
    async query(entity: string, filter: Record<string, unknown>) {
      let rows = table(entity).filter((r) => matches(r, filter));
      if (filter.$order) rows = [...rows].sort((a, b) => a.id.localeCompare(b.id));
      const offset = typeof filter.$offset === "number" ? filter.$offset : 0;
      const asked = typeof filter.$limit === "number" ? filter.$limit : MAX_LIMIT;
      return rows.slice(offset, offset + Math.min(asked, MAX_LIMIT));
    },
    async count(entity: string, filter: Record<string, unknown> = {}) {
      return table(entity).filter((r) => matches(r, filter)).length;
    },
    async advisoryLock(key: string) {
      locks.push(key);
      ops.push(`lock ${key}`);
    },
  };
  const fns: Record<string, unknown> = {
    _deleteWorkspaceData: deleteWorkspaceData,
    _workspaceBilling: workspaceBilling,
  };
  const ctx = {
    auth: { userId: "u1" },
    env: {} as Record<string, string>,
    db: { ...db, unsafe: db },
    async requireMember() {},
    error: (code: string, message: string) => Object.assign(new Error(`${code}: ${message}`), { code }),
    runQuery: (name: string, args: Record<string, unknown>) => run(fns[name], ctx, args),
    runMutation: (name: string, args: Record<string, unknown>) => run(fns[name], ctx, args),
  };
  table("Org").push({ id: "o1", name: "Acme" });
  return { ctx, db, table, locks, ops };
}

/** A fake Stripe API. Records each call and answers from `subs` and `sessions`. */
function fakeStripe(subs: Array<{ id: string; status: string; cancel_at_period_end?: boolean }>, sessions: string[] = []) {
  const calls: string[] = [];
  globalThis.fetch = (async (input: string | URL, init?: RequestInit) => {
    const url = new URL(String(input));
    const method = init?.method ?? "GET";
    calls.push(`${method} ${url.pathname}`);
    let body: unknown = {};
    if (method === "GET" && url.pathname === "/v1/subscriptions") {
      body = { data: subs, has_more: false };
    } else if (method === "GET" && url.pathname === "/v1/checkout/sessions") {
      body = { data: sessions.map((id) => ({ id })), has_more: false };
    } else if (method === "DELETE" && url.pathname.startsWith("/v1/subscriptions/")) {
      const sub = subs.find((s) => url.pathname.endsWith(`/${s.id}`));
      if (sub) sub.status = "canceled";
      body = sub ?? {};
    }
    return new Response(JSON.stringify(body), { status: 200 });
  }) as typeof fetch;
  return calls;
}

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

test("deleteProject deletes every task when the server caps the page", async () => {
  const { ctx, db, table } = fakeCtx();
  const projectId = await db.insert("Project", { orgId: "o1", name: "Launch", status: "active" });
  for (let i = 0; i < 95; i++) await db.insert("Task", { orgId: "o1", projectId, title: `t${i}` });
  const result = await run(deleteProject, ctx, { projectId });
  expect(result.tasks).toBe(95);
  expect(table("Task")).toHaveLength(0);
  expect(table("Project")).toHaveLength(0);
});

test("deleteProject takes the project-count lock before the project lock", async () => {
  const { ctx, db, locks } = fakeCtx();
  const projectId = await db.insert("Project", { orgId: "o1", name: "Launch", status: "archived" });
  await run(deleteProject, ctx, { projectId });
  // activeProjectCount reads two counts under this lock, so a delete must
  // not run between them.
  expect(locks).toEqual(["org-projects:o1", `project:${projectId}`]);
});

test("updateProfile renames the assignee on every task when the server caps the page", async () => {
  const { ctx, db, table } = fakeCtx();
  await db.insert("OrgMember", { orgId: "o1", userId: "u1", role: "owner" });
  for (let i = 0; i < 95; i++) {
    await db.insert("Task", { orgId: "o1", projectId: "p", assigneeId: "u1", assigneeName: "Old" });
  }
  await run(updateProfile, ctx, { displayName: "New" });
  expect(table("Task").filter((t) => t.assigneeName !== "New")).toHaveLength(0);
});

test("deleteWorkspace deletes the projects and tasks, not only the Org row", async () => {
  const { ctx, db, table } = fakeCtx();
  await db.insert("OrgMember", { orgId: "o1", userId: "u1", role: "owner" });
  await db.insert("OrgMember", { orgId: "o2", userId: "u1", role: "owner" });
  table("Org").push({ id: "o2", name: "Other" });
  for (let p = 0; p < 3; p++) {
    const projectId = await db.insert("Project", { orgId: "o1", name: `p${p}`, status: "active" });
    for (let i = 0; i < 40; i++) await db.insert("Task", { orgId: "o1", projectId });
  }
  const keep = await db.insert("Project", { orgId: "o2", name: "keep", status: "active" });
  await db.insert("Task", { orgId: "o2", projectId: keep });

  const result = await run(deleteWorkspace, ctx, { orgId: "o1" });
  expect(result).toEqual({ ok: true, projects: 3, tasks: 120 });
  expect(table("Task").map((t) => t.orgId)).toEqual(["o2"]);
  expect(table("Project").map((p) => p.orgId)).toEqual(["o2"]);
  expect(table("OrgMember").map((m) => m.orgId)).toEqual(["o2"]);
  expect(table("Org").map((o) => o.id)).toEqual(["o2"]);
});

test("deleteWorkspace refuses while a subscription still renews", async () => {
  const { ctx, db, table } = fakeCtx();
  await db.insert("StripeSubscription", { referenceId: "o1", plan: "pro", status: "active" });
  await expect(run(deleteWorkspace, ctx, { orgId: "o1" })).rejects.toThrow("Cancel the subscription");
  expect(table("Org")).toHaveLength(1);
});

test("deleteWorkspace finds a renewing subscription after a full page of canceled ones", async () => {
  const { ctx, db, table } = fakeCtx();
  for (let i = 0; i < MAX_LIMIT + 5; i++) {
    await db.insert("StripeSubscription", { referenceId: "o1", plan: "pro", status: "canceled" });
  }
  await db.insert("StripeSubscription", { referenceId: "o1", plan: "pro", status: "active" });
  await expect(run(deleteWorkspace, ctx, { orgId: "o1" })).rejects.toThrow("Cancel the subscription");
  expect(table("Org")).toHaveLength(1);
});

test("deleteWorkspace asks Stripe, not the local row, whether the subscription renews", async () => {
  const { ctx, db, table } = fakeCtx();
  ctx.env.STRIPE_SECRET_KEY = "sk_test_x";
  table("Org")[0].stripeCustomerId = "cus_1";
  // The owner restored the subscription; the webhook has not arrived yet.
  await db.insert("StripeSubscription", {
    referenceId: "o1",
    plan: "pro",
    status: "active",
    cancelAtPeriodEnd: true,
    stripeSubscriptionId: "sub_1",
  });
  const calls = fakeStripe([{ id: "sub_1", status: "active", cancel_at_period_end: false }]);
  await expect(run(deleteWorkspace, ctx, { orgId: "o1" })).rejects.toThrow("Cancel the subscription");
  expect(table("Org")).toHaveLength(1);
  expect(calls.filter((c) => c.startsWith("DELETE"))).toEqual([]);
});

test("deleteWorkspace ends a canceling subscription and open checkouts in Stripe", async () => {
  const { ctx, db, table } = fakeCtx();
  ctx.env.STRIPE_SECRET_KEY = "sk_test_x";
  table("Org")[0].stripeCustomerId = "cus_1";
  await db.insert("StripeSubscription", { referenceId: "o1", plan: "pro", status: "active", cancelAtPeriodEnd: true });
  const subs = [
    { id: "sub_1", status: "active", cancel_at_period_end: true },
    { id: "sub_0", status: "canceled" },
  ];
  const calls = fakeStripe(subs, ["cs_1"]);
  await run(deleteWorkspace, ctx, { orgId: "o1" });
  expect(calls).toContain("POST /v1/checkout/sessions/cs_1/expire");
  expect(calls).toContain("DELETE /v1/subscriptions/sub_1");
  expect(calls).not.toContain("DELETE /v1/subscriptions/sub_0");
  expect(table("Org")).toHaveLength(0);
  expect(table("StripeSubscription")).toHaveLength(0);
});

test("deleteWorkspace locks each project before it deletes the project's tasks", async () => {
  const { ctx, db, ops } = fakeCtx();
  const projectId = await db.insert("Project", { orgId: "o1", name: "Launch", status: "active" });
  const taskId = await db.insert("Task", { orgId: "o1", projectId });
  await run(deleteWorkspace, ctx, { orgId: "o1" });
  // createTask takes only the project lock, so the tasks must go after it.
  const lock = ops.indexOf(`lock project:${projectId}`);
  expect(lock).toBeGreaterThan(-1);
  expect(lock).toBeLessThan(ops.indexOf(`delete Task ${taskId}`));
  expect(ops.indexOf(`delete Task ${taskId}`)).toBeLessThan(ops.indexOf(`delete Project ${projectId}`));
});

test("a create that waited on the lock adds nothing to a deleted workspace", async () => {
  const { ctx, db, table } = fakeCtx();
  const projectId = await db.insert("Project", { orgId: "o1", name: "Launch", status: "active" });
  await run(deleteWorkspace, ctx, { orgId: "o1" });
  // Each request below passed its membership check before the delete.
  await expect(run(createProject, ctx, { orgId: "o1", name: "Late" })).rejects.toThrow("NOT_FOUND");
  await expect(run(seedWorkspace, ctx, { orgId: "o1" })).rejects.toThrow("NOT_FOUND");
  await expect(run(createTask, ctx, { projectId, title: "Late" })).rejects.toThrow("NOT_FOUND");
  expect(table("Project")).toHaveLength(0);
  expect(table("Task")).toHaveLength(0);
});

test("a failed switch after a create does not let the caller create a second workspace", async () => {
  let creates = 0;
  const result = await createAndOpenWorkspace("Side", {
    createOrg: async () => ({ id: `org-${++creates}` }),
    selectOrg: async () => {
      throw new Error("Network error");
    },
  });
  expect(creates).toBe(1);
  expect(result.id).toBe("org-1");
  expect(result.openError).toBeInstanceOf(Error);
});
