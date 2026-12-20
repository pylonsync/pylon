import { describe, expect, test } from "bun:test";
import { createMarkQueue, type MarkKind, type MarkResult } from "../lib/mark-queue";
import { isPostPath } from "../lib/social-view";

// A server that answers each request when the test says so. It holds one
// row per mark: an "on" request creates the next row id, an "off" request
// deletes the row.
function slowServer() {
  const calls: { owner: string; kind: MarkKind; postId: string; on: boolean; answer: (ok: boolean) => void }[] = [];
  const state = new Map<string, boolean>();
  const rows = new Map<string, string>();
  let next = 0;
  const send = (owner: string, kind: MarkKind, postId: string, on: boolean) =>
    new Promise<MarkResult>((resolve, reject) => {
      calls.push({
        owner,
        kind,
        postId,
        on,
        answer: (ok) => {
          if (!ok) return reject(new Error("offline"));
          const key = `${kind}:${postId}`;
          state.set(key, on);
          const row = rows.get(key);
          if (on) {
            const id = row ?? `r${++next}`;
            rows.set(key, id);
            resolve({ id });
          } else {
            rows.delete(key);
            resolve({ deleted: row ? [row] : [] });
          }
        },
      });
    });
  return { calls, state, rows, send };
}

/** The replica's row ids for one mark, as `release` reads them. */
const replica = (ids: string[]) => () => ids;

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("createMarkQueue", () => {
  test("each request names the user who tapped, also when it starts after another user's tap", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    const a1 = marks.set("a", "Save", "p1", true);
    const a2 = marks.set("a", "Save", "p1", false);
    // Another user signs in and taps while a's second request waits.
    const b1 = marks.set("b", "Save", "p1", true);
    await settle();
    expect(server.calls.map((c) => [c.owner, c.on])).toEqual([
      ["a", true],
      ["b", true],
    ]);
    server.calls.shift()!.answer(true);
    await a1;
    await settle();
    // a's unsave starts now, after b's tap, and still names a: the server
    // refuses it for b (lib/post-mark.ts).
    expect(server.calls.map((c) => [c.owner, c.on])).toEqual([
      ["b", true],
      ["a", false],
    ]);
    for (const call of server.calls.splice(0)) call.answer(true);
    await Promise.all([a2, b1]);
  });

  test("an unsave and a quick save reach the server in tap order", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    server.rows.set("Save:p1", "r0");
    marks.release("u1", replica(["r0"]));
    const first = marks.set("u1", "Save", "p1", false);
    const second = marks.set("u1", "Save", "p1", true);
    await settle();
    // The save waits for the unsave.
    expect(server.calls.map((c) => c.on)).toEqual([false]);
    expect(marks.pending("u1").get("Save:p1")).toBe(true);
    server.calls[0]!.answer(true);
    await first;
    await settle();
    expect(server.calls.map((c) => c.on)).toEqual([false, true]);
    server.calls[1]!.answer(true);
    await second;
    expect(server.state.get("Save:p1")).toBe(true);
    // Done, but the replica may not hold it yet.
    expect(marks.pending("u1").get("Save:p1")).toBe(true);
    marks.release("u1", replica([]));
    expect(marks.pending("u1").get("Save:p1")).toBe(true);
    marks.release("u1", replica([server.rows.get("Save:p1")!]));
    expect(marks.pending("u1").has("Save:p1")).toBe(false);
  });

  test("an unsave and a save stay pending while the replica holds the first save row", async () => {
    // Both responses are in before either change syncs. The first save row
    // matches the final state, but the unsave that deletes it is still on
    // the way.
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    server.rows.set("Save:p1", "r0");
    marks.release("u1", replica(["r0"]));
    const first = marks.set("u1", "Save", "p1", false);
    const second = marks.set("u1", "Save", "p1", true);
    await settle();
    server.calls[0]!.answer(true);
    await first;
    await settle();
    server.calls[1]!.answer(true);
    await second;
    marks.release("u1", replica(["r0"]));
    expect(marks.pending("u1").get("Save:p1")).toBe(true);
    // The unsave syncs: the post shows as saved, from the pending state.
    marks.release("u1", replica([]));
    expect(marks.pending("u1").get("Save:p1")).toBe(true);
    // The save syncs.
    marks.release("u1", replica(["r1"]));
    expect(marks.pending("u1").has("Save:p1")).toBe(false);
  });

  test("a save and an unsave stay pending until the replica shows the new row go", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    marks.release("u1", replica([]));
    const first = marks.set("u1", "Save", "p1", true);
    const second = marks.set("u1", "Save", "p1", false);
    await settle();
    server.calls[0]!.answer(true);
    await first;
    await settle();
    server.calls[1]!.answer(true);
    await second;
    // No row yet: the save has not synced, so its deletion has not either.
    marks.release("u1", replica([]));
    expect(marks.pending("u1").get("Save:p1")).toBe(false);
    marks.release("u1", replica(["r1"]));
    expect(marks.pending("u1").get("Save:p1")).toBe(false);
    marks.release("u1", replica([]));
    expect(marks.pending("u1").has("Save:p1")).toBe(false);
  });

  test("one user's pending marks are not another user's", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    const run = marks.set("u1", "Save", "p1", true);
    await settle();
    server.calls[0]!.answer(true);
    await run;
    expect(marks.pending("u1").get("Save:p1")).toBe(true);
    expect(marks.pending("u2").has("Save:p1")).toBe(false);
    // The other user's rows do not release it.
    marks.release("u2", replica(["r1"]));
    expect(marks.pending("u1").get("Save:p1")).toBe(true);
  });

  test("a request that runs is not released by rows that match", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    void marks.set("u1", "Like", "p1", true);
    marks.release("u1", replica(["r1"]));
    expect(marks.pending("u1").get("Like:p1")).toBe(true);
    server.calls[0]?.answer(true);
  });

  test("a failed last request shows the rows again", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    const run = marks.set("u1", "Like", "p1", true);
    await settle();
    server.calls[0]!.answer(false);
    await expect(run).rejects.toThrow("offline");
    expect(marks.pending("u1").has("Like:p1")).toBe(false);
  });

  test("a done request stops holding its state after the hold time", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send, { holdMs: 5 });
    const seen: number[] = [];
    marks.subscribe(() => seen.push(marks.version()));
    const run = marks.set("u1", "Save", "p1", true);
    await settle();
    server.calls[0]!.answer(true);
    await run;
    expect(marks.pending("u1").get("Save:p1")).toBe(true);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(marks.pending("u1").has("Save:p1")).toBe(false);
    expect(seen.length).toBeGreaterThanOrEqual(3);
  });

  test("a failed request does not stop the next one", async () => {
    const server = slowServer();
    const marks = createMarkQueue(server.send);
    const first = marks.set("u1", "Like", "p1", true);
    const second = marks.set("u1", "Like", "p1", false);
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
    void marks.set("u1", "Like", "p1", true);
    void marks.set("u1", "Save", "p1", true);
    void marks.set("u1", "Like", "p2", true);
    await settle();
    expect(server.calls).toHaveLength(3);
  });
});

test("isPostPath accepts a trailing slash", () => {
  expect(isPostPath("/p/abc", "abc")).toBe(true);
  expect(isPostPath("/p/abc/", "abc")).toBe(true);
  expect(isPostPath("/p/abcd", "abc")).toBe(false);
});
