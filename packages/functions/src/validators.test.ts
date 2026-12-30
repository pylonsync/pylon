import { describe, expect, test } from "bun:test";
import { v, validateArgs } from "./validators";

describe("validateArgs keeps only declared fields", () => {
  test("a caller cannot add a field to the handler's args", () => {
    const checked = validateArgs({ title: "a", isAdmin: true }, { title: v.string() });
    expect(checked).toEqual({
      valid: true,
      errors: [],
      args: { title: "a" },
      undeclared: ["isAdmin"],
    });
  });

  test("nested objects and arrays keep only their declared fields", () => {
    const { args, undeclared } = validateArgs(
      { patch: { name: "n", ownerId: "x" }, items: [{ id: "1", price: 0 }] },
      { patch: v.object({ name: v.string() }), items: v.array(v.object({ id: v.string() })) },
    );
    expect(args).toEqual({ patch: { name: "n" }, items: [{ id: "1" }] });
    expect(undeclared).toEqual(["patch.ownerId", "items[0].price"]);
  });

  test("a union keeps the fields of the variant that fits best", () => {
    const { args, undeclared } = validateArgs(
      { block: { type: "image", src: "/a.png" } },
      {
        block: v.union(
          v.object({ type: v.string() }),
          v.object({ type: v.string(), src: v.string() }),
        ),
      },
    );
    expect(args).toEqual({ block: { type: "image", src: "/a.png" } });
    expect(undeclared).toEqual([]);
  });

  test("json and any values are kept whole, and an empty optional field stays", () => {
    const input = { data: { a: { b: 1 } }, extra: [1, { c: 2 }], note: null };
    const { args } = validateArgs(input, {
      data: v.json(),
      extra: v.any(),
      note: v.optional(v.string()),
    });
    expect(args).toEqual(input);
  });

  test("an inherited property does not count as a field", () => {
    expect(validateArgs({}, { toString: v.string() }).valid).toBe(false);
    const parsed = JSON.parse('{"__proto__":{"isAdmin":true},"a":"x"}');
    const { args } = validateArgs(parsed, { a: v.string() });
    expect((args as { isAdmin?: boolean }).isAdmin).toBeUndefined();
  });
});

test("int refuses fractions and values that are not finite", () => {
  const ok = (value: unknown) => validateArgs({ n: value }, { n: v.int() }).valid;
  for (const n of [0, -3, 9_007_199_254_740_991]) expect(ok(n)).toBe(true);
  for (const n of [1.5, NaN, Infinity, "3"]) expect(ok(n)).toBe(false);
  expect(validateArgs({ n: 1.5 }, { n: v.float() }).valid).toBe(true);
  expect(validateArgs({ n: NaN }, { n: v.number() }).valid).toBe(false);
});

test("datetime accepts ISO dates and datetimes that exist", () => {
  const check = (value: unknown) => validateArgs({ at: value }, { at: v.datetime() });
  for (const at of [
    "2026-05-01",
    "2024-02-29",
    "2026-05-01T09:30",
    "2026-05-01 09:30:15",
    "2026-05-01T09:30:15.123Z",
    "2026-05-01T09:30:15+05:30",
    new Date().toISOString(),
  ]) {
    expect(check(at)).toMatchObject({ valid: true, args: { at } });
  }
  for (const at of ["", "tomorrow", "2026-02-29", "2026-13-01", "2026-05-01T24:00Z", "1 May 2026", "2026-05-01T09:30Z; x", 1]) {
    expect(check(at).valid).toBe(false);
  }
});
