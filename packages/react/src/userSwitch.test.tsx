// What `setSessionToken`, `useInfiniteQuery` and `useLoroDoc` do when another
// user signs in while the page stays open.

import { afterEach, beforeEach, expect, test } from "bun:test";
import { act, cleanup, render, renderHook, screen, waitFor } from "@testing-library/react";

import { detachLoro, globalRegistry, useCollabText } from "../../loro/src/index";
import { db, init, setSessionToken, useInfiniteQuery } from "./index";

type Me = { user_id: string | null; merged_guest_id?: string | null };
type Edit = { token: string | null; expected: string | null | undefined };

const realFetch = globalThis.fetch;
/** Who each token belongs to. */
let users: Record<string, Me> = {};
/** The user the server resolves requests to, when it is not the token's. */
let caller: string | null = null;
let offline = false;
let pushes: { token: string | null; ids: string[] }[] = [];
let edits: Edit[] = [];
/** The document updates of `edits`. */
let updates: Uint8Array[] = [];
let refused = 0;

beforeEach(() => {
  users = {};
  caller = null;
  offline = false;
  pushes = [];
  edits = [];
  updates = [];
  refused = 0;
  localStorage.clear();
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (offline) throw new TypeError("offline");
    const url = new URL(String(input), "http://switch.invalid");
    const token = new Headers(init?.headers).get("authorization")?.slice(7) ?? null;
    const me: Me = caller !== null ? { user_id: caller } : ((token && users[token]) || { user_id: null });
    const body = typeof init?.body === "string" ? JSON.parse(init.body) : {};
    if (url.pathname === "/api/auth/me") return Response.json({ merged_guest_id: null, ...me });
    if (url.pathname === "/api/sync/push") {
      const changes = body.changes as { op_id: string; row_id: string }[];
      if (body.expected_user !== me.user_id) {
        return Response.json({ error: { code: "SESSION_CHANGED" } }, { status: 409 });
      }
      pushes.push({ token, ids: changes.map((c) => c.row_id) });
      return Response.json({
        applied: changes.length, errors: [], cursor: { last_seq: 9 },
        results: changes.map((c) => ({ op_id: c.op_id, status: "applied", seq: 9 })),
      });
    }
    if (url.pathname === "/api/sync/pull") {
      return Response.json({ changes: [], cursor: { last_seq: 9 }, has_more: false, snapshot: true, snapshot_entities: [] });
    }
    if (url.pathname.startsWith("/api/crdt/")) {
      if (body.expected_user !== me.user_id) {
        refused += 1;
        return Response.json({ error: { code: "SESSION_CHANGED" } }, { status: 409 });
      }
      edits.push({ token, expected: body.expected_user });
      updates.push(Uint8Array.from(Buffer.from(body.update, "hex")));
      return Response.json({ ok: true });
    }
    if (url.pathname.endsWith("/cursor")) {
      return Response.json({ data: [{ id: `${me.user_id}-1` }], has_more: false, next_cursor: null });
    }
    return Response.json([]);
  }) as typeof fetch;
});

afterEach(() => {
  cleanup();
  detachLoro();
  for (const { entity, rowId } of globalRegistry.rows()) globalRegistry.evict(entity, rowId);
  db.sync.stop();
  globalThis.fetch = realFetch;
});

async function open(token: string) {
  localStorage.setItem("pylon_token", token);
  init({ baseUrl: "http://switch.invalid", persist: false, multiTab: false, transport: "poll", pollInterval: 1e9 });
  const engine = db.sync;
  await waitFor(() => expect(engine.sessionResolved()).toBe(true));
  await waitFor(() => expect(engine.isSynced()).toBe(true));
  return engine;
}

test("setSessionToken keeps the offline writes of a guest that the sign-in merged", async () => {
  users = { g: { user_id: "guest_1" }, a: { user_id: "uA", merged_guest_id: "guest_1" } };
  const engine = await open("g");
  offline = true;
  await engine.insert("Note", { text: "draft" });
  offline = false;
  await setSessionToken("a");
  await waitFor(() => expect(pushes.map((p) => p.token)).toEqual(["a"]));
  expect(engine.pendingCount()).toBe(0);
});

test("setSessionToken with a new token of the same user keeps the offline writes", async () => {
  users = { a1: { user_id: "uA" }, a2: { user_id: "uA" } };
  const engine = await open("a1");
  offline = true;
  await engine.insert("Note", { text: "draft" });
  await setSessionToken("a2");
  expect(engine.store.list("Note")).toEqual([]);
  offline = false;
  await engine.notifySessionChanged();
  expect(engine.store.list("Note").map((r) => r.text)).toEqual(["draft"]);
  await waitFor(() => expect(pushes.map((p) => p.token)).toEqual(["a2"]));
});

test("setSessionToken never sends one account's writes as another", async () => {
  users = { a: { user_id: "uA" }, b: { user_id: "uB" } };
  const engine = await open("a");
  offline = true;
  await engine.insert("Note", { text: "draft" });
  offline = false;
  await setSessionToken("b");
  await waitFor(() => expect(engine.pendingCount()).toBe(0));
  expect(pushes).toEqual([]);
});

test("useInfiniteQuery shows the new user's first page", async () => {
  users = { a: { user_id: "uA" }, b: { user_id: "uB" } };
  const engine = await open("a");
  const { result } = renderHook(() => useInfiniteQuery(engine, "Note"));
  await waitFor(() => expect(result.current.data).toEqual([{ id: "uA-1" }]));
  expect(result.current).toMatchObject({ loading: false, hasMore: false, error: null });
  await act(() => setSessionToken("b"));
  await waitFor(() => expect(result.current.data).toEqual([{ id: "uB-1" }]));
});

let type: (text: string) => void = () => {};
function Editor() {
  const [text, set] = useCollabText("Doc", "row", "body");
  type = set;
  return <p data-testid="text">{text}</p>;
}
const shown = () => screen.getByTestId("text").textContent;

test("a document edit is never sent as another user, and that user does not see it", async () => {
  users = { a: { user_id: "uA" }, b: { user_id: "uB" } };
  await open("a");
  render(<Editor />);
  act(() => type("first"));
  await waitFor(() => expect(edits).toEqual([{ token: "a", expected: "uA" }]));
  offline = true;
  act(() => type("private"));
  expect(shown()).toBe("private");
  offline = false;
  await act(() => setSessionToken("b"));
  await waitFor(() => expect(shown()).toBe(""));
  await new Promise((r) => setTimeout(r, 700));
  expect(edits.filter((e) => e.token === "b")).toEqual([]);
  act(() => type("of b"));
  await waitFor(() => expect(edits.at(-1)).toEqual({ token: "b", expected: "uB" }));
});

test("a document edit waits while signed out, and is sent when its user returns", async () => {
  users = { a: { user_id: "uA" }, a2: { user_id: "uA" } };
  await open("a");
  render(<Editor />);
  offline = true;
  act(() => type("draft"));
  offline = false;
  await act(() => setSessionToken(null));
  await waitFor(() => expect(shown()).toBe(""));
  expect(edits).toEqual([]);
  await act(() => setSessionToken("a2"));
  await waitFor(() => expect(shown()).toBe("draft"));
  await waitFor(() => expect(edits.at(-1)).toEqual({ token: "a2", expected: "uA" }));
});

test("an edit is not sent while the session of a new token is not known", async () => {
  users = { a: { user_id: "uA" }, b: { user_id: "uB" } };
  const engine = await open("a");
  render(<Editor />);
  await waitFor(() => expect(engine.sender()).toBe("uA"));
  // Another tab stored the token of another account.
  localStorage.setItem("pylon_token", "b");
  act(() => type("private"));
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(refused).toBe(0);
  await act(() => engine.notifySessionChanged());
  await waitFor(() => expect(shown()).toBe(""));
  expect(edits).toEqual([]);
});

test("a cookie change that this page has not heard of refuses the edit", async () => {
  users = { a: { user_id: "uA" } };
  const engine = await open("a");
  render(<Editor />);
  await waitFor(() => expect(engine.sender()).toBe("uA"));
  caller = "uB";
  act(() => type("private"));
  await waitFor(() => expect(engine.resolvedSession().userId).toBe("uB"));
  await waitFor(() => expect(shown()).toBe(""));
  expect(refused).toBe(1);
  expect(edits).toEqual([]);
});

test("a write right after setSessionToken reaches the server as the new user", async () => {
  users = { a: { user_id: "uA" }, b: { user_id: "uB" } };
  for (const from of ["", "a"]) {
    pushes = [];
    const engine = await open(from);
    await setSessionToken("b");
    const id = await engine.insert("Note", { text: "of b" });
    await waitFor(() => expect(pushes).toEqual([{ token: "b", ids: [id] }]));
    expect(engine.outbox().failed).toEqual([]);
    engine.stop();
  }
});

test("a document edit is sent once a session that could not be read at start is", async () => {
  users = { a: { user_id: "uA" } };
  offline = true;
  localStorage.setItem("pylon_token", "a");
  init({ baseUrl: "http://switch.invalid", persist: false, multiTab: false, transport: "poll", pollInterval: 1e9 });
  void db.sync.start();
  render(<Editor />);
  await new Promise((resolve) => setTimeout(resolve, 50));
  act(() => type("early"));
  offline = false;
  await waitFor(() => expect(edits).toEqual([{ token: "a", expected: "uA" }]), { timeout: 10_000 });
}, 15_000);

test("useInfiniteQuery with a page size of 0 settles", async () => {
  users = { a: { user_id: "uA" } };
  const engine = await open("a");
  let renders = 0;
  const { result } = renderHook(() => {
    renders += 1;
    return useInfiniteQuery(engine, "Note", { pageSize: 0 });
  });
  await waitFor(() => expect(result.current.data).toEqual([{ id: "uA-1" }]));
  const before = renders;
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(renders).toBe(before);
});

test("a guest's document edits merge into the account's open document, and both are sent", async () => {
  users = { g: { user_id: "guest_1" }, a: { user_id: "uA", merged_guest_id: null } };
  const engine = await open("g");
  render(<Editor />);
  act(() => type("start "));
  await waitFor(() => expect(edits).toHaveLength(1));
  const stored = globalRegistry.doc("Doc", "row").export({ mode: "snapshot" });
  offline = true;
  act(() => type("start guest "));
  offline = false;
  await act(() => setSessionToken("a"));
  await waitFor(() => expect(shown()).toBe(""));
  // The server sends the document's state.
  act(() => {
    globalRegistry.doc("Doc", "row").import(stored);
    globalRegistry.touch("Doc", "row");
  });
  offline = true;
  act(() => type("start account "));
  offline = false;
  edits = [];
  updates = [];
  // The server finished the merge.
  users.a = { user_id: "uA", merged_guest_id: "guest_1" };
  await act(() => engine.refreshResolvedSession());
  await waitFor(() => expect([...(shown() ?? "").matchAll(/guest |account /g)]).toHaveLength(2));
  const served = () => {
    const doc = globalRegistry.doc("Doc", "served");
    doc.import(stored);
    // The server refuses an update that depends on edits it does not have.
    for (const update of updates) expect(doc.import(update).pending).toBeNull();
    return JSON.stringify(doc.toJSON());
  };
  await waitFor(() => expect(served()).toContain("guest "));
  await waitFor(() => expect(served()).toContain("account "));
  expect(new Set(edits.map((e) => `${e.token} ${e.expected}`))).toEqual(new Set(["a uA"]));
  // Later edits go on in the same document.
  act(() => type(`${shown()}more`));
  await waitFor(() => expect(served()).toContain("more"));
});
