// Build the client-side hydration bundle for a Pylon SSR project.
//
// Phase 1.5e: code splitting with shared chunks. The bundler:
//
//   1. Discovers `app/**/page.tsx` + `app/**/layout.tsx` under cwd.
//   2. Generates one tiny `client-runtime.ts` module containing the
//      hydration dispatcher + React imports (the *only* place that
//      pulls in react-dom/client).
//   3. Generates one per-route entry — `client-entry-<slug>.tsx` —
//      that statically imports its page + its layout chain, then
//      calls into the runtime.
//   4. Hands every per-route entry to `Bun.build` with
//      `splitting: true` + `metafile: true`. Bun's splitter sees
//      `client-runtime` (and thus React) imported by every entry
//      and extracts it into a shared chunk under `chunks/`.
//   5. Walks `metafile.outputs` to emit a `manifest.json` keyed on
//      the project-relative component path the SSR side already
//      uses. The manifest lists the route's entry file + every
//      transitive `import` chunk so the SSR HTML head can emit the
//      right `<script type=module>` + `<link rel=modulepreload>`
//      pair.
//
// Result for `examples/ssr-hello` (2 routes, 1 layout): one shared
// `chunks/chunk-*.js` carrying React (~120KB gz), plus two tiny
// per-route entries (~1-2KB each). A visit to /hello loads the
// shared chunk + the /hello entry; a subsequent click to / hits the
// cache for the shared chunk and only pulls the / entry.
//
// What it doesn't do (Phase 1.5f+):
//   - File-watcher invalidation. Rebuild requires pylon dev restart.
//   - Source maps. Will enable in dev once the basics are solid.
//   - Link prefetching. <PylonLink> with IntersectionObserver
//     prefetch is a follow-up — splitting is the precondition.
//   - CSS chunking. No CSS support in SSR yet.

import type { BunPlugin } from "bun";
import { buildFonts, readManifestFonts, type ManifestFonts } from "./ssr-fonts";
import {
  applyClientCompat,
  resolveClientCompat,
  transformCss,
  type ClientCompat,
  type ManifestBuildConfig,
} from "./build-compat";
import { serverBundle } from "./server-bundle";
import { declaresClientNavigation, stripComments } from "./ssr-client-nav";
import { precompressBuild } from "./ssr-precompress";
import { parseNamespaceBarrel, rewriteBarrelImports } from "./ssr-barrel-imports";
import { buildOfflineWorker, readManifestOffline, type BundleOffline } from "./ssr-offline";

type Send = (msg: Record<string, unknown>) => void;

interface BundleClientMessage {
  type: "bundle_client";
  call_id: string;
  /**
   * Project-relative directory holding the route tree
   * (`<app_dir>/**​/page.tsx`). Defaults to `"app"` when the host
   * doesn't send it (older hosts, or the default single-`app/`
   * layout). The full-stack app that namespaces its frontend under a
   * subdir — e.g. `web/app` via `discoverAppRoutes({appDir:"web/app"})`
   * — sends the same dir here so the client bundler and the SSR
   * manifest agree on where the routes live.
   */
  app_dir?: string;
}

interface DiscoveredRoute {
  /**
   * Project-relative module path without extension. This is the
   * key the SSR side passes in __PYLON_DATA__.component and the key
   * the manifest is indexed by.
   */
  component: string;
  /** Layout chain root → leaf, same format as `component`. */
  layouts: string[];
  /**
   * URL pattern this page serves (e.g. `/`, `/p/[slug]`). Set for `page`
   * routes only — boundary modules (not-found/error) leave it undefined so the
   * client route matcher (optimistic navigation) never resolves to them.
   */
  pattern?: string;
}

/**
 * Specifiers marking a module as SERVER-ONLY: `@pylonsync/functions/server-only`
 * (in-ecosystem) or the bare `server-only` (Next.js compat). A module that
 * imports one must never reach the browser.
 */
const SERVER_ONLY_RE = /^(@pylonsync\/functions\/server-only|server-only)$/;

/**
 * Fail the CLIENT bundle when a `server-only` module is resolved — meaning it
 * was pulled into a page/layout's client graph. Page/layout modules (and their
 * transitive imports) are bundled for hydration, so a literal secret or server
 * config in that graph would ship to the browser (the `process.env.*` `define`
 * only neutralizes env reads). Authors mark such modules with
 * `import "@pylonsync/functions/server-only"`; this turns an accidental client
 * import into a loud build failure that names the offending importer.
 */
export function assertNotServerOnly(specifier: string, importer: string): void {
  if (SERVER_ONLY_RE.test(specifier)) {
    throw new Error(
      `pylon: "${specifier}" is server-only but was imported into the client bundle by ` +
        `${importer || "a page/layout module"}. Page/layout modules (and everything they import) ship to ` +
        `the browser — move server-only code (secrets, server config, node-only APIs) into a server function ` +
        `(functions/) or a route.ts handler and pass only the rendered values as props.`,
    );
  }
}

/**
 * A module file → its project-relative, extension-less component path
 * (`<cwd>/app/blog/page.tsx` → `app/blog/page`). Always "/"-separated, on
 * Windows too: the result is a manifest key, the input to the SSR boundary
 * walk, and is spliced into generated `import` specifiers, where a backslash
 * is a string escape (`"../app\page"` resolves `../apppage`).
 */
export function componentPathFor(path: any, cwd: string, file: string): string {
  return path
    .relative(cwd, file)
    .replace(/\.(tsx?|jsx?)$/, "")
    .replace(/\\/g, "/");
}

/**
 * Synchronously walk the route dir (`<appDirRel>` under cwd, e.g.
 * `app` or `web/app`) and return one entry per discovered page, each
 * carrying its layout chain (root → leaf). `appDirRel` MUST match the
 * `appDir` the manifest was built with (`discoverAppRoutes({appDir})`)
 * so the component paths — `path.relative(cwd, file)` — line up with
 * the manifest's `component` field byte-for-byte. Mirrors the
 * discovery logic in @pylonsync/sdk's `discoverAppRoutes` exactly:
 * same sort order, same group-strip.
 */
function discoverRoutes(
  fs: any,
  path: any,
  cwd: string,
  appDirRel: string,
): DiscoveredRoute[] {
  const appDir = path.join(cwd, appDirRel);
  if (!fs.existsSync(appDir) || !fs.statSync(appDir).isDirectory()) {
    return [];
  }

  type PageHit = {
    segments: string[];
    component: string;
    layouts: string[];
    // URL pattern, set for real pages only (boundary modules get none).
    pattern?: string;
  };
  const pages: PageHit[] = [];

  function walk(dir: string, segments: string[], layouts: string[]): void {
    let entries: Array<{ name: string; isDirectory(): boolean }>;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    const layoutHere = ["layout.tsx", "layout.ts", "layout.jsx", "layout.js"]
      .map((n: string) => path.join(dir, n))
      .find((p: string) => fs.existsSync(p));
    const nextLayouts = layoutHere
      ? [...layouts, componentPathFor(path, cwd, layoutHere)]
      : layouts;
    const pageHere = ["page.tsx", "page.ts", "page.jsx", "page.js"]
      .map((n: string) => path.join(dir, n))
      .find((p: string) => fs.existsSync(p));
    if (pageHere) {
      pages.push({
        segments: [...segments],
        component: componentPathFor(path, cwd, pageHere),
        layouts: nextLayouts,
        // e.g. [] → "/", ["p","[slug]"] → "/p/[slug]".
        pattern: "/" + segments.join("/"),
      });
    }
    // Boundary modules (not-found.tsx / error.tsx) are hydrated like pages
    // (#279) so onClick/useState/reset() work — that means each needs its own
    // client entry + manifest key, keyed by component path exactly like a page.
    // They wrap in the layouts ABOVE them (nextLayouts), same as a page here.
    for (const base of ["not-found", "error"]) {
      const bHere = [`${base}.tsx`, `${base}.ts`, `${base}.jsx`, `${base}.js`]
        .map((n: string) => path.join(dir, n))
        .find((p: string) => fs.existsSync(p));
      if (bHere) {
        pages.push({
          segments: [...segments],
          component: componentPathFor(path, cwd, bHere),
          layouts: nextLayouts,
        });
      }
    }
    for (const e of entries) {
      if (!e.isDirectory()) continue;
      if (e.name.startsWith(".") || e.name === "node_modules") continue;
      const sub = path.join(dir, e.name);
      const isGroup = e.name.startsWith("(") && e.name.endsWith(")");
      const newSegments = isGroup ? segments : [...segments, e.name];
      walk(sub, newSegments, nextLayouts);
    }
  }
  walk(appDir, [], []);

  return pages.map((p) => ({
    component: p.component,
    layouts: p.layouts,
    pattern: p.pattern,
  }));
}

/**
 * Every route-level `loading` module under the app dir, as project-relative
 * component paths (`app/dashboard/loading`), sorted for a stable build.
 *
 * Unlike not-found / error, these get NO client entry of their own — see
 * `generateLoadingRegistry` for why.
 */
export function discoverLoadingModules(
  fs: any,
  path: any,
  cwd: string,
  appDirRel: string,
): string[] {
  const found: string[] = [];
  function walk(dir: string) {
    let entries: any[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    const here = ["loading.tsx", "loading.ts", "loading.jsx", "loading.js"]
      .map((n: string) => path.join(dir, n))
      .find((p: string) => fs.existsSync(p));
    if (here) {
      found.push(componentPathFor(path, cwd, here));
    }
    for (const e of entries) {
      if (!e.isDirectory()) continue;
      if (e.name.startsWith(".") || e.name === "node_modules") continue;
      walk(path.join(dir, e.name));
    }
  }
  walk(path.join(cwd, appDirRel));
  found.sort();
  return found;
}

/**
 * The module the client runtime imports as `./loading-registry`: every
 * loading.tsx in the app, keyed by component path so the runtime can walk up
 * from a destination route to its nearest one — the same nearest-ancestor rule
 * the server's findBoundary applies.
 *
 * Statically imported, so these land in the SHARED chunk rather than shipping
 * as route entries the way not-found / error do. A loading state exists to
 * acknowledge a click that is already waiting on the network; fetching a chunk
 * to render it would put it behind the very delay it covers.
 *
 * Route groups need no special handling: a page under `app/(dash)/settings`
 * resolves against `app/(dash)/loading` by path, exactly as it does on the
 * server.
 */
export function generateLoadingRegistry(components: string[]): string {
  const imports = components
    .map((c, i) => `import M${i} from "${cwd_to_import(c)}";`)
    .join("\n");
  const entries = components
    .map((c, i) => `  ${JSON.stringify(c)}: M${i},`)
    .join("\n");
  return `// Generated by Pylon SSR (route-level loading.tsx registry).
// DO NOT EDIT — overwritten on every pylon dev / build.
${imports ? "\n" + imports + "\n" : ""}
export const LOADING_MODULES = {
${entries}
};
`;
}

/**
 * The shared hydration dispatcher + router. ONE module, imported
 * by every per-route entry. Bun's splitter sees N entries reach
 * for it and pulls it (and React via the transitive imports) into
 * a shared chunk.
 *
 * Two responsibilities:
 *   1. `hydrate(component, Page, Layouts)` — called by each route
 *      entry. The first call (matching the SSR'd component) calls
 *      hydrateRoot; subsequent calls (after a client-side
 *      navigation) re-render the cached root with the new tree.
 *      Either way, the entry also registers itself in the route
 *      cache so future navigations don't need to refetch the chunk.
 *   2. `navigate(href)` — fetches the new SSR HTML, parses out the
 *      `__PYLON_DATA__` payload, dynamically loads the new route's
 *      entry from the manifest, and re-renders into the existing
 *      React root. Layouts that match the previous render survive
 *      reconciliation (React keeps their state).
 *
 * Global click handler intercepts `a[data-pylon-link]` clicks for
 * client-side nav. popstate handles back/forward. The runtime
 * exposes `window.__pylon` for the `<Link>` component to call
 * directly (prefetch, navigate).
 */
export const CLIENT_RUNTIME_SOURCE = `// Generated by Pylon SSR (Phase 2 client runtime).
// DO NOT EDIT — overwritten on every pylon dev / build.

import { createContext, createElement, Fragment, Suspense } from "react";
import { hydrateRoot } from "react-dom/client";
import { configureClient, registerOfflineWorker } from "@pylonsync/react";
// A namespace import for what an older @pylonsync/react may not export, so
// an app on it still builds (the missing export is undefined).
import * as pylonReact from "@pylonsync/react";
import { createPylonBoundary, nearestBoundaryComponent } from "./client-boundary";
import { LOADING_MODULES } from "./loading-registry";
import { createNavPayloadCache } from "./nav-cache";
import { matchRoute, prefetchTargets } from "./route-match";
import { carriedPageProps, clientRouteFor, isOfflinePath } from "./client-nav";
import { withMetaSlot, withServerSession } from "./page-tree";

const routeCache = Object.create(null);
// The session the server render gave \`useSession\` (\`serverSession\` in
// __PYLON_DATA__), or null. Set before the first hydration and again by each
// navigation whose page carries one; the sync engine's own answer replaces it
// once it arrives.
let serverSession = null;
// The sync engine checks the rows stored on the device against this session
// before the server answers it (see \`pageSessionHint\` in @pylonsync/sync).
function setServerSession(next) {
  serverSession = next;
  globalThis[Symbol.for("@pylonsync/sync.serverSession")] = next
    ? { userId: next.userId, tenantId: next.tenantId ?? null }
    : null;
}
let activeRoot = null;
// Component path of the route currently mounted (the manifest key). Its cached
// layout chain is what a pending-navigation skeleton renders inside.
let currentComponent = null;
// Destination of an in-flight client navigation. Read by hydrateRoot's
// onUncaughtError so a re-render that throws mid-nav degrades to a full page
// load instead of a white screen. Null when no nav is in flight.
let pendingNav = null;
let manifestPromise = null;
const prefetchedChunks = new Set();
// The build this page runs (the service worker version from
// __PYLON_DATA__), or null in an app without \`buildManifest({ offline })\`.
let pageBuild = null;

function buildTree(Page, Layouts, props, loadingFor) {
  let tree = createElement(Page, props);
  // The server wraps the page of a route with a loading.tsx in ONE Suspense
  // boundary, fallback = that loading module (ssr-runtime.ts, #278). The
  // tree that hydrates the server HTML must have the same boundary, or React
  // finds <Suspense> where it expects the page's first element, throws a
  // hydration mismatch (#418) and re-renders the whole document; clicks in
  // that window are lost. \`loadingFor\` is the page's component path.
  const Loading = loadingFor ? nearestLoading(loadingFor) : null;
  if (Loading) {
    tree = createElement(Suspense, { fallback: createElement(Loading, props) }, tree);
  }
  // The server renders the page's metadata in this slot; the browser leaves
  // it empty. Same shape on both sides, so useId values match (page-tree.ts).
  tree = withMetaSlot(createElement, Fragment, null, tree);
  for (let i = Layouts.length - 1; i >= 0; i--) {
    const Layout = Layouts[i];
    if (!Layout) continue;
    tree = createElement(Layout, props, tree);
  }
  // The server wraps its tree the same way (ssr-runtime.ts).
  return withServerSession(createElement, createContext, serverSession, tree);
}

// The loading module the server wraps \`component\` in: the nearest
// loading.tsx walking up from the page's directory.
function nearestLoading(component) {
  const key = nearestBoundaryComponent(component, "loading", Object.keys(LOADING_MODULES));
  return key ? LOADING_MODULES[key] : null;
}

// ---------------------------------------------------------------------------
// Client error / not-found boundary. notFound() (from @pylonsync/react) and
// any other error thrown DURING a client render — the normal case when an
// async lookup 404s after hydration — would otherwise propagate uncaught and
// blank the whole document. React error boundaries must be class components;
// this one catches the throw, resolves the nearest not-found.tsx / error.tsx
// for the active route from the build manifest (the same nearest-ancestor
// model the server's findBoundary uses), and renders it in its own layout
// chain. It sits at the root and is transparent until something throws, so
// hydration still matches the server HTML exactly. It resets on navigation
// via a changing navEpoch prop (NOT a key — a key change would remount every
// layout on each nav and lose their state).
// ---------------------------------------------------------------------------

let navEpoch = 0;
// The props the active page was rendered with (auth, serverData, params, …).
// The boundary reuses them so a boundary module AND its layout chain — e.g. an
// auth-guarding dashboard layout that reads props.auth — render with the SAME
// context the page had. The server renders boundaries with the page props too;
// a minimal hand-built props object would make such a layout see no auth and
// (for instance) redirect to /login instead of showing the not-found page.
let currentPageProps = {};

// Seed data for the in-flight navigation — the object handed to <Link seed>,
// exposed to the destination page via useRouteSeed() so it can paint its
// Suspense fallback with real content before the SSR fetch lands. Set at the
// start of every navigation (to the seed, or null), so useRouteSeed() reads a
// value that's consistent for the whole nav. Null on hard load / seedless nav.
let currentSeed = null;

// The not-found / error boundary lives in a real module (./client-boundary,
// emitted next to this file by the bundler) so its render behavior is
// unit-testable instead of buried in this string. Wire the runtime's
// internals in as deps; the returned withBoundary(tree, component, navEpoch)
// wraps every page tree as the transparent root error boundary.
const { withBoundary } = createPylonBoundary({
  loadManifest,
  loadRouteEntry,
  navigate,
  buildTree,
  getPageProps: () => currentPageProps,
  getResetHref: () => location.pathname + location.search,
});

// Deterministic stringify — MUST match stableStringify in ssr-runtime.ts so
// a serverData call's cache key is identical on server and client.
function stableStringify(v) {
  if (v === null || v === undefined || typeof v !== "object") {
    return JSON.stringify(v === undefined ? null : v);
  }
  if (Array.isArray(v)) return "[" + v.map(stableStringify).join(",") + "]";
  const keys = Object.keys(v).sort();
  return (
    "{" +
    keys.map((k) => JSON.stringify(k) + ":" + stableStringify(v[k])).join(",") +
    "}"
  );
}

const SERVER_DATA_METHODS = [
  "get",
  "list",
  "lookup",
  "query",
  "queryGraph",
  "paginate",
  "search",
];

// A React-recognized fulfilled thenable: use() reads .value synchronously
// (status === "fulfilled") instead of suspending. Critical for hydration —
// the server streamed the post-Suspense content, so the client must render
// that content on the FIRST pass without re-suspending (no fallback flash,
// no mismatch).
function fulfilledThenable(value) {
  return {
    status: "fulfilled",
    value,
    then(onFulfilled) {
      return onFulfilled ? onFulfilled(value) : value;
    },
  };
}

// Client stand-in for the server's serverData handle. Each method returns a
// pre-fulfilled thenable (cached per key) sourced from the SSR'd ssrData map,
// keyed identically to the server. Misses yield undefined — the page
// rendered with whatever the server fetched, so a hit is expected.
function makeClientServerData(ssrData) {
  const cache = ssrData || {};
  const pc = new Map();
  const wrap = (prefix) => {
    const out = {};
    for (const m of SERVER_DATA_METHODS) {
      out[m] = (...args) => {
        const key = prefix + m + ":" + stableStringify(args);
        if (!pc.has(key)) pc.set(key, fulfilledThenable(cache[key]));
        return pc.get(key);
      };
    }
    return out;
  };
  const sd = wrap("");
  sd.unsafe = wrap("u:");
  // serverData.fn(name, args) — key MUST match the server's makeServerData
  // ("fn:" + name + ":" + stableStringify(args ?? {})) so hydration replays
  // the query function's SSR'd result without a mismatch.
  sd.fn = (name, args) => {
    const key = "fn:" + name + ":" + stableStringify(args ?? {});
    if (!pc.has(key)) pc.set(key, fulfilledThenable(cache[key]));
    return pc.get(key);
  };
  return sd;
}

// serverData stand-in used during the OPTIMISTIC first paint of a navigation:
// every method returns a never-resolving thenable, so a page that use()s it
// suspends and shows its Suspense fallback (which useRouteSeed() renders from
// the clicked-link seed). The thenable is cached per key so React never sees an
// "uncached promise" if it re-renders the optimistic tree. It never resolves on
// its own — navigate() replaces the whole tree with real, fulfilled serverData
// the moment the SSR fetch lands, which is what actually swaps fallback→content.
function makePendingServerData() {
  const pc = new Map();
  const pending = () => ({ then() {} });
  const wrap = (prefix) => {
    const out = {};
    for (const m of SERVER_DATA_METHODS) {
      out[m] = (...args) => {
        const key = prefix + m + ":" + stableStringify(args);
        if (!pc.has(key)) pc.set(key, pending());
        return pc.get(key);
      };
    }
    return out;
  };
  const sd = wrap("");
  sd.unsafe = wrap("u:");
  sd.fn = (name, args) => {
    const key = "fn:" + name + ":" + stableStringify(args ?? {});
    if (!pc.has(key)) pc.set(key, pending());
    return pc.get(key);
  };
  return sd;
}

// Server-only response controller has no meaning on the client (the status/
// redirect/cookies already shipped). Give pages a no-op so a body that
// touches props.response during hydration doesn't crash.
function makeNoopResponse() {
  const noop = () => {};
  return {
    setStatus: noop,
    setHeader: noop,
    setCookie: noop,
    redirect: noop,
    notFound: noop,
  };
}

// Rehydrate the live, server-only props (serverData + response) that were
// stripped before serialization, so the client tree matches the server's.
// For a hydrated error boundary (#279), synthesize the reset() the server
// rendered as a no-op: re-fetch + re-render the current URL (a transient
// error clears to the page; a deterministic one re-shows the boundary).
// The current route's dynamic params (e.g. { projectId: "p_1" }). Lives here,
// not in the DOM __PYLON_DATA__ (which navigate() never rewrites), so useParams()
// in a deep client child has a reactive source. A fresh object per nav → stable
// reference between navs (useSyncExternalStore needs that).
let currentParams = {};
function setNavParamsRaw(params) {
  currentParams = params || {};
}
function setNavParams(data) {
  setNavParamsRaw(data && data.props && data.props.params);
}

function withClientProps(data) {
  const props = { ...(data.props || {}) };
  props.serverData = makeClientServerData(data.ssrData);
  props.response = makeNoopResponse();
  if (data.kind === "error") {
    props.reset = function () {
      navigate(location.pathname + location.search, { replace: true });
    };
  }
  return props;
}

function readPylonData() {
  const dataEl = document.getElementById("__PYLON_DATA__");
  if (!dataEl) return null;
  try {
    return JSON.parse(dataEl.textContent || "{}");
  } catch {
    return null;
  }
}

// The build manifest of this page's build. A manifest of another build is
// not used: its route files cannot run next to this page's (two copies of
// React, a layout from each build). That happens when an older service
// worker answers from its cache, or when the server already runs a newer
// build. Navigation then moves the page to the server's build
// (moveToLatestBuild). A failed fetch is not kept, so the next call asks
// again.
async function loadManifest() {
  if (!manifestPromise) {
    const pending = fetch("/_pylon/build/manifest.json", {
      credentials: "same-origin",
    })
      .then((r) => (r.ok ? r.json() : null))
      .catch(() => null)
      .then((manifest) => {
        if (!manifest && manifestPromise === pending) manifestPromise = null;
        const build = manifest && manifest.offline && manifest.offline.version;
        if (build && pageBuild && build !== pageBuild) {
          console.warn(
            "[pylon ssr] the build manifest is for build " + build +
              ", and this page runs build " + pageBuild + ". Not using it.",
          );
          return null;
        }
        return manifest;
      });
    manifestPromise = pending;
  }
  return manifestPromise;
}

// Move this page to the server's build when it runs another one (see
// moveToLatestBuild in @pylonsync/react): the outbox is sent first, the
// waiting service worker takes over, and \`url\` loads once. Resolves with
// what happened: "moving", "current", "offline", "pending-writes",
// "blocked", or "inert" (no offline build, or an older @pylonsync/react).
function moveToLatestBuild(options) {
  const move = pylonReact.moveToLatestBuild;
  if (typeof move !== "function") return Promise.resolve("inert");
  return move(options).catch((e) => {
    console.warn("[pylon ssr] could not move to the new build:", e);
    return "inert";
  });
}

// A route entry failed to load, or the server answered with a page of
// another build. True when navigate() is done: the page is loading the
// server's build, or the device is offline and the page keeps its screen.
// False when the caller falls back to a full page load (the server runs
// this build, or the page already moved and is still on it).
async function movedForFailedRoute(href) {
  const result = await moveToLatestBuild({ url: href, recheck: true });
  if (result === "offline") {
    console.warn("[pylon ssr] offline: " + href + " cannot open now.");
  }
  return result === "moving" || result === "offline";
}

function preloadChunks(routeInfo) {
  if (!routeInfo) return;
  const prefix = routeInfo.public_prefix || "/_pylon/build/";
  const all = [routeInfo.file, ...(routeInfo.imports || [])];
  for (const c of all) {
    // prefetch() passes file: "" (HTML-only prefetch has no route entry);
    // an empty name would modulepreload the bare prefix ("/_pylon/build/")
    // and the host answers that with a 400 on every page load.
    if (!c) continue;
    if (prefetchedChunks.has(c)) continue;
    prefetchedChunks.add(c);
    const link = document.createElement("link");
    link.rel = "modulepreload";
    link.href = prefix + c;
    document.head.appendChild(link);
  }
}

// Run fn once the page itself has finished loading. modulepreload fetches at
// high priority, and a sidebar of links warms on first paint (Link's
// IntersectionObserver), so warming a dozen route chunks inline would compete
// with the current page's own scripts and data — buying a faster second
// navigation with a slower first render.
function whenLoaded(fn) {
  if (document.readyState === "complete") {
    fn();
    return;
  }
  window.addEventListener("load", fn, { once: true });
}

// Run fn when the browser is idle after the page loaded, so warming the next
// route never competes with this one.
function whenIdle(fn) {
  whenLoaded(() => {
    if (typeof window.requestIdleCallback === "function") {
      window.requestIdleCallback(fn, { timeout: 2000 });
    } else {
      setTimeout(fn, 200);
    }
  });
}

// Import a client-navigable route's entry ahead of the click, so navigate()
// finds it in routeCache and renders in the same frame. Only after the first
// hydration: an entry that loads before it would be taken for the page.
function warmRouteEntry(component) {
  if (!activeRoot || routeCache[component]) return;
  loadRouteEntry(component).catch(() => {});
}

// Marks a request as a client-side NAVIGATION rather than a document load.
// The server answers with the head metadata + __PYLON_DATA__ and skips the
// page markup, which this runtime re-renders from that data anyway. The host
// keys its render cache on the same header, so the two shapes never share an
// entry. Prefetch and navigate MUST both send these, or the prefetched
// response is the wrong shape for the click that consumes it.
const NAV_REQUEST_HEADERS = { Accept: "text/html", "X-Pylon-Nav": "1" };

// Marks a navigation request as a prefetch: the user has not clicked yet.
// The host answers 503 instead of rendering when it already has renders in
// flight (PYLON_SSR_PREFETCH_MAX_RENDERS), and the click then fetches the
// page itself. The header changes neither the response shape nor the host's
// cache key.
const PREFETCH_REQUEST_HEADERS = { ...NAV_REQUEST_HEADERS, "X-Pylon-Prefetch": "1" };

// Payloads warmed by a hover, consumed by the click that follows. See
// ./nav-cache for why this is in memory rather than an HTTP-level prefetch.
const navPayloads = createNavPayloadCache({
  now: () => Date.now(),
  fetchPage: (target) =>
    fetch(target, {
      credentials: "same-origin",
      headers: PREFETCH_REQUEST_HEADERS,
    }).then((res) => {
      // A redirect means the URL navigate() would commit isn't the one that
      // answered; let the real navigation resolve that itself.
      if (!res.ok || res.redirected) return null;
      return res.text();
    }),
});

async function prefetch(href, opts) {
  const url = new URL(href, location.href);
  if (url.origin !== location.origin) return;
  const manifest = await loadManifest();
  // A route that renders from the client never fetches its page, so there is
  // no payload to warm. Its entry is warmed instead, below.
  const clientRoute = clientRouteFor(manifest, url.pathname, matchRoute);
  // The page payload, but ONLY on a real intent signal (hover / touch). It
  // costs a full SSR render, so warming a screenful of links on sight would
  // spend a dozen renders per page load to save one.
  if (opts && opts.document && !clientRoute) {
    navPayloads.prefetch(url.pathname + url.search);
  }
  if (!manifest) return;
  // Chunk prefetch. The page payload above is the half that was already
  // cheap: nothing can render until the destination's own entry chunk lands,
  // so warming only the HTML leaves a full round-trip on the click.
  const targets = prefetchTargets(manifest, url.pathname);
  const warm = () => {
    preloadChunks({
      public_prefix: manifest.public_prefix,
      file: targets.file,
      imports: targets.imports,
    });
    if (clientRoute) warmRouteEntry(clientRoute.component);
  };
  // Intent (hover, touch, pointerdown, focus): the tap is coming, fetch now.
  // Otherwise (a link on screen) wait until the page has painted and the
  // browser is idle, so warming routes never counts against this page's
  // first paint, and skip it on a connection the user asked to save.
  if (opts && opts.document) warm();
  else if (!saveData()) whenIdle(warm);
}

// The user asked for less data (Save-Data), or the connection is 2G.
// Prefetch on sight costs bytes the user may never use.
function saveData() {
  const c = typeof navigator !== "undefined" ? navigator.connection : undefined;
  if (!c) return false;
  return c.saveData === true || /(^|-)2g$/.test(c.effectiveType || "");
}

async function loadRouteEntry(component) {
  if (routeCache[component]) return routeCache[component];
  const manifest = await loadManifest();
  if (!manifest) throw new Error("manifest unavailable");
  const routeInfo = manifest.routes[component];
  if (!routeInfo) throw new Error("unknown component " + component);
  const prefix = manifest.public_prefix || "/_pylon/build/";
  preloadChunks({ ...routeInfo, public_prefix: prefix });
  // Dynamic import the entry. It will call hydrate(...) which
  // populates routeCache[component], then this returns.
  await import(/* @vite-ignore */ prefix + routeInfo.file);
  if (!routeCache[component]) {
    throw new Error("route entry did not register: " + component);
  }
  return routeCache[component];
}

export function hydrate(component, Page, Layouts, metadata) {
  // Always cache the route for nav. \`metadata\` is the page's static
  // \`metadata\` export: a navigation with no page fetch takes its title.
  routeCache[component] = { Page, Layouts, metadata };
  // Start the manifest fetch NOW rather than on first use. Nothing can resolve
  // a route without it — the first <Link> reaching the viewport warms its
  // chunks only after it lands — so leaving it lazy put a round trip in front
  // of all prefetching. In flight from here, it resolves during hydration.
  void loadManifest();
  const data = readPylonData();
  // Namespace client storage by the app's manifest name (injected into
  // __PYLON_DATA__ as \`app\`) BEFORE any db hook / auth helper reads a token.
  // Without this every app on a shared origin (all localhost:4321 in dev)
  // shares the default \`pylon_token\` and clobbers each other's sessions.
  // configureClient runs once here; it also migrates a legacy default-keyspace
  // token so an existing session survives the switch.
  if (data && data.app) configureClient({ appName: data.app });
  // First hydrate: the entry's component MATCHES the SSR'd page.
  // Establish the root + install the click + popstate handlers
  // exactly once.
  if (!activeRoot) {
    if (!data || data.component !== component) {
      console.warn(
        "[pylon ssr] entry/__PYLON_DATA__ mismatch — initial hydration skipped",
      );
      return;
    }
    pageBuild = (data.offline && data.offline.version) || null;
    setServerSession(data.serverSession || null);
    setNavParams(data);
    currentPageProps = withClientProps(data);
    currentComponent = data.component;
    const tree = withBoundary(
      buildTree(Page, Layouts, currentPageProps, data.component),
      data.component,
      navEpoch,
    );
    activeRoot = hydrateRoot(document, tree, {
      // Safety net for client navigation. If a nav re-render throws an uncaught
      // error in React's commit phase, the URL has already changed but the page
      // can't swap — a white/stale screen. The classic trigger is a page that
      // renders hoisted <title>/<meta>/<link> in its own tree (use the
      // \`metadata\` export instead); React 19 owns those head nodes on the client
      // and reconciling them across routes can throw. Rather than strand the
      // user, fall back to a full page load of the pending destination, which
      // re-renders it cleanly from SSR. Non-navigation errors keep React's
      // default reporting.
      onUncaughtError(error) {
        if (pendingNav) {
          const dest = pendingNav;
          pendingNav = null;
          console.error(
            "[pylon ssr] client navigation failed to render; falling back to a full page load:",
            error,
          );
          window.location.href = dest;
          return;
        }
        console.error(error);
      },
    });
    installNavHandlers();
    // Registers the offline service worker for an app that opted in, and
    // removes one left on this origin by an earlier build otherwise.
    // \`build\` is the build this page runs, for useAppUpdate. An option
    // rather than its own import, so an app on an older @pylonsync/react
    // still builds.
    registerOfflineWorker({
      optedIn: !!data.offline,
      production: !(data.offline && data.offline.dev),
      signedIn: !!(data.props && data.props.session && data.props.session.exists),
      build:
        data.offline && data.offline.version
          ? { version: data.offline.version, builtAt: data.offline.builtAt || null }
          : undefined,
    });
    if (data.offline) {
      // The service worker answered this load with the page it kept for
      // another URL: a dynamic offline route, or no network. The page on
      // screen is that URL's; render the address bar's URL from the replica.
      const shellPath = data.props && data.props.pathname;
      if (typeof shellPath === "string" && shellPath !== location.pathname) {
        navigate(location.pathname + location.search + location.hash, {
          replace: true,
          shellPath,
        });
      }
    }
    return;
  }
  // Subsequent hydrate calls fire from dynamic-loaded entries
  // during navigation. The render is driven by navigate(), so we
  // only need to populate the cache (already done above).
}

// Swap the page's SEO/social <head> tags on a client-side navigation.
// The SSR runtime marks every page-metadata <meta>/<link> with
// data-pylon-meta; we drop the current set and import the incoming page's
// set, so description / canonical / og:* / twitter:* / icons track the new
// route. The layout's charset/viewport and Pylon's injected stylesheet
// links carry no marker, so they survive untouched (no FOUC). The page
// component never renders these tags on the client, so React doesn't own
// them — this manual swap can't fight hydration.
function syncHeadMeta(doc) {
  const head = document.head;
  if (!head) return;
  const current = head.querySelectorAll("[data-pylon-meta]");
  for (let i = 0; i < current.length; i++) current[i].remove();
  const incoming = doc.head
    ? doc.head.querySelectorAll("[data-pylon-meta]")
    : [];
  for (let i = 0; i < incoming.length; i++) {
    head.appendChild(document.importNode(incoming[i], true));
  }
}

// How long a navigation may run before the destination's loading.tsx takes
// over the page area. Below this, the transition finishes on its own and
// swapping to a skeleton would read as a flicker rather than as feedback.
const PENDING_PLACEHOLDER_MS = 100;

// Paint the destination's nearest loading.tsx in place of the current page,
// so a click that can't complete immediately is still acknowledged. Returns
// whether anything was rendered — apps without a loading.tsx keep the old
// behavior (previous page stays put until the new one is ready).
//
// Rendered inside the CURRENTLY MOUNTED layout chain, not the destination's:
// the destination's layouts live in the chunk this skeleton exists to cover,
// so waiting for them would defeat the point. Sibling routes (the common case
// for a nav that's slow enough to reach here) share that chain anyway, and
// React keeps those layouts mounted across the swap — only the page area
// changes.
//
// Props are the current page's, verbatim. Layouts re-render with the data they
// already had, so one that read serverData or params can't suspend on a
// never-resolving handle or crash on a cache miss halfway through a
// transition. A skeleton has no data of its own to show.
function renderPendingPlaceholder(pathname, manifest, myEpoch) {
  if (!activeRoot || !currentComponent) return false;
  const matched = matchRoute(manifest, pathname);
  if (!matched) return false;
  const key = nearestBoundaryComponent(
    matched.component,
    "loading",
    Object.keys(LOADING_MODULES),
  );
  const Loading = key ? LOADING_MODULES[key] : null;
  if (!Loading) return false;
  const current = routeCache[currentComponent];
  const tree = withBoundary(
    buildTree(Loading, (current && current.Layouts) || [], currentPageProps),
    currentComponent,
    myEpoch,
  );
  activeRoot.render(tree);
  return true;
}

// Scroll positions by history entry. Every entry the runtime writes
// carries a key; a scroll listener records the position under the current
// entry's key, and Back and Forward restore it.
let entryKey = "";
const scrollByKey = new Map();
// The positions survive a full page load in sessionStorage (one tab), so
// Back to a page of another document, or a reload, can restore them.
const SCROLL_STORE_KEY = "pylon:scroll";
const SCROLL_STORE_MAX = 100;
// The page's position when the running navigation started. While it is
// set, scroll events do not record: a loading placeholder or a shorter new
// page would otherwise record its own position for the page being left.
let scrollHold = null;
let scrollHoldSeq = 0;

function newEntryKey() {
  return Date.now().toString(36) + Math.random().toString(36).slice(2, 8);
}

function recordScroll(key, y) {
  if (!key) return;
  // Re-insert so the Map keeps the most recent entries last.
  scrollByKey.delete(key);
  scrollByKey.set(key, y);
  while (scrollByKey.size > SCROLL_STORE_MAX) scrollByKey.delete(scrollByKey.keys().next().value);
}

function pushEntry(component, target) {
  const held = scrollHold && scrollHold.key === entryKey;
  recordScroll(entryKey, held ? scrollHold.y : window.scrollY);
  entryKey = newEntryKey();
  history.pushState({ component, key: entryKey }, "", target);
}

function saveScrollStore() {
  try {
    sessionStorage.setItem(SCROLL_STORE_KEY, JSON.stringify(Array.from(scrollByKey.entries())));
  } catch (_e) {
    // Storage blocked or full: positions stay in memory for this document.
  }
}

function loadScrollStore() {
  try {
    const saved = JSON.parse(sessionStorage.getItem(SCROLL_STORE_KEY) || "[]");
    if (!Array.isArray(saved)) return;
    for (const pair of saved) {
      if (Array.isArray(pair) && typeof pair[0] === "string" && typeof pair[1] === "number") {
        recordScroll(pair[0], pair[1]);
      }
    }
  } catch (_e) {
    // A damaged or blocked entry counts as no saved positions.
  }
}

function replaceEntry(component, target) {
  history.replaceState({ component, key: entryKey }, "", target);
}

// Sets the current entry's component and keeps its URL and the rest of its
// state (an entry that page code made with history.pushState holds its own).
function setEntryComponent(component) {
  history.replaceState(Object.assign({}, history.state, { component, key: entryKey }), "");
}

// Where a navigation leaves the page scrolled, decided before the URL
// changes. Back and Forward restore the entry's saved position. Otherwise
// scroll: true or a new path scrolls to the top, and scroll: false or a
// change of only the query or hash keeps the position. null keeps it.
function planScroll(url, opts) {
  if (opts && opts.restoreScroll) {
    const y = scrollByKey.get(entryKey);
    return { y: typeof y === "number" ? y : 0 };
  }
  if (opts && opts.scroll === false) return null;
  if (opts && opts.scroll === true) return { y: 0 };
  return url.pathname === location.pathname ? null : { y: 0 };
}

// Applies the plan after the new page is rendered. React commits a render
// a moment after render() returns, so a position below the old page's
// height is set again on the next frames until it holds, or a newer
// navigation starts. When the navigation commits (not for a loading
// placeholder), the new entry's position is recorded at once: a kept
// position fires no scroll event.
function applyScroll(opts, myEpoch, commit) {
  const plan = opts && opts.scrollPlan;
  if (commit !== false) recordScroll(entryKey, plan ? plan.y : window.scrollY);
  if (!plan) return;
  scrollToHeld(plan.y, () => myEpoch === navEpoch);
}

function scrollToHeld(y, current) {
  window.scrollTo(0, y);
  if (y <= 0 || typeof requestAnimationFrame !== "function") return;
  let frames = 0;
  const again = () => {
    if (!current() || window.scrollY === y || frames++ > 10) return;
    window.scrollTo(0, y);
    requestAnimationFrame(again);
  };
  requestAnimationFrame(again);
}

// The path and query the page last rendered. A popstate that keeps them and
// only changes the hash is a same-page jump (an anchor link, a back press
// between anchors), not a navigation: re-rendering for it would reset the
// scroll to the top.
let renderedPath = "";
// What the page area shows for renderedPath: "page" (the page, with its
// data), "seeded" (a seeded paint whose server data is still loading) or
// "placeholder" (the route's loading state).
let pageArea = "page";
// The navigation that is loading: the path and query it loads, its scroll
// hold and its options (opts, set once navigateNow planned its scroll).
// null when none is.
let activeNav = null;
// The navigation that painted the page area's seeded page or loading
// placeholder. null while the page area shows a page.
let pageAreaNav = null;

// The scroll options of a move to another entry of the page on screen: the
// entry's saved position. An entry with no saved position and a fragment
// keeps the position its anchor gives it.
function entryScrollOpts() {
  if (typeof scrollByKey.get(entryKey) !== "number" && location.hash) return { scroll: false };
  return { restoreScroll: true };
}

function renderedPathname() {
  return renderedPath ? new URL(renderedPath, location.href).pathname : location.pathname;
}

// Holds the outgoing scroll position for the whole navigation (see
// scrollHold), then lets scroll events record again.
async function navigate(href, opts) {
  const url = new URL(href, location.href);
  const seq = ++scrollHoldSeq;
  scrollHold = { seq, key: entryKey, y: window.scrollY };
  const nav = { target: url.pathname + url.search, holdSeq: seq, opts: null };
  activeNav = nav;
  try {
    return await navigateNow(href, Object.assign({}, opts, { scrollHoldSeq: seq }));
  } finally {
    releaseScrollHold(seq);
    if (activeNav === nav) activeNav = null;
  }
}

function releaseScrollHold(seq) {
  if (scrollHold && scrollHold.seq === seq) scrollHold = null;
}

async function navigateNow(href, opts) {
  const push = !opts || opts.push !== false;
  const url = new URL(href, location.href);
  if (url.origin !== location.origin) {
    window.location.href = href;
    return;
  }
  // Compared with the page on screen. On Back and Forward the browser has
  // already changed location when popstate fires, so location is not it.
  const samePath = url.pathname === renderedPathname();
  opts = Object.assign({}, opts, { scrollPlan: planScroll(url, opts) });
  const target = url.pathname + url.search;
  // A Back or Forward to another entry of this page while the page loads
  // changes the options (see the popstate handler).
  const nav = activeNav && activeNav.holdSeq === opts.scrollHoldSeq ? activeNav : null;
  if (nav) nav.opts = opts;

  // Claim an epoch for this navigation. A later navigate() bumps navEpoch, so
  // every await below can bail once it's been superseded by a newer nav —
  // otherwise a slow fetch could render a stale destination over a newer one.
  const myEpoch = ++navEpoch;
  currentSeed = opts && opts.seed != null ? opts.seed : null;

  // Flipped the moment this nav commits or gives up, so a pending-placeholder
  // timer that fires late can never paint a skeleton over real content.
  const navState = { settled: false };

  // ---- New build -----------------------------------------------------------
  // The last check found a newer build on the server: open the link in it
  // instead of rendering it with this page's build, whose files the deploy
  // removed. Not while writes wait to be sent; a failure below moves then.
  if (activeRoot) {
    const early = await moveToLatestBuild({ url: href, skipIfPendingWrites: true });
    if (early === "moving" || myEpoch !== navEpoch) return;
  }

  // ---- Instant navigation --------------------------------------------------
  // A route whose page exports \`navigation = "client"\`, or whose URL is an
  // offline route, renders from the client with no page fetch: its data comes
  // from the local replica. The manifest is in hand after hydration, and a
  // Link warms the entry ahead of the click, so this paints in the same frame.
  if (activeRoot) {
    const manifest = await loadManifest();
    if (myEpoch !== navEpoch) return;
    const matched = clientRouteFor(manifest, url.pathname, matchRoute);
    if (matched) {
      let route = null;
      try {
        route = await loadRouteEntry(matched.component);
      } catch (e) {
        // After a deploy: move to the new build. Offline: keep the screen.
        // Otherwise fall through to the fetch below, which reloads the page
        // when the entry cannot load.
        if (myEpoch !== navEpoch) return;
        if (await movedForFailedRoute(href)) return;
        console.warn("[pylon ssr] client navigation fell back to a page fetch:", e);
      }
      if (myEpoch !== navEpoch) return;
      if (route) {
        renderFromClient(url, matched, route, myEpoch, opts, push);
        return;
      }
    }
  }
  // A document load of the destination, with the history a render would
  // have left. A newer navigation owns the page and the history: then this
  // does nothing.
  // - The destination's entry exists (a seeded paint wrote it, or Back or
  //   Forward moved to it), or a replace names the page in the location:
  //   put the requested URL on the entry, then reload it. The requested URL
  //   is the one resolved before a seeded paint changed the location. Back
  //   and Forward name no fragment, so the entry keeps its own. An entry of
  //   the page that the user selected while it loaded (an anchor, Back or
  //   Forward) keeps its URL. Page code may have changed the URL of a
  //   seeded entry while the page loaded; the requested URL goes back on it.
  // - A replace, or a navigation that does not push: replace the entry.
  // - A push to the page in the location: assigning a URL that differs
  //   only in its fragment scrolls and loads nothing, so add the entry and
  //   reload it.
  const fullLoad = () => {
    if (myEpoch !== navEpoch) return;
    navState.settled = true;
    const dest = url;
    const atDest = dest.pathname + dest.search === location.pathname + location.search;
    const explicitReplace = Boolean(opts.replace);
    const replace = explicitReplace || !push;
    if (didOptimistic || (atDest && (replace || opts.traversed))) {
      const traversal = atDest && (opts.traversed || (!push && !explicitReplace && !dest.hash));
      const target = traversal ? location.href : dest.href;
      if (target !== location.href) history.replaceState(history.state, "", target);
      location.reload();
    } else if (replace) {
      location.replace(href);
    } else if (atDest) {
      pushEntry(currentComponent, dest.href);
      location.reload();
    } else {
      window.location.href = href;
    }
  };

  // ---- Optimistic first paint --------------------------------------------
  // With a seed AND a client-resolvable route, render the destination NOW —
  // before the SSR fetch — with a pending serverData, so the page shows its
  // Suspense fallback painted from the seed (via useRouteSeed). The real render
  // below swaps in full data in place. Any failure (no route match, chunk load
  // error) falls through to the normal blocking fetch-then-render path, so a
  // seed can never break navigation. Requires the page to keep its serverData
  // reads inside a <Suspense> (the store detail page does) — a bare top-level
  // use() would suspend the whole page with no seeded fallback to show.
  let didOptimistic = false;
  if (currentSeed != null && activeRoot) {
    try {
      const manifest = await loadManifest();
      if (myEpoch !== navEpoch) return;
      const matched = matchRoute(manifest, url.pathname);
      if (matched) {
        const route = await loadRouteEntry(matched.component);
        if (myEpoch !== navEpoch) return;
        setNavParamsRaw(matched.params);
        // The page before's session and auth, so a page that reads
        // session.exists renders before the fetch lands.
        currentPageProps = {
          ...carriedPageProps(currentPageProps, url, matched.params),
          serverData: makePendingServerData(),
          response: makeNoopResponse(),
        };
        const tree = withBoundary(
          buildTree(route.Page, route.Layouts, currentPageProps),
          matched.component,
          myEpoch,
        );
        pendingNav = target;
        currentComponent = matched.component;
        activeRoot.render(tree);
        if (opts && opts.replace) {
          replaceEntry(matched.component, target);
        } else if (push) {
          pushEntry(matched.component, target);
        }
        window.dispatchEvent(new Event("pylon:navigation"));
        renderedPath = location.pathname + location.search;
        pageArea = "seeded";
        pageAreaNav = nav;
        applyScroll(opts, myEpoch);
        // The destination is on screen under its own entry: scrolls from
        // here on are its position.
        releaseScrollHold(opts.scrollHoldSeq);
        didOptimistic = true;
      }
    } catch (e) {
      // Fall through to the normal fetch-then-render path below.
    }
  }

  // ---- Pending-state placeholder -----------------------------------------
  // Nothing below paints until the SSR payload AND the destination's chunk are
  // both in hand, which on a cold route is long enough for the click to look
  // ignored. Hand the page area to the destination's loading.tsx once the nav
  // outlives the flicker threshold. Skipped when a seed already painted the
  // real destination — that's strictly better than a skeleton.
  // A change of only the query (a ?task= sheet) keeps the page on screen:
  // a placeholder would replace the page the sheet opens over.
  let placeholderTimer = null;
  if (!didOptimistic && activeRoot && !samePath) {
    placeholderTimer = setTimeout(() => {
      placeholderTimer = null;
      // loadManifest resolves instantly once warm (Link prefetch primes it on
      // first paint); the settled check covers the cold first navigation,
      // where the fetch can win the race with it.
      loadManifest().then((manifest) => {
        if (navState.settled || myEpoch !== navEpoch) return;
        if (renderPendingPlaceholder(url.pathname, manifest, myEpoch)) {
          renderedPath = location.pathname + location.search;
          pageArea = "placeholder";
          pageAreaNav = nav;
          applyScroll(opts, myEpoch, false);
        }
      });
    }, PENDING_PLACEHOLDER_MS);
  }

  // ---- Real fetch + render -----------------------------------------------
  let html;
  try {
    // A hover-prefetch usually has this in hand, or in flight — either way the
    // click joins it instead of opening a second request for the same page.
    const prefetched = navPayloads.take(target);
    html = prefetched ? await prefetched : null;
    if (html == null) {
      const res = await fetch(target, {
        credentials: "same-origin",
        headers: NAV_REQUEST_HEADERS,
      });
      if (!res.ok) {
        fullLoad();
        return;
      }
      html = await res.text();
    }
  } catch {
    // No network. An offline route renders from the replica; anything else
    // needs the server.
    if (myEpoch !== navEpoch) return;
    if (await renderOffline(url, myEpoch, opts, push)) {
      navState.settled = true;
      if (placeholderTimer) clearTimeout(placeholderTimer);
      return;
    }
    if (opts && opts.shellPath) {
      // This load already came from a kept page and the URL cannot open
      // offline. Reloading would get the same kept page again; show its URL.
      navState.settled = true;
      if (placeholderTimer) clearTimeout(placeholderTimer);
      replaceEntry(currentComponent, opts.shellPath);
      renderedPath = location.pathname + location.search;
      pageArea = "page";
      pageAreaNav = null;
      window.dispatchEvent(new Event("pylon:navigation"));
      return;
    }
    fullLoad();
    return;
  }
  if (myEpoch !== navEpoch) return;
  const doc = new DOMParser().parseFromString(html, "text/html");
  const dataEl = doc.getElementById("__PYLON_DATA__");
  if (!dataEl) {
    fullLoad();
    return;
  }
  let data;
  try {
    data = JSON.parse(dataEl.textContent || "{}");
  } catch {
    fullLoad();
    return;
  }
  // The page was rendered for a signed-in user other than the one of the
  // page on screen. The running sync engine can hold rows stored for the
  // user before, so a full load starts it again for the new user.
  if ("serverSession" in data) {
    const nextUser = (data.serverSession && data.serverSession.userId) || null;
    const shownUser = serverSession ? serverSession.userId : null;
    if (nextUser !== null && nextUser !== shownUser) {
      fullLoad();
      return;
    }
  }
  // The server runs another build: this page's route files cannot render
  // its pages.
  const otherBuild =
    pageBuild && data.offline && data.offline.version && data.offline.version !== pageBuild;
  let route = null;
  if (!otherBuild) {
    try {
      route = await loadRouteEntry(data.component);
    } catch (e) {
      console.warn("[pylon ssr] nav fallback (entry load failed):", e);
    }
  }
  if (myEpoch !== navEpoch) return;
  if (!route) {
    if (await movedForFailedRoute(href)) {
      navState.settled = true;
      if (placeholderTimer) clearTimeout(placeholderTimer);
      return;
    }
    if (myEpoch !== navEpoch) return;
    fullLoad();
    return;
  }
  navState.settled = true;
  if (placeholderTimer) clearTimeout(placeholderTimer);
  document.title = doc.title || document.title;
  syncHeadMeta(doc);
  setNavParams(data);
  // A bucketed page's data leaves the session out: keep the one we have.
  // The same user's session can change (roles, tenant); a null one clears it.
  if ("serverSession" in data) setServerSession(data.serverSession || null);
  // Keep currentSeed set for the rest of this nav: useRouteData renders the seed
  // as CONTENT (not a Suspense fallback) and upgrades it to real data in place,
  // so the seed must stay readable across the optimistic→real render. It's reset
  // at the START of the next navigation. (Clearing it here would degrade the
  // page to its skeleton for a frame during the swap — a visible flash.)
  currentPageProps = withClientProps(data);
  // Reuse myEpoch (do NOT bump) so the optimistic tree and the real tree share
  // a boundary identity: React resolves the Suspense fallback into the real
  // content in place instead of remounting the whole subtree (no flash).
  const tree = withBoundary(
    buildTree(route.Page, route.Layouts, currentPageProps),
    data.component,
    myEpoch,
  );
  // Track the in-flight destination so hydrateRoot's onUncaughtError can fall
  // back to a full page load if this re-render throws in React's commit phase
  // (instead of leaving the URL changed but the page unswapped). Cleared on the
  // next macrotask once the commit has settled with no error.
  pendingNav = target;
  currentComponent = data.component;
  // Drop every other prefetched payload once a navigation commits: they were
  // rendered against the previous page's state, and whatever the user does
  // here can invalidate them. Hovering on the new page re-warms in one request.
  navPayloads.clear();
  activeRoot.render(tree);
  pageArea = "page";
  pageAreaNav = null;
  setTimeout(() => {
    if (pendingNav === target) pendingNav = null;
  }, 0);
  if (didOptimistic) {
    // URL + scroll already handled during the optimistic paint; only keep the
    // history entry's component in sync with the authoritative SSR component.
    // A jump to another entry of the page while it loaded (an anchor, or an
    // entry that page code added) keeps that entry's URL and state.
    const here = location.pathname + location.search;
    if (here === target) setEntryComponent(data.component);
    else replaceEntry(data.component, target);
  } else if (opts.traversed) {
    // Back or Forward moved to another entry of this page while it loaded:
    // that entry stays as it is, and gets its own position.
    setEntryComponent(data.component);
    window.dispatchEvent(new Event("pylon:navigation"));
    renderedPath = location.pathname + location.search;
    applyScroll(opts, myEpoch);
  } else {
    if (opts && opts.replace) {
      replaceEntry(data.component, target);
    } else if (push) {
      pushEntry(data.component, target);
    }
    // Notify the router hooks (useSearchParams / usePathname) so deep children
    // re-read location after a Link click or a router.push(). popstate already
    // covers back/forward, but pushState/replaceState fire no event.
    window.dispatchEvent(new Event("pylon:navigation"));
    renderedPath = location.pathname + location.search;
    applyScroll(opts, myEpoch);
  }
}

// Render an offline route with no server, after the page fetch failed: the
// page reads its data from the local replica (db.useQuery), so it needs only
// its code, its params and the identity-free props the last page had. Returns
// false when the URL is not an offline route, or its code is not on the
// device.
async function renderOffline(url, myEpoch, opts, push) {
  const manifest = await loadManifest();
  if (!manifest || !activeRoot) return false;
  if (!isOfflinePath(manifest, url.pathname, matchRoute)) return false;
  const matched = matchRoute(manifest, url.pathname);
  if (!matched) return false;
  let route;
  try {
    route = await loadRouteEntry(matched.component);
  } catch (e) {
    return false;
  }
  if (myEpoch !== navEpoch) return true;
  renderFromClient(url, matched, route, myEpoch, opts, push);
  return true;
}

// Commit a navigation rendered from the client (instant navigation, or an
// offline route with no network). History, the navigation event and the
// scroll reset are the same as a fetched navigation's.
function renderFromClient(url, matched, route, myEpoch, opts, push) {
  const data = {
    component: matched.component,
    props: carriedPageProps(currentPageProps, url, matched.params),
    ssrData: {},
  };
  setNavParams(data);
  currentPageProps = withClientProps(data);
  const tree = withBoundary(
    buildTree(route.Page, route.Layouts, currentPageProps),
    data.component,
    myEpoch,
  );
  const target = url.pathname + url.search + url.hash;
  // See the fetched path: a commit that throws falls back to a page load.
  pendingNav = target;
  currentComponent = data.component;
  navPayloads.clear();
  const title = route.metadata && route.metadata.title;
  if (typeof title === "string" && title) document.title = title;
  activeRoot.render(tree);
  setTimeout(() => {
    if (pendingNav === target) pendingNav = null;
  }, 0);
  if (opts && opts.replace) {
    replaceEntry(data.component, target);
  } else if (push) {
    pushEntry(data.component, target);
  }
  window.dispatchEvent(new Event("pylon:navigation"));
  renderedPath = location.pathname + location.search;
  pageArea = "page";
  pageAreaNav = null;
  applyScroll(opts, myEpoch);
}

// The current history entry's key, given one if it has none (the first
// entry, or one written by code outside the runtime).
function keyOfCurrentEntry() {
  const state = history.state;
  if (state && typeof state.key === "string") return state.key;
  const key = newEntryKey();
  history.replaceState(Object.assign({}, state, { key }), "");
  return key;
}

// The element id a URL fragment names. A fragment with a bad percent
// escape (#100%) is valid in a URL, and names the id as written.
function anchorId(hash) {
  const raw = hash.slice(1);
  try {
    return decodeURIComponent(raw);
  } catch (_e) {
    return raw;
  }
}

function installNavHandlers() {
  // The runtime restores positions itself; the browser's own restore would
  // run before the new page renders.
  if ("scrollRestoration" in history) history.scrollRestoration = "manual";
  loadScrollStore();
  entryKey = keyOfCurrentEntry();
  // Back to this document from another one, or a reload: put the page
  // where it was. A new visit has no saved position and stays at the top.
  const navEntry =
    typeof performance !== "undefined" && performance.getEntriesByType
      ? performance.getEntriesByType("navigation")[0]
      : null;
  const loadType = navEntry ? navEntry.type : "";
  const savedY = scrollByKey.get(entryKey);
  if ((loadType === "back_forward" || loadType === "reload") && typeof savedY === "number") {
    const epoch = navEpoch;
    scrollToHeld(savedY, () => epoch === navEpoch);
  }
  window.addEventListener(
    "scroll",
    () => {
      if (!scrollHold) recordScroll(entryKey, window.scrollY);
    },
    { passive: true },
  );
  window.addEventListener("pagehide", saveScrollStore);
  // A document back from the back-forward cache holds the positions it had
  // when it was hidden. Documents loaded since then saved theirs: read them,
  // so the next save does not drop them.
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) loadScrollStore();
  });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") saveScrollStore();
  });
  document.addEventListener("click", (e) => {
    if (e.defaultPrevented) return;
    if (e.button !== 0) return;
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const target = e.target;
    if (!target || !target.closest) return;
    const link = target.closest("a[data-pylon-link]");
    if (!link) return;
    const href = link.getAttribute("href");
    if (!href) return;
    if (link.target && link.target !== "" && link.target !== "_self") return;
    if (href.startsWith("http://") || href.startsWith("https://") || href.startsWith("//")) {
      // External — let the browser handle.
      return;
    }
    e.preventDefault();
    // A <Link seed> registers its seed in window.__pylonLinkSeeds keyed by the
    // anchor element; pass it through so navigate() can paint optimistically.
    const seeds =
      typeof window !== "undefined" ? window.__pylonLinkSeeds : undefined;
    const seed = seeds ? seeds.get(link) : undefined;
    // <Link scroll={false}> keeps the scroll position; scroll={true}
    // scrolls to the top even when only the query changes.
    const scrollAttr = link.getAttribute("data-pylon-scroll");
    const navOpts = {};
    if (seed != null) navOpts.seed = seed;
    if (scrollAttr === "false") navOpts.scroll = false;
    if (scrollAttr === "true") navOpts.scroll = true;
    navigate(href, navOpts);
  });
  renderedPath = location.pathname + location.search;
  window.addEventListener("popstate", () => {
    const next = location.pathname + location.search;
    entryKey = keyOfCurrentEntry();
    if (next === renderedPath) {
      // Same page, another entry (a hash, or a repeated URL): no render,
      // only the entry's position, or its anchor when none is saved.
      // The navigation that painted the page area's loading state, or that
      // loads the page for an entry of it, still loading this page.
      const owner =
        activeNav && activeNav === pageAreaNav && activeNav.target === next && activeNav.opts
          ? activeNav
          : null;
      const scrollOpts = entryScrollOpts();
      if (pageArea !== "page" && owner) {
        // It continues, and on commit (or a full load) it keeps this entry
        // and gives it its position.
        owner.opts.traversed = true;
        owner.opts.scrollPlan = planScroll(new URL(location.href), scrollOpts);
        if (pageArea === "placeholder") return;
      } else if (pageArea !== "page") {
        // The page area shows a loading state that no running navigation
        // will replace with this entry's page: load the page for this
        // entry. This stops any other navigation (a refresh, or a push that
        // has not painted), which would change this entry's URL or add one.
        // Later moves between entries of this page keep this load.
        navigate(next, Object.assign({ push: false }, scrollOpts));
        pageAreaNav = activeNav;
      } else {
        // On a page that shows, any other navigation stops: one to another
        // page (Back, then Forward before it painted) would render that
        // page under this URL, and one of this page (a refresh, a push)
        // would replace this entry's URL or add an entry. Scrolls record
        // for this entry again.
        navEpoch++;
        if (activeNav) {
          releaseScrollHold(activeNav.holdSeq);
          activeNav = null;
        }
      }
      const y = scrollByKey.get(entryKey);
      if (typeof y === "number") window.scrollTo(0, y);
      else if (location.hash) {
        const el = document.getElementById(anchorId(location.hash));
        if (el) el.scrollIntoView();
      }
      return;
    }
    navigate(next, { push: false, restoreScroll: true });
  });
  // Progressive-enhancement form submit (#276): intercept <form data-pylon-form>
  // so the page doesn't full-reload. fetch the same route.ts endpoint, follow
  // the handler's redirect, and swap the destination in via navigate(). Without
  // JS this listener never runs and the browser submits natively (POST →
  // handler → 303 → GET) — identical result, just a full navigation.
  document.addEventListener("submit", (e) => {
    if (e.defaultPrevented) return;
    const form = e.target;
    if (!form || form.tagName !== "FORM") return;
    if (!form.hasAttribute("data-pylon-form")) return;
    const action = form.getAttribute("action");
    if (!action) return;
    // Off-origin actions / new-tab targets → let the browser submit.
    if (action.startsWith("http://") || action.startsWith("https://") || action.startsWith("//")) return;
    const tgt = form.getAttribute("target");
    if (tgt && tgt !== "" && tgt !== "_self") return;
    const method = (form.getAttribute("method") || "post").toUpperCase();
    e.preventDefault();
    // urlencoded body (matches the server's parser; files use the native path).
    const body = new URLSearchParams();
    const fd = new FormData(form);
    fd.forEach((v, k) => {
      if (typeof v === "string") body.append(k, v);
    });
    fetch(action, {
      method,
      body,
      credentials: "same-origin",
      headers: { Accept: "text/html" },
    })
      .then((res) => {
        // fetch followed the handler's 303 → res.url is the destination page.
        // Drive a client navigation to it (re-renders without a full reload).
        const dest = new URL(res.url || action, location.href);
        if (dest.origin === location.origin) {
          navigate(dest.pathname + dest.search);
        } else {
          window.location.href = dest.href;
        }
      })
      .catch(() => {
        // Network/abort — fall back to a native submit so the user isn't stuck.
        form.removeAttribute("data-pylon-form");
        form.submit();
      });
  });
}

// Expose for <Link> component prefetch.
const pylonGlobal = {
  prefetch,
  navigate,
  // Read by useParams(); a getter so it always reflects the latest nav.
  get params() {
    return currentParams;
  },
  // Read by useRouteSeed(); the seed the active navigation was started with
  // (from <Link seed>), or null. A getter so it always reflects the latest nav.
  get seed() {
    return currentSeed;
  },
};
if (typeof window !== "undefined") {
  window.__pylon = pylonGlobal;
}
`;

/**
 * Write the client runtime (`client-runtime.ts`) and the sibling modules it
 * imports into `stageDir`. Each sibling's source of truth is this package's
 * real, unit-tested module (ssr-client-boundary.ts and so on), not an inline
 * string. The app-specific `loading-registry.ts` and route entries are
 * written by the caller.
 */
export async function writeClientRuntimeModules(fs: any, path: any, stageDir: string): Promise<void> {
  fs.writeFileSync(path.join(stageDir, "client-runtime.ts"), CLIENT_RUNTIME_SOURCE, "utf8");
  // Resolve THIS module's directory from the standard `import.meta.url`
  // (via node:url) rather than Bun's `import.meta.dir`: the latter is a
  // Bun-only extension that `tsc` doesn't know about, so any app that
  // imports `@pylonsync/functions` and runs `tsc` would otherwise fail
  // type-checking on this file. `import.meta.url` works in Bun and Node.
  const urlMod: any = await import("node:url");
  const fileURLToPath = urlMod.fileURLToPath ?? urlMod.default?.fileURLToPath;
  const here = path.dirname(fileURLToPath(import.meta.url));
  const siblings: Array<[string, string]> = [
    // The not-found/error boundary (`./client-boundary`).
    ["client-boundary.ts", "ssr-client-boundary.ts"],
    // The page's tree shape, shared with the server render (`./page-tree`).
    ["page-tree.ts", "ssr-page-tree.ts"],
    // The route matcher for optimistic navigation (`./route-match`).
    ["route-match.ts", "ssr-route-match.ts"],
    // The prefetch payload cache (`./nav-cache`).
    ["nav-cache.ts", "ssr-nav-cache.ts"],
    // Which routes navigate with no page fetch (`./client-nav`).
    ["client-nav.ts", "ssr-client-nav.ts"],
  ];
  for (const [staged, source] of siblings) {
    fs.writeFileSync(
      path.join(stageDir, staged),
      fs.readFileSync(path.join(here, source), "utf8"),
      "utf8",
    );
  }
}

/** A component's source (`app/leads/page` → the .tsx/.ts/.jsx/.js file), or
 *  "" when none is found. */
function readComponentSource(fs: any, path: any, cwd: string, component: string): string {
  for (const ext of ["tsx", "ts", "jsx", "js"]) {
    const file = path.join(cwd, `${component}.${ext}`);
    if (fs.existsSync(file)) return fs.readFileSync(file, "utf8");
  }
  return "";
}

/** Whether a page exports a static `metadata` object. The route entry passes
 *  it to the runtime, which takes the title from it on a navigation with no
 *  page fetch. A static scan, so a page without one imports nothing extra. */
export function exportsStaticMetadata(source: string): boolean {
  const code = stripComments(source);
  return (
    /\bexport\s+(?:const|let|var)\s+metadata\b/.test(code) ||
    /\bexport\s*\{[^}]*\bmetadata\b[^}]*\}/.test(code)
  );
}

/**
 * Per-route entry source. Stays tiny on purpose — react /
 * react-dom / client-runtime get hoisted into the shared chunk
 * by the splitter, so this body ends up as roughly "load the
 * shared chunk, then call hydrate(Page, [L0, L1, ...])".
 *
 * Each route gets its own entry file under `.pylon/`. The entry
 * path for component `app/hello/page` is
 * `.pylon/client-entry-app__hello__page.tsx` — flat namespace
 * keyed on the slug we'd already need anyway for the manifest.
 */
function generateRouteEntry(
  route: DiscoveredRoute,
  opts: { metadata?: boolean } = {},
): string {
  const layoutImports = route.layouts
    .map((l, i) => `import L${i} from "${cwd_to_import(l)}";`)
    .join("\n");
  const layoutArray = route.layouts.map((_, i) => `L${i}`).join(", ");
  return `// Generated by Pylon SSR (Phase 2 per-route entry).
// DO NOT EDIT — overwritten on every pylon dev / build.

import { hydrate } from "./client-runtime";
import Page${opts.metadata ? ", { metadata }" : ""} from "${cwd_to_import(route.component)}";
${layoutImports}

hydrate(${JSON.stringify(route.component)}, Page, [${layoutArray}]${opts.metadata ? ", metadata" : ""});
`;
}

/**
 * Bun's static import-path resolution runs against the source
 * file's directory. Per-route entries live at
 * `<cwd>/.pylon/client-entry-<slug>.tsx`, so reaching
 * `<cwd>/app/page.tsx` is `../app/page`. The shared runtime stays
 * at `./client-runtime` since it sits next to the entries.
 */
function cwd_to_import(modulePath: string): string {
  return `../${modulePath}`;
}

/**
 * Project-relative component path → filename-safe slug.
 * `app/hello/page` → `app__hello__page`. Used for the entry
 * filename and (after Bun appends the hash) for the manifest key
 * mapping back to the component path.
 */
function slugForComponent(component: string): string {
  return component.replace(/[^A-Za-z0-9_]/g, "__");
}

/**
 * Manifest schema. One entry per route, indexed by the same
 * project-relative component path the SSR side passes through.
 * `file` is the entry chunk, `imports` is the transitive set of
 * shared chunks the browser needs to load BEFORE the entry runs
 * — that's the modulepreload list.
 *
 * Paths in the manifest are relative to `.pylon/client-build/` so
 * the Rust host can serve them under `/_pylon/build/<path>` with
 * no rewriting.
 */
export interface PylonBundleManifest {
  /** Build identity — bumps every successful build. */
  build_id: string;
  /** Output root, relative to cwd: `.pylon/client-build`, or `client` in a
   *  `pylon build` artifact. */
  outdir: string;
  /** core-js polyfill bundle (relative to outdir), loaded before any route
   *  entry. Present when `build.polyfill` is set and the targets need one. */
  polyfills?: string;
  /** Public URL prefix the Rust host serves chunks under. */
  public_prefix: string;
  /** routeComponentPath → file + imports for that route. */
  routes: Record<
    string,
    {
      /** Per-route entry file, relative to outdir. */
      file: string;
      /** Transitive shared chunks to modulepreload, relative to outdir. */
      imports: string[];
      /** CSS chunks (Phase 1.5f). */
      css: string[];
      /** URL pattern (e.g. `/p/[slug]`) — page routes only. Lets the client
       *  matcher resolve an href to this route for optimistic navigation. */
      path?: string;
      /** `"client"` when the page exports \`navigation = "client"\`: the
       *  runtime renders it with no page fetch (ssr-client-nav.ts). */
      navigation?: "client";
    }
  >;
  /** Self-hosted fonts (next/font parity): structured `@font-face`s + the
   *  `:root` CSS variables + the woff2 files to preload. Global (route-
   *  independent); rendered into every SSR `<head>` against `public_prefix`.
   *  Absent when the app declares no `font({...})`. */
  fonts?: ManifestFonts;
  /** `buildManifest({ offline })`: the install tags for every page's head,
   *  the routes the client may render with no network, and the service
   *  worker version. The worker is `pylon-sw.js` in the outdir. Absent when
   *  the app did not opt in. */
  offline?: BundleOffline;
  /** Set when the Tailwind compile failed for this build: the pages are
   *  serving WITHOUT styles. Dev surfaces it as an on-page banner (see
   *  pylonDevHud) — a silent unstyled page reads as a CSS bug, not a
   *  build failure, and costs real debugging time. */
  css_error?: string;
}

/** Result of an in-process build — same shape the protocol returns. */
export interface BuildOutput {
  manifestPath: string;
  outdir: string;
}

/**
 * Single-flight in-process build promise. SSR + asset-route handlers
 * both reach for `buildClientBundle()` lazily, so without dedup we
 * could fire two concurrent Bun.build calls under load and trample
 * each other's outputs (especially the `rm -rf outdir` step). The
 * Promise is kept as long as a build is in flight, then cleared so
 * the next invalidation re-builds.
 */
let _inflightBuild: Promise<BuildOutput> | null = null;

/**
 * If a complete prebuilt client-build is present on disk (Pylon Cloud: shipped
 * in the artifact by the builder, marked with `.prebuilt` written last), return
 * its manifest + outdir so callers skip the rebuild entirely. Returns null when
 * there's no prebuilt bundle (dev, or a deploy that didn't pre-build) — callers
 * then build normally.
 */
async function _prebuiltBundle(): Promise<BuildOutput | null> {
  const fsMod: any = await import("node:fs");
  const pathMod: any = await import("node:path");
  const fs = fsMod.default ?? fsMod;
  const path = pathMod.default ?? pathMod;
  const outdir = path.join(process.cwd(), clientBuildDir());
  const manifestPath = path.join(outdir, "manifest.json");
  if (!fs.existsSync(manifestPath)) return null;

  // Reuse a prebuilt bundle when it's explicitly marked (`.prebuilt`) OR when
  // its manifest already targets an ABSOLUTE (CDN) `public_prefix`. The builder
  // bakes an absolute prefix only when it pre-built for the CDN, and it
  // published the hashed assets under THOSE exact hashes — so the runtime must
  // serve this exact manifest verbatim (a local rebuild emits different hashes
  // that would 404 on the CDN). The manifest is a regular file that always
  // ships with the build; keying on it (not just the `.prebuilt` dotfile, which
  // can be dropped in transit) makes reuse robust. A same-origin
  // `/_pylon/build/` manifest is a normal dev/local build → don't short-circuit
  // (let dev hot-rebuild).
  const marker = path.join(outdir, ".prebuilt");
  if (fs.existsSync(marker)) return { manifestPath, outdir };
  try {
    const m = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
    if (
      typeof m.public_prefix === "string" &&
      /^https?:\/\//i.test(m.public_prefix)
    ) {
      return { manifestPath, outdir };
    }
  } catch {
    /* unreadable/partial manifest → fall through and rebuild */
  }
  return null;
}

/**
 * Run the bundler in-process and return the manifest path + outdir.
 * Used from `handleBundleClient` (protocol RPC path from Rust) AND
 * from `getManifest` (in-process SSR path).
 */
export async function buildClientBundle(
  appDirRel: string = "app",
): Promise<BuildOutput> {
  // Prebuilt bundle (Pylon Cloud): the builder already produced a complete,
  // content-hashed client-build with `public_prefix` baked to the CDN, shipped
  // it in the artifact, and published the hashed assets to the CDN. Reuse it
  // verbatim instead of rebuilding on the app machine — rebuilding would (a)
  // burn cold-start CPU on every machine on every boot and (b) risk emitting a
  // manifest whose hashes don't match the assets already on the CDN. The
  // `.prebuilt` marker is written LAST by the builder, so a torn/partial copy
  // is never mistaken for complete. Dev never writes the marker, so local
  // hot-rebuild is unaffected.
  const prebuilt = await _prebuiltBundle();
  if (prebuilt) return prebuilt;

  if (_inflightBuild) return _inflightBuild;
  _inflightBuild = (async () => {
    try {
      return await _doBuild(appDirRel);
    } finally {
      _inflightBuild = null;
    }
  })();
  return _inflightBuild;
}

/** Default client bundle directory, relative to the project root. */
export const CLIENT_BUILD_DIR = ".pylon/client-build";

/** The client bundle directory, relative to cwd. A production server bundle
 *  names its own; source mode uses `CLIENT_BUILD_DIR`. */
export function clientBuildDir(): string {
  return serverBundle()?.clientDir ?? CLIENT_BUILD_DIR;
}

export interface ClientBuildOptions {
  /** Absolute output directory. Default: `<cwd>/.pylon/client-build`. */
  outdir?: string;
  /** The manifest's `outdir` value. Default: `outdir` relative to cwd. A
   *  `pylon build` artifact sets `client`, its path at run time. */
  manifestOutdir?: string;
  /** The `build` block to apply. Default: read from `pylon.manifest.json`,
   *  except in dev (`NODE_ENV=development`), which applies none. `null`
   *  applies none. */
  buildConfig?: ManifestBuildConfig | null;
  /** Fail on a CSS or font build error instead of shipping without it. */
  strict?: boolean;
  /** The app manifest (fonts, build settings). Default
   *  `<cwd>/pylon.manifest.json`. */
  manifestPath?: string;
  /** Write brotli and gzip copies of the build's text files for the
   *  runtime to send. Default: on, except in dev (`NODE_ENV=development`),
   *  where every edit rebuilds and the browser is local. */
  precompress?: boolean;
}

/** The `build` block of `<cwd>/pylon.manifest.json`, if any. */
export function readManifestBuildConfig(
  fs: any,
  path: any,
  cwd: string,
): ManifestBuildConfig | undefined {
  const manifestPath = path.join(cwd, "pylon.manifest.json");
  if (!fs.existsSync(manifestPath)) return undefined;
  try {
    const m = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
    return m && typeof m.build === "object" && m.build !== null ? m.build : undefined;
  } catch {
    return undefined;
  }
}

async function _doBuild(appDirRel: string): Promise<BuildOutput> {
  // node:* are available in Bun, but `globalThis.require` is
  // not defined in ESM. Use dynamic import; Bun fast-paths these.
  const fsMod: any = await import("node:fs");
  const pathMod: any = await import("node:path");
  const fs = fsMod.default ?? fsMod;
  const path = pathMod.default ?? pathMod;
  const cwd = process.cwd();
  return _doBuildInner(fs, path, cwd, appDirRel);
}

// Per-process counter for the Tailwind temp filename — with the pid it gives
// every concurrent compile a unique temp path (see buildTailwind below).
let _styleBuildSeq = 0;

/**
 * Compile `app/globals.css` through Tailwind v4 (`@tailwindcss/cli`)
 * if both are present. Returns the relative output path (under
 * outdir) when produced, else null. Skipped silently when the
 * project hasn't opted in to Tailwind — we don't want every SSR
 * project to need Tailwind installed.
 */
// Exported for the concurrency regression test (ssr-client-bundler.test.ts):
// it drives several compiles at once against one outdir to prove they no longer
// race on a shared temp file.
export async function buildTailwind(
  fs: any,
  path: any,
  cwd: string,
  outdir: string,
  appDirRel: string,
  cssTargets?: string[],
): Promise<string | null> {
  const globalsPath = path.join(cwd, appDirRel, "globals.css");
  if (!fs.existsSync(globalsPath)) return null;
  // Resolve @tailwindcss/cli. The package only exports
  // `./package.json` in its `exports` map (it's a binary, not a
  // library), so we resolve THAT and reach for `dist/index.mjs`
  // next to it. If the dep isn't installed, surface a clear hint.
  let cliPath: string;
  try {
    const pkgPath = Bun.resolveSync(
      "@tailwindcss/cli/package.json",
      cwd,
    );
    cliPath = path.join(path.dirname(pkgPath), "dist", "index.mjs");
    if (!fs.existsSync(cliPath)) {
      throw new Error(`tailwindcss CLI entry not found at ${cliPath}`);
    }
  } catch (err: any) {
    throw new Error(
      `app/globals.css exists but @tailwindcss/cli is not installed — run \`bun add @tailwindcss/cli tailwindcss\` (resolver said: ${err?.message ?? err})`,
    );
  }

  // Compile to a temp file first, then name the asset by a hash of the
  // COMPILED OUTPUT — NOT the source. Hashing `globals.css` was the wrong
  // input: adding a Tailwind class in any component regenerates the CSS but
  // leaves globals.css untouched, so the `styles-<hash>.css` filename never
  // changed and browsers / CDNs kept serving the STALE stylesheet (missing the
  // new classes — dropdowns rendered unstyled, etc.). The compiled output, by
  // contrast, changes iff a scanned class changes: its hash busts the cache
  // exactly when it must, and stays identical (cache stays warm) otherwise.
  //
  // Spawn the CLI. Bun is already running; reuse it as the interpreter so the
  // user doesn't need node on PATH.
  // PROCESS-UNIQUE temp file. A shared name (`.styles.build.css`) let a
  // concurrent build rename the file out from under this one — its `renameSync`
  // then ENOENT'd, the compile threw, the route shipped with no `css`, and the
  // page rendered UNSTYLED. Worst under cold-boot traffic (a warm build racing
  // the first requests), which is exactly when it must not happen.
  const tmpPath = path.join(
    outdir,
    `.styles.build.${process.pid}.${_styleBuildSeq++}.css`,
  );
  const proc = Bun.spawn({
    cmd: [process.execPath, cliPath, "-i", globalsPath, "-o", tmpPath, "--minify"],
    cwd,
    stdout: "pipe",
    stderr: "pipe",
  });
  const exitCode = await proc.exited;
  if (exitCode !== 0) {
    const err = await new Response(proc.stderr).text();
    try {
      fs.rmSync(tmpPath, { force: true });
    } catch {
      /* nothing to clean up */
    }
    throw new Error(`tailwindcss build failed (exit ${exitCode}): ${err}`);
  }

  let out = fs.readFileSync(tmpPath, "utf8");
  if (cssTargets && cssTargets.length > 0) {
    // Hash the TRANSFORMED output (below), so a CSS target change changes
    // the file name.
    out = await transformCss(cwd, out, "globals.css", cssTargets);
    fs.writeFileSync(tmpPath, out, "utf8");
  }
  let hash = 0;
  for (let i = 0; i < out.length; i++) {
    hash = (hash * 31 + out.charCodeAt(i)) >>> 0;
  }
  // Pad the base36 hash to 8 chars: the runtime's `is_hashed_name`
  // (frontend.rs) only sends `Cache-Control: immutable` for hashes ≥8 chars
  // (Bun's JS chunk convention). A 32-bit base36 hash is ≤7 chars, so without
  // the pad the content-hashed CSS would be served `no-cache` — browsers + any
  // CDN would refetch it on every page load (and, behind Cloudflare, wake an
  // autostopped origin).
  const stylesName = `styles-${hash.toString(36).padStart(8, "0")}.css`;
  const outPath = path.join(outdir, stylesName);

  // Publish our freshly-compiled CSS FIRST (rename replaces atomically on
  // POSIX, so the asset is never momentarily absent), THEN prune OTHER stale
  // styles-*.css. The old order pruned before renaming, so a concurrent build
  // could delete the file we were about to publish; pruning our own name could
  // delete a concurrent winner's identical output. Excluding `stylesName` keeps
  // both safe while still clearing builds from earlier class changes.
  fs.renameSync(tmpPath, outPath);
  try {
    for (const f of fs.readdirSync(outdir) as string[]) {
      if (f.startsWith("styles-") && f.endsWith(".css") && f !== stylesName) {
        fs.rmSync(path.join(outdir, f), { force: true });
      }
    }
  } catch {
    /* outdir may not be listable on the first build — ignore */
  }
  return stylesName;
}

// Exported for the Windows-separator regression test (ssr-client-bundler.test.ts),
// which injects a `path` whose `relative` returns "\"-separated paths.
export async function _doBuildInner(
  fs: any,
  path: any,
  cwd: string,
  appDirRel: string,
  opts: ClientBuildOptions = {},
): Promise<BuildOutput> {
  // Production settings from the manifest's `build` block. Dev builds skip
  // them: lowering and polyfills cost build time and change nothing a modern
  // dev browser needs.
  const buildConfig =
    opts.buildConfig !== undefined
      ? opts.buildConfig
      : process.env.NODE_ENV === "development"
        ? undefined
        : readManifestBuildConfig(fs, path, cwd);
  const compat = resolveClientCompat(buildConfig ?? undefined);
  const manifestFile = opts.manifestPath ?? path.join(cwd, "pylon.manifest.json");
  const sourcemap = buildConfig?.sourcemap === true;
  const routes = discoverRoutes(fs, path, cwd, appDirRel);
    if (routes.length === 0) {
      throw new Error(
        `no SSR routes discovered under ${appDirRel}/ — nothing to bundle`,
      );
    }

    const stageDir = path.join(cwd, ".pylon");
    fs.mkdirSync(stageDir, { recursive: true });

    // Wipe stale per-route entries so deletions are picked up.
    // Hashed chunk outputs live under client-build/ and are wiped
    // by the same `rm -rf` so renamed routes don't leave orphans.
    for (const name of fs.readdirSync(stageDir)) {
      if (name.startsWith("client-entry-")) {
        try {
          fs.unlinkSync(path.join(stageDir, name));
        } catch {
          /* ignore */
        }
      }
    }
    const outdir = opts.outdir ?? path.join(cwd, CLIENT_BUILD_DIR);
    try {
      fs.rmSync(outdir, { recursive: true, force: true });
    } catch {
      /* ignore */
    }
    fs.mkdirSync(outdir, { recursive: true });

    // The shared runtime + per-route entries. We track which file
    // each entry corresponds to so we can match metafile.outputs
    // back to the original route afterwards.
    await writeClientRuntimeModules(fs, path, stageDir);

    // The app's loading.tsx modules, gathered into one module the runtime
    // imports statically (`./loading-registry`) so a pending navigation can
    // paint a skeleton without fetching anything. Always written — an app with
    // no loading.tsx gets an empty registry, since the runtime's import of it
    // is unconditional.
    fs.writeFileSync(
      path.join(stageDir, "loading-registry.ts"),
      generateLoadingRegistry(
        discoverLoadingModules(fs, path, cwd, appDirRel),
      ),
      "utf8",
    );

    const entryPaths: string[] = [];
    // entryPath (absolute) → component path (for manifest lookup).
    const entryToComponent = new Map<string, string>();
    // Pages that export `navigation = "client"` (instant navigation).
    const clientNavigation = new Set<string>();
    for (const r of routes) {
      const slug = slugForComponent(r.component);
      const entryPath = path.join(stageDir, `client-entry-${slug}.tsx`);
      const source = readComponentSource(fs, path, cwd, r.component);
      if (r.pattern && declaresClientNavigation(source)) clientNavigation.add(r.component);
      fs.writeFileSync(
        entryPath,
        generateRouteEntry(r, { metadata: exportsStaticMetadata(source) }),
        "utf8",
      );
      entryPaths.push(entryPath);
      entryToComponent.set(entryPath, r.component);
    }

    // splitting: true gates code-splitting. Bun 1.3.14 does NOT
    // expose a `metafile` flag — its build result lists per-output
    // `path` + `kind` (`entry-point` vs `chunk`) but no import
    // graph. We recover the per-entry preload set by parsing the
    // entry files' literal `import "./chunks/<name>.js"`
    // statements after the build.
    const result = await Bun.build({
      // Report failures through `result.logs` below. With the default
      // (`throw: true`) Bun throws an AggregateError whose message is only
      // "Bundle failed".
      throw: false,
      entrypoints: entryPaths,
      outdir,
      // Pin the build root to the project dir, NOT the inferred common
      // parent of the entrypoints (which is `.pylon/`). Bun discovers
      // `tsconfig.json` from `root`, and the entries we stage under
      // `.pylon/client-entry-*.tsx` would otherwise resolve tsconfig from
      // `.pylon/` and never see the project's `compilerOptions.paths` — so
      // `@/` path-alias imports (e.g. shadcn's `@/lib/utils`) compile fine
      // server-side but fail in the client bundle. `[name]-[hash]` naming
      // has no `[dir]`, so pinning root doesn't move outputs. Keeps client
      // and server alias resolution identical.
      root: cwd,
      target: "browser",
      format: "esm",
      minify: true,
      sourcemap: sourcemap ? "linked" : "none",
      splitting: true,
      // The browser has no `process`. React, next-themes, sonner, and most
      // npm UI deps reference `process.env.NODE_ENV` (and migrated Next code
      // may reference other `process.env.*`), so without this the very first
      // such reference throws `ReferenceError: process is not defined` during
      // hydration — React then unmounts the tree and the page renders blank.
      // Statically replace `process.env.NODE_ENV` with the build mode and
      // collapse any other `process.env.*` to an empty object (→ undefined),
      // so no `process` reference survives into the browser bundle.
      define: {
        "process.env.NODE_ENV": JSON.stringify(
          process.env.NODE_ENV === "development" ? "development" : "production",
        ),
        "process.env": "({})",
      },
      naming: {
        entry: "[name]-[hash].js",
        chunk: "chunks/[name]-[hash].js",
        // Bun's `[ext]` has no leading dot.
        asset: "assets/[name]-[hash].[ext]",
      },

      // Refuse to bundle a server-only module into a client-reachable page —
      // secrets / server config in a page's import graph would otherwise ship
      // to the browser.
      plugins: [
        absoluteAssetPlugin(outdir, fs, path, (await import("node:crypto")).createHash),
        ...[barrelImportsPlugin(fs, path, cwd)].filter((p) => p !== null),
        {
          name: "pylon-server-only",
          setup(build) {
            build.onResolve({ filter: SERVER_ONLY_RE }, (args) => {
              assertNotServerOnly(args.path, args.importer);
              return undefined;
            });
          },
        },
      ],
    });

    if (!result.success) {
      const msgs = (result.logs ?? [])
        .map((l) => `${l.level}: ${l.message}`)
        .join("\n");
      throw new Error(`Bun.build failed:\n${msgs || "(no log messages)"}`);
    }

    // Index outputs:
    //   - entries (kind === "entry-point") — matched to components
    //     by filename stem (`client-entry-<slug>`).
    //   - chunks (kind === "chunk") — looked up by basename when
    //     scanning entry files for static `import "./chunks/..."`
    //     specifiers.
    // Manifest paths are URL paths under `public_prefix` ("/"-separated). The
    // runtime's /_pylon/build/ handler rejects any request with a backslash.
    const toUrlPath = (p: string) => p.replace(/\\/g, "/");
    const outdirRel =
      opts.manifestOutdir ?? toUrlPath(path.relative(cwd, outdir));

    // Browser compatibility pass (build.target): lowers syntax, collects
    // polyfills, and renames the .js outputs. Later steps read the renamed
    // paths.
    let outputs: Array<{ path: string; kind: string }> = result.outputs.map(
      (o) => ({ path: o.path, kind: o.kind }),
    );
    let polyfills: string | undefined;
    if (compat && compat.jsTargets.length > 0) {
      const jsFiles = outputs
        .filter((o) => o.path.endsWith(".js"))
        .map((o) => toUrlPath(path.relative(outdir, o.path)));
      const res = await applyClientCompat({ fs, path, cwd, outdir, jsFiles, compat });
      if (res.unsupported.length > 0) {
        // eslint-disable-next-line no-console
        console.warn(
          `[pylon build] build.target includes browsers that cannot run the Pylon client runtime ` +
            `(it needs ES modules and dynamic import()): ${res.unsupported.join(", ")}`,
        );
      }
      outputs = outputs.map((o) => {
        const rel = toUrlPath(path.relative(outdir, o.path));
        const next = res.renamed.get(rel);
        return next ? { ...o, path: path.join(outdir, next) } : o;
      });
      polyfills = res.polyfills;
    }
    const entriesByStem = new Map<
      string,
      { absPath: string; relPath: string }
    >();
    const chunksByBasename = new Map<
      string,
      { absPath: string; relPath: string }
    >();
    for (const o of outputs) {
      const absPath: string = o.path;
      const relPath = toUrlPath(path.relative(outdir, absPath));
      const base = path.basename(absPath);
      // Strip `-<hash>.js` to recover the entry source's stem
      // (e.g. `client-entry-app__hello__page`). The hash is
      // alphanumeric (Bun uses base36-ish), the slug we wrote is
      // `[A-Za-z0-9_]+`, so splitting on the LAST `-<hash>.js` is
      // unambiguous.
      const stem = base.replace(/-[A-Za-z0-9]+\.(?:m?js)$/, "");
      if (o.kind === "entry-point") {
        entriesByStem.set(stem, { absPath, relPath });
      } else if (o.kind === "chunk") {
        chunksByBasename.set(base, { absPath, relPath });
      }
    }

    // loro-crdt's web build locates its WASM sibling at RUNTIME via
    // `new URL("loro_wasm_bg.wasm", import.meta.url)` — the file never
    // appears in the static import graph, so Bun doesn't emit it and every
    // CRDT-using page 404s on /_pylon/build/loro_wasm_bg.wasm during
    // hydration. When any built output references the wasm by name, copy
    // the binary next to the entries AND into chunks/ so the runtime URL
    // resolves from either an entry or a split chunk.
    try {
      const referencesLoroWasm = outputs.some((o) => {
        if (!o.path.endsWith(".js")) return false;
        try {
          return fs.readFileSync(o.path, "utf8").includes("loro_wasm_bg.wasm");
        } catch {
          return false;
        }
      });
      if (referencesLoroWasm) {
        const loroPkg = Bun.resolveSync(
          "loro-crdt/package.json",
          cwd,
        ) as string;
        // The wasm must come from the SAME build variant whose JS glue got
        // bundled — the wasm-bindgen import namespaces differ between
        // variants (mixing them fails instantiation with `Import #0 "wbg"`).
        // `target: "browser"` resolves the package's "browser" condition, so
        // prefer browser/; web/ is the fallback for older package layouts.
        const loroDir = path.dirname(loroPkg);
        const wasmSrc = ["browser", "web"]
          .map((v) => path.join(loroDir, v, "loro_wasm_bg.wasm"))
          .find((p) => fs.existsSync(p));
        if (wasmSrc) {
          fs.copyFileSync(wasmSrc, path.join(outdir, "loro_wasm_bg.wasm"));
          const chunksDir = path.join(outdir, "chunks");
          if (fs.existsSync(chunksDir)) {
            fs.copyFileSync(
              wasmSrc,
              path.join(chunksDir, "loro_wasm_bg.wasm"),
            );
          }
        }
      }
    } catch {
      // Best-effort: failing to copy just reproduces the 404 this guards
      // against; the build itself is fine.
    }

    const chunkRelPaths = new Set(
      Array.from(chunksByBasename.values()).map((c) => c.relPath),
    );

    const manifest: PylonBundleManifest = {
      build_id: makeBuildId(),
      outdir: outdirRel,
      public_prefix: BUILD_PREFIX,
      routes: {},
      ...(polyfills ? { polyfills } : {}),
    };
    for (const r of routes) {
      const slug = slugForComponent(r.component);
      const stem = `client-entry-${slug}`;
      const entry = entriesByStem.get(stem);
      if (!entry) continue;
      // The SSR head modulepreloads every file in the static graph, so the
      // browser fetches them in parallel instead of level by level.
      const seen = staticImportGraph(fs, path, outdir, entry.absPath, chunkRelPaths);
      manifest.routes[r.component] = {
        file: entry.relPath,
        imports: Array.from(seen),
        css: [],
        // Page routes carry their URL pattern for the client route matcher;
        // boundary modules (no pattern) are omitted so they never match.
        ...(r.pattern ? { path: r.pattern } : {}),
        ...(clientNavigation.has(r.component) ? { navigation: "client" as const } : {}),
      };
    }

    // Bail loudly if discovery succeeded but the manifest came
    // out empty — means our entryPoint → component matching broke
    // and SSR will silently hydration-skip.
    if (Object.keys(manifest.routes).length === 0) {
      throw new Error(
        "manifest is empty after build — entryPoint matching against metafile failed",
      );
    }
    if (Object.keys(manifest.routes).length !== routes.length) {
      const missing = routes
        .filter((r) => !(r.component in manifest.routes))
        .map((r) => r.component);
      throw new Error(
        `manifest missing entries for routes: ${missing.join(", ")}`,
      );
    }

    // Manifest-driven features (fonts, route metadata) read
    // pylon.manifest.json from cwd. It's generated output — commonly
    // gitignored — so when it's absent the bundle still builds but
    // silently loses those features. Say so, loudly, instead.
    if (!fs.existsSync(manifestFile)) {
      // eslint-disable-next-line no-console
      console.warn(
        "[pylon ssr] pylon.manifest.json not found — building the client " +
          "bundle WITHOUT manifest-derived features (declared fonts will " +
          "be missing). Run `pylon codegen` first, or deploy through a " +
          "path that derives the manifest.",
      );
    }

    // Tailwind v4 compile. Optional — only fires if the project has
    // `app/globals.css`. Adds the stylesheet to every route's css
    // array so SSR head injection emits `<link rel="stylesheet">`.
    let stylesRel: string | null = null;
    try {
      const styles = await buildTailwind(
        fs,
        path,
        cwd,
        outdir,
        appDirRel,
        compat?.cssTargets,
      );
      if (styles) {
        stylesRel = styles;
        for (const r of Object.values(manifest.routes)) {
          r.css = [styles];
        }
      }
    } catch (twErr: any) {
      // Tailwind failure shouldn't kill the SSR build — ship the bundle
      // without styles so devs can iterate. But NOT silently: the error
      // rides the bundle manifest so dev renders banner it on-page.
      // (The log line alone proved invisible in practice — an unstyled
      // page doesn't say "go read the bundler log".)
      // Tailwind's CLI output arrives ANSI-colored; strip the escapes —
      // this string renders in a browser banner, not a terminal.
      const cssMsg = String(twErr?.message ?? twErr).replace(
        /\u001b\[[0-9;]*m/g,
        "",
      );
      if (opts.strict) throw new Error(`CSS build failed: ${cssMsg}`);
      manifest.css_error = cssMsg;
      // eslint-disable-next-line no-console
      console.warn(`[pylon ssr] tailwind compile failed: ${cssMsg}`);
    }

    // Self-hosted fonts (next/font parity). Reads `fonts` from the app's
    // pylon.manifest.json, fetches + self-hosts each woff2 into outdir (served
    // under /_pylon/build/), and bakes the structured faces + size-adjusted
    // fallback metrics into the bundle manifest for SSR head injection. On
    // Pylon Cloud the builder runs this same path, so the woff2 + faces ship in
    // the prebuilt artifact. A fetch/parse failure degrades to a variable-only
    // entry — it never kills the build.
    try {
      const declaredFonts = readManifestFonts(fs, path, cwd, manifestFile);
      if (declaredFonts.length > 0) {
        const builtFonts = await buildFonts(fs, path, cwd, outdir, declaredFonts);
        if (builtFonts) manifest.fonts = builtFonts;
      }
    } catch (fErr: any) {
      if (opts.strict) throw new Error(`font build failed: ${fErr?.message ?? fErr}`);
      // eslint-disable-next-line no-console
      console.warn(`[pylon ssr] font build failed: ${fErr?.message ?? fErr}`);
    }

    // Offline service worker (`buildManifest({ offline })`). After the CSS
    // and fonts, because the precache list is every file the offline routes'
    // pages load. A failure never kills the build: the app still works
    // online, and the runtime answers 404 for `/pylon-sw.js`.
    try {
      const offline = readManifestOffline(fs, path, cwd, manifestFile);
      if (offline) {
        manifest.offline = await buildOfflineWorker(
          fs,
          path,
          outdir,
          manifest,
          offline,
          cwd,
          appDirRel,
        );
      }
    } catch (oErr: any) {
      if (opts.strict) throw new Error(`offline worker build failed: ${oErr?.message ?? oErr}`);
      // eslint-disable-next-line no-console
      console.warn(`[pylon offline] service worker build failed: ${oErr?.message ?? oErr}`);
    }

    // App-overridable rate-limit page. The rate limiter short-circuits in the
    // Rust layer BEFORE SSR, so it can't render a route per (shed) request —
    // instead pre-render `app/rate-limit.tsx` ONCE here to a self-contained
    // static HTML (compiled CSS inlined, so it needs no asset fetch) that the
    // runtime serves on 429 for browser navigations. FULLY GATED: any failure
    // just skips the override and the framework's built-in default 429 page is
    // used — a broken/absent rate-limit.tsx never affects the build.
    try {
      const rlPath = path.join(cwd, appDirRel, "rate-limit.tsx");
      if (fs.existsSync(rlPath)) {
        const ReactMod: any = await import("react");
        const React = ReactMod.default ?? ReactMod;
        const { renderToStaticMarkup }: any = await import("react-dom/server");
        const mod: any = await import(rlPath);
        const Comp = mod.default;
        if (typeof Comp === "function") {
          const inner = renderToStaticMarkup(React.createElement(Comp));
          const css = stylesRel
            ? fs.readFileSync(path.join(outdir, stylesRel), "utf8")
            : "";
          const html =
            `<!DOCTYPE html><html lang="en"><head><meta charset="utf-8">` +
            `<meta name="viewport" content="width=device-width, initial-scale=1">` +
            `<title>Too many requests</title>` +
            (css ? `<style>${css}</style>` : "") +
            `</head><body>${inner}</body></html>`;
          fs.writeFileSync(path.join(outdir, "rate-limit.html"), html, "utf8");
          // eslint-disable-next-line no-console
          console.log(
            "[pylon ssr] pre-rendered app/rate-limit.tsx → rate-limit.html",
          );
        }
      }
    } catch (rlErr: any) {
      // eslint-disable-next-line no-console
      console.warn(
        `[pylon ssr] rate-limit.tsx pre-render skipped: ${rlErr?.message ?? rlErr}`,
      );
    }

  const manifestPath = path.join(outdir, "manifest.json");
  fs.writeFileSync(manifestPath, JSON.stringify(manifest, null, 2), "utf8");

  // Last, so the copies cover every file above (CSS, fonts' CSS, the
  // service worker, the manifest).
  const precompress = opts.precompress ?? process.env.NODE_ENV !== "development";
  if (precompress) {
    const zlib: any = await import("node:zlib");
    const { files, bytes, brotliBytes } = precompressBuild(fs, path, zlib.default ?? zlib, outdir);
    if (files > 0) {
      // eslint-disable-next-line no-console
      console.log(
        `[pylon ssr] precompressed ${files} files: ${Math.round(bytes / 1024)} KB, ` +
          `${Math.round(brotliBytes / 1024)} KB with brotli`,
      );
    }
  }

  // Bump our in-process manifest cache so SSR re-reads on next request.
  _manifestCache = null;

  return { manifestPath, outdir };
}

/**
 * Cached parsed manifest for the SSR head-injection path. Keyed on
 * mtime so an external `pylon build` that overwrites manifest.json
 * gets picked up by the next SSR request without a process restart.
 */
let _manifestCache: { mtimeMs: number; data: PylonBundleManifest } | null = null;

/**
 * Return the bundle manifest. If a fresh manifest exists on disk,
 * use it (caching parse output across requests). Otherwise build
 * the bundle in-process (deduped by `buildClientBundle`) and read.
 *
 * Called from `ssr-runtime.ts` per-request, so the disk-stat fast
 * path matters. Bun's `fs.statSync` is a ~5µs syscall; cheap enough
 * that we don't gate it on a flag.
 */
export async function getManifest(): Promise<PylonBundleManifest> {
  const fsMod: any = await import("node:fs");
  const pathMod: any = await import("node:path");
  const fs = fsMod.default ?? fsMod;
  const path = pathMod.default ?? pathMod;
  const cwd = process.cwd();
  const manifestPath = path.join(cwd, clientBuildDir(), "manifest.json");

  if (fs.existsSync(manifestPath)) {
    const stat = fs.statSync(manifestPath);
    if (_manifestCache && _manifestCache.mtimeMs === stat.mtimeMs) {
      return _manifestCache.data;
    }
    const raw = fs.readFileSync(manifestPath, "utf8");
    const data = JSON.parse(raw) as PylonBundleManifest;
    _manifestCache = { mtimeMs: stat.mtimeMs, data };
    return data;
  }

  // Manifest missing → build in-process, then read.
  const { manifestPath: built } = await buildClientBundle();
  const raw = fs.readFileSync(built, "utf8");
  const data = JSON.parse(raw) as PylonBundleManifest;
  const stat = fs.statSync(built);
  _manifestCache = { mtimeMs: stat.mtimeMs, data };
  return data;
}

/**
 * Protocol entry. Builds + responds. Rust calls this via the
 * `bundle_client` RPC; on success the response carries both
 * the manifest path (so Rust can load it if it wants, today it
 * doesn't) and the outdir (so `/_pylon/build/<rel>` serves the
 * right tree).
 */
export async function handleBundleClient(
  msg: BundleClientMessage,
  send: Send,
): Promise<void> {
  try {
    const appDirRel =
      msg.app_dir && msg.app_dir.length > 0 ? msg.app_dir : "app";
    const { manifestPath, outdir } = await buildClientBundle(appDirRel);
    send({
      type: "bundle_client_result",
      call_id: msg.call_id,
      path: manifestPath,
      outdir,
    });
  } catch (err: any) {
    send({
      type: "bundle_client_result",
      call_id: msg.call_id,
      path: "",
      outdir: "",
      error: err?.message || String(err),
    });
  }
}

/**
 * Stable-ish build id. We don't have Date.now() in workflow scripts
 * but Bun's runtime is fine — performance.now() + a counter would
 * also do. Falling back to a randomish hex string keyed on the
 * process pid + a monotonic counter is good enough for telling
 * "did the bundle change" without claiming to be cryptographic.
 */
let _buildCounter = 0;
function makeBuildId(): string {
  _buildCounter += 1;
  return `${process.pid.toString(36)}-${Date.now().toString(36)}-${_buildCounter}`;
}

/** Where the Rust host serves the client build (`/_pylon/build/<path>`): the
 *  manifest's `public_prefix`, and the prefix of imported assets' URLs. */
const BUILD_PREFIX = "/_pylon/build/";

/** Files a page can import as a URL (Bun's `file` loader). */
const ASSET_RE = /\.(wasm|png|jpe?g|gif|webp|avif|ico|svg|woff2?|ttf|otf|mp3|mp4|webm|wav|ogg)$/i;

/**
 * Assets JavaScript imports (a `.wasm`, an image) as absolute URLs under the
 * build prefix. Bun's `file` loader exports a RELATIVE path ("assets/x.wasm"),
 * and code that fetches it resolves it against the page: loro-crdt's browser
 * build fetched /dashboard/orgs/acme/assets/loro_wasm_bg-….wasm and 404'd.
 * Bun's `publicPath` would make it absolute, but it also rewrites imports
 * between split chunks and drops their `chunks/` directory (Bun 1.3.14), so
 * this plugin writes the file itself, named by its content hash, and exports
 * the absolute URL. A stylesheet's `url(...)` is left to Bun: CSS cannot
 * import a JavaScript module.
 */
/**
 * The outdir-relative chunks a built entry reaches through STATIC imports,
 * nearest first. Specifiers are relative to the importing file: an entry
 * imports `./chunks/<file>.js`, a chunk imports its siblings as
 * `./<file>.js`. Following only the first form dropped every chunk-to-chunk
 * import, so those chunks were missing from the route's modulepreload set
 * and loaded in a second wave (3 of 28 files on the Veritas home page).
 *
 * DYNAMIC `import("Y")` is deliberately not followed. This list becomes the
 * route's modulepreload set, and a chunk the author deferred behind
 * `import()` must not be downloaded eagerly: that would ship every byte the
 * split was meant to defer. The trailing `(` tells the forms apart; Bun's
 * minified output quotes specifiers plainly, so one pattern covers
 * `import X from "Y"`, `import{a}from"Y"` and bare `import "Y"`.
 */
export function staticImportGraph(
  fs: any,
  path: any,
  outdir: string,
  entryAbsPath: string,
  chunkRelPaths: Set<string>,
): Set<string> {
  const toUrlPath = (p: string) => p.replace(/\\/g, "/");
  const scan = (jsAbsPath: string): string[] => {
    let src: string;
    try {
      src = fs.readFileSync(jsAbsPath, "utf8");
    } catch {
      return [];
    }
    const found = new Set<string>();
    const dir = path.dirname(jsAbsPath);
    for (const m of src.matchAll(/(?:from\s*|import\s*)["']([^"']+)["']/g)) {
      const spec = m[1]!;
      if (!spec.startsWith("./") && !spec.startsWith("../") && !spec.startsWith("chunks/")) {
        continue;
      }
      const rel = toUrlPath(
        path.relative(outdir, path.resolve(spec.startsWith("chunks/") ? outdir : dir, spec)),
      );
      if (chunkRelPaths.has(rel)) found.add(rel);
    }
    return Array.from(found);
  };
  const seen = new Set<string>();
  const queue = scan(entryAbsPath);
  for (const q of queue) seen.add(q);
  while (queue.length > 0) {
    const rel = queue.shift()!;
    for (const nested of scan(path.join(outdir, rel))) {
      if (!seen.has(nested)) {
        seen.add(nested);
        queue.push(nested);
      }
    }
  }
  return seen;
}

/**
 * Rewrite named imports from namespace barrels (`radix-ui`) in app source
 * into imports of the re-exported packages, so a route bundles only the
 * ones it uses. See ssr-barrel-imports.ts.
 *
 * The app's files are scanned before the build and the plugin loads only
 * the files whose source changes. An onLoad that matches a file changes how
 * Bun resolves that file's own imports (a workspace package's CommonJS
 * dependency stopped resolving when every file went through one), so the
 * filter names exactly those files.
 */
function barrelImportsPlugin(
  fs: typeof import("node:fs"),
  path: typeof import("node:path"),
  cwd: string,
): BunPlugin | null {
  const resolve = (spec: string, from: string): string | null => {
    try {
      return Bun.resolveSync(spec, from);
    } catch {
      return null;
    }
  };
  // Barrel entry file → its namespaces (null: not a barrel).
  const parsed = new Map<string, Map<string, string> | null>();
  const rewritten = new Map<string, string>();
  const SOURCE = /\.(tsx|ts|jsx|js|mjs)$/;
  const NAMED_BARE_IMPORT = /import\s*\{[^}]*\}\s*from\s*["'][^"'./]/;
  const walk = (dir: string) => {
    let entries: import("node:fs").Dirent[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      if (entry.name === "node_modules" || entry.name.startsWith(".")) continue;
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        walk(full);
        continue;
      }
      if (!entry.isFile() || !SOURCE.test(entry.name)) continue;
      const source = fs.readFileSync(full, "utf8");
      if (!NAMED_BARE_IMPORT.test(source)) continue;
      const fileDir = path.dirname(full);
      const entriesBySpec = new Map<string, string>();
      const barrelOf = (spec: string) => {
        const entryFile = resolve(spec, fileDir);
        if (!entryFile || !entryFile.split(path.sep).includes("node_modules")) return null;
        entriesBySpec.set(spec, entryFile);
        if (!parsed.has(entryFile)) {
          let map: Map<string, string> | null = null;
          try {
            map = parseNamespaceBarrel(fs.readFileSync(entryFile, "utf8"));
          } catch {
            map = null;
          }
          parsed.set(entryFile, map);
        }
        return parsed.get(entryFile) ?? null;
      };
      // The re-exported package as the barrel resolves it; the bare name
      // when this file resolves it to the same file.
      const target = (barrel: string, spec: string) => {
        const fromBarrel = resolve(spec, path.dirname(entriesBySpec.get(barrel)!));
        if (!fromBarrel) return spec;
        return resolve(spec, fileDir) === fromBarrel ? spec : fromBarrel;
      };
      const out = rewriteBarrelImports(source, barrelOf, target);
      if (out !== source) {
        // Bun may name the file by either path when the app dir sits
        // behind a symlink (/var and /private/var on macOS).
        rewritten.set(full, out);
        rewritten.set(fs.realpathSync(full), out);
      }
    }
  };
  walk(cwd);
  if (rewritten.size === 0) return null;
  const escape = (p: string) => p.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const filter = new RegExp(`^(?:${[...rewritten.keys()].map(escape).join("|")})$`);
  const loaders: Record<string, "tsx" | "ts" | "jsx" | "js"> = {
    ".tsx": "tsx",
    ".ts": "ts",
    ".jsx": "jsx",
    ".js": "js",
    ".mjs": "js",
  };
  return {
    name: "pylon-barrel-imports",
    setup(build) {
      build.onLoad({ filter }, (args) => {
        const contents = rewritten.get(args.path) ?? fs.readFileSync(args.path, "utf8");
        return { contents, loader: loaders[path.extname(args.path)] ?? "tsx" };
      });
    },
  };
}

function absoluteAssetPlugin(
  outdir: string,
  fs: typeof import("node:fs"),
  path: typeof import("node:path"),
  createHash: typeof import("node:crypto").createHash,
): BunPlugin {
  const NAMESPACE = "pylon-asset";
  return {
    name: "pylon-absolute-assets",
    setup(build) {
      build.onResolve({ filter: ASSET_RE }, (args) => {
        if (!args.importer || /\.css$/i.test(args.importer)) return undefined;
        const from = path.dirname(args.importer);
        const resolved = args.path.startsWith(".") || path.isAbsolute(args.path)
          ? path.resolve(from, args.path)
          : (Bun.resolveSync(args.path, from));
        return { path: resolved, namespace: NAMESPACE };
      });
      build.onLoad({ filter: /.*/, namespace: NAMESPACE }, (args) => {
        const bytes = fs.readFileSync(args.path);
        const hash = createHash("sha256").update(bytes).digest("hex").slice(0, 12);
        const ext = path.extname(args.path);
        const rel = `assets/${path.basename(args.path, ext)}-${hash}${ext}`;
        fs.mkdirSync(path.join(outdir, "assets"), { recursive: true });
        fs.writeFileSync(path.join(outdir, rel), bytes);
        return { contents: `export default ${JSON.stringify(BUILD_PREFIX + rel)};`, loader: "js" };
      });
    },
  };
}

/**
 * Base URL/path prepended to every SSR-emitted asset reference (the entry
 * `<script type="module">`, `<link rel="stylesheet">`, and `modulepreload`s)
 * and to client-side chunk loads — baked into the bundle manifest as
 * `public_prefix`.
 *
 * Defaults to `/_pylon/build/`, which the Rust host serves from the build's
 * local `outdir`. That keeps dev and any deploy that doesn't opt in unchanged.
 *
 * Set `PYLON_PUBLIC_PREFIX` to an ABSOLUTE base (a CDN / object-storage URL for
 * this build's content-hashed assets, e.g. `https://assets.pyln.dev/<build>/`)
 * to serve assets off the app machines entirely. This is what makes hashed
 * assets survive an artifact prune and resolve IDENTICALLY across every Fly
 * machine: the entry filename SSR emits becomes an absolute URL that always
 * exists, instead of a machine-local path a prune/rollover can 404 (the bug
 * where a stale machine emitted `client-entry-…-<oldhash>.js` after that file
 * was pruned, breaking hydration). A trailing slash is enforced so
 * `${prefix}${file}` always joins correctly.
 */
function resolvePublicPrefix(): string {
  const raw = (process.env.PYLON_PUBLIC_PREFIX ?? "").trim();
  if (!raw) return "/_pylon/build/";
  return raw.endsWith("/") ? raw : `${raw}/`;
}
