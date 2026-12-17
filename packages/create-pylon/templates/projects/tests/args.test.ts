import { describe, expect, test } from "bun:test";
import { validateArgs } from "@pylonsync/functions";
import createTask from "../functions/createTask";

// The task form sends `assigneeId: null` when nobody is picked.
describe("createTask arguments", () => {
  const task = { projectId: "p1", title: "Draft", status: "todo", estimateMinutes: 0 };

  test("a task with no assignee is valid", () => {
    expect(validateArgs({ ...task, assigneeId: null }, createTask.args!)).toEqual({ valid: true, errors: [] });
    expect(validateArgs(task, createTask.args!).valid).toBe(true);
  });

  test("a null title is rejected", () => {
    expect(validateArgs({ ...task, title: null }, createTask.args!).valid).toBe(false);
  });
});
