import { expect, test } from "bun:test";
import { formatDate, plural, unixToIso } from "../lib/format";
import { RECENT_LIMIT, overviewData } from "../lib/overview";
import { projectTeam, projectsIn, type Project } from "../lib/projects";
import type { TaskRow } from "../lib/tasks";
import { billingSubscriptions, isActiveSubscription, isManager } from "../lib/workspace";

const TODAY = "2026-03-10";

const projects: Project[] = [
  { id: "p1", orgId: "o", name: "Launch", status: "active", createdAt: "2026-03-01T00:00:00Z" },
  { id: "p2", orgId: "o", name: "Docs", createdAt: "2026-03-05T00:00:00Z" },
  { id: "p3", orgId: "o", name: "Old", status: "archived", createdAt: "2026-02-01T00:00:00Z" },
];

function task(id: string, fields: Partial<TaskRow>): TaskRow {
  return { id, orgId: "o", projectId: "p1", title: id, status: "todo", createdAt: "2026-03-01T00:00:00Z", ...fields };
}

const tasks: TaskRow[] = [
  task("late", { dueDate: "2026-03-08", assigneeId: "me" }),
  task("soon", { dueDate: "2026-03-12" }),
  task("later", { dueDate: "2026-04-30", assigneeId: "me" }),
  task("undated", { projectId: "p2" }),
  task("done", { status: "done", completedAt: "2026-03-09T10:00:00Z" }),
  task("archived", { projectId: "p3", dueDate: "2026-03-01" }),
];

test("the overview counts only tasks in active projects", () => {
  const data = overviewData(projects, tasks, "me", TODAY);
  expect(data.active.map((p) => p.id)).toEqual(["p1", "p2"]);
  expect(data.openCount).toBe(4);
  expect(data.doneCount).toBe(1);
  expect(data.overdue).toBe(1);
  expect(data.dueThisWeek).toBe(1);
  expect(data.doneThisWeek).toBe(1);
});

test("up next sorts by due date with undated tasks last, and filters to mine", () => {
  const data = overviewData(projects, tasks, "me", TODAY);
  expect(data.upNext.everyone.map((t) => t.id)).toEqual(["late", "soon", "later", "undated"]);
  expect(data.upNext.mine.map((t) => t.id)).toEqual(["late", "later"]);
  expect(data.mineCount).toBe(2);
});

test("recently done keeps the newest done tasks", () => {
  const many = Array.from({ length: RECENT_LIMIT + 2 }, (_, i) =>
    task(`d${i}`, { status: "done", completedAt: `2026-03-0${i + 1}T00:00:00Z` }),
  );
  const data = overviewData(projects, many, "me", TODAY);
  expect(data.recent).toHaveLength(RECENT_LIMIT);
  expect(data.recent[0]!.id).toBe(`d${RECENT_LIMIT + 1}`);
});

test("projectsIn splits active and archived, newest first", () => {
  expect(projectsIn(projects, "active").map((p) => p.id)).toEqual(["p2", "p1"]);
  expect(projectsIn(projects, "archived").map((p) => p.id)).toEqual(["p3"]);
});

test("projectTeam lists the assignees with the most tasks, at most four", () => {
  const rows = ["a", "a", "b", "c", "c", "c", "d", "e", null].map((id) => ({ assigneeId: id, assigneeName: id }));
  expect(projectTeam(rows).map((m) => m.id)).toEqual(["c", "a", "b", "d"]);
});

test("format helpers", () => {
  expect(plural(1, "task")).toBe("1 task");
  expect(plural(3, "task")).toBe("3 tasks");
  expect(formatDate("2026-03-04T12:00:00Z")).toBe("Mar 4, 2026");
  expect(formatDate("not a date")).toBe("—");
  expect(unixToIso(0)).toBe("1970-01-01T00:00:00.000Z");
});

test("only owners and admins manage the workspace, and only live plans count", () => {
  expect(isManager("owner")).toBe(true);
  expect(isManager("admin")).toBe(true);
  expect(isManager("member")).toBe(false);
  const sub = { id: "s", referenceId: "o", plan: "pro", status: "trialing" };
  expect(isActiveSubscription(sub)).toBe(true);
  expect(isActiveSubscription({ ...sub, status: "canceled" })).toBe(false);
  expect(isActiveSubscription(null)).toBe(false);
});

test("the Billing page shows each usable subscription, the ones that renew first", () => {
  const base = { referenceId: "o1", plan: "pro", status: "active" };
  const canceling = { ...base, id: "s1", stripeSubscriptionId: "sub_1", cancelAtPeriodEnd: true };
  const renewing = { ...base, id: "s2", stripeSubscriptionId: "sub_2" };
  const ended = { ...base, id: "s3", status: "canceled" };
  const other = { ...base, id: "s4", referenceId: "o2" };
  expect(billingSubscriptions([canceling, renewing, ended, other], "o1").map((s) => s.id)).toEqual(["s2", "s1"]);
  expect(billingSubscriptions([ended, other], "o1").map((s) => s.id)).toEqual(["s3"]);
  expect(billingSubscriptions([other], "o1")).toEqual([]);
});
