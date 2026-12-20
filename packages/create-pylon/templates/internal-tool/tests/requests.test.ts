import { describe, expect, test } from "bun:test";
import {
  changedFields,
  draftOf,
  draftProblem,
  filterRequests,
  formatAmount,
  nextUpdatedAt,
  openRequest,
  paginate,
  parseAmount,
  sortRequests,
  tabCounts,
  withRequestParam,
  type RequestRow,
} from "../lib/requests";
import { SEED_TEAM, shapeSeed } from "../lib/seed";

const row = (over: Partial<RequestRow> & { id: string }): RequestRow => ({
  title: `Request ${over.id}`,
  category: "software",
  status: "pending",
  requesterId: "u1",
  requesterName: "Sam Lee",
  createdAt: "2026-03-01T00:00:00.000Z",
  ...over,
});

const ROWS: RequestRow[] = [
  row({ id: "a", title: "Figma seats", status: "pending", category: "software", amountCents: 108000, createdAt: "2026-03-05T00:00:00.000Z" }),
  row({ id: "b", title: "Monitor", status: "pending", category: "hardware", amountCents: 32900, createdAt: "2026-03-04T00:00:00.000Z", requesterName: "Maya Castillo" }),
  row({ id: "c", title: "Flights to Austin", status: "approved", category: "travel", amountCents: 64240, createdAt: "2026-03-03T00:00:00.000Z" }),
  row({ id: "d", title: "Drive access", status: "rejected", category: "other", amountCents: null, createdAt: "2026-03-02T00:00:00.000Z", details: "Finance shared drive" }),
  row({ id: "e", title: "Linear plan", status: "approved", category: "software", amountCents: 336000, createdAt: "2026-03-01T00:00:00.000Z" }),
];

const ids = (rows: RequestRow[]) => rows.map((r) => r.id);

describe("the request list", () => {
  test("each tab shows its status, and All shows every status", () => {
    const all = { query: "", category: "" };
    expect(ids(filterRequests(ROWS, { ...all, tab: "pending" }))).toEqual(["a", "b"]);
    expect(ids(filterRequests(ROWS, { ...all, tab: "approved" }))).toEqual(["c", "e"]);
    expect(ids(filterRequests(ROWS, { ...all, tab: "rejected" }))).toEqual(["d"]);
    expect(ids(filterRequests(ROWS, { ...all, tab: "all" }))).toEqual(["a", "b", "c", "d", "e"]);
  });

  test("the counts match the rows each tab shows, after the search and the category", () => {
    for (const filter of [
      { query: "", category: "" },
      { query: "", category: "software" },
      { query: "maya", category: "" },
      { query: "finance", category: "" },
      { query: "zzz", category: "" },
    ]) {
      const counts = tabCounts(ROWS, filter);
      for (const tab of ["pending", "approved", "rejected", "all"]) {
        expect(counts[tab], `${tab} ${JSON.stringify(filter)}`).toBe(
          filterRequests(ROWS, { ...filter, tab }).length,
        );
      }
    }
    expect(tabCounts(ROWS, { query: "", category: "" })).toEqual({
      all: 5,
      pending: 2,
      approved: 2,
      rejected: 1,
    });
    expect(tabCounts(ROWS, { query: "", category: "software" })).toEqual({
      all: 2,
      pending: 1,
      approved: 1,
      rejected: 0,
    });
  });

  test("search matches the title, the details and the requester, in any case", () => {
    const find = (query: string) => ids(filterRequests(ROWS, { tab: "all", query, category: "" }));
    expect(find("FIGMA")).toEqual(["a"]);
    expect(find("finance")).toEqual(["d"]);
    expect(find("maya")).toEqual(["b"]);
    expect(find("  ")).toEqual(["a", "b", "c", "d", "e"]);
  });

  test("the category filter keeps one category", () => {
    expect(ids(filterRequests(ROWS, { tab: "all", query: "", category: "software" }))).toEqual(["a", "e"]);
  });

  test("sort by date and by amount; a request with no amount sorts last both ways", () => {
    expect(ids(sortRequests(ROWS, "newest"))).toEqual(["a", "b", "c", "d", "e"]);
    expect(ids(sortRequests(ROWS, "oldest"))).toEqual(["e", "d", "c", "b", "a"]);
    expect(ids(sortRequests(ROWS, "amount-desc"))).toEqual(["e", "a", "c", "b", "d"]);
    expect(ids(sortRequests(ROWS, "amount-asc"))).toEqual(["b", "c", "a", "e", "d"]);
    // The input is not changed.
    expect(ids(ROWS)).toEqual(["a", "b", "c", "d", "e"]);
  });

  test("paging shows each row once and clamps the page number", () => {
    const rows = Array.from({ length: 25 }, (_, i) => i + 1);
    const first = paginate(rows, 1, 10);
    const last = paginate(rows, 3, 10);
    expect(first).toMatchObject({ page: 1, pageCount: 3, from: 1, to: 10, total: 25 });
    expect(last).toMatchObject({ page: 3, from: 21, to: 25 });
    expect([...first.rows, ...paginate(rows, 2, 10).rows, ...last.rows]).toEqual(rows);
    expect(paginate(rows, 9, 10).page).toBe(3);
    expect(paginate(rows, 0, 10).page).toBe(1);
    expect(paginate([], 1, 10)).toMatchObject({ page: 1, pageCount: 1, from: 0, to: 0, total: 0 });
  });
});

describe("amounts", () => {
  test("parse what a person types into cents", () => {
    expect(parseAmount("1250")).toBe(125000);
    expect(parseAmount("$1,250.5")).toBe(125050);
    expect(parseAmount(" 0.99 ")).toBe(99);
    expect(parseAmount("12,345,678.90")).toBe(1234567890);
  });

  test("refuse a comma that does not separate groups of three digits", () => {
    for (const bad of ["12,50", "1,,2", "1,2345", ",125", "125,", "1,250,5"]) {
      expect(parseAmount(bad), bad).toBeNull();
    }
  });

  test("refuse text that is not an amount instead of reading a different number", () => {
    for (const bad of ["", "1,5.5.5", "8%5", "-20", "12.345", "1e3", "abc", "$", "."]) {
      expect(parseAmount(bad), bad).toBeNull();
    }
  });

  test("format cents as dollars", () => {
    expect(formatAmount(125050)).toBe("$1,250.50");
    expect(formatAmount(null)).toBe("");
  });
});

describe("the request form", () => {
  test("an edit sends only the fields that changed", () => {
    const saved = draftOf(ROWS[0]);
    expect(changedFields(saved, { ...saved })).toEqual({});
    expect(changedFields(saved, { ...saved, title: "Figma seats for two" })).toEqual({
      title: "Figma seats for two",
    });
    expect(changedFields(saved, { ...saved, amountCents: null, category: "other" })).toEqual({
      amountCents: null,
      category: "other",
    });
  });

  test("the server's checks refuse a bad field and ignore an absent one", () => {
    expect(draftProblem({})).toBeNull();
    expect(draftProblem({ title: "  " })).toBe("Enter a title.");
    expect(draftProblem({ title: "x".repeat(201) })).toContain("200");
    expect(draftProblem({ amountCents: -1 })).not.toBeNull();
    expect(draftProblem({ amountCents: 1.5 })).not.toBeNull();
    expect(draftProblem({ category: "food" as never })).toBe("Choose a category.");
    expect(draftProblem({ title: "Laptop", amountCents: null, category: "hardware" })).toBeNull();
  });
});

describe("the request sheet in the URL", () => {
  test("opening a request sets ?request= and keeps the other parameters", () => {
    expect(withRequestParam("/", "", "r1")).toBe("/?request=r1");
    expect(withRequestParam("/", "?tab=all", "r1")).toBe("/?tab=all&request=r1");
    expect(withRequestParam("/", "?request=r0", "r1")).toBe("/?request=r1");
  });

  test("closing removes only ?request=", () => {
    expect(withRequestParam("/", "?request=r1", null)).toBe("/");
    expect(withRequestParam("/", "?tab=all&request=r1", null)).toBe("/?tab=all");
  });

  test("the sheet opens only for a request that exists", () => {
    expect(openRequest(ROWS, "c")?.id).toBe("c");
    expect(openRequest(ROWS, "missing")).toBeNull();
    expect(openRequest(ROWS, null)).toBeNull();
  });
});

describe("the demo queue", () => {
  const seed = shapeSeed(Date.parse("2026-03-10T12:00:00.000Z"));

  test("has about 25 requests across every status and category", () => {
    expect(seed.length).toBeGreaterThanOrEqual(20);
    expect(new Set(seed.map((s) => s.row.status))).toEqual(new Set(["pending", "approved", "rejected"]));
    expect(new Set(seed.map((s) => s.row.category))).toEqual(
      new Set(["software", "hardware", "travel", "other"]),
    );
  });

  test("passes the same checks as a filed request, and every rejection has a note", () => {
    for (const { row: r } of seed) {
      expect(draftProblem(r), r.title).toBeNull();
      if (r.status === "rejected") expect(r.decisionNote, r.title).toBeTruthy();
      if (r.status === "pending") expect(r.decidedAt).toBeNull();
    }
  });

  test("spreads requests across the person who signed in and the demo team", () => {
    const requesters = new Set(seed.map((s) => s.requester));
    expect(requesters.size).toBe(SEED_TEAM.length + 1);
    expect(requesters.has(0)).toBe(true);
  });
});

describe("nextUpdatedAt", () => {
  const now = new Date("2026-03-10T12:00:00.000Z");
  test("is the current time after an older revision", () => {
    expect(nextUpdatedAt("2026-03-10T11:00:00.000Z", now)).toBe("2026-03-10T12:00:00.000Z");
    expect(nextUpdatedAt(null, now)).toBe("2026-03-10T12:00:00.000Z");
  });
  test("is one millisecond later than a revision at or after the current time", () => {
    expect(nextUpdatedAt("2026-03-10T12:00:00.000Z", now)).toBe("2026-03-10T12:00:00.001Z");
    expect(nextUpdatedAt("2026-03-10T12:05:00.000Z", now)).toBe("2026-03-10T12:05:00.001Z");
  });
});
