/**
 * #278 Stage 2 — streaming-hydration regression guard (the prod-killer check).
 *
 * Proves the load-bearing claim behind multi-boundary streaming: hydrating the
 * RESOLVED SSR DOM (which is what a streamed page's DOM becomes after React's
 * $RC reveals run) with a `fulfilledThenable`-backed serverData shim produces
 * clean output — the inner <Suspense> boundary renders its RESOLVED rows on the
 * first committed pass, NOT a fallback, and React logs NO hydration mismatch.
 *
 * This is why Pylon needs NO inline per-boundary patch scripts: it withholds
 * the bootstrap from renderToReadableStream and runs hydrateRoot ONCE, after
 * the full ssrData blob — so `use()` reads a fulfilled value synchronously and
 * never re-suspends. If a future change made `use()` suspend at hydration (a
 * broken shim handing back a pending promise), the boundary would mismatch /
 * lose its content — caught here.
 *
 * Isolated in its own file because it registers DOM globals (window/document)
 * for react-dom/client; they're restored after each test.
 */
import { afterEach, describe, expect, test } from "bun:test";
import { Window } from "happy-dom";
import React, { Suspense, use } from "react";
import { renderToReadableStream } from "react-dom/server.browser";
import { type ServerSession, withMetaSlot, withServerSession } from "./ssr-page-tree";

// Mirrors `fulfilledThenable` in ssr-client-bundler.ts's CLIENT_RUNTIME_SOURCE:
// a React-recognized fulfilled thenable so use() reads `.value` synchronously
// (status === "fulfilled") instead of suspending.
function fulfilledThenable<T>(value: T) {
  return {
    status: "fulfilled" as const,
    value,
    then(onFulfilled?: (v: T) => any) {
      return onFulfilled ? onFulfilled(value) : (value as any);
    },
  };
}

function Rows({ p }: { p: PromiseLike<string[]> }) {
  const rows = use(p as any) as string[];
  return React.createElement(
    "ul",
    { id: "rows" },
    rows.map((r) => React.createElement("li", { key: r }, r)),
  );
}
function Page({ p }: { p: PromiseLike<string[]> }) {
  return React.createElement(
    "div",
    { id: "app" },
    React.createElement("h1", { id: "shell" }, "Shell"),
    React.createElement(
      Suspense,
      { fallback: React.createElement("p", { id: "fallback" }, "Loading…") },
      React.createElement(Rows, { p }),
    ),
  );
}

const dec = new TextDecoder();

// Server-render the page (data pre-resolved) to its final resolved HTML — the
// same DOM a streamed page settles to once React's reveal scripts have run.
async function renderResolvedHtml(rows: string[]): Promise<string> {
  const stream = await renderToReadableStream(
    React.createElement(Page, { p: Promise.resolve(rows) }),
  );
  await (stream as any).allReady;
  const reader = stream.getReader();
  let html = "";
  for (;;) {
    const { value, done } = await reader.read();
    if (done) break;
    html += dec.decode(value);
  }
  return html;
}

// Globals react-dom/client touches; saved + restored so this file's DOM
// registration never bleeds into sibling test files.
const DOM_GLOBAL_KEYS = [
  "window",
  "document",
  "navigator",
  "HTMLElement",
  "Node",
  "Event",
  "MutationObserver",
  "requestAnimationFrame",
  "cancelAnimationFrame",
];
let savedGlobals: Record<string, any> | null = null;

function registerDom(win: any) {
  const g = globalThis as any;
  savedGlobals = {};
  for (const k of DOM_GLOBAL_KEYS) savedGlobals[k] = g[k];
  g.window = win;
  g.document = win.document;
  g.navigator = win.navigator;
  g.HTMLElement = win.HTMLElement;
  g.Node = win.Node;
  g.Event = win.Event;
  g.MutationObserver = win.MutationObserver;
  g.requestAnimationFrame = (cb: any) => setTimeout(() => cb(Date.now()), 0);
  g.cancelAnimationFrame = (id: any) => clearTimeout(id);
}

afterEach(() => {
  if (!savedGlobals) return;
  const g = globalThis as any;
  for (const k of DOM_GLOBAL_KEYS) {
    if (savedGlobals[k] === undefined) delete g[k];
    else g[k] = savedGlobals[k];
  }
  savedGlobals = null;
});

describe("streaming hydration (#278)", () => {
  test("fulfilledThenable shim → boundary hydrates to RESOLVED rows, no fallback, no mismatch", async () => {
    const rows = ["alpha", "beta"];
    const serverHtml = await renderResolvedHtml(rows);
    // Sanity: the SSR DOM has the resolved rows (not a fallback).
    expect(serverHtml).toContain("<li>alpha</li>");

    const win = new Window({ url: "http://localhost/" });
    // Parse the server HTML into a container element via HTML parsing (this
    // preserves React's <!--$--> boundary comment markers, which hydrateRoot
    // reads to locate Suspense boundaries). insertAdjacentHTML is the parse
    // entry point; the input is our own rendered markup, not untrusted data.
    const root = win.document.createElement("div");
    root.setAttribute("id", "root");
    root.insertAdjacentHTML("afterbegin", serverHtml);
    win.document.body.appendChild(root);
    registerDom(win);

    const errors: string[] = [];
    const origErr = console.error;
    console.error = (...a: any[]) => {
      errors.push(a.map(String).join(" "));
    };
    try {
      const { hydrateRoot } = await import("react-dom/client");
      // Client tree: same component, but serverData yields a fulfilled thenable
      // (the value the server already streamed) — exactly the client shim's job.
      hydrateRoot(
        root as any,
        React.createElement(Page, { p: fulfilledThenable(rows) }),
      );
      await new Promise((r) => setTimeout(r, 50));
      const html = (root as any).innerHTML as string;

      // The boundary committed its RESOLVED content on hydration...
      expect(html).toContain("alpha");
      expect(html).toContain("beta");
      // ...NOT the fallback (no flash / no stuck boundary)...
      expect(html).not.toContain("Loading…");
      // ...and React logged NO hydration mismatch.
      const mismatch = errors.filter((e) =>
        /hydrat|did not match|mismatch|Text content does not match/i.test(e),
      );
      expect(mismatch).toEqual([]);
    } finally {
      console.error = origErr;
    }
  });
});

// A route with a loading.tsx: ssr-runtime.ts wraps the page in ONE Suspense
// boundary whose fallback is the loading module, inside the layouts. The
// client's first hydration must build the same tree (buildTree's
// `loadingFor` in ssr-client-bundler.ts). Without the boundary, React finds
// the server's Suspense marker where it expects the page's first element and
// throws a hydration mismatch (#418): Stack0 Cloud's dashboard did this on
// every load, since app/dashboard/loading.tsx exists.
describe("route-level loading.tsx hydration", () => {
  function Layout({ children }: { children?: any }) {
    return React.createElement("main", { id: "layout" }, children);
  }
  function Loading() {
    return React.createElement("p", { id: "pending" }, "Loading…");
  }
  function DashPage() {
    return React.createElement("div", { id: "page" }, "Dashboard");
  }
  const withBoundary = (page: any) =>
    React.createElement(Suspense, { fallback: React.createElement(Loading) }, page);

  async function serverHtml(): Promise<string> {
    const stream = await renderToReadableStream(
      React.createElement(Layout, null, withBoundary(React.createElement(DashPage))),
    );
    await (stream as any).allReady;
    const reader = stream.getReader();
    let html = "";
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      html += dec.decode(value);
    }
    return html;
  }

  async function hydrateErrors(clientTree: any): Promise<string[]> {
    const html = await serverHtml();
    const win = new Window({ url: "http://localhost/" });
    const root = win.document.createElement("div");
    root.insertAdjacentHTML("afterbegin", html);
    win.document.body.appendChild(root);
    registerDom(win);
    const errors: string[] = [];
    const origErr = console.error;
    console.error = (...a: any[]) => {
      errors.push(a.map(String).join(" "));
    };
    try {
      const { hydrateRoot } = await import("react-dom/client");
      hydrateRoot(root as any, clientTree, {
        onRecoverableError: (e: any) => errors.push(String(e?.message ?? e)),
      });
      await new Promise((r) => setTimeout(r, 50));
    } finally {
      console.error = origErr;
    }
    return errors.filter((e) => /hydrat|did not match|mismatch/i.test(e));
  }

  test("the client tree with the same boundary hydrates without a mismatch", async () => {
    const errors = await hydrateErrors(
      React.createElement(Layout, null, withBoundary(React.createElement(DashPage))),
    );
    expect(errors).toEqual([]);
  });

  test("the client tree without the boundary mismatches (the bug)", async () => {
    const errors = await hydrateErrors(
      React.createElement(Layout, null, React.createElement(DashPage)),
    );
    expect(errors.length).toBeGreaterThan(0);
  });
});

// Every page with metadata had different useId values on the server and in
// the browser: the server put the metadata beside the page, the browser
// hydrated the page alone. Radix menus, dialogs and form labels then
// mismatched. Both sides now share withMetaSlot (ssr-page-tree.ts).
describe("metadata slot keeps useId values stable", () => {
  function Layout({ children }: { children?: any }) {
    return React.createElement("main", { id: "layout" }, children);
  }
  function Control() {
    const id = React.useId();
    return React.createElement("button", { id: `menu-${id}`, "data-probe": "" }, "Menu");
  }
  function MenuPage() {
    return React.createElement("div", { id: "page" }, React.createElement(Control));
  }
  const meta = React.createElement("meta", { name: "description", content: "A page" });

  async function render(tree: any): Promise<string> {
    const stream = await renderToReadableStream(tree);
    await (stream as any).allReady;
    const reader = stream.getReader();
    let html = "";
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      html += dec.decode(value);
    }
    return html;
  }

  async function hydrate(serverTree: any, clientTree: any) {
    const html = await render(serverTree);
    const serverId = /id="(menu-[^"]+)"/.exec(html)?.[1];
    const win = new Window({ url: "http://localhost/" });
    const root = win.document.createElement("div");
    root.insertAdjacentHTML("afterbegin", html);
    win.document.body.appendChild(root);
    registerDom(win);
    const errors: string[] = [];
    const origErr = console.error;
    console.error = (...a: any[]) => {
      errors.push(a.map(String).join(" "));
    };
    try {
      const { hydrateRoot } = await import("react-dom/client");
      hydrateRoot(root as any, clientTree, {
        onRecoverableError: (e: any) => errors.push(String(e?.message ?? e)),
      });
      await new Promise((r) => setTimeout(r, 50));
    } finally {
      console.error = origErr;
    }
    return {
      serverId,
      errors: errors.filter((e) => /hydrat|did not match|mismatch/i.test(e)),
    };
  }

  const e = React.createElement;

  test("the server's slot with metadata and the browser's empty slot give the same ids", async () => {
    // What the browser's ids are, rendered alone with the client shape.
    const clientHtml = await render(e(Layout, null, withMetaSlot(e, React.Fragment, null, e(MenuPage))));
    const clientId = /id="(menu-[^"]+)"/.exec(clientHtml)?.[1];
    const { serverId, errors } = await hydrate(
      e(Layout, null, withMetaSlot(e, React.Fragment, meta, e(MenuPage))),
      e(Layout, null, withMetaSlot(e, React.Fragment, null, e(MenuPage))),
    );
    expect(serverId).toBeDefined();
    expect(serverId).toBe(clientId);
    expect(errors).toEqual([]);
  });

  test("a page without metadata has the same shape", async () => {
    const { errors } = await hydrate(
      e(Layout, null, withMetaSlot(e, React.Fragment, null, e(MenuPage))),
      e(Layout, null, withMetaSlot(e, React.Fragment, null, e(MenuPage))),
    );
    expect(errors).toEqual([]);
  });

  test("hydrating the page without the slot mismatches (the bug)", async () => {
    const { errors } = await hydrate(
      e(Layout, null, e(React.Fragment, null, meta, e(MenuPage))),
      e(Layout, null, e(MenuPage)),
    );
    expect(errors.length).toBeGreaterThan(0);
  });
});

// A signed-in page: the server wraps the tree in the server session context
// (ssr-runtime.ts) and the client runtime wraps its tree the same way, inside
// its root error boundary, with `serverSession` from __PYLON_DATA__. An auth
// gate then renders the app on both sides, with matching useId values, before
// the sync engine has answered.
describe("server session hydration", () => {
  const session = { userId: "u1", tenantId: null, isAdmin: false, roles: [] };
  // The engine before it has asked the server who the token belongs to.
  const engine: any = {
    store: { subscribe: () => () => {} },
    resolvedSession: () => ({ userId: null, tenantId: null, isAdmin: false, roles: [] }),
    sessionResolved: () => false,
    refreshSessionIfStale: async () => {},
    usesPageSession: () => true,
  };

  async function gateTree() {
    // Imported by URL, so the typecheck of this package does not follow it
    // into @pylonsync/sync, which this package does not depend on.
    const { useSession } = await import(new URL("../../react/src/useSession.ts", import.meta.url).href);
    function Gate() {
      const s = useSession(engine);
      const id = React.useId();
      return React.createElement(
        "p",
        { id: "gate", "data-id": id },
        !s.resolved ? "loading" : s.userId ? `app:${s.userId}` : "sign-in",
      );
    }
    function Layout({ children }: { children?: any }) {
      return React.createElement("main", null, children);
    }
    return (value: ServerSession | null) =>
      withServerSession(
        React.createElement,
        React.createContext,
        value,
        React.createElement(Layout, null, withMetaSlot(React.createElement, React.Fragment, null, React.createElement(Gate))),
      );
  }

  class RootBoundary extends React.Component<{ children?: any }> {
    render() {
      return this.props.children;
    }
  }

  test("the app renders on the server and hydrates without a mismatch", async () => {
    const tree = await gateTree();
    const stream = await renderToReadableStream(tree(session));
    await (stream as any).allReady;
    const reader = stream.getReader();
    let serverHtml = "";
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      serverHtml += dec.decode(value);
    }
    expect(serverHtml).toContain("app:u1");

    const win = new Window({ url: "http://localhost/" });
    const root = win.document.createElement("div");
    root.insertAdjacentHTML("afterbegin", serverHtml);
    win.document.body.appendChild(root);
    registerDom(win);
    const errors: string[] = [];
    const origErr = console.error;
    console.error = (...a: any[]) => {
      errors.push(a.map(String).join(" "));
    };
    try {
      const { hydrateRoot } = await import("react-dom/client");
      // The session arrives as JSON, so it is a different object.
      hydrateRoot(root as any, React.createElement(RootBoundary, null, tree(JSON.parse(JSON.stringify(session)))));
      await new Promise((r) => setTimeout(r, 50));
      expect((root as any).innerHTML).toContain("app:u1");
      const mismatch = errors.filter((e) =>
        /hydrat|did not match|mismatch|Text content does not match/i.test(e),
      );
      expect(mismatch).toEqual([]);
    } finally {
      console.error = origErr;
    }
  });
});
