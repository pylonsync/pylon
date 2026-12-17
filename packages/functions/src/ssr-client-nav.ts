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
