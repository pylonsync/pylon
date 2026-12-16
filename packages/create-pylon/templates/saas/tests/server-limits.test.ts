// The server clamps $limit to PYLON_QUERY_MAX_LIMIT, so a read can return
// fewer rows than asked for while more rows match. These tests run the
// functions that read or delete many rows against a fake with a small cap.
import { expect, test } from "bun:test";
import deleteProject from "../functions/deleteProject";
import deleteWorkspace from "../functions/deleteWorkspace";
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
    },
  };
  const ctx = {
    auth: { userId: "u1" },
    db: { ...db, unsafe: db },
    async requireMember() {},
    error: (code: string, message: string) => Object.assign(new Error(`${code}: ${message}`), { code }),
  };
  return { ctx, db, table, locks };
}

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
  table("Org").push({ id: "o1", name: "Acme" }, { id: "o2", name: "Other" });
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
  table("Org").push({ id: "o1", name: "Acme" });
  await db.insert("StripeSubscription", { referenceId: "o1", plan: "pro", status: "active" });
  await expect(run(deleteWorkspace, ctx, { orgId: "o1" })).rejects.toThrow("Cancel the subscription");
  expect(table("Org")).toHaveLength(1);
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
