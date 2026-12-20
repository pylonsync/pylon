// The dashboard counts hook over a fake myMarketCounts: one load at a time,
// unknown counts after a failed load, and partial answers when one call of
// several fails.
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
  const { result, rerender } = renderHook(({ version }) => useMarketCounts(["l1"], version), {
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
  const { result, rerender } = renderHook(({ version }) => useMarketCounts(["l1"], version), {
    initialProps: { version: 0 },
  });
  await waitFor(() => expect(result.current).not.toBeNull());
  fail = true;
  rerender({ version: 1 });
  await waitFor(() => expect(result.current).toBeNull());
});

test("one failed call keeps the counts of the calls that succeeded", async () => {
  const ids = Array.from({ length: 130 }, (_, i) => `l${i}`);
  let failSecond = false;
  fake.callFn = async (_name, args) => {
    const batch = idsOf(args);
    if (failSecond && batch.includes("l120")) throw new Error("the second call failed");
    return answer(batch, (id) => (id === "l5" || id === "l120" ? 2 : 0));
  };
  const { result, rerender } = renderHook(({ version }) => useMarketCounts(ids, version), {
    initialProps: { version: 0 },
  });
  await waitFor(() => expect(result.current?.pendingByListing.l120).toBe(2));
  failSecond = true;
  rerender({ version: 1 });
  await act(() => sleep(20));
  expect(result.current?.listings).toBe(1);
  expect(result.current?.pendingByListing.l5).toBe(2);
  // The failed listing keeps its last count.
  expect(result.current?.pendingByListing.l120).toBe(2);
});
