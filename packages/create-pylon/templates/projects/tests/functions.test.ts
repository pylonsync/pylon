import { describe, expect, test } from "bun:test";
import logTime from "../functions/logTime";
import moveTask from "../functions/moveTask";
import createTask from "../functions/createTask";
import removeTeammate from "../functions/removeTeammate";
import { OWNERS } from "../lib/team";
import { fakeCtx } from "./fake-ctx";

// Server functions, called with a fake ctx. `maxLimit` stands in for
// PYLON_QUERY_MAX_LIMIT, which clamps every `$limit`.

describe("logTime", () => {
  test("stores the name of the person who logged it", async () => {
    // The name stays on the entry when the person is removed from the team.
    const { ctx, tables } = fakeCtx({
      Task: [{ id: "t1", projectId: "p1", title: "Route import" }],
      User: [{ id: "u1", email: "dana@team.test", displayName: "Dana Lee" }],
    });
    await logTime.handler(ctx, { taskId: "t1", minutes: 90 });
    expect(tables.TimeEntry[0]).toMatchObject({
      projectId: "p1",
      userId: "u1",
      authorName: "Dana Lee",
      minutes: 90,
    });
  });
});

describe("task positions", () => {
  // Only position 2 is left in "todo": the next task goes after it, not on
  // top of it.
  const board = () => ({
    Project: [{ id: "p1", name: "Portal" }],
    Task: [
      { id: "t1", projectId: "p1", title: "A", status: "todo", position: 2 },
      { id: "t2", projectId: "p1", title: "B", status: "doing", position: 0 },
    ],
  });

  test("a new task goes after the last one in its column, under the project lock", async () => {
    const { ctx, tables, calls } = fakeCtx(board());
    await createTask.handler(ctx, {
      projectId: "p1",
      title: "C",
      status: "todo",
      assigneeId: null,
      estimateMinutes: 0,
    });
    expect(calls[0]).toBe("lock:project:p1");
    expect(tables.Task.find((t) => t.title === "C")).toMatchObject({ status: "todo", position: 3 });
  });

  test("a moved task goes after the last one in its new column", async () => {
    const { ctx, tables } = fakeCtx(board());
    await moveTask.handler(ctx, { taskId: "t2", status: "todo" });
    expect(tables.Task.find((t) => t.id === "t2")).toMatchObject({ status: "todo", position: 3 });
  });

  test("refuses a task for a project that does not exist", async () => {
    const { ctx } = fakeCtx(board());
    await expect(
      createTask.handler(ctx, { projectId: "nope", title: "C", status: "todo", assigneeId: null, estimateMinutes: 0 }),
    ).rejects.toThrow("Project not found");
  });
});

describe("removeTeammate", () => {
  test("deletes every invite for the email when the server clamps each page", async () => {
    const invites = Array.from({ length: 7 }, (_, index) => ({ id: `i${index}`, email: "sam@team.test" }));
    const { ctx, tables } = fakeCtx(
      { User: [{ id: "u2", email: "sam@team.test" }], Invite: invites },
      { maxLimit: 3, userId: "u1" },
    );
    tables.User.push({ id: "u1", email: "owner@fixture.test" });
    // A fixed owner list, so the test does not depend on the app's own owners.
    await withOwners(["owner@fixture.test"], () => removeTeammate.handler(ctx, { userId: "u2" }));
    expect(tables.Invite).toEqual([]);
  });
});

/** Run `action` with OWNERS set to `owners`, then put the app's list back. */
async function withOwners<T>(owners: string[], action: () => Promise<T>): Promise<T> {
  const saved = [...OWNERS];
  OWNERS.splice(0, OWNERS.length, ...owners);
  try {
    return await action();
  } finally {
    OWNERS.splice(0, OWNERS.length, ...saved);
  }
}
