import { describe, expect, test } from "bun:test";
import { v, validateArgs } from "./validators";

// One rule at every level: v.optional means the field may be omitted. null
// is valid only when the validator accepts it.

const check = (args: Record<string, unknown>, schema: Parameters<typeof validateArgs>[1]) =>
  validateArgs(args, schema);

describe("a top-level field", () => {
  test("an optional field may be omitted", () => {
    expect(check({}, { title: v.optional(v.string()) })).toEqual({ valid: true, errors: [] });
  });

  test("null is not a value for an optional string", () => {
    expect(check({ title: null }, { title: v.optional(v.string()) })).toEqual({
      valid: false,
      errors: ["title: expected string, got null (use v.union(v.string(), v.null()) to allow null)"],
    });
  });

  test("null is not a value for a required string either", () => {
    expect(check({ title: null }, { title: v.string() }).errors).toEqual([
      "title: expected string, got null (use v.union(v.string(), v.null()) to allow null)",
    ]);
  });

  test("a union with v.null() takes null, optional or not", () => {
    const nullable = v.union(v.string(), v.null());
    expect(check({ title: null }, { title: v.optional(nullable) }).valid).toBe(true);
    expect(check({ title: null }, { title: nullable }).valid).toBe(true);
    expect(check({}, { title: nullable }).valid).toBe(false);
  });

  test("v.null(), v.any() and v.json() take null", () => {
    expect(check({ a: null, b: null, c: null }, { a: v.null(), b: v.any(), c: v.json() }).valid).toBe(true);
  });

  test("a union without v.null() names the fix", () => {
    expect(check({ n: null }, { n: v.optional(v.union(v.string(), v.int())) }).errors).toEqual([
      "n: expected one of the union's variants, got null (add v.null() to the union to allow null)",
    ]);
  });

  test("the hint names an id's table", () => {
    expect(check({ owner: null }, { owner: v.optional(v.id("User")) }).errors).toEqual([
      'owner: expected id, got null (use v.union(v.id("User"), v.null()) to allow null)',
    ]);
  });

  // crates/router/src/routes/actions.rs sends the same text for /api/actions.
  test("an int names int", () => {
    expect(check({ count: null }, { count: v.int() }).errors).toEqual([
      "count: expected int, got null (use v.union(v.int(), v.null()) to allow null)",
    ]);
  });
});

describe("a field inside v.object", () => {
  const schema = { patch: v.object({ title: v.optional(v.string()), note: v.optional(v.union(v.string(), v.null())) }) };

  test("follows the same rule as the top level", () => {
    expect(check({ patch: {} }, schema).valid).toBe(true);
    expect(check({ patch: { note: null } }, schema).valid).toBe(true);
    expect(check({ patch: { title: null } }, schema).errors).toEqual([
      "patch.title: expected string, got null (use v.union(v.string(), v.null()) to allow null)",
    ]);
  });

  test("an array item gets the same message", () => {
    expect(check({ tags: ["a", null] }, { tags: v.array(v.string()) }).errors).toEqual([
      "tags[1]: expected string, got null (use v.union(v.string(), v.null()) to allow null)",
    ]);
  });
});
