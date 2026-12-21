// The local replica answers a filter the way the server does. The cases in
// query-filter-cases.json also run against the server
// (crates/runtime/tests/query_filter_parity.rs), so both sides are held to
// the same answers.

import { expect, spyOn, test } from "bun:test";
import cases from "./query-filter-cases.json";
import { compareForOrder, compareRows, compileWhere, orderTerms, type OrderSpec } from "./queryFilter";

for (const { where, keys } of cases.cases) {
  test(`where ${JSON.stringify(where)}`, () => {
    const match = compileWhere(where);
    const got = cases.rows.filter((r) => match(r)).map((r) => r.key);
    expect(got).toEqual(keys);
  });
}

for (const { order, keys } of cases.orders) {
  test(`$order ${JSON.stringify(order)}`, () => {
    const sorted = [...cases.rows].sort(compareRows(orderTerms(order as OrderSpec)));
    expect(sorted.map((r) => r.key)).toEqual(keys);
  });
}

for (const order of cases.invalidOrders) {
  test(`$order ${JSON.stringify(order)} is rejected`, () => {
    expect(() => orderTerms(order as unknown as OrderSpec)).toThrow("$order");
  });
}

test("a multi-field order object names the array form", () => {
  expect(() => orderTerms({ startsAt: "asc", id: "asc" })).toThrow(
    '[{ "a": "asc" }, { "b": "desc" }]',
  );
});

test("the array form keeps its element order", () => {
  expect(orderTerms([{ startsAt: "asc" }, { id: "desc" }])).toEqual([
    ["startsAt", "asc"],
    ["id", "desc"],
  ]);
  expect(orderTerms({ id: "DESC" as "desc" })).toEqual([["id", "desc"]]);
  expect(orderTerms(undefined)).toEqual([]);
  expect(orderTerms({})).toEqual([]);
  expect(orderTerms([])).toEqual([]);
});

test("an operator that cannot apply matches nothing and warns once in dev", () => {
  const warn = spyOn(console, "warn").mockImplementation(() => {});
  const match = compileWhere({ rank: { $gt: "2" } });
  expect(cases.rows.filter((r) => match(r))).toEqual([]);
  expect(cases.rows.filter((r) => match(r))).toEqual([]);
  expect(warn).toHaveBeenCalledTimes(1);
  expect(String(warn.mock.calls[0]?.[0])).toContain("where.rank.$gt");

  const unknown = compileWhere({ rank: { $between: [1, 2] } });
  expect(cases.rows.filter((r) => unknown(r))).toEqual([]);
  expect(warn).toHaveBeenCalledTimes(2);
  warn.mockRestore();
});

test("ordering follows the server: code units, not locale; datetimes by time", () => {
  const titles = ["banana", "Banana", "apple", "cherry"];
  expect([...titles].sort((a, b) => compareForOrder(a, b, "asc"))).toEqual([
    "Banana",
    "apple",
    "banana",
    "cherry",
  ]);
  const times = ["2026-10-01T12:00:00Z", "2026-10-01T08:00:00-05:00"];
  expect([...times].sort((a, b) => compareForOrder(a, b, "asc"))).toEqual([
    "2026-10-01T12:00:00Z",
    "2026-10-01T08:00:00-05:00",
  ]);
});

test("a missing field and null tie, so the next order term decides", () => {
  const rows = [
    { key: "a", startsAt: null, id: "2" },
    { key: "b", id: "1" },
    { key: "c", startsAt: "2026-01-01", id: "3" },
  ];
  const compare = compareRows(orderTerms([{ startsAt: "asc" }, { id: "asc" }]));
  expect([...rows].sort(compare).map((r) => r.key)).toEqual(["c", "b", "a"]);
  expect([...rows].reverse().sort(compare).map((r) => r.key)).toEqual(["c", "b", "a"]);
  expect(compareForOrder(null, undefined, "asc")).toBe(0);
  expect(compareForOrder(undefined, null, "desc")).toBe(0);
});
