// usePagedList against a fake owner query whose answers the test releases one
// at a time, so two loads can overlap in a chosen order.
import { afterEach, describe, expect, test } from "bun:test";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import type { PageCursor } from "../lib/key-page";
import { usePagedList, type PageAnswer } from "../lib/use-paged-list";

afterEach(cleanup);

type Row = { id: string };

/** A sorted list of ids, paged two at a time. Each answer waits for `release`. */
function fakeQuery(initial: string[]) {
  let ids = [...initial];
  const waiting: Array<{ after: PageCursor | null; settle: () => void; reject: (err: Error) => void }> = [];
  const fetchPage = (after: PageCursor | null) =>
    new Promise<PageAnswer<Row>>((resolve, reject) => {
      waiting.push({
        after,
        // The rows are read when the answer is released, like a server read.
        settle: () => {
          const from = after ? ids.findIndex((id) => id > after.id) : 0;
          const page = from === -1 ? [] : ids.slice(from, from + 2);
          const last = page.at(-1);
          const more = last !== undefined && ids.some((id) => id > last);
          resolve({ authorized: true, rows: page.map((id) => ({ id })), next: more ? { at: last, id: last } : null });
        },
        reject,
      });
    });
  const release = async (i = 0) => {
    const [w] = waiting.splice(i, 1);
    await act(async () => w.settle());
  };
  const fail = async (i = 0) => {
    const [w] = waiting.splice(i, 1);
    await act(async () => w.reject(new Error("the request failed")));
  };
  return { fetchPage, release, fail, waiting, setIds: (next: string[]) => (ids = [...next].sort()) };
}

const idsOf = (rows: Row[] | null) => (rows ?? []).map((r) => r.id);

describe("usePagedList", () => {
  test("Show more during a refresh loads after the refreshed rows, so no row is lost", async () => {
    const q = fakeQuery(["b", "c", "d", "e", "f"]);
    const { result } = renderHook(() => usePagedList<Row>("tab", q.fetchPage, 2));
    await q.release();
    expect(idsOf(result.current.rows)).toEqual(["b", "c"]);

    // A row is added before the loaded rows, and a live update refreshes the list.
    q.setIds(["a", "b", "c", "d", "e", "f"]);
    let refreshed: Promise<void> | undefined;
    act(() => {
      refreshed = result.current.refresh();
    });
    act(() => result.current.showMore());
    expect(result.current.loadingMore).toBe(true);
    // Only the refresh is in flight: the page waits for the refreshed cursor.
    expect(q.waiting).toHaveLength(1);
    await q.release();
    await refreshed;
    await q.release();
    expect(idsOf(result.current.rows)).toEqual(["a", "b", "c", "d"]);
    expect(result.current.loadingMore).toBe(false);
  });

  test("refreshIfIdle lets a running load finish instead of starting again", async () => {
    const q = fakeQuery(["a", "b", "c", "d"]);
    const { result } = renderHook(() => usePagedList<Row>("tab", q.fetchPage, 2));
    await q.release();
    // A slow refresh runs. Timer ticks during it do not start another load.
    q.setIds(["a", "b", "c", "d", "e"]);
    act(() => void result.current.refresh());
    act(() => void result.current.refreshIfIdle());
    act(() => void result.current.refreshIfIdle());
    expect(q.waiting).toHaveLength(1);
    await q.release();
    expect(idsOf(result.current.rows)).toEqual(["a", "b"]);
    // With no load running, a tick loads the list again.
    act(() => void result.current.refreshIfIdle());
    expect(q.waiting).toHaveLength(1);
    await q.release();
  });

  test("refreshIfIdle lets a running Show more page finish", async () => {
    const q = fakeQuery(["a", "b", "c", "d"]);
    const { result } = renderHook(() => usePagedList<Row>("tab", q.fetchPage, 2));
    await q.release();
    act(() => result.current.showMore());
    // Timer ticks while the page loads do not start a refresh.
    act(() => void result.current.refreshIfIdle());
    act(() => void result.current.refreshIfIdle());
    expect(q.waiting).toHaveLength(1);
    await q.release();
    expect(idsOf(result.current.rows)).toEqual(["a", "b", "c", "d"]);
    expect(result.current.loadingMore).toBe(false);
    // With the page in, a tick loads the list again.
    act(() => void result.current.refreshIfIdle());
    expect(q.waiting).toHaveLength(1);
    await q.release();
  });

  test("a Show more page for the last tab does not hold back the clock on the new tab", async () => {
    const q = fakeQuery(["a", "b", "c", "d"]);
    const { result, rerender } = renderHook(({ tab }) => usePagedList<Row>(tab, q.fetchPage, 2), {
      initialProps: { tab: "upcoming" },
    });
    await q.release();
    act(() => result.current.showMore());
    // The owner opens another tab while the page loads. The new tab loads.
    rerender({ tab: "past" });
    await q.release(1);
    expect(q.waiting).toHaveLength(1);
    // The old page is still out, but it cannot change the new tab. A tick loads the new tab again.
    act(() => void result.current.refreshIfIdle());
    expect(q.waiting).toHaveLength(2);
    await q.release(1);
    await q.release(0);
  });

  test("a refresh during Show more loads that page again after it", async () => {
    const q = fakeQuery(["b", "c", "d", "e", "f"]);
    const { result } = renderHook(() => usePagedList<Row>("tab", q.fetchPage, 2));
    await q.release();
    act(() => result.current.showMore());
    q.setIds(["a", "b", "c", "d", "e", "f"]);
    act(() => void result.current.refresh());
    // The old page answers first, then the refresh, then the page after it.
    await q.release(0);
    await q.release(0);
    await q.release(0);
    expect(idsOf(result.current.rows)).toEqual(["a", "b", "c", "d"]);
    expect(result.current.loadingMore).toBe(false);
  });

  test("a failed Show more for the last tab does not replace the open tab", async () => {
    const q = fakeQuery(["a", "b", "c", "d"]);
    const { result, rerender } = renderHook(({ tab }) => usePagedList<Row>(tab, q.fetchPage, 2), {
      initialProps: { tab: "upcoming" },
    });
    await q.release();
    act(() => result.current.showMore());
    rerender({ tab: "past" });
    // The new tab loads, then the old tab's page fails.
    await q.release(1);
    await q.fail(0);
    expect(result.current.error).toBeNull();
    expect(idsOf(result.current.rows)).toEqual(["a", "b"]);
    expect(result.current.loadingMore).toBe(false);
  });

  test("a refresh that a newer one replaces settles when the newer one shows", async () => {
    const q = fakeQuery(["a", "b"]);
    const { result } = renderHook(() => usePagedList<Row>("tab", q.fetchPage, 2));
    await q.release();
    let first: Promise<void> | undefined;
    let done = false;
    act(() => {
      first = result.current.refresh();
      void first.then(() => (done = true));
    });
    q.setIds(["a"]);
    act(() => void result.current.refresh());
    // The first refresh answers, but a newer one runs: the first must still wait.
    await q.release(0);
    expect(done).toBe(false);
    await q.release(0);
    await first;
    await waitFor(() => expect(done).toBe(true));
    expect(idsOf(result.current.rows)).toEqual(["a"]);
  });
});
