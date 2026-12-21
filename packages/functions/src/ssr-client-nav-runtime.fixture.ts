// The browser half of ssr-client-nav-runtime.test.ts, run in its own Bun
// process: it stages CLIENT_RUNTIME_SOURCE and its sibling modules exactly as
// the bundler does (writeClientRuntimeModules), imports the runtime into a
// happy-dom window, hydrates a page, taps links, goes back and forward, and
// prints what it saw as JSON. Its own process, because loading react-dom and
// the staged runtime into the test runner broke later Bun.build calls in the
// same run (EISDIR reading scheduler/index.js).

import fs from "node:fs";
import path from "node:path";
import { Window } from "happy-dom";
import React from "react";
import { renderToString } from "react-dom/server";
import { writeClientRuntimeModules } from "./ssr-client-bundler";

const PKG_NODE_MODULES = path.join(import.meta.dir, "..", "node_modules");

const MANIFEST = {
  build_id: "t",
  outdir: ".pylon/client-build",
  public_prefix: "/_pylon/build/",
  routes: {
    "app/home/page": { file: "home.js", imports: [], css: [], path: "/" },
    "app/fast/page": { file: "fast.js", imports: [], css: [], path: "/fast", navigation: "client" },
    "app/slow/page": { file: "slow.js", imports: [], css: [], path: "/slow" },
    "app/offline/page": { file: "offline.js", imports: [], css: [], path: "/offline" },
    // The server answers this page with 404.
    "app/docs/slow/page": { file: "docs-slow.js", imports: [], css: [], path: "/docs/slow" },
    // Never registered by a test hydrate() call, and their files do not
    // exist: loading them fails like a file the deploy removed.
    "app/reports/page": { file: "reports-v1.js", imports: [], css: [], path: "/reports" },
    "app/quick/page": { file: "quick-v1.js", imports: [], css: [], path: "/quick", navigation: "client" },
  },
  offline: { routes: ["/offline"] },
};

/** \`stale-manifest\`: the page runs build v1, and the build manifest it gets
 *  is build v0's, as an older service worker answers from its cache. */
const MODE = process.argv[2] ?? "default";

/** Build v0's manifest: other files for the same routes. */
const STALE_MANIFEST = {
  ...MANIFEST,
  routes: Object.fromEntries(
    Object.entries(MANIFEST.routes).map(([k, v]) => [k, { ...v, file: v.file.replace(/(-v1)?\.js$/, "-v0.js") }]),
  ),
  offline: { ...MANIFEST.offline, version: "v0" },
};

/** The page's build: the home page's __PYLON_DATA__ carries it. */
const PAGE_BUILD = "v1";
/** The build the server runs after the deploy. */
let serverBuild = "v1";

const LINKS = ["/", "/fast", "/slow", "/offline", "/reports", "/quick"];

function Layout({ children }: { children?: React.ReactNode }) {
  return React.createElement(
    "html",
    null,
    React.createElement("head", null, React.createElement("title", null, "App")),
    React.createElement(
      "body",
      null,
      React.createElement(
        "nav",
        null,
        ...LINKS.map((href) =>
          React.createElement(
            "a",
            { key: href, href, "data-pylon-link": "", id: "to" + (href.slice(1) || "home") },
            href,
          ),
        ),
        // Query-only links that keep the scroll position (<Link scroll={false}>).
        ...["/fast", "/slow"].map((href) =>
          React.createElement(
            "a",
            {
              key: href + "-keep",
              href: href + "?task=1",
              "data-pylon-link": "",
              "data-pylon-scroll": "false",
              id: "to" + href.slice(1) + "keep",
            },
            href + "?task=1",
          ),
        ),
      ),
      React.createElement("main", { id: "page" }, children),
    ),
  );
}

const page = (name: string) =>
  function Page(props: any) {
    return React.createElement("h1", null, `${name} ${props.pathname ?? ""}`);
  };
const Home = page("home");
const Fast = page("fast");
const Slow = page("slow");
const Offline = page("offline");

const fetches: string[] = [];
/** The X-Pylon-Nav and X-Pylon-Prefetch headers of each fetch, by URL. */
const fetchHeaders: Record<string, { nav: string | null; prefetch: string | null }> = {};
const scrolls: number[] = [];
/** How long the server takes to answer /slow. */
let slowDelayMs = 0;
/** Full page loads the runtime started: an assigned href, `replace:<url>`
 *  for location.replace, or `reload:<url>` for location.reload. */
const fullLoads: string[] = [];
/** Calls to @pylonsync/react's moveToLatestBuild, and its answer. */
const moves: any[] = [];
let moveResult = "moving";
/** The server's build as the page's updater last saw it: a recheck asks
 *  the server; null until then (no check has run). */
let knownBuild: string | null = null;
let win: any;
let rt: any;
let dir = "";

/** The server session each page's data carries. The same user has another
 *  tenant on /slow (selected in another tab); /reports leaves the field
 *  out, as a bucketed page does. The `user-change` mode changes /slow's. */
const SERVER_SESSIONS: Record<string, unknown> = {
  "/": { userId: "u1", tenantId: null, isAdmin: false, roles: [] },
  "/slow": { userId: "u1", tenantId: "t1", isAdmin: false, roles: [] },
};

function pylonData(component: string, pathname: string, build = serverBuild): string {
  const data = {
    component,
    layouts: [],
    props: { pathname, url: pathname, params: {}, searchParams: {} },
    ssrData: {},
    offline: { version: build },
    ...(pathname in SERVER_SESSIONS ? { serverSession: SERVER_SESSIONS[pathname] } : {}),
  };
  return `<script id="__PYLON_DATA__" type="application/json">${JSON.stringify(data)}</script>`;
}

async function settle() {
  for (let i = 0; i < 20; i++) await new Promise((r) => setTimeout(r, 0));
}

function click(id: string) {
  const el = win.document.getElementById(id);
  el.dispatchEvent(new win.MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
}

// A browser fires popstate after back() and forward(); happy-dom 15 moves
// the location without it, so the test fires it.
async function traverse(direction: "back" | "forward") {
  win.history[direction]();
  win.dispatchEvent(new win.PopStateEvent("popstate", { state: win.history.state }));
  await settle();
}

const heading = () => win.document.querySelector("#page h1")?.textContent;
const pageFetches = () => fetches.filter((u) => !u.includes("/_pylon/build/manifest.json"));

async function setUp() {
  // Inside this package's node_modules, so the runtime resolves react and
  // react-dom the way the test does. A symlinked node_modules in a temp dir
  // left Bun's resolver cache broken for later Bun.build calls in the run.
  const cacheDir = path.join(PKG_NODE_MODULES, ".cache");
  fs.mkdirSync(cacheDir, { recursive: true });
  dir = fs.mkdtempSync(path.join(cacheDir, "pylon-client-nav-"));
  await writeClientRuntimeModules(fs, path, dir);
  // @pylonsync/react is not a dependency of this package: stand in for the
  // functions the runtime calls.
  const runtimeFile = path.join(dir, "client-runtime.ts");
  fs.writeFileSync(
    runtimeFile,
    fs
      .readFileSync(runtimeFile, "utf8")
      .replaceAll('from "@pylonsync/react"', 'from "./pylon-react-stub"'),
  );
  fs.writeFileSync(
    path.join(dir, "pylon-react-stub.ts"),
    "export function configureClient() {}\n" +
      "export async function registerOfflineWorker() { return null; }\n" +
      "export function moveToLatestBuild(options) { return globalThis.__moveToLatestBuild(options); }\n",
  );
  // Answers like AppUpdater.moveToLatestBuild: from the last check, or
  // from the server on a recheck.
  (globalThis as any).__moveToLatestBuild = async (options: any) => {
    moves.push(options);
    if (options.recheck) knownBuild = serverBuild;
    if (knownBuild === null) return "offline";
    if (knownBuild === PAGE_BUILD) return "current";
    return moveResult;
  };
  // /slow has a loading.tsx: a slow fetch of it paints a placeholder.
  fs.writeFileSync(
    path.join(dir, "loading-registry.ts"),
    'export const LOADING_MODULES = { "app/slow/loading": function Loading() { globalThis.__loadingRendered = (globalThis.__loadingRendered ?? 0) + 1; return null; } };\n',
  );

  win = new Window({ url: "http://localhost/" });
  const g = globalThis as any;
  g.window = win;
  g.document = win.document;
  g.navigator = win.navigator;
  g.location = win.location;
  g.history = win.history;
  g.HTMLElement = win.HTMLElement;
  g.Node = win.Node;
  g.Event = win.Event;
  g.MouseEvent = win.MouseEvent;
  g.DOMParser = win.DOMParser;
  g.MutationObserver = win.MutationObserver;
  g.sessionStorage = win.sessionStorage;
  g.requestAnimationFrame = (cb: any) => setTimeout(() => cb(Date.now()), 0);
  g.cancelAnimationFrame = (id: any) => clearTimeout(id);
  // Record each scroll, and keep scrollY where the last one left it.
  let scrollY = 0;
  Object.defineProperty(win, "scrollY", { configurable: true, get: () => scrollY });
  win.scrollTo = (_x: number, y: number) => {
    scrolls.push(y);
    scrollY = y;
  };
  // Record full page loads instead of letting happy-dom navigate.
  const hrefDescriptor = Object.getOwnPropertyDescriptor(
    Object.getPrototypeOf(win.location),
    "href",
  )!;
  Object.defineProperty(win.location, "href", {
    configurable: true,
    get: () => hrefDescriptor.get!.call(win.location),
    set: (value: string) => fullLoads.push(value),
  });
  win.location.replace = (value: string) => fullLoads.push(`replace:${value}`);
  win.location.reload = () =>
    fullLoads.push(`reload:${win.location.pathname}${win.location.search}${win.location.hash}`);
  const fakeFetch = async (input: any, init?: any) => {
    const url = typeof input === "string" ? input : input.url;
    fetches.push(url);
    const sent = new Headers(init?.headers);
    fetchHeaders[url] = { nav: sent.get("x-pylon-nav"), prefetch: sent.get("x-pylon-prefetch") };
    if (url === "/_pylon/build/manifest.json") {
      const body = MODE === "stale-manifest" ? STALE_MANIFEST : MANIFEST;
      return new Response(JSON.stringify(body), { status: 200 });
    }
    const pathname = new URL(url, "http://localhost").pathname;
    if (pathname === "/slow") {
      if (slowDelayMs) await new Promise((r) => setTimeout(r, slowDelayMs));
      return new Response(
        `<!DOCTYPE html><html><head><title>Slow</title></head><body>${pylonData("app/slow/page", pathname)}</body></html>`,
        { status: 200 },
      );
    }
    if (pathname === "/missing") {
      // Answers late: a newer navigation commits first.
      await new Promise((r) => setTimeout(r, 50));
      return new Response("not found", { status: 404 });
    }
    if (pathname === "/reports") {
      return new Response(
        `<!DOCTYPE html><html><head><title>Reports</title></head><body>${pylonData("app/reports/page", pathname)}</body></html>`,
        { status: 200 },
      );
    }
    return new Response("not found", { status: 404 });
  };
  g.fetch = fakeFetch;
  win.fetch = fakeFetch;

  // The server-rendered home page, with its hydration data.
  const props = { pathname: "/", url: "/", params: {}, searchParams: {} };
  const html = renderToString(React.createElement(Layout, null, React.createElement(Home, props)));
  const parsed = new win.DOMParser().parseFromString(
    "<!DOCTYPE html>" + html.replace("</body>", pylonData("app/home/page", "/", PAGE_BUILD) + "</body>"),
    "text/html",
  );
  // Remove, then append: happy-dom 20's replaceChild inserts the new root
  // before it removes the old one, which a document refuses.
  const root = win.document.importNode(parsed.documentElement, true);
  win.document.documentElement.remove();
  win.document.appendChild(root);

  if (MODE === "scroll-restore") {
    // Back to this page from another document: the entry has a key and a
    // saved position, and the load is a back_forward one.
    win.history.replaceState({ key: "k0" }, "");
    win.sessionStorage.setItem("pylon:scroll", JSON.stringify([["k0", 700]]));
    const orig = performance.getEntriesByType.bind(performance);
    (performance as any).getEntriesByType = (type: string) =>
      type === "navigation" ? [{ type: "back_forward" }] : orig(type);
  }
  rt = await import(path.join(dir, "client-runtime.ts"));
  rt.hydrate("app/home/page", Home, [Layout]);
  await settle();
  // The other routes' entries, as their chunks register them.
  rt.hydrate("app/fast/page", Fast, [Layout], { title: "Fast" });
  rt.hydrate("app/slow/page", Slow, [Layout]);
  rt.hydrate("app/offline/page", Offline, [Layout]);
  rt.hydrate("app/docs/slow/page", Slow, [Layout]);
}




interface Observation {
  heading: string | null;
  /** Full page loads the runtime started since the last observation. */
  fullLoads: string[];
  pathname: string;
  pageFetches: string[];
  historyLength: number;
  scrolls: number[];
  title: string;
  /** The user id the runtime gave the sync engine (see setServerSession). */
  serverUserId: string | null;
}

function observe(): Observation {
  const seen = {
    heading: heading() ?? null,
    pathname: win.location.pathname,
    pageFetches: pageFetches(),
    historyLength: win.history.length,
    scrolls: [...scrolls],
    title: win.document.title,
    serverUserId: (globalThis as any)[Symbol.for("@pylonsync/sync.serverUserId")] ?? null,
    fullLoads: fullLoads.splice(0),
  };
  fetches.length = 0;
  scrolls.length = 0;
  return seen;
}

const report: Record<string, any> = {};

const preloads = () =>
  [...win.document.querySelectorAll('link[rel="modulepreload"]')].map((l: any) => l.getAttribute("href"));

/** Prefetch timing: chunks for a link on screen wait for idle and skip
 *  Save-Data; intent fetches at once. */
async function prefetchTiming() {
  const pylon = win.__pylon;
  const before = preloads().length;
  // Idle callbacks run only when the test says so.
  const idle: Array<() => void> = [];
  win.requestIdleCallback = (fn: () => void) => {
    idle.push(fn);
    return idle.length;
  };
  await pylon.prefetch("/fast");
  await settle();
  const sightBeforeIdle = preloads().length - before;
  for (const fn of idle.splice(0)) fn();
  await settle();
  const sightAfterIdle = preloads().length - before;

  // Save-Data: nothing on sight, even when idle.
  Object.defineProperty(win.navigator, "connection", {
    value: { saveData: true, effectiveType: "4g" },
    configurable: true,
  });
  const beforeSave = preloads().length;
  await pylon.prefetch("/offline");
  await settle();
  for (const fn of idle.splice(0)) fn();
  await settle();
  const saveDataSight = preloads().length - beforeSave;

  // Intent fetches at once, Save-Data or not.
  await pylon.prefetch("/offline", { document: true });
  await settle();
  const intent = preloads().length - beforeSave;

  // A page prefetch tells the server the user has not clicked yet. The URL
  // has a query no later step navigates to, so the payload stays unused.
  await pylon.prefetch("/reports?prefetched=1", { document: true });
  await settle();
  return {
    sightBeforeIdle,
    sightAfterIdle,
    saveDataSight,
    intent,
    prefetchHeaders: fetchHeaders["/reports?prefetched=1"] ?? null,
    clickHeaders: fetchHeaders["/slow"] ?? null,
  };
}
/** A deploy while the page is open: its build's route files are gone. */
async function afterDeploy() {
  const out: Record<string, any> = {};
  const take = () => {
    const seen = {
      moves: moves.splice(0),
      fullLoads: fullLoads.splice(0),
      heading: heading() ?? null,
      pageFetches: pageFetches(),
    };
    fetches.length = 0;
    return seen;
  };
  take();

  // Before the deploy, a route entry that fails to load (a bug, not a
  // deploy) still falls back to one full page load.
  click("toreports");
  await settle();
  out.sameBuildFailure = take();

  serverBuild = "v2";
  knownBuild = null;
  // A click on a page route: the server answers with build v2's page. The
  // page moves to v2 once, through moveToLatestBuild, opening the link;
  // before the fix this was a full load of the old build, on every click.
  click("toreports");
  await settle();
  out.pageRoute = take();

  // A click on a route that renders on the client, whose entry the deploy
  // removed: the same move, with no page fetch.
  knownBuild = null;
  click("toquick");
  await settle();
  out.clientRoute = take();

  // The page's last check already saw the new build: the click moves at
  // once, with no page fetch and no entry load.
  knownBuild = "v2";
  click("toreports");
  await settle();
  out.knownAhead = take();

  // Offline: the entry cannot load and the server cannot be asked. The
  // page keeps its screen; no full load, which would show a kept page.
  moveResult = "offline";
  knownBuild = null;
  serverBuild = null as any;
  click("toquick");
  await settle();
  out.offline = take();

  // A page that already moved and is still on the old build: one full
  // load, and no loop of moves.
  moveResult = "blocked";
  serverBuild = "v2";
  knownBuild = null;
  click("toreports");
  await settle();
  out.blocked = take();
  return out;
}

/** The page of build v1 got build v0's manifest. Before the fix it loaded
 *  v0's route files (gone, so every click was a full page load). */
async function staleManifest() {
  const warnings: string[] = [];
  const warn = console.warn;
  console.warn = (...args: any[]) => warnings.push(args.map(String).join(" "));
  try {
    await setUp();
    // The server and the page agree on v1; the page's own worker waits
    // behind the old one, so the updater moves.
    knownBuild = null;
    moveResult = "moving";
    serverBuild = "v1";
    (globalThis as any).__moveToLatestBuild = async (options: any) => {
      moves.push(options);
      return options.recheck ? "moving" : "offline";
    };
    click("toreports");
    await settle();
    return {
      moves: moves.splice(0),
      fullLoads: fullLoads.splice(0),
      preloads: preloads(),
      pageFetches: pageFetches(),
      warnedAboutManifest: warnings.some((w) => w.includes("build manifest is for build v0")),
    };
  } finally {
    console.warn = warn;
  }
}

async function defaultFlow() {
  await setUp();
  report.hydrated = observe();
  click("tofast");
  await settle();
  report.fast = observe();
  click("tooffline");
  await settle();
  report.offline = observe();
  click("toslow");
  await settle();
  report.slow = observe();
  await traverse("back");
  report.back1 = observe();
  await traverse("back");
  report.back2 = observe();
  await traverse("forward");
  report.forward1 = observe();
  await traverse("forward");
  report.forward2 = observe();
  click("tofastkeep");
  await settle();
  report.keepFast = observe();
  click("toslowkeep");
  await settle();
  report.keepSlow = observe();
  await win.__pylon.navigate("/fast?task=2", { push: true, scroll: false });
  await settle();
  report.keepRouter = observe();
  // Only the query changes and no option is given: the position stays.
  await win.__pylon.navigate("/fast?task=3", { push: true });
  await settle();
  report.sameQuery = observe();
  // scroll: true scrolls to the top on the same path.
  await win.__pylon.navigate("/fast?task=4", { push: true, scroll: true });
  await settle();
  report.forceTop = observe();
  // The reader scrolls down, opens another page, and goes back.
  win.scrollTo(0, 500);
  win.dispatchEvent(new win.Event("scroll"));
  observe();
  click("toslow");
  await settle();
  report.leaveScrolled = observe();
  await traverse("back");
  report.backScrolled = observe();
  await traverse("forward");
  report.forwardTop = observe();
  report.scrollCases = await scrollCases();
  // The deploy steps below start on /slow (forwardTop left it there).
  report.prefetch = await prefetchTiming();
  report.deploy = await afterDeploy();
}

/** Positions the runtime must keep across slow loads, kept positions and
 *  hash entries. Starts and ends on /slow. */
async function scrollCases(): Promise<Record<string, any>> {
  const out: Record<string, any> = {};
  const scrollTo = (y: number) => {
    win.scrollTo(0, y);
    win.dispatchEvent(new win.Event("scroll"));
  };
  const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));
  // 1. A slow page with a loading placeholder: Back finds the old position.
  click("tofast");
  await settle();
  scrollTo(500);
  slowDelayMs = 300;
  click("toslow");
  await wait(500);
  await settle();
  slowDelayMs = 0;
  out.slowLoaded = win.location.pathname;
  observe();
  await traverse("back");
  out.afterSlowBack = observe();
  // 2. A kept position (query only): Back, then Forward with no scroll.
  scrollTo(400);
  await win.__pylon.navigate("/fast?task=9", { push: true });
  await settle();
  observe();
  await traverse("back");
  await traverse("forward");
  out.keptForward = observe();
  // 3. Hash entries: the anchor entry and the entry before it keep their
  //    own positions.
  scrollTo(300);
  win.history.pushState(null, "", "/fast?task=9#tab");
  win.dispatchEvent(new win.PopStateEvent("popstate", { state: null }));
  scrollTo(550);
  observe();
  await traverse("back");
  out.hashBack = observe();
  out.hashForwardFetches = (await traverse("forward"), observe()).pageFetches;
  await traverse("back");
  observe();
  // 4. A slow change of only the query keeps the page: no placeholder.
  click("toslow");
  await settle();
  (globalThis as any).__loadingRendered = 0;
  slowDelayMs = 300;
  await win.__pylon.navigate("/slow?task=3", { push: true, scroll: false });
  await wait(100);
  await settle();
  slowDelayMs = 0;
  out.queryOnlyPlaceholders = (globalThis as any).__loadingRendered;
  // The same delay on a new path does paint one.
  click("tofast");
  await settle();
  slowDelayMs = 300;
  click("toslow");
  await wait(500);
  await settle();
  slowDelayMs = 0;
  out.newPathPlaceholders = (globalThis as any).__loadingRendered;
  await win.__pylon.navigate("/fast?task=9", { push: true });
  await settle();
  // 5. pagehide saves the positions for a later document.
  win.dispatchEvent(new win.Event("pagehide"));
  const saved = JSON.parse(win.sessionStorage.getItem("pylon:scroll") ?? "[]");
  out.savedHas300 = saved.some((pair: [string, number]) => pair[1] === 300);
  click("toslow");
  await settle();
  observe();
  return out;
}

/** History and scroll cases from a review of the runtime. */
async function scrollReview(): Promise<Record<string, any>> {
  await setUp();
  const out: Record<string, any> = {};
  const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));
  const scrollTo = (y: number) => {
    win.scrollTo(0, y);
    win.dispatchEvent(new win.Event("scroll"));
  };

  // 1. Back to a slow page, then Forward before it loads: the page on
  //    screen matches the URL. Forward comes before the loading placeholder
  //    (50 ms) and after it (200 ms).
  for (const forwardAfter of [50, 200]) {
    click("toslow");
    await settle();
    click("tofast");
    await settle();
    (globalThis as any).__loadingRendered = 0;
    slowDelayMs = 400;
    await traverse("back");
    await wait(forwardAfter);
    const placeholders = (globalThis as any).__loadingRendered;
    await traverse("forward");
    await wait(600);
    await settle();
    slowDelayMs = 0;
    out[`forwardAfter${forwardAfter}`] = {
      pathname: win.location.pathname,
      heading: heading() ?? null,
      placeholders,
    };
  }

  // 2. A seeded navigation paints at once; a scroll while its page loads
  //    is that page's position, which Forward restores.
  click("tofast");
  await settle();
  scrollTo(0);
  slowDelayMs = 300;
  const seeded = win.__pylon.navigate("/slow", { push: true, seed: { title: "Slow" } });
  await settle();
  out.seededPainted = heading() ?? null;
  scrollTo(400);
  await seeded;
  await settle();
  slowDelayMs = 0;
  await traverse("back");
  observe();
  await traverse("forward");
  out.seededForward = observe().scrolls.at(-1) ?? null;

  // 3. Back from another document to this one, from the back-forward
  //    cache: the other document's saved positions survive this one's
  //    next save.
  win.dispatchEvent(new win.Event("pagehide"));
  const stored = JSON.parse(win.sessionStorage.getItem("pylon:scroll") ?? "[]");
  stored.push(["other-document-entry", 650]);
  win.sessionStorage.setItem("pylon:scroll", JSON.stringify(stored));
  const show = new win.Event("pageshow");
  Object.defineProperty(show, "persisted", { value: true });
  win.dispatchEvent(show);
  win.dispatchEvent(new win.Event("pagehide"));
  const saved = JSON.parse(win.sessionStorage.getItem("pylon:scroll") ?? "[]");
  out.otherDocumentKept = saved.some(
    (pair: [string, number]) => pair[0] === "other-document-entry" && pair[1] === 650,
  );

  // 4. A fragment with a bad percent escape still finds its anchor.
  const anchor = win.document.createElement("div");
  anchor.id = "100%";
  let anchorScrolled = false;
  anchor.scrollIntoView = () => {
    anchorScrolled = true;
  };
  win.document.body.appendChild(anchor);
  const errors: string[] = [];
  win.addEventListener("error", (e: any) => errors.push(String(e.message ?? e.error)));
  win.history.pushState(null, "", win.location.pathname + win.location.search + "#100%");
  try {
    win.dispatchEvent(new win.PopStateEvent("popstate", { state: null }));
  } catch (e) {
    errors.push(String(e));
  }
  out.badEscape = { anchorScrolled, errors };

  // 5. Back to a slow page's anchor entry paints its loading placeholder.
  //    Back again, to the entry of the same page without the anchor,
  //    before the page loads: the page still loads, with one fetch, and
  //    gets the position of the entry Back selected.
  click("toslow");
  await settle();
  scrollTo(250);
  win.history.pushState(null, "", "/slow#tab");
  win.dispatchEvent(new win.PopStateEvent("popstate", { state: null }));
  scrollTo(120);
  click("tofast");
  await settle();
  (globalThis as any).__loadingRendered = 0;
  slowDelayMs = 400;
  observe();
  await traverse("back");
  await wait(200);
  const placeholderPainted = (globalThis as any).__loadingRendered;
  await traverse("back");
  await wait(600);
  await settle();
  slowDelayMs = 0;
  const afterBack = observe();
  out.placeholderThenBack = {
    placeholderPainted,
    url: win.location.pathname + win.location.hash,
    heading: heading() ?? null,
    fetches: afterBack.pageFetches,
    scroll: afterBack.scrolls.at(-1) ?? null,
  };

  // 6. A jump to an anchor while a seeded page loads: the page still gets
  //    its server data, and the URL keeps the fragment.
  click("tofast");
  await settle();
  slowDelayMs = 300;
  const seededLoad = win.__pylon.navigate("/slow", { push: true, seed: { title: "Slow" } });
  await settle();
  win.history.pushState(null, "", "/slow#part");
  win.dispatchEvent(new win.PopStateEvent("popstate", { state: null }));
  await seededLoad;
  await wait(100);
  await settle();
  slowDelayMs = 0;
  out.seededAnchor = { url: win.location.pathname + win.location.hash, heading: heading() ?? null };

  // 7. Back to a slow page, then Forward before its placeholder paints: a
  //    scroll on the restored page records at once, while the stopped
  //    fetch has not ended.
  click("toslow");
  await settle();
  click("tofast");
  await settle();
  slowDelayMs = 400;
  await traverse("back");
  await wait(50);
  await traverse("forward");
  scrollTo(321);
  win.dispatchEvent(new win.Event("pagehide"));
  const key = win.history.state?.key;
  const positions = JSON.parse(win.sessionStorage.getItem("pylon:scroll") ?? "[]");
  out.forwardScroll = positions.find((pair: [string, number]) => pair[0] === key)?.[1] ?? null;
  await wait(500);
  await settle();
  slowDelayMs = 0;

  // 8. A navigation without a seed to the page on screen (a refresh), then
  //    a jump to an anchor before it loads: the navigation stops, so the
  //    URL keeps the fragment and no entry is added.
  click("toslow");
  await settle();
  slowDelayMs = 300;
  const lengthBefore = win.history.length;
  const refresh = win.__pylon.navigate("/slow", { push: true });
  await settle();
  win.history.pushState(null, "", "/slow#part");
  win.dispatchEvent(new win.PopStateEvent("popstate", { state: null }));
  await refresh;
  await wait(100);
  await settle();
  slowDelayMs = 0;
  out.unseededThenAnchor = {
    url: win.location.pathname + win.location.hash,
    added: win.history.length - lengthBefore,
  };

  // 9. Page code adds an entry of the seeded page with its own state while
  //    the page loads: the state stays when the load ends.
  click("tofast");
  await settle();
  slowDelayMs = 300;
  const seededTab = win.__pylon.navigate("/slow", { push: true, seed: { title: "Slow" } });
  await settle();
  win.history.pushState({ tabName: "new" }, "", "/slow#new");
  win.dispatchEvent(new win.PopStateEvent("popstate", { state: win.history.state }));
  await seededTab;
  await settle();
  slowDelayMs = 0;
  out.seededState = {
    url: win.location.pathname + win.location.hash,
    tabName: win.history.state?.tabName ?? null,
    component: win.history.state?.component ?? null,
  };

  // 10. A URL that does not parse leaves scrolls recording.
  let parseError: string | null = null;
  try {
    await win.__pylon.navigate("https://[");
  } catch (e) {
    parseError = String(e);
  }
  scrollTo(777);
  win.dispatchEvent(new win.Event("pagehide"));
  const badUrlKey = win.history.state?.key;
  const afterBadUrl = JSON.parse(win.sessionStorage.getItem("pylon:scroll") ?? "[]");
  out.badUrl = {
    threw: parseError !== null,
    recorded: afterBadUrl.find((pair: [string, number]) => pair[0] === badUrlKey)?.[1] ?? null,
  };
    // 11. A seeded navigation, then a refresh of the page before its server
  //     data arrives, then a jump to an anchor: the page still gets its
  //     server data, and the entry keeps its fragment.
  click("tofast");
  await settle();
  slowDelayMs = 300;
  const seededFirst = win.__pylon.navigate("/slow", { push: true, seed: { title: "Slow" } });
  await settle();
  const refreshed = win.__pylon.navigate("/slow", { replace: true, scroll: false });
  await settle();
  const lengthAtRefresh = win.history.length;
  // The anchor of #part is 600 px down the page.
  const part = win.document.createElement("div");
  part.id = "part";
  part.scrollIntoView = () => win.scrollTo(0, 600);
  win.document.body.appendChild(part);
  win.history.pushState(null, "", "/slow#part");
  win.scrollTo(0, 600);
  win.dispatchEvent(new win.PopStateEvent("popstate", { state: null }));
  // More moves between this page's entries while the page loads.
  await settle();
  observe();
  await traverse("back");
  await traverse("forward");
  await Promise.all([seededFirst, refreshed]);
  await wait(500);
  await settle();
  slowDelayMs = 0;
  out.seededRefreshAnchor = {
    url: win.location.pathname + win.location.hash,
    heading: heading() ?? null,
    added: win.history.length - lengthAtRefresh,
    scrollY: win.scrollY,
    fetches: observe().pageFetches,
  };
  part.remove();

  // 12. Back to a slow page paints its loading placeholder. A seeded push
  //     of the same page starts, and an anchor jump comes before its paint:
  //     the push stops, and the page loads under the anchor's entry.
  click("toslow");
  await settle();
  click("tofast");
  await settle();
  (globalThis as any).__loadingRendered = 0;
  slowDelayMs = 400;
  await traverse("back");
  await wait(200);
  const placeholderShown = (globalThis as any).__loadingRendered;
  // The anchor's entry takes the place of the forward entry (/fast), so
  // the length stays the same unless another entry is added.
  const lengthAtPush = win.history.length;
  const seededPush = win.__pylon.navigate("/slow", { push: true, seed: { title: "Slow" } });
  win.history.pushState(null, "", "/slow#new");
  win.dispatchEvent(new win.PopStateEvent("popstate", { state: null }));
  await seededPush;
  await wait(600);
  await settle();
  slowDelayMs = 0;
  out.placeholderSeededPushAnchor = {
    placeholderShown,
    url: win.location.pathname + win.location.hash,
    heading: heading() ?? null,
    added: win.history.length - lengthAtPush,
  };
  return out;
}

/** A fetched page rendered for another signed-in user: another account
 *  signed in, in another tab. */
async function userChange() {
  await setUp();
  const out: Record<string, Observation> = {};
  observe();
  // u1 -> u2.
  SERVER_SESSIONS["/slow"] = { userId: "u2", tenantId: null, isAdmin: false, roles: [] };
  click("toslow");
  await settle();
  out.otherUser = observe();
  // u1 -> signed out: the page renders, and the session clears.
  SERVER_SESSIONS["/slow"] = null;
  click("toslow");
  await settle();
  out.signedOut = observe();
  // Signed out -> u2.
  click("tofast");
  await settle();
  observe();
  SERVER_SESSIONS["/slow"] = { userId: "u2", tenantId: null, isAdmin: false, roles: [] };
  click("toslow");
  await settle();
  out.signedIn = observe();
  // A seeded navigation to another user's page, with a fragment: the seeded
  // paint already put /slow#top in the location.
  click("tofast");
  await settle();
  SERVER_SESSIONS["/slow"] = null;
  click("toslow");
  await settle();
  observe();
  SERVER_SESSIONS["/slow"] = { userId: "u3", tenantId: null, isAdmin: false, roles: [] };
  await win.__pylon.navigate("/slow#top", { push: true, seed: { title: "Slow" } });
  await settle();
  out.seededSamePath = observe();
  // A replace navigation to another user's page.
  click("tofast");
  await settle();
  SERVER_SESSIONS["/slow"] = null;
  click("toslow");
  await settle();
  click("tofast");
  await settle();
  observe();
  SERVER_SESSIONS["/slow"] = { userId: "u4", tenantId: null, isAdmin: false, roles: [] };
  await win.__pylon.navigate("/slow", { replace: true });
  await settle();
  out.replaced = observe();
  // A push from /slow to /slow#part, with no seed, for another user's page.
  click("tofast");
  await settle();
  SERVER_SESSIONS["/slow"] = null;
  click("toslow");
  await settle();
  observe();
  const lengthBefore = win.history.length;
  SERVER_SESSIONS["/slow"] = { userId: "u5", tenantId: null, isAdmin: false, roles: [] };
  await win.__pylon.navigate("/slow#part", { push: true });
  await settle();
  out.samePathPush = observe();
  out.samePathPushAdded = { added: win.history.length - lengthBefore } as any;
  // Back to an entry with a fragment, whose page is now another user's.
  SERVER_SESSIONS["/slow"] = null;
  click("toslow");
  await settle();
  win.history.replaceState(win.history.state, "", "/slow#part");
  click("tofast");
  await settle();
  observe();
  SERVER_SESSIONS["/slow"] = { userId: "u6", tenantId: null, isAdmin: false, roles: [] };
  await traverse("back");
  await settle();
  out.backToFragment = observe();
  // A replace that fails after a newer navigation committed.
  observe();
  const stale = win.__pylon.navigate("/missing", { replace: true });
  // The newer navigation starts while the server has not answered.
  while (!fetches.includes("/missing")) await new Promise((r) => setTimeout(r, 1));
  await win.__pylon.navigate("/fast", { push: true });
  await stale;
  await settle();
  out.staleReplace = observe();
  // An explicit replace to /slow from /slow#part, for another user's page:
  // the requested URL has no fragment.
  SERVER_SESSIONS["/slow"] = null;
  click("toslow");
  await settle();
  win.history.replaceState(win.history.state, "", "/slow#part");
  observe();
  SERVER_SESSIONS["/slow"] = { userId: "u7", tenantId: null, isAdmin: false, roles: [] };
  await win.__pylon.navigate("/slow", { replace: true });
  await settle();
  out.replaceDropsFragment = observe();
  // A seeded navigation to /slow?item=1; page code changes the URL to
  // ?item=2 while the page loads, and the page is another user's.
  click("tofast");
  await settle();
  observe();
  slowDelayMs = 300;
  const seeded = win.__pylon.navigate("/slow?item=1", { push: true, seed: { title: "Slow" } });
  await settle();
  win.history.replaceState(win.history.state, "", "/slow?item=2");
  SERVER_SESSIONS["/slow"] = { userId: "u8", tenantId: null, isAdmin: false, roles: [] };
  await seeded;
  await settle();
  slowDelayMs = 0;
  out.seededUrlChanged = observe();
  // A seeded navigation to /slow; the user jumps to /slow#part while the
  // page loads, and the page is another user's.
  click("tofast");
  await settle();
  observe();
  slowDelayMs = 300;
  const seededAnchor = win.__pylon.navigate("/slow", { push: true, seed: { title: "Slow" } });
  await settle();
  win.history.pushState(null, "", "/slow#part");
  win.dispatchEvent(new win.PopStateEvent("popstate", { state: null }));
  SERVER_SESSIONS["/slow"] = { userId: "u9", tenantId: null, isAdmin: false, roles: [] };
  await seededAnchor;
  await settle();
  slowDelayMs = 0;
  out.seededAnchorFullLoad = observe();
  // A seeded navigation to a relative URL whose page fails to load.
  click("tofast");
  await settle();
  observe();
  await win.__pylon.navigate("docs/slow", { push: true, seed: { title: "Docs" } });
  await settle();
  out.seededRelative = observe();
  // A replace to a relative fragment for another user's page; page code
  // changes the URL while the page loads. The full load goes to the URL
  // the fragment resolved to, not to the fragment alone.
  SERVER_SESSIONS["/slow"] = null;
  click("toslow");
  await settle();
  observe();
  slowDelayMs = 300;
  SERVER_SESSIONS["/slow"] = { userId: "u10", tenantId: null, isAdmin: false, roles: [] };
  const relativeReplace = win.__pylon.navigate("#part", { replace: true });
  await new Promise((r) => setTimeout(r, 20));
  win.history.replaceState(win.history.state, "", "/slow?changed");
  await relativeReplace;
  await settle();
  slowDelayMs = 0;
  out.relativeReplaceChanged = observe();
  return out;
}

async function scrollRestore() {
  await setUp();
  await settle();
  return { scrolls: [...scrolls] };
}

try {
  if (MODE === "scroll-restore") report.scrollRestore = await scrollRestore();
  else if (MODE === "scroll-review") report.scrollReview = await scrollReview();
  else if (MODE === "stale-manifest") report.staleManifest = await staleManifest();
  else if (MODE === "user-change") report.userChange = await userChange();
  else await defaultFlow();
} finally {
  if (dir) fs.rmSync(dir, { recursive: true, force: true });
}
console.log("REPORT " + JSON.stringify(report));
process.exit(0);
