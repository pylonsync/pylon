// A signed-in request renders signed in. The runtime gives `useSession` the
// session it read from the request (`withServerSession`), so an auth gate
// renders the app on the server, not a loading state or the sign-in form, and
// the hydration tail carries the same session for the browser.
//
// The session is the request's identity, so reading it counts as reading
// `props.auth`: such a render is never stored in a shared cache. A guest gets
// no session, but its read counts too, because the host caches a guest in the
// signed-in bucket. An offline shell is stored on the device for whoever
// opens it, so it gets no session and stays a shell.
//
// Each render runs in a child process (ssr-render-child.fixture.ts).

import { expect, test } from "bun:test";
import { join } from "node:path";
import { makeApp, renderInChild } from "./ssr-render-child.fixture";

const USE_SESSION = join(import.meta.dir, "..", "..", "react", "src", "useSession.ts");

/** An auth gate as templates write one, over an engine that has not
 *  answered yet: what the server render shows. `pageSession` is false for an
 *  engine with its own baseUrl or token, which does not get the page's
 *  session. */
const gatePage = (exports: string, pageSession = true) => `${exports}
import { useSession } from ${JSON.stringify(USE_SESSION)};
const engine: any = {
  store: { subscribe: () => () => {} },
  resolvedSession: () => ({ userId: null, tenantId: null, isAdmin: false, roles: [] }),
  sessionResolved: () => false,
  refreshSessionIfStale: async () => {},
  usesPageSession: () => ${pageSession},
};
function Gate() {
  const s = useSession(engine);
  if (!s.resolved) return <p>GATE:loading</p>;
  return <p>{s.userId ? "GATE:app:" + s.userId + ":" + s.tenantId + ":" + s.session.roles.join(",") : "GATE:sign-in"}</p>;
}
export default function Page() {
  return <Gate />;
}
`;

const PLAIN_BUCKET_PAGE = `export const cache = "auth-bucketed";
export const revalidate = 300;
export default function Page() {
  return <p>PLAIN</p>;
}
`;

const render = (dir: string, userId: string | null, isGuest = false) =>
  renderInChild(dir, { user_id: userId, is_guest: isGuest, tenant_id: "org1", roles: ["owner"] });

test("a signed-in render shows the app and hands the browser the same session", async () => {
  const dir = makeApp(gatePage(""));
  const alice = await render(dir, "alice");
  expect(alice.html).toContain("GATE:app:alice:org1:owner");
  expect(alice.data.serverSession).toEqual({
    userId: "alice",
    tenantId: "org1",
    isAdmin: false,
    roles: ["owner"],
  });
});

test("an engine that does not use the page's session renders the loading state", async () => {
  const dir = makeApp(gatePage("", false));
  const alice = await render(dir, "alice");
  expect(alice.html).toContain("GATE:loading");
  expect(alice.html).not.toContain("GATE:app");
});

test("a bucketed gate over such an engine does not read the session and stays bucketable", async () => {
  const dir = makeApp(gatePage('export const cache = "auth-bucketed";\nexport const revalidate = 300;', false));
  const alice = await render(dir, "alice");
  expect(alice.html).toContain("GATE:loading");
  expect(alice.headers["x-pylon-bucket"]).toBe("300");
  expect(JSON.stringify(alice.data)).not.toContain("alice");
});

test("an anonymous render keeps the loading state and stays cacheable", async () => {
  const dir = makeApp(gatePage("export const revalidate = 300;"));
  const anon = await render(dir, null);
  expect(anon.html).toContain("GATE:loading");
  // Null, not left out: a navigation to this page clears the browser's copy.
  expect(anon.data.serverSession).toBeNull();
  expect(anon.headers["x-pylon-cacheable"]).toBe("300");
});

test("a guest render keeps the loading state", async () => {
  const dir = makeApp(gatePage(""));
  const guest = await render(dir, "guest_1", true);
  expect(guest.html).toContain("GATE:loading");
  expect(guest.data.serverSession).toBeNull();
});

test("a guest render of a bucketed gate is not stored in the signed-in bucket", async () => {
  const dir = makeApp(gatePage('export const cache = "auth-bucketed";\nexport const revalidate = 300;'));
  const guest = await render(dir, "guest_1", true);
  expect(guest.html).toContain("GATE:loading");
  expect(guest.headers["x-pylon-bucket"]).toBeUndefined();
});

test("a signed-in offline shell request renders without the session and stays a shell", async () => {
  const dir = makeApp(gatePage(""));
  const shell = await renderInChild(
    dir,
    { user_id: "alice", tenant_id: "org1", roles: ["owner"] },
    { headers: { "x-pylon-offline-shell": "1" } },
  );
  expect(shell.html).toContain("GATE:loading");
  expect(shell.html).not.toContain("alice");
  expect(shell.headers["x-pylon-offline-shell"]).toBe("1");
});

test("a bucketed page that reads the session is not stored in the shared bucket", async () => {
  const dir = makeApp(gatePage('export const cache = "auth-bucketed";\nexport const revalidate = 300;'));
  const alice = await render(dir, "alice");
  expect(alice.html).toContain("GATE:app:alice");
  expect(alice.headers["x-pylon-bucket"]).toBeUndefined();
});

test("a bucketed page that does not read the session stays bucketable, with no identity in the tail", async () => {
  const dir = makeApp(PLAIN_BUCKET_PAGE);
  const alice = await render(dir, "alice");
  expect(alice.headers["x-pylon-bucket"]).toBe("300");
  expect(alice.data.serverSession).toBeUndefined();
  expect(JSON.stringify(alice.data)).not.toContain("alice");
});
