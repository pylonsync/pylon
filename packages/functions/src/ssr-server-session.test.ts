// A signed-in request renders signed in. The runtime gives `useSession` the
// session it read from the request (`withServerSession`), so an auth gate
// renders the app on the server, not a loading state or the sign-in form, and
// the hydration tail carries the same session for the browser.
//
// The session is the request's identity, so reading it counts as reading
// `props.auth`: such a render is never stored in a shared cache. A render
// that does not read it, an anonymous render, and a guest render are as
// before.
//
// Each render runs in a child process (ssr-render-child.fixture.ts).

import { expect, test } from "bun:test";
import { join } from "node:path";
import { makeApp, renderInChild } from "./ssr-render-child.fixture";

const USE_SESSION = join(import.meta.dir, "..", "..", "react", "src", "useSession.ts");

/** An auth gate as templates write one, over an engine that has not
 *  answered yet: what the server render shows. */
const gatePage = (exports: string) => `${exports}
import { useSession } from ${JSON.stringify(USE_SESSION)};
const engine: any = {
  store: { subscribe: () => () => {} },
  resolvedSession: () => ({ userId: null, tenantId: null, isAdmin: false, roles: [] }),
  sessionResolved: () => false,
  refreshSessionIfStale: async () => {},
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

test("an anonymous render keeps the loading state and stays cacheable", async () => {
  const dir = makeApp(gatePage("export const revalidate = 300;"));
  const anon = await render(dir, null);
  expect(anon.html).toContain("GATE:loading");
  expect(anon.data.serverSession).toBeUndefined();
  expect(anon.headers["x-pylon-cacheable"]).toBe("300");
});

test("a guest render keeps the loading state", async () => {
  const dir = makeApp(gatePage(""));
  const guest = await render(dir, "guest_1", true);
  expect(guest.html).toContain("GATE:loading");
  expect(guest.data.serverSession).toBeUndefined();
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
