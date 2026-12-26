// Which routes navigate with no page fetch: a page that exports
// `navigation = "client"`, or an offline route.

import { describe, expect, test } from "bun:test";
import { exportsStaticMetadata } from "./ssr-client-bundler";
import {
  carriedPageProps,
  clientRouteFor,
  declaresClientNavigation,
  isOfflinePath,
  isPageResponse,
  pageAddress,
} from "./ssr-client-nav";
import { matchRoute } from "./ssr-route-match";

const MANIFEST = {
  routes: {
    "app/leads/page": { path: "/leads", navigation: "client" },
    "app/leads/[id]/page": { path: "/leads/[id]" },
    "app/map/page": { path: "/map" },
    "app/reports/page": { path: "/reports" },
  },
  offline: { routes: ["/map", "/leads/[id]"] },
};

describe("declaresClientNavigation", () => {
  test("finds the export in its usual spellings", () => {
    for (const src of [
      `export const navigation = "client";`,
      `export const navigation = 'client'`,
      "export const navigation = `client`;",
      `export const navigation: "client" | "server" = "client";`,
      `export   const navigation="client" as const;`,
    ]) {
      expect(declaresClientNavigation(src)).toBe(true);
    }
  });

  test("ignores other values and other names", () => {
    for (const src of [
      `export const navigation = "server";`,
      `const navigation = "client";`,
      `export const navigationMode = "client";`,
      `// navigation = "client"`,
      `// export const navigation = "client";`,
      `/* export const navigation = "client"; */`,
      "",
    ]) {
      expect(declaresClientNavigation(src)).toBe(false);
    }
  });
});

test("comments are stripped; strings that contain // are not", () => {
  expect(declaresClientNavigation(`const u = "http://x"; export const navigation = "client";`)).toBe(true);
});

describe("clientRouteFor", () => {
  test("a page that opted in", () => {
    expect(clientRouteFor(MANIFEST, "/leads", matchRoute)?.component).toBe("app/leads/page");
  });

  test("an offline route, static or dynamic", () => {
    expect(clientRouteFor(MANIFEST, "/map", matchRoute)?.component).toBe("app/map/page");
    const lead = clientRouteFor(MANIFEST, "/leads/42", matchRoute);
    expect(lead?.component).toBe("app/leads/[id]/page");
    expect(lead?.params).toEqual({ id: "42" });
  });

  test("anything else fetches its page", () => {
    expect(clientRouteFor(MANIFEST, "/reports", matchRoute)).toBeNull();
    expect(clientRouteFor(MANIFEST, "/nowhere", matchRoute)).toBeNull();
    expect(clientRouteFor(null, "/leads", matchRoute)).toBeNull();
    const { offline: _o, ...noOffline } = MANIFEST;
    expect(clientRouteFor(noOffline, "/map", matchRoute)).toBeNull();
  });

  test("isOfflinePath matches route patterns", () => {
    expect(isOfflinePath(MANIFEST, "/leads/7", matchRoute)).toBe(true);
    expect(isOfflinePath(MANIFEST, "/leads", matchRoute)).toBe(false);
  });
});

describe("exportsStaticMetadata", () => {
  test("finds a static metadata export", () => {
    expect(exportsStaticMetadata(`export const metadata = { title: "Leads" };`)).toBe(true);
    expect(exportsStaticMetadata(`const metadata = {}; export { metadata };`)).toBe(true);
    expect(exportsStaticMetadata(`export async function generateMetadata() {}`)).toBe(false);
    expect(exportsStaticMetadata(`const metadata = {};`)).toBe(false);
    expect(exportsStaticMetadata(`// export const metadata = { title: "x" };`)).toBe(false);
  });
});

describe("carriedPageProps", () => {
  test("keeps the session, auth and host of the page before", () => {
    const prev = {
      host: "app.example.com",
      auth: { user_id: null },
      session: { exists: true },
      serverData: {},
    };
    const props = carriedPageProps(prev, new URL("https://x.dev/leads/7?tab=notes"), { id: "7" });
    expect(props).toEqual({
      pathname: "/leads/7",
      url: "/leads/7",
      host: "app.example.com",
      params: { id: "7" },
      searchParams: { tab: "notes" },
      auth: { user_id: null },
      session: { exists: true },
      headers: {},
      cookies: {},
    });
  });

  test("works with no page before", () => {
    const props = carriedPageProps(null, new URL("https://x.dev/"), {});
    expect(props.host).toBe("");
    expect(props.session).toBeUndefined();
  });
});

describe("isPageResponse", () => {
  const ORIGIN = "https://app.example";
  const res = (headers: Record<string, string>, over: { ok?: boolean; url?: string } = {}) => ({
    ok: true,
    url: ORIGIN + "/x",
    headers: new Headers(headers),
    ...over,
  });
  const html = { "Content-Type": "text/html; charset=utf-8" };
  const marked = { ...html, "X-Pylon-Nav": "1" };

  test("takes a marked page of this origin only", () => {
    expect(isPageResponse(res(marked), ORIGIN, true)).toBe(true);
    expect(isPageResponse(res(marked, { url: "https://other.example/x" }), ORIGIN, true)).toBe(false);
    expect(isPageResponse(res(marked, { url: "" }), ORIGIN, true)).toBe(false);
    expect(isPageResponse(res(marked, { ok: false }), ORIGIN, true)).toBe(false);
    expect(isPageResponse(res(html), ORIGIN, true)).toBe(false);
  });

  test("on a server that sends no mark, takes what the browser would open as a page", () => {
    expect(isPageResponse(res(html), ORIGIN, false)).toBe(true);
    for (const file of <Record<string, string>[]>[
      { "Content-Type": "application/octet-stream" },
      {},
      { ...html, "Content-Disposition": "attachment" },
      { ...html, "Content-Security-Policy": "default-src 'none'; sandbox" },
    ]) {
      expect(isPageResponse(res(file), ORIGIN, false)).toBe(false);
    }
    expect(isPageResponse(res(html, { url: "https://other.example/x" }), ORIGIN, false)).toBe(false);
  });
});

test("a page address keeps its origin when the path starts with two slashes", () => {
  const url = new URL("/.//other.example/x?a=1", "https://app.example/");
  expect(pageAddress(url)).toBe("https://app.example//other.example/x?a=1");
  expect(new URL(pageAddress(url), "https://app.example/").origin).toBe("https://app.example");
});
