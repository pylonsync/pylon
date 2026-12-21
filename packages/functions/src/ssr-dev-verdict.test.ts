// In dev, the runtime sends the page's cache verdict to the host in the
// `x-pylon-dev` header. The host logs one line per render from it, but only
// for a page that opted into caching (`optedIn`): for any other page the
// verdict is the same on every render, and the dev HUD still shows it.

import { expect, test } from "bun:test";
import { makeApp, renderInChild } from "./ssr-render-child.fixture";

const devHeader = async (page: string) => {
  const rendered = await renderInChild(makeApp(page), { user_id: null }, { devMode: true });
  return JSON.parse(rendered.headers["x-pylon-dev"]!);
};

test("a page with no cache export is not opted in", async () => {
  const header = await devHeader(`export default function Page() { return <p>x</p>; }\n`);
  expect(header.optedIn).toBe(false);
  expect(header.verdict).toBe("dynamic");
});

test("a page with revalidate is opted in", async () => {
  const header = await devHeader(
    `export const revalidate = 60;\nexport default function Page() { return <p>x</p>; }\n`,
  );
  expect(header.optedIn).toBe(true);
});

test("an auth-bucketed page is opted in", async () => {
  const header = await devHeader(
    `export const cache = "auth-bucketed";\nexport default function Page() { return <p>x</p>; }\n`,
  );
  expect(header.optedIn).toBe(true);
});
