import { describe, expect, test } from "bun:test";
import { createMarkQueue, type MarkKind } from "../lib/mark-queue";
import { isPostPath } from "../lib/social-view";

// A server that answers each request when the test says so.
function slowServer() {
  const calls: { kind: MarkKind; postId: string; on: boolean; answer: (ok: boolean) => void }[] = [];
  const state = new Map<string, boolean>();
  const send = (kind: MarkKind, postId: string, on: boolean) =>
    new Promise<void>((resolve, reject) => {
      calls.push({
        kind,
        postId,
        on,
        answer: (ok) => {
          if (ok) state.set(`${kind}:${postId}`, on);
          if (ok) resolve();
          else reject(new Error("offline"));
        },
      });
    });
  return { calls, state, send };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("createMarkQueue", () => {
  test("an unsave and a quick save reach the server in tap order", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    const first = marks.set("Save", "p1", false);
    const second = marks.set("Save", "p1", true);
    await settle();
    // The save waits for the unsave.
    expect(server.calls.map((c) => c.on)).toEqual([false]);
    expect(marks.wanted("Save", "p1")).toBe(true);
    server.calls[0]!.answer(true);
    await first;
    await settle();
    expect(server.calls.map((c) => c.on)).toEqual([false, true]);
    server.calls[1]!.answer(true);
    await second;
    expect(server.state.get("Save:p1")).toBe(true);
    expect(marks.wanted("Save", "p1")).toBeUndefined();
  });

  test("a failed request does not stop the next one", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    const first = marks.set("Like", "p1", true);
    const second = marks.set("Like", "p1", false);
    await settle();
    server.calls[0]!.answer(false);
    await expect(first).rejects.toThrow("offline");
    await settle();
    server.calls[1]!.answer(true);
    await second;
    expect(server.state.get("Like:p1")).toBe(false);
  });

  test("other posts and kinds do not wait", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    void marks.set("Like", "p1", true);
    void marks.set("Save", "p1", true);
    void marks.set("Like", "p2", true);
    await settle();
    expect(server.calls).toHaveLength(3);
  });
});

test("isPostPath accepts a trailing slash", () => {
  expect(isPostPath("/p/abc", "abc")).toBe(true);
  expect(isPostPath("/p/abc/", "abc")).toBe(true);
  expect(isPostPath("/p/abcd", "abc")).toBe(false);
});
