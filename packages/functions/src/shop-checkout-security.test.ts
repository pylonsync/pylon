import { afterAll, beforeEach, expect, test } from "bun:test";
import { mkdtempSync, readdirSync, rmdirSync, unlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import ts from "typescript";

const dir = mkdtempSync(join(tmpdir(), "pylon-shop-security-"));
const root = new URL("../../create-pylon/templates/shop/", import.meta.url);
const stripePath = join(dir, "stripe.ts");
await Bun.write(stripePath, `
export { assertSafeRedirectUrl } from ${JSON.stringify(new URL("../../plugins/stripe/src/safe-url.ts", import.meta.url).pathname)};
export const requests = [];
export const state = { fail: false };
export async function stripeRequest(...args) {
  requests.push(args);
  if (state.fail) throw new Error("local payment failure");
  return { id: "session-test", url: "https://payments.example.test/session" };
}
`);
const stripe = await import(stripePath);

/**
 * Rewrites the module specifiers of `source` with the TypeScript parser:
 * import and export declarations and dynamic `import()` calls.
 */
function rewriteSpecifiers(source: string, fileName: string, map: (specifier: string) => string): string {
  const file = ts.createSourceFile(fileName, source, ts.ScriptTarget.Latest, false, ts.ScriptKind.TS);
  const edits: Array<{ start: number; end: number; text: string }> = [];
  const visit = (node: ts.Node) => {
    let specifier: ts.Expression | undefined;
    if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) specifier = node.moduleSpecifier;
    else if (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword) specifier = node.arguments[0];
    if (specifier && ts.isStringLiteralLike(specifier)) {
      const next = map(specifier.text);
      if (next !== specifier.text) edits.push({ start: specifier.getStart(file), end: specifier.end, text: JSON.stringify(next) });
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  let out = source;
  for (const edit of edits.sort((x, y) => y.start - x.start)) out = out.slice(0, edit.start) + edit.text + out.slice(edit.end);
  return out;
}

async function loadHandler(name: string) {
  const at = new URL(`functions/${name}.ts`, root);
  const source = rewriteSpecifiers(await Bun.file(at).text(), at.pathname, (specifier) => {
    if (specifier === "@pylonsync/functions") return new URL("./index.ts", import.meta.url).pathname;
    if (specifier === "@pylonsync/stripe") return stripePath;
    // A relative import, such as ../lib/order-lock, points at the template.
    if (specifier.startsWith(".")) return new URL(specifier, at).pathname;
    return specifier;
  });
  const path = join(dir, `${name}.ts`);
  await Bun.write(path, source);
  return (await import(path)).default;
}

const checkout = await loadHandler("checkout");
const reserve = await loadHandler("reserveCart");
const release = await loadHandler("releaseGroup");

afterAll(() => {
  for (const name of readdirSync(dir)) unlinkSync(join(dir, name));
  rmdirSync(dir);
});
beforeEach(() => {
  stripe.requests.length = 0;
  stripe.state.fail = false;
});

function fixture(stripeEnabled = true) {
  const product = { id: "product", slug: "shirt", name: "Shirt", stock: 3, priceCents: 2000 };
  const orders: Record<string, unknown>[] = [];
  const totals: Record<string, unknown>[] = [];
  const mutations: string[] = [];
  const rowsOf = (entity: string): Record<string, unknown>[] =>
    entity === "Order" ? orders : entity === "SalesTotal" ? totals : [product];
  // Equality, `$gt`, `$in`, `$order: { id }` and `$limit`: the filters the
  // order and sales-total helpers use. Another operator throws, so a helper
  // that starts to use one fails here instead of matching no rows.
  const meets = (value: unknown, ops: Record<string, unknown>) =>
    Object.entries(ops).every(([op, arg]) => {
      if (op === "$gt") return String(value) > String(arg);
      if (op === "$in") return (arg as unknown[]).includes(value);
      throw new Error(`The fake db does not support ${op}.`);
    });
  const matches = (row: Record<string, unknown>, filter: Record<string, unknown>) =>
    Object.entries(filter).every(([field, want]) =>
      field.startsWith("$") ||
      (want !== null && typeof want === "object"
        ? meets(row[field], want as Record<string, unknown>)
        : row[field] === want));
  const db = {
    advisoryLock: async () => {},
    unsafe: {
      lookup: async (entity: string, field: string, value: unknown) =>
        rowsOf(entity).find(row => row[field] === value) ?? null,
      query: async (entity: string, filter: Record<string, unknown>) =>
        rowsOf(entity)
          .filter(row => matches(row, filter))
          .sort((a, b) => String(a.id).localeCompare(String(b.id)))
          .slice(0, Number(filter.$limit ?? 10_000))
          .map(row => ({ ...row })),
      insert: async (entity: string, row: Record<string, unknown>) => {
        const rows = rowsOf(entity);
        const id = `${entity.toLowerCase()}-${rows.length}`;
        rows.push({ ...row, id });
        return id;
      },
      update: async (entity: string, id: string, patch: Record<string, unknown>) => {
        Object.assign(rowsOf(entity).find(row => row.id === id)!, patch);
      },
    },
  };
  const ctx = {
    auth: { userId: null },
    env: { STRIPE_SECRET_KEY: stripeEnabled ? "local-test-key" : "", PYLON_PUBLIC_URL: "https://shop.example.test" },
    error: (code: string, message: string) => Object.assign(new Error(message), { code }),
    runMutation: async (name: string, args: unknown) => {
      mutations.push(name);
      if (name === "reserveCart") return reserve.handler({ db }, args);
      if (name === "releaseGroup") return release.handler({ db }, args);
      throw new Error(`Unexpected mutation: ${name}`);
    },
  };
  const args = {
    items: [{ slug: "shirt", qty: 3 }], customerName: "Test", customerEmail: "test@example.test",
    successUrl: "https://shop.example.test/success", cancelUrl: "https://shop.example.test/cart",
  };
  return { ctx, args, product, orders, totals, mutations };
}

for (const field of ["successUrl", "cancelUrl"] as const) {
  for (const url of ["not-a-url", "https://untrusted.example.test/"]) {
    test(`rejects ${field} ${url} without holding stock`, async () => {
      const f = fixture();
      f.args[field] = url;
      await expect(checkout.handler(f.ctx, f.args)).rejects.toThrow();
      expect(f.product.stock).toBe(3);
      expect(f.orders).toEqual([]);
      expect(f.mutations).toEqual([]);
      expect(stripe.requests).toEqual([]);
    });
  }
}

test("valid checkout holds stock and creates a payment session", async () => {
  const f = fixture();
  expect(await checkout.handler(f.ctx, f.args)).toMatchObject({ ok: true, mode: "stripe" });
  expect(f.product.stock).toBe(0);
  expect(f.orders[0].status).toBe("pending");
  expect(stripe.requests).toHaveLength(1);
});

test("payment failure restores held stock", async () => {
  const f = fixture();
  stripe.state.fail = true;
  await expect(checkout.handler(f.ctx, f.args)).rejects.toMatchObject({ code: "STRIPE_ERROR" });
  expect(f.product.stock).toBe(3);
  expect(f.orders[0].status).toBe("cancelled");
  expect(f.totals).toEqual([]);
});

test("manual orders do not require unused payment redirects", async () => {
  const f = fixture(false);
  f.args.successUrl = "";
  f.args.cancelUrl = "";
  expect(await checkout.handler(f.ctx, f.args)).toMatchObject({ ok: true, mode: "reserved" });
  expect(f.product.stock).toBe(0);
  expect(f.orders[0].status).toBe("reserved");
  expect(f.totals).toMatchObject([{ key: "all", units: 3, revenueCents: 6000 }]);
  expect(stripe.requests).toEqual([]);
});

test("the loader rewrites import specifiers only, in any quote style", () => {
  const source = [
    `import { a } from '../lib/a';`,
    `import type { B } from "../lib/nested/b";`,
    `export { c } from "../lib/c";`,
    `const d = await import("../lib/d");`,
    `const text = "../lib/a";`,
  ].join("\n");
  const out = rewriteSpecifiers(source, "/t/functions/f.ts", (s) => (s.startsWith(".") ? `/abs/${s.slice(3)}` : s));
  expect(out.split("\n")).toEqual([
    `import { a } from "/abs/lib/a";`,
    `import type { B } from "/abs/lib/nested/b";`,
    `export { c } from "/abs/lib/c";`,
    `const d = await import("/abs/lib/d");`,
    `const text = "../lib/a";`,
  ]);
});
