// The dashboard counts hook over a fake myMarketCounts: one load at a time,
// unknown counts after a failed load, partial answers when one call of
// several fails, and no answer from the account that signed out.
import { afterEach, expect, test } from "bun:test";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import type { MarketCounts } from "../lib/market-counts";
import { fake, resetFake } from "./pylon-react-mock";

const { useMarketCounts } = await import("../client/use-market-counts");

afterEach(() => {
  cleanup();
  resetFake();
});

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const totals = { listed: 1, listings: 1, waiting: 0, sent: 0, watching: 0 };
const answer = (ids: string[], pending: (id: string) => number): MarketCounts => ({
  ...totals,
  pendingByListing: Object.fromEntries(ids.map((id) => [id, pending(id)])),
});
const idsOf = (args: unknown) => (args as { listingIds: string[] }).listingIds;

test("a slow load shows its answer while changes keep arriving", async () => {
  let calls = 0;
  fake.callFn = async (_name, args) => {
    calls++;
    await sleep(60);
    return answer(idsOf(args), () => 1);
  };
  const { result, rerender } = renderHook(({ version }) => useMarketCounts(["l1"], version, "u1"), {
    initialProps: { version: 0 },
  });
  // A change every 20 ms, each shorter than one load.
  for (let version = 1; version <= 10; version++) {
    await act(() => sleep(20));
    rerender({ version });
  }
  expect(result.current?.pendingByListing).toEqual({ l1: 1 });
  // One load at a time: far fewer calls than changes.
  expect(calls).toBeLessThanOrEqual(5);
  // The changes during the last load start one more load.
  const before = calls;
  await waitFor(() => expect(calls).toBe(before + 1));
});

test("a load in which every call fails makes the counts unknown", async () => {
  let fail = false;
  fake.callFn = async (_name, args) => {
    if (fail) throw new Error("the counts failed");
    return answer(idsOf(args), () => 0);
  };
  const { result, rerender } = renderHook(({ version }) => useMarketCounts(["l1"], version, "u1"), {
    initialProps: { version: 0 },
  });
  await waitFor(() => expect(result.current).not.toBeNull());
  fail = true;
  rerender({ version: 1 });
  await waitFor(() => expect(result.current).toBeNull());
});

test("one failed call keeps the counts of the calls that succeeded", async () => {
  const ids = Array.from({ length: 130 }, (_, i) => `l${i}`);
  let load = 0;
  fake.callFn = async (_name, args) => {
    const batch = idsOf(args);
    if (load === 2 && batch.includes("l120")) throw new Error("the second call failed");
    return {
      ...answer(batch, (id) => (id === "l5" || id === "l120" ? load * 2 : 0)),
      listings: load,
    };
  };
  load = 1;
  const { result, rerender } = renderHook(({ version }) => useMarketCounts(ids, version, "u1"), {
    initialProps: { version: 0 },
  });
  await waitFor(() => expect(result.current?.pendingByListing.l120).toBe(2));
  // The second load changes the counts, and its call for l120 fails.
  load = 2;
  rerender({ version: 1 });
  // The call that succeeded gives the new totals and the new count for l5.
  await waitFor(() => expect(result.current?.listings).toBe(2));
  expect(result.current?.pendingByListing.l5).toBe(4);
  // The failed listing keeps its last count.
  expect(result.current?.pendingByListing.l120).toBe(2);
});

test("an answer that is not a count is a failed call", async () => {
  const ids = Array.from({ length: 130 }, (_, i) => `l${i}`);
  // Answers for the second call (l100 to l129) that are not counts.
  const bad: Array<(batch: string[]) => unknown> = [
    () => null,
    // No pending count for the listings asked about.
    () => ({ ...totals, pendingByListing: {} }),
    // A negative total. Its pending counts are new, so a used answer shows.
    (batch) => ({ ...answer(batch, () => 7), waiting: -1 }),
    // A pending count that is not a whole number.
    (batch) => answer(batch, () => 0.5),
    // A pending count that is not a number, for a listing not asked about.
    (batch) => {
      const good = answer(batch, () => 7);
      return { ...good, pendingByListing: { ...good.pendingByListing, l999: null } };
    },
  ];
  let load = 1;
  let allBad = false;
  fake.callFn = async (_name, args) => {
    const batch = idsOf(args);
    if (allBad) return null;
    if (load > 1 && batch.includes("l120")) return bad[load - 2](batch);
    return { ...answer(batch, (id) => (id === "l5" ? load * 2 : 1)), listings: load };
  };
  const { result, rerender } = renderHook(({ version }) => useMarketCounts(ids, version, "u1"), {
    initialProps: { version: 1 },
  });
  await waitFor(() => expect(result.current?.pendingByListing.l120).toBe(1));
  for (load = 2; load <= bad.length + 1; load++) {
    rerender({ version: load });
    // The first call's new counts show, and l120 keeps its last count.
    await waitFor(() => expect(result.current?.listings).toBe(load));
    expect(result.current?.pendingByListing.l5).toBe(load * 2);
    expect(result.current?.pendingByListing.l120).toBe(1);
    expect(result.current?.waiting).toBe(0);
  }
  allBad = true;
  rerender({ version: 99 });
  await waitFor(() => expect(result.current).toBeNull());
});

test("an answer for the account that signed out is not shown", async () => {
  const release: Array<() => void> = [];
  fake.callFn = (_name, args) =>
    new Promise((resolve) => {
      const user = currentUser;
      release.push(() => resolve({ ...answer(idsOf(args), () => 0), watching: user === "u1" ? 11 : 22 }));
    });
  let currentUser = "u1";
  const seen: Array<number | undefined> = [];
  const { result, rerender } = renderHook(
    ({ user }) => {
      const counts = useMarketCounts(["l1"], 0, user);
      seen.push(counts?.watching);
      return counts;
    },
    { initialProps: { user: "u1" } },
  );
  await waitFor(() => expect(release).toHaveLength(1));
  // Another account signs in while the first account's load runs.
  currentUser = "u2";
  rerender({ user: "u2" });
  await act(async () => release[0]());
  await waitFor(() => expect(release).toHaveLength(2));
  await act(async () => release[1]());
  await waitFor(() => expect(result.current?.watching).toBe(22));
  expect(seen).not.toContain(11);
});
