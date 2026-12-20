// The server clamps $limit to PYLON_QUERY_MAX_LIMIT, so a read can return
// fewer rows than asked for while more rows match. These tests run the
// functions that read or delete many rows against a fake with a small cap.
import { afterEach, expect, setSystemTime, test } from "bun:test";
import deleteProject from "../functions/deleteProject";
import createProject from "../functions/createProject";
import createTask from "../functions/createTask";
import deleteWorkspace from "../functions/deleteWorkspace";
import seedWorkspace from "../functions/seedWorkspace";
import deleteWorkspaceData from "../functions/_deleteWorkspaceData";
import workspaceBilling from "../functions/_workspaceBilling";
import setCustomerId from "../functions/_pylonStripeSetCustomerId";
import dueWorkspaceCleanups from "../functions/_dueWorkspaceCleanups";
import recordWorkspaceCleanup from "../functions/_recordWorkspaceCleanup";
import recordWorkspaceCleanupStep from "../functions/_recordWorkspaceCleanupStep";
import cleanupDeletedWorkspaces, { RUN_BUDGET_MS } from "../functions/cleanupDeletedWorkspaces";
import findByCustomerId from "../functions/_pylonStripeFindByCustomerId";
import {
  CLEANUP_EVERY_MS,
  CLEANUP_WAITING_EVERY_MS,
  CLEANUP_WINDOW_MS,
  expireIfWorkspaceDeleted,
  nextCleanupStep,
} from "../lib/workspace-billing";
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
    if (want && typeof want === "object" && "$lte" in want) {
      return String(row[key]) <= String((want as { $lte: unknown }).$lte);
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
      if (filter.$order) {
        const key = Object.keys(filter.$order as object)[0];
        rows = [...rows].sort((a, b) => String(a[key]).localeCompare(String(b[key])));
      }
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
    _pylonStripeSetCustomerId: setCustomerId,
    _dueWorkspaceCleanups: dueWorkspaceCleanups,
    _recordWorkspaceCleanup: recordWorkspaceCleanup,
    _recordWorkspaceCleanupStep: recordWorkspaceCleanupStep,
    _pylonStripeGetCustomerHolder: {
      handler: async (_ctx: unknown, args: { entity: string; id: string }) => db.get(args.entity, args.id),
    },
  };
  const ctx = {
    auth: { userId: "u1", tenantId: "o1", async elevate() {} },
    env: {} as Record<string, string>,
    db: { ...db, unsafe: db },
    async requireMember() {},
    error: (code: string, message: string) => Object.assign(new Error(`${code}: ${message}`), { code }),
    runQuery: (name: string, args: Record<string, unknown>) => run(fns[name], ctx, args),
    runMutation: (name: string, args: Record<string, unknown>) => run(fns[name], ctx, args),
  };
  table("Org").push({ id: "o1", name: "Acme" });
  return { ctx, db, table, locks, ops, fns };
}

type FakeSub = { id: string; status: string; cancel_at_period_end?: boolean; created?: number };
type FakeInvoice = {
  id: string;
  subscription: string;
  amount_paid: number;
  payment_intent: string;
  /** Default "paid". */
  status?: string;
  /** The payment intent's status. Default "succeeded". */
  paymentStatus?: string;
};
type FakeRefund = { id: string; payment_intent: string; amount: number; status: string };

/**
 * A fake Stripe API with one account for each customer: its subscriptions
 * and its open Checkout pages, and the invoices and refunds of the
 * subscriptions. Set `down` to make every call fail, and `refundStatus` for
 * the status of a new refund.
 */
function fakeStripeCustomers(
  customers: Record<string, { subs?: FakeSub[]; sessions?: string[] }>,
  invoices: FakeInvoice[] = [],
) {
  const calls: string[] = [];
  const refunds: Array<{ paymentIntent: string | null; idempotencyKey: string | null }> = [];
  const refundRows: FakeRefund[] = [];
  const state = {
    down: false,
    checkoutDown: false,
    refundStatus: "succeeded",
    onCall: null as null | ((path: string, customer: string) => void),
  };
  const account = (id: string) => (customers[id] ??= {});
  globalThis.fetch = (async (input: string | URL, init?: RequestInit) => {
    const url = new URL(String(input));
    const method = init?.method ?? "GET";
    const customer = url.searchParams.get("customer") ?? "";
    calls.push(`${method} ${url.pathname}${customer ? ` ${customer}` : ""}`);
    state.onCall?.(url.pathname, customer);
    if (state.down || (state.checkoutDown && url.pathname.startsWith("/v1/checkout/"))) {
      return new Response(JSON.stringify({ error: { message: "Stripe is down" } }), { status: 500 });
    }
    let body: unknown = {};
    if (method === "GET" && url.pathname === "/v1/subscriptions") {
      body = { data: account(customer).subs ?? [], has_more: false };
    } else if (method === "GET" && url.pathname === "/v1/checkout/sessions") {
      body = { data: (account(customer).sessions ?? []).map((id) => ({ id })), has_more: false };
    } else if (method === "POST" && url.pathname.endsWith("/expire")) {
      for (const a of Object.values(customers)) a.sessions = (a.sessions ?? []).filter((id) => !url.pathname.includes(`/${id}/`));
    } else if (method === "DELETE" && url.pathname.startsWith("/v1/subscriptions/")) {
      for (const a of Object.values(customers)) {
        for (const sub of a.subs ?? []) if (url.pathname.endsWith(`/${sub.id}`)) sub.status = "canceled";
      }
    } else if (method === "GET" && url.pathname === "/v1/invoices") {
      const sub = url.searchParams.get("subscription");
      const expand = url.searchParams.getAll("expand[]").includes("data.payment_intent");
      body = {
        data: invoices
          .filter((i) => i.subscription === sub)
          .map((i) => ({
            id: i.id,
            status: i.status ?? "paid",
            amount_paid: i.amount_paid,
            payment_intent: expand ? { id: i.payment_intent, status: i.paymentStatus ?? "succeeded" } : i.payment_intent,
          })),
        has_more: false,
      };
    } else if (method === "DELETE" && url.pathname.startsWith("/v1/invoices/")) {
      const invoice = invoices.find((i) => url.pathname.endsWith(`/${i.id}`));
      if (invoice) invoice.status = "deleted";
    } else if (method === "POST" && url.pathname.endsWith("/void")) {
      const invoice = invoices.find((i) => url.pathname.includes(`/${i.id}/`));
      if (invoice) invoice.status = "void";
    } else if (method === "GET" && url.pathname === "/v1/refunds") {
      body = { data: refundRows.filter((r) => r.payment_intent === url.searchParams.get("payment_intent")), has_more: false };
    } else if (method === "POST" && url.pathname === "/v1/refunds") {
      const form = new URLSearchParams(String(init?.body ?? ""));
      const headers = new Headers(init?.headers);
      refunds.push({ paymentIntent: form.get("payment_intent"), idempotencyKey: headers.get("Idempotency-Key") });
      const invoice = invoices.find((i) => i.payment_intent === form.get("payment_intent"));
      const row = {
        id: `re_${refundRows.length + 1}`,
        payment_intent: String(form.get("payment_intent")),
        amount: invoice?.amount_paid ?? 0,
        status: state.refundStatus,
      };
      refundRows.push(row);
      body = row;
    }
    return new Response(JSON.stringify(body), { status: 200 });
  }) as typeof fetch;
  return { calls, customers, state, refunds, refundRows };
}

const changes = (calls: string[]) => calls.filter((c) => !c.startsWith("GET"));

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
  await run(cleanupDeletedWorkspaces, ctx, {});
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

// Workspace deletion with Stripe billing. Codex round 4.

function stripeWorkspace() {
  const fake = fakeCtx();
  fake.ctx.env.STRIPE_SECRET_KEY = "sk_test_x";
  fake.table("Org")[0].stripeCustomerId = "cus_1";
  return fake;
}

test("a failed delete leaves every subscription as it was", async () => {
  const { ctx, table, fns } = stripeWorkspace();
  const stripe = fakeStripeCustomers({
    cus_1: { subs: [{ id: "sub_1", status: "active", cancel_at_period_end: true }], sessions: ["cs_1"] },
  });
  fns._deleteWorkspaceData = {
    handler: async () => {
      throw new Error("TIMEOUT: the database did not answer");
    },
  };
  await expect(run(deleteWorkspace, ctx, { orgId: "o1" })).rejects.toThrow("TIMEOUT");
  // The paid period continues, and the owner can try again. Only the open
  // Checkout page is gone.
  expect(changes(stripe.calls)).toEqual(["POST /v1/checkout/sessions/cs_1/expire"]);
  expect(stripe.customers.cus_1.subs?.[0].status).toBe("active");
  expect(table("Org")).toHaveLength(1);
});

test("deleteWorkspace checks the subscriptions of every customer of the workspace", async () => {
  const { ctx, db, table } = stripeWorkspace();
  // A second first Checkout replaced cus_1 on the Org row with cus_2.
  table("Org")[0].stripeCustomerId = "cus_2";
  await db.insert("OrgStripeCustomer", { orgId: "o1", customerId: "cus_1" });
  await db.insert("OrgStripeCustomer", { orgId: "o1", customerId: "cus_2" });
  fakeStripeCustomers({ cus_1: { subs: [{ id: "sub_1", status: "active" }] }, cus_2: {} });
  await expect(run(deleteWorkspace, ctx, { orgId: "o1" })).rejects.toThrow("Cancel the subscription");
  expect(table("Org")).toHaveLength(1);
});

test("deleteWorkspace checks the customer on a subscription row", async () => {
  const { ctx, db, table } = stripeWorkspace();
  await db.insert("StripeSubscription", {
    referenceId: "o1",
    plan: "pro",
    status: "canceled",
    stripeCustomerId: "cus_0",
    stripeSubscriptionId: "sub_0",
  });
  // The webhook row is out of date: Stripe has the subscription active.
  fakeStripeCustomers({ cus_0: { subs: [{ id: "sub_0", status: "active" }] }, cus_1: {} });
  await expect(run(deleteWorkspace, ctx, { orgId: "o1" })).rejects.toThrow("Cancel the subscription");
  expect(table("Org")).toHaveLength(1);
});

test("the delete fails when the workspace got a customer after the Stripe check", async () => {
  const { ctx, db, table } = stripeWorkspace();
  await db.insert("OrgStripeCustomer", { orgId: "o1", customerId: "cus_late" });
  await expect(
    run(deleteWorkspaceData, ctx, { orgId: "o1", checkedCustomerIds: ["cus_1"] }),
  ).rejects.toThrow("BILLING_CHANGED");
  expect(table("Org")).toHaveLength(1);
});

test("a first Checkout records its customer, and fails after the workspace is deleted", async () => {
  const { ctx, table, locks } = fakeCtx();
  await run(setCustomerId, ctx, { entity: "Org", id: "o1", stripeCustomerId: "cus_9" });
  expect(table("Org")[0].stripeCustomerId).toBe("cus_9");
  expect(table("OrgStripeCustomer").map((r) => [r.orgId, r.customerId])).toEqual([["o1", "cus_9"]]);
  // _deleteWorkspaceData takes the same lock.
  expect(locks).toEqual(["org-billing:o1"]);

  table("Org").splice(0, 1);
  await expect(
    run(setCustomerId, ctx, { entity: "Org", id: "o1", stripeCustomerId: "cus_10" }),
  ).rejects.toThrow("NOT_FOUND");
  expect(table("OrgStripeCustomer")).toHaveLength(1);
});

test("_deleteWorkspaceData takes the billing lock before it reads the customers", async () => {
  const { ctx, ops } = stripeWorkspace();
  await run(deleteWorkspaceData, ctx, { orgId: "o1", checkedCustomerIds: ["cus_1"] });
  expect(ops.indexOf("lock org-billing:o1")).toBeGreaterThan(-1);
  expect(ops.indexOf("lock org-billing:o1")).toBeLessThan(ops.indexOf("delete Org o1"));
});

test("a Checkout page made while the workspace is deleted is expired", async () => {
  const { ctx, table } = stripeWorkspace();
  const stripe = fakeStripeCustomers({ cus_1: { sessions: ["cs_new"] } });
  const plugin = {
    type: "action",
    handler: async () => {
      // deleteWorkspace commits while Stripe creates the page.
      table("Org").splice(0, 1);
      return { id: "cs_new", url: "https://checkout.stripe.test/cs_new" };
    },
  };
  const checkout = expireIfWorkspaceDeleted(plugin);
  await expect(run(checkout, ctx, { plan: "pro" })).rejects.toThrow("NOT_FOUND");
  expect(changes(stripe.calls)).toEqual(["POST /v1/checkout/sessions/cs_new/expire"]);
});

test("a Checkout page for a workspace that exists is returned", async () => {
  const { ctx } = stripeWorkspace();
  const stripe = fakeStripeCustomers({});
  const session = { id: "cs_ok", url: "https://checkout.stripe.test/cs_ok" };
  const checkout = expireIfWorkspaceDeleted({ type: "action", handler: async () => session });
  expect(await run(checkout, ctx, { plan: "pro" })).toEqual(session);
  expect(stripe.calls).toEqual([]);
});

test("the delete saves a cleanup job, and the cron finishes it after Stripe fails", async () => {
  const { ctx, db, table } = stripeWorkspace();
  await db.insert("OrgStripeCustomer", { orgId: "o1", customerId: "cus_1" });
  const stripe = fakeStripeCustomers({ cus_1: {} });
  await run(deleteWorkspace, ctx, { orgId: "o1" });
  expect(table("Org")).toHaveLength(0);
  const [job] = table("WorkspaceCleanup");
  expect(job).toMatchObject({ orgId: "o1", attempts: 0 });

  // Stripe fails at the first check.
  stripe.state.down = true;
  await run(cleanupDeletedWorkspaces, ctx, {});
  expect(job).toMatchObject({ attempts: 1 });
  expect(String(job.lastError)).toContain("cus_1");

  // A Checkout that started before the delete completed after it.
  stripe.state.down = false;
  stripe.customers.cus_1 = { subs: [{ id: "sub_late", status: "active" }], sessions: ["cs_late"] };
  job.nextAttemptAt = new Date(Date.now() - 1000).toISOString();
  await run(cleanupDeletedWorkspaces, ctx, {});
  expect(changes(stripe.calls)).toEqual([
    "POST /v1/checkout/sessions/cs_late/expire",
    "DELETE /v1/subscriptions/sub_late",
  ]);
  // The window is still open, so the job checks again later.
  expect(table("WorkspaceCleanup")).toHaveLength(1);
  expect(job.attempts).toBe(0);

  // After the window, the next check that succeeds ends the job.
  job.deletedAt = new Date(Date.now() - CLEANUP_WINDOW_MS - 1000).toISOString();
  job.nextAttemptAt = new Date(Date.now() - 1000).toISOString();
  await db.insert("StripeSubscription", { referenceId: "o1", stripeCustomerId: "cus_1", status: "canceled" });
  await run(cleanupDeletedWorkspaces, ctx, {});
  expect(table("WorkspaceCleanup")).toHaveLength(0);
  expect(table("OrgStripeCustomer")).toHaveLength(0);
  expect(table("StripeSubscription")).toHaveLength(0);
});

test("the cron skips jobs that are not due", async () => {
  const { ctx, db } = stripeWorkspace();
  const stripe = fakeStripeCustomers({});
  await db.insert("OrgStripeCustomer", { orgId: "gone", customerId: "cus_9" });
  await db.insert("WorkspaceCleanup", {
    orgId: "gone",
    deletedAt: new Date().toISOString(),
    nextAttemptAt: new Date(Date.now() + 60_000).toISOString(),
    attempts: 0,
  });
  expect(await run(cleanupDeletedWorkspaces, ctx, {})).toEqual({ checked: 0, failed: 0 });
  expect(stripe.calls).toEqual([]);
});

test("nextCleanupStep checks again in the window, backs off on failure, and ends after the window", () => {
  const deletedAt = "2026-01-01T00:00:00.000Z";
  const t0 = Date.parse(deletedAt);
  expect(nextCleanupStep({ deletedAt, attempts: 0 }, { ok: true, settled: true }, t0)).toEqual({
    done: false,
    attempts: 0,
    nextAttemptAt: new Date(t0 + CLEANUP_EVERY_MS).toISOString(),
  });
  // The last check in the window is at the end of the window.
  const late = t0 + CLEANUP_WINDOW_MS - 1000;
  expect(nextCleanupStep({ deletedAt, attempts: 0 }, { ok: true, settled: true }, late)).toMatchObject({
    done: false,
    nextAttemptAt: new Date(t0 + CLEANUP_WINDOW_MS).toISOString(),
  });
  expect(nextCleanupStep({ deletedAt, attempts: 0 }, { ok: true, settled: true }, t0 + CLEANUP_WINDOW_MS)).toEqual({ done: true });
  // After the window, a payment or refund that has not ended keeps the job.
  expect(nextCleanupStep({ deletedAt, attempts: 0 }, { ok: true, settled: false }, t0 + CLEANUP_WINDOW_MS)).toEqual({
    done: false,
    attempts: 0,
    nextAttemptAt: new Date(t0 + CLEANUP_WINDOW_MS + CLEANUP_WAITING_EVERY_MS).toISOString(),
  });
  // A failure never ends the job, also after the window.
  const after = t0 + 2 * CLEANUP_WINDOW_MS;
  expect(nextCleanupStep({ deletedAt, attempts: 0 }, { ok: false }, after)).toEqual({
    done: false,
    attempts: 1,
    nextAttemptAt: new Date(after + 60_000).toISOString(),
  });
  expect(nextCleanupStep({ deletedAt, attempts: 3 }, { ok: false }, after)).toMatchObject({
    nextAttemptAt: new Date(after + 8 * 60_000).toISOString(),
  });
  expect(nextCleanupStep({ deletedAt, attempts: 20 }, { ok: false }, after)).toMatchObject({
    nextAttemptAt: new Date(after + 60 * 60_000).toISOString(),
  });
});

test("the delete expires the open Checkout pages before the commit and makes no Stripe call after it", async () => {
  const { ctx, table } = stripeWorkspace();
  const stripe = fakeStripeCustomers({
    cus_1: { subs: [{ id: "sub_1", status: "active", cancel_at_period_end: true }], sessions: ["cs_1"] },
  });
  let callsAtCommit: string[] = [];
  const realRunMutation = (ctx as { runMutation: Function }).runMutation;
  (ctx as { runMutation: Function }).runMutation = async (name: string, args: Record<string, unknown>) => {
    if (name === "_deleteWorkspaceData") callsAtCommit = [...stripe.calls];
    return realRunMutation(name, args);
  };
  await run(deleteWorkspace, ctx, { orgId: "o1" });
  (ctx as { runMutation: Function }).runMutation = realRunMutation;
  expect(table("Org")).toHaveLength(0);
  expect(changes(callsAtCommit)).toEqual(["POST /v1/checkout/sessions/cs_1/expire"]);
  expect(stripe.calls).toEqual(callsAtCommit);
  const [job] = table("WorkspaceCleanup");
  expect(Date.parse(String(job.nextAttemptAt))).toBeLessThanOrEqual(Date.now());

  await run(cleanupDeletedWorkspaces, ctx, {});
  expect(changes(stripe.calls)).toEqual([
    "POST /v1/checkout/sessions/cs_1/expire",
    "DELETE /v1/subscriptions/sub_1",
  ]);
});

test("the delete fails and keeps the workspace when Stripe cannot expire the Checkout pages", async () => {
  const { ctx, table } = stripeWorkspace();
  const stripe = fakeStripeCustomers({
    cus_1: { subs: [{ id: "sub_1", status: "active", cancel_at_period_end: true }], sessions: ["cs_1"] },
  });
  stripe.state.checkoutDown = true;
  await expect(run(deleteWorkspace, ctx, { orgId: "o1" })).rejects.toThrow("STRIPE_UNAVAILABLE");
  expect(table("Org")).toHaveLength(1);
  expect(table("WorkspaceCleanup")).toHaveLength(0);
  expect(stripe.customers.cus_1.subs?.[0].status).toBe("active");
});

test("a subscription started from a Checkout page during the delete is canceled and refunded", async () => {
  const { ctx, table } = stripeWorkspace();
  const before = Math.floor(Date.now() / 1000) - 3600;
  const stripe = fakeStripeCustomers(
    { cus_1: { subs: [{ id: "sub_old", status: "active", cancel_at_period_end: true, created: before }] } },
    [
      { id: "in_old", subscription: "sub_old", amount_paid: 2000, payment_intent: "pi_old" },
      { id: "in_new", subscription: "sub_new", amount_paid: 2000, payment_intent: "pi_new" },
    ],
  );
  await run(deleteWorkspace, ctx, { orgId: "o1" });
  // A Checkout page that passed its workspace check before the commit was paid after it.
  stripe.customers.cus_1.subs!.push({ id: "sub_new", status: "active", created: Math.floor(Date.now() / 1000) });
  const [job] = table("WorkspaceCleanup");
  expect(job.refundSince).toBeDefined();
  await run(cleanupDeletedWorkspaces, ctx, {});
  expect(changes(stripe.calls)).toContain("DELETE /v1/subscriptions/sub_new");
  expect(changes(stripe.calls)).toContain("DELETE /v1/subscriptions/sub_old");
  // Only the subscription created after the delete started is refunded.
  expect(stripe.refunds).toEqual([{ paymentIntent: "pi_new", idempotencyKey: "workspace-cleanup-refund-in_new-0" }]);
});

test("a cron run stops at its time budget, and the slow job waits behind the others", async () => {
  const { ctx, db, table } = stripeWorkspace();
  const now = Date.now();
  const due = new Date(now - 60_000).toISOString();
  await db.insert("OrgStripeCustomer", { orgId: "gone1", customerId: "cus_slow" });
  await db.insert("OrgStripeCustomer", { orgId: "gone2", customerId: "cus_ok" });
  const slow = String(await db.insert("WorkspaceCleanup", { orgId: "gone1", deletedAt: due, nextAttemptAt: due, attempts: 0 }));
  const later = new Date(now - 30_000).toISOString();
  await db.insert("WorkspaceCleanup", { orgId: "gone2", deletedAt: later, nextAttemptAt: later, attempts: 0 });
  const stripe = fakeStripeCustomers({ cus_slow: { sessions: ["cs_slow"] }, cus_ok: { sessions: ["cs_ok"] } });
  try {
    setSystemTime(new Date(now));
    // The first Stripe call of the slow job takes the whole budget.
    stripe.state.onCall = (path) => {
      if (path === "/v1/checkout/sessions" && Date.now() < now + RUN_BUDGET_MS) setSystemTime(new Date(now + RUN_BUDGET_MS + 1));
    };
    expect(await run(cleanupDeletedWorkspaces, ctx, {})).toEqual({ checked: 1, failed: 1 });
    expect(stripe.calls.some((c) => c.includes("cus_ok"))).toBe(false);
    const slowJob = table("WorkspaceCleanup").find((j) => j.id === slow)!;
    expect(slowJob.attempts).toBe(1);

    // The next run takes the other job first; the slow one waits for its backoff.
    stripe.state.onCall = null;
    setSystemTime(new Date(now + 60_000));
    expect(await run(cleanupDeletedWorkspaces, ctx, {})).toEqual({ checked: 1, failed: 0 });
    expect(changes(stripe.calls)).toContain("POST /v1/checkout/sessions/cs_ok/expire");
  } finally {
    setSystemTime();
  }
});

test("without the Stripe key, a delete keeps a cleanup job for the workspace's customers", async () => {
  const { ctx, db, table } = fakeCtx();
  await db.insert("OrgStripeCustomer", { orgId: "o1", customerId: "cus_1" });
  await run(deleteWorkspace, ctx, { orgId: "o1" });
  expect(table("Org")).toHaveLength(0);
  expect(table("WorkspaceCleanup")).toHaveLength(1);

  // The cron waits while the key is missing.
  const [job] = table("WorkspaceCleanup");
  await run(cleanupDeletedWorkspaces, ctx, {});
  expect(table("OrgStripeCustomer").map((r) => r.customerId)).toEqual(["cus_1"]);
  expect(job.attempts).toBe(1);

  // With the key set again, the next check reaches the customer.
  ctx.env.STRIPE_SECRET_KEY = "sk_test_x";
  const stripe = fakeStripeCustomers({ cus_1: { subs: [{ id: "sub_1", status: "active" }], sessions: ["cs_1"] } });
  job.nextAttemptAt = new Date(Date.now() - 1000).toISOString();
  await run(cleanupDeletedWorkspaces, ctx, {});
  expect(changes(stripe.calls)).toEqual(["POST /v1/checkout/sessions/cs_1/expire", "DELETE /v1/subscriptions/sub_1"]);
});

test("a failed Checkout expire does not stop the cancel of the subscriptions", async () => {
  const { ctx, db, table } = stripeWorkspace();
  const stripe = fakeStripeCustomers({ cus_1: { sessions: ["cs_1"] } });
  await run(deleteWorkspace, ctx, { orgId: "o1" });
  // A subscription started during the delete; the key cannot read Checkout.
  stripe.customers.cus_1.subs = [{ id: "sub_new", status: "active" }];
  stripe.state.checkoutDown = true;
  expect(await run(cleanupDeletedWorkspaces, ctx, {})).toEqual({ checked: 1, failed: 1 });
  expect(changes(stripe.calls)).toEqual(["POST /v1/checkout/sessions/cs_1/expire", "DELETE /v1/subscriptions/sub_new"]);
  // The job stays, so the Checkout pages are tried again.
  expect(table("WorkspaceCleanup")[0]).toMatchObject({ attempts: 1 });
  expect(String(table("WorkspaceCleanup")[0].lastError)).toContain("cus_1 expire");
  void db;
});

test("a webhook for an earlier customer of the workspace finds the workspace", async () => {
  const { ctx, db, table } = fakeCtx();
  // A second first Checkout replaced cus_1 on the Org row with cus_2.
  table("Org")[0].stripeCustomerId = "cus_2";
  await db.insert("OrgStripeCustomer", { orgId: "o1", customerId: "cus_1" });
  await db.insert("OrgStripeCustomer", { orgId: "o1", customerId: "cus_2" });
  const find = (stripeCustomerId: string) => run(findByCustomerId, ctx, { entity: "Org", stripeCustomerId });
  expect((await find("cus_2"))?.id).toBe("o1");
  expect((await find("cus_1"))?.id).toBe("o1");
  expect(await find("cus_other")).toBeNull();
  // After the delete, the customer finds no workspace.
  table("Org").splice(0, 1);
  expect(await find("cus_1")).toBeNull();
});

/** A deleted workspace's cleanup job that is due, with its customers recorded. */
async function dueCleanup(db: ReturnType<typeof fakeCtx>["db"], customers: string[], deletedAt: number, refundSince = deletedAt) {
  for (const customerId of customers) await db.insert("OrgStripeCustomer", { orgId: "gone", customerId });
  return String(
    await db.insert("WorkspaceCleanup", {
      orgId: "gone",
      deletedAt: new Date(deletedAt).toISOString(),
      refundSince: new Date(refundSince).toISOString(),
      nextAttemptAt: new Date(deletedAt).toISOString(),
      attempts: 0,
    }),
  );
}

test("a cleanup run that stops at its time budget resumes at the first step that did not end", async () => {
  const { ctx, db, table } = stripeWorkspace();
  const now = Date.now();
  const id = await dueCleanup(db, ["cus_a", "cus_b"], now - 60_000);
  const stripe = fakeStripeCustomers({
    cus_a: { subs: [{ id: "sub_a", status: "active" }], sessions: ["cs_a"] },
    cus_b: { subs: [{ id: "sub_b", status: "active" }], sessions: ["cs_b"] },
  });
  try {
    setSystemTime(new Date(now));
    // Each Stripe request is slow: the budget ends at the first read of cus_b.
    stripe.state.onCall = (_path, customer) => {
      if (customer === "cus_b") setSystemTime(new Date(now + RUN_BUDGET_MS + 1));
    };
    expect(await run(cleanupDeletedWorkspaces, ctx, {})).toEqual({ checked: 1, failed: 1 });
    expect(stripe.customers.cus_b.subs?.[0].status).toBe("active");
    const job = table("WorkspaceCleanup").find((j) => j.id === id)!;
    expect(job.progress).toEqual({ "cus_a:expire": "done", "cus_a:cancel": "done", "cus_a:refund": "done" });

    // The next run does not read cus_a again, so cus_b gets the budget.
    stripe.state.onCall = null;
    stripe.calls.length = 0;
    setSystemTime(new Date(Date.parse(String(job.nextAttemptAt))));
    expect(await run(cleanupDeletedWorkspaces, ctx, {})).toEqual({ checked: 1, failed: 0 });
    expect(stripe.calls.filter((c) => c.includes("cus_a"))).toEqual([]);
    expect(stripe.customers.cus_b.subs?.[0].status).toBe("canceled");
    // The round ended, so the next round starts with no progress.
    expect(job.progress).toEqual({});
  } finally {
    setSystemTime();
  }
});

test("the cleanup job stays open until a payment that is processing after the window ends, then refunds it", async () => {
  const { ctx, db, table } = stripeWorkspace();
  const deletedAt = Date.now() - CLEANUP_WINDOW_MS - 60_000;
  await dueCleanup(db, ["cus_1"], deletedAt);
  const created = Math.floor(deletedAt / 1000) + 10;
  const invoice: FakeInvoice = {
    id: "in_bank",
    subscription: "sub_bank",
    amount_paid: 0,
    payment_intent: "pi_bank",
    status: "open",
    paymentStatus: "processing",
  };
  const stripe = fakeStripeCustomers({ cus_1: { subs: [{ id: "sub_bank", status: "active", created }] } }, [invoice]);
  await run(cleanupDeletedWorkspaces, ctx, {});
  const [job] = table("WorkspaceCleanup");
  expect(job).toBeDefined();
  expect(String(job.waiting)).toContain("in_bank");
  expect(Date.parse(String(job.nextAttemptAt))).toBeGreaterThan(Date.now() + CLEANUP_EVERY_MS);
  // A processing payment cannot be voided.
  expect(changes(stripe.calls)).toEqual(["DELETE /v1/subscriptions/sub_bank"]);

  // The bank debit succeeds: the invoice is paid, and the job refunds it.
  Object.assign(invoice, { status: "paid", amount_paid: 2000, paymentStatus: "succeeded" });
  job.nextAttemptAt = new Date(Date.now() - 1000).toISOString();
  await run(cleanupDeletedWorkspaces, ctx, {});
  expect(stripe.refunds).toEqual([{ paymentIntent: "pi_bank", idempotencyKey: "workspace-cleanup-refund-in_bank-0" }]);
  expect(table("WorkspaceCleanup")).toHaveLength(0);
});

test("the cleanup job voids an open invoice and deletes a draft of a new subscription", async () => {
  const { ctx, db, table } = stripeWorkspace();
  const deletedAt = Date.now() - CLEANUP_WINDOW_MS - 60_000;
  await dueCleanup(db, ["cus_1"], deletedAt);
  const created = Math.floor(deletedAt / 1000) + 10;
  const stripe = fakeStripeCustomers({ cus_1: { subs: [{ id: "sub_new", status: "past_due", created }] } }, [
    { id: "in_open", subscription: "sub_new", amount_paid: 0, payment_intent: "pi_open", status: "open", paymentStatus: "requires_payment_method" },
    { id: "in_draft", subscription: "sub_new", amount_paid: 0, payment_intent: "", status: "draft" },
  ]);
  await run(cleanupDeletedWorkspaces, ctx, {});
  expect(changes(stripe.calls)).toEqual([
    "DELETE /v1/subscriptions/sub_new",
    "POST /v1/invoices/in_open/void",
    "DELETE /v1/invoices/in_draft",
  ]);
  expect(table("WorkspaceCleanup")).toHaveLength(0);
});

test("the cleanup job ends only after Stripe completes the refund, and makes a new refund after a failed one", async () => {
  const { ctx, db, table } = stripeWorkspace();
  const deletedAt = Date.now() - CLEANUP_WINDOW_MS - 60_000;
  await dueCleanup(db, ["cus_1"], deletedAt);
  const created = Math.floor(deletedAt / 1000) + 10;
  const stripe = fakeStripeCustomers({ cus_1: { subs: [{ id: "sub_new", status: "active", created }] } }, [
    { id: "in_1", subscription: "sub_new", amount_paid: 2000, payment_intent: "pi_1" },
  ]);
  const due = () => {
    table("WorkspaceCleanup")[0].nextAttemptAt = new Date(Date.now() - 1000).toISOString();
  };

  // The refund is pending: the job stays.
  stripe.state.refundStatus = "pending";
  expect(await run(cleanupDeletedWorkspaces, ctx, {})).toEqual({ checked: 1, failed: 0 });
  expect(table("WorkspaceCleanup")).toHaveLength(1);

  // Stripe reports that the refund failed: the job makes a new refund with a new key.
  stripe.refundRows[0].status = "failed";
  stripe.state.refundStatus = "failed";
  due();
  expect(await run(cleanupDeletedWorkspaces, ctx, {})).toEqual({ checked: 1, failed: 1 });
  expect(String(table("WorkspaceCleanup")[0].lastError)).toContain("in_1");
  stripe.state.refundStatus = "succeeded";
  due();
  expect(await run(cleanupDeletedWorkspaces, ctx, {})).toEqual({ checked: 1, failed: 0 });
  expect(stripe.refunds.map((r) => r.idempotencyKey)).toEqual([
    "workspace-cleanup-refund-in_1-0",
    "workspace-cleanup-refund-in_1-1",
    "workspace-cleanup-refund-in_1-2",
  ]);
  expect(table("WorkspaceCleanup")).toHaveLength(0);
});

test("without the Stripe key, the cleanup job refunds from the time the delete started", async () => {
  const { ctx, db, table } = fakeCtx();
  await db.insert("OrgStripeCustomer", { orgId: "o1", customerId: "cus_1" });
  const started = Date.now();
  try {
    setSystemTime(new Date(started));
    const realRunMutation = (ctx as { runMutation: Function }).runMutation;
    (ctx as { runMutation: Function }).runMutation = async (name: string, args: Record<string, unknown>) => {
      // The delete transaction ends a minute after the action started.
      if (name === "_deleteWorkspaceData") setSystemTime(new Date(started + 60_000));
      return realRunMutation(name, args);
    };
    await run(deleteWorkspace, ctx, { orgId: "o1" });
  } finally {
    setSystemTime();
  }
  expect(table("WorkspaceCleanup")[0].refundSince).toBe(new Date(started).toISOString());
});
