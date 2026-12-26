// Instant client navigation: which routes the client runtime renders with no
// page fetch.
//
// A client navigation normally fetches the destination's SSR payload for its
// props and serverData, then renders. A route that reads neither does not
// need that round trip: its data comes from the local replica (db.useQuery),
// and the props it may read are the identity-free ones the last page had.
// Such a route opts in one of two ways:
//
//   - its page declares `export const navigation = "client"`, or
//   - its URL is one of `buildManifest({ offline: { routes } })`, which
//     already follow the same render rule (see ssr-offline.ts).
//
// The client runtime imports this module as `./client-nav` (the bundler
// stages this file next to it, like ./route-match), and the bundler uses
// `declaresClientNavigation` to mark pages in the bundle manifest. No imports:
// the staged copy must stand alone.

/** A route match, as `matchRoute` in ssr-route-match.ts returns it. */
export interface ClientRouteMatch {
  component: string;
  params: Record<string, string | string[]>;
}

/** The bundle manifest fields this module reads. */
export interface ClientNavManifest {
  routes: Record<string, { path?: string; navigation?: string }>;
  offline?: { routes?: string[] };
}

type MatchRoute = (manifest: any, pathname: string) => ClientRouteMatch | null;

/**
 * Whether page source declares `export const navigation = "client"` (single,
 * double or backtick quotes, with an optional type annotation or `as const`).
 * A static scan: the bundler reads the page file without running it.
 */
export function declaresClientNavigation(source: string): boolean {
  return /export\s+const\s+navigation\s*(?::[^=]+)?=\s*(["'`])client\1/.test(
    stripComments(source),
  );
}

/**
 * `source` with `//` and `/* *\/` comments replaced by spaces, so a static
 * scan sees code only (a commented-out export is not an export). Strings
 * and template literals are skipped over intact, so a `//` inside one is
 * not taken for a comment.
 */
export function stripComments(source: string): string {
  let out = "";
  let i = 0;
  while (i < source.length) {
    const c = source[i]!;
    const next = source[i + 1];
    if (c === "/" && next === "/") {
      const end = source.indexOf("\n", i);
      const stop = end === -1 ? source.length : end;
      out += " ".repeat(stop - i);
      i = stop;
    } else if (c === "/" && next === "*") {
      const end = source.indexOf("*/", i + 2);
      const stop = end === -1 ? source.length : end + 2;
      out += source.slice(i, stop).replace(/[^\n]/g, " ");
      i = stop;
    } else if (c === '"' || c === "'" || c === "`") {
      let j = i + 1;
      while (j < source.length && source[j] !== c) {
        if (source[j] === "\\") j++;
        else if (c !== "`" && source[j] === "\n") break;
        j++;
      }
      out += source.slice(i, j + 1);
      i = j + 1;
    } else {
      out += c;
      i++;
    }
  }
  return out;
}

/** Whether `pathname` is one of the app's offline routes. */
export function isOfflinePath(
  manifest: ClientNavManifest | null,
  pathname: string,
  matchRoute: MatchRoute,
): boolean {
  const patterns = manifest?.offline?.routes;
  if (!patterns || patterns.length === 0) return false;
  const routes: Record<string, { path: string }> = {};
  for (const pattern of patterns) routes[pattern] = { path: pattern };
  return matchRoute({ routes }, pathname) !== null;
}

/**
 * The page to render from the client for `pathname`, or null when the
 * navigation must fetch the page (no match, or the page did not opt in).
 */
export function clientRouteFor(
  manifest: ClientNavManifest | null,
  pathname: string,
  matchRoute: MatchRoute,
): ClientRouteMatch | null {
  if (!manifest) return null;
  const matched = matchRoute(manifest, pathname);
  if (!matched) return null;
  if (manifest.routes[matched.component]?.navigation === "client") return matched;
  if (isOfflinePath(manifest, pathname, matchRoute)) return matched;
  return null;
}

/** The props a page keeps across a navigation rendered in the browser. */
export interface CarriedPageProps {
  pathname: string;
  url: string;
  host: string;
  params: Record<string, string | string[]>;
  searchParams: Record<string, string>;
  auth: unknown;
  session: unknown;
  headers: Record<string, string>;
  cookies: Record<string, string>;
}

/**
 * The props for a page that the browser renders before, or instead of,
 * its SSR payload: the destination's path, params and query, and the
 * identity-free props of the page before it (`host`, `auth`, `session`).
 * A page may read `session.exists` as a required prop, so a navigation
 * must not render it with `session` missing.
 */
export function carriedPageProps(
  prev: { host?: string; auth?: unknown; session?: unknown } | null | undefined,
  url: { pathname: string; searchParams: { forEach(cb: (value: string, key: string) => void): void } },
  params: Record<string, string | string[]>,
): CarriedPageProps {
  const searchParams: Record<string, string> = {};
  url.searchParams.forEach((value, key) => {
    searchParams[key] = value;
  });
  return {
    pathname: url.pathname,
    url: url.pathname,
    host: (prev && prev.host) || "",
    params,
    searchParams,
    auth: prev ? prev.auth : undefined,
    session: prev ? prev.session : undefined,
    headers: {},
    cookies: {},
  };
}

/** The document fields `pageDataElement` reads. */
interface PageDocument {
  getElementsByTagName(name: string): ArrayLike<PageElement>;
}
interface PageElement {
  namespaceURI: string | null;
  textContent: string | null;
  getAttribute(name: string): string | null;
}

/**
 * The script element that holds a document's page data.
 *
 * Page content can contain HTML that users wrote, and that HTML can repeat
 * any id. The server appends the page data after React's whole stream (also
 * after the late content of <Suspense> boundaries, which arrives in that
 * stream), so nothing a page renders comes after it. The page data is thus
 * the last JSON script with the id, whatever the page content holds.
 *
 * The lookup goes through the prototype: an `<img name="getElementById">` in
 * the page replaces the method of that name on `document`.
 */
export function pageDataElement<D extends PageDocument>(doc: D): PageElement | null {
  const proto = (globalThis as { Document?: { prototype: PageDocument } }).Document?.prototype;
  const lookup = proto ? proto.getElementsByTagName : doc.getElementsByTagName;
  const scripts = lookup.call(doc, "script");
  for (let i = scripts.length - 1; i >= 0; i--) {
    const el = scripts[i]!;
    if (
      el.namespaceURI === "http://www.w3.org/1999/xhtml" &&
      el.getAttribute("id") === "__PYLON_DATA__" &&
      el.getAttribute("type") === "application/json"
    ) {
      return el;
    }
  }
  return null;
}

/** The header a server puts on the navigation response of a page. */
export const NAV_RESPONSE_HEADER = "X-Pylon-Nav";

/** Whether the server marked `res` as the navigation response of a page. */
export function isMarkedPage(res: { headers: { get(name: string): string | null } }): boolean {
  return res.headers.get(NAV_RESPONSE_HEADER) === "1";
}

/**
 * Whether a navigation may take page data and head tags from `res`. The
 * response must come from this origin, after redirects too, and carry the
 * server's page mark.
 *
 * `serverMarks` is false while the page has not seen a server that sends the
 * mark. An app can run on an older server than its client was built with;
 * its pages are then recognized as documents the browser itself would open
 * as HTML on this origin. An uploaded file never is one: the server sends it
 * as a download, or in a sandbox.
 */
export function isPageResponse(
  res: { ok: boolean; url: string; headers: { get(name: string): string | null } },
  origin: string,
  serverMarks: boolean,
): boolean {
  if (!res.ok) return false;
  try {
    if (new URL(res.url).origin !== origin) return false;
  } catch {
    return false;
  }
  if (isMarkedPage(res)) return true;
  if (serverMarks) return false;
  const type = (res.headers.get("Content-Type") ?? "").split(";")[0]!.trim().toLowerCase();
  if (type !== "text/html" || res.headers.get("Content-Disposition") !== null) return false;
  return !/\bsandbox\b/i.test(res.headers.get("Content-Security-Policy") ?? "");
}

/**
 * The address of a page on this origin, with the origin in it. A path alone
 * is not enough: `new URL("/.//host/x")` has this origin and the path
 * `//host/x`, which fetch and history read as another host.
 */
export function pageAddress(url: { origin: string; pathname: string; search: string }): string {
  return url.origin + url.pathname + url.search;
}
