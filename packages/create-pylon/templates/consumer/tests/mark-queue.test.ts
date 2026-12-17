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
    expect(marks.pending().get("Save:p1")).toBe(true);
    server.calls[0]!.answer(true);
    await first;
    await settle();
    expect(server.calls.map((c) => c.on)).toEqual([false, true]);
    server.calls[1]!.answer(true);
    await second;
    expect(server.state.get("Save:p1")).toBe(true);
    // Done, but the rows may not show it yet.
    expect(marks.pending().get("Save:p1")).toBe(true);
    marks.release(() => false);
    expect(marks.pending().get("Save:p1")).toBe(true);
    marks.release(() => true);
    expect(marks.pending().has("Save:p1")).toBe(false);
  });

  test("a request that runs is not released by rows that match", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    void marks.set("Like", "p1", true);
    marks.release(() => true);
    expect(marks.pending().get("Like:p1")).toBe(true);
    server.calls[0]?.answer(true);
  });

  test("a failed last request shows the rows again", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    const run = marks.set("Like", "p1", true);
    await settle();
    server.calls[0]!.answer(false);
    await expect(run).rejects.toThrow("offline");
    expect(marks.pending().has("Like:p1")).toBe(false);
  });

  test("a done request stops holding its state after the hold time", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send, { holdMs: 5 });
    const seen: number[] = [];
    marks.subscribe(() => seen.push(marks.version()));
    const run = marks.set("Save", "p1", true);
    await settle();
    server.calls[0]!.answer(true);
    await run;
    expect(marks.pending().get("Save:p1")).toBe(true);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(marks.pending().has("Save:p1")).toBe(false);
    expect(seen.length).toBeGreaterThanOrEqual(3);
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
