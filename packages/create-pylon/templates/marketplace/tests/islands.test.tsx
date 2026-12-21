// The client islands with a fake `@pylonsync/react` and a fake session: the
// test sets the signed-in user and the live Offer rows.
import { afterEach, describe, expect, mock, test } from "bun:test";
import { useEffect, useState } from "react";
import { renderToString } from "react-dom/server";
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import type { Identity, Listing, Offer } from "../client/market";

let identity: Identity | null = null;
let offers: Offer[] = [];
const listeners = new Set<() => void>();
const pushed: string[] = [];
const inserts: Record<string, unknown>[] = [];

import { fake, resetFake } from "./pylon-react-mock";

/** The live Offer rows, through a hook that renders again when `listeners` run. */
function useOffers() {
  const [, rerender] = useState(0);
  useEffect(() => {
    const listener = () => rerender((n) => n + 1);
    listeners.add(listener);
    return () => void listeners.delete(listener);
  }, []);
  return { data: offers, loading: false };
}
function useFakes() {
  fake.useQuery = useOffers;
  fake.insert = async (_entity, row) => {
    inserts.push(row);
    return "new-id";
  };
  fake.push = (href) => void pushed.push(href);
}
useFakes();
const market = await import("../client/market");
mock.module("../client/market", () => ({
  ...market,
  ensureReadSession: async () => {},
  ensureDemoSeed: async () => {},
  readIdentity: () => identity,
}));

const { SellButton } = await import("../client/SellSheet");
const { OfferPanel } = await import("../client/OfferPanel");
const { LoginCard } = await import("../client/LoginCard");
const { MarketProvider } = await import("../client/MarketProvider");
const { default: BrowsePage } = await import("../app/(market)/page");
const { MyMarket } = await import("../client/MyMarket");
const { useEntityChanges } = await import("../client/use-entity-changes");

afterEach(() => {
  cleanup();
  resetFake();
  useFakes();
  identity = null;
  offers = [];
  pushed.length = 0;
  inserts.length = 0;
});

test("the sell sheet closes after the listing is posted", async () => {
  identity = { userId: "u1", name: "Pat" };
  render(<SellButton />);
  fireEvent.click(screen.getByRole("button", { name: "Sell" }));
  fireEvent.change(await screen.findByLabelText("Title"), { target: { value: "Oak desk" } });
  fireEvent.change(screen.getByLabelText("Photo link"), { target: { value: "https://example.com/desk.jpg" } });
  fireEvent.change(screen.getByLabelText("Price"), { target: { value: "120" } });
  fireEvent.click(screen.getByRole("button", { name: "Post listing" }));

  await waitFor(() => expect(pushed).toHaveLength(1));
  expect(inserts[0]).toMatchObject({ title: "Oak desk", price: 120 });
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

test("the offer dialog closes when an offer from another tab arrives", async () => {
  identity = { userId: "b1", name: "Ana" };
  render(<OfferPanel listingId="l1" sellerId="s1" sellerName="Nora" title="Teak chair" price={200} status="active" />);
  fireEvent.click(await screen.findByRole("button", { name: "Make an offer" }));
  expect(await screen.findByRole("dialog")).toBeDefined();

  // The same buyer sends an offer from another tab; the live query delivers it here.
  offers = [
    {
      id: "o1",
      listingId: "l1",
      listingTitle: "Teak chair",
      sellerId: "s1",
      buyerId: "b1",
      buyerName: "Ana",
      amount: 150,
      status: "pending",
      createdAt: "2026-12-16T10:00:00.000Z",
    },
  ];
  act(() => {
    for (const listener of listeners) listener();
  });
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

  // The dialog stays closed when the seller declines that offer.
  offers = [{ ...offers[0], status: "declined" }];
  act(() => {
    for (const listener of listeners) listener();
  });
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("two login cards on one page each label their own fields", async () => {
  render(
    <MarketProvider>
      <LoginCard title="Sign in to see your market" />
      <LoginCard title="Sign in to list an item" />
    </MarketProvider>,
  );
  await screen.findAllByText("Email");
  // Each label points at the field in its own card.
  const labels = Array.from(document.querySelectorAll("label")).filter((l) => /^(Email|Password)$/.test(l.textContent ?? ""));
  expect(labels).toHaveLength(4);
  for (const label of labels) {
    const field = document.getElementById(label.htmlFor);
    expect(field?.closest("[data-slot=card]")).toBe(label.closest("[data-slot=card]"));
  }
});

test("the browse page starts both catalog reads before it waits for one", () => {
  // Like the real serverData, one promise per read, kept for the next render.
  // It never settles, so the page waits on the first read it uses.
  const reads = new Map<string, Promise<never>>();
  const serverData = {
    query: (entity: string) => {
      if (!reads.has(entity)) reads.set(entity, new Promise<never>(() => {}));
      return reads.get(entity);
    },
  };
  renderToString(<BrowsePage searchParams={{}} params={{}} serverData={serverData as never} />);
  expect([...reads.keys()].sort()).toEqual(["Listing", "Offer"]);
});

test("the browse page renders from the browser's settled reads, which have no catch method", () => {
  // In the browser, serverData returns a settled thenable with `then` only.
  const settled = (value: unknown) => ({
    status: "fulfilled",
    value,
    then: (onFulfilled?: (v: unknown) => unknown) => (onFulfilled ? onFulfilled(value) : value),
  });
  const reads = new Map([
    ["Listing", settled([{ ...listingRow(1), title: "Oak desk" }])],
    ["Offer", settled([])],
  ]);
  const serverData = { query: (entity: string) => reads.get(entity) };
  const html = renderToString(<BrowsePage searchParams={{}} params={{}} serverData={serverData as never} />);
  expect(html).toContain("Oak desk");
});

test("a listing posted from an earlier opening does not close a new draft", async () => {
  identity = { userId: "u1", name: "Pat" };
  let finish: () => void = () => {};
  fake.insert = (_entity, row) =>
    new Promise((resolve) => {
      inserts.push(row);
      finish = () => resolve("new-id");
    });
  render(<SellButton />);
  fireEvent.click(screen.getByRole("button", { name: "Sell" }));
  fireEvent.change(await screen.findByLabelText("Title"), { target: { value: "Oak desk" } });
  fireEvent.change(screen.getByLabelText("Photo link"), { target: { value: "https://example.com/desk.jpg" } });
  fireEvent.change(screen.getByLabelText("Price"), { target: { value: "120" } });
  fireEvent.click(screen.getByRole("button", { name: "Post listing" }));
  await waitFor(() => expect(inserts).toHaveLength(1));

  // The seller closes the sheet, opens it again and starts another listing.
  fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  fireEvent.click(screen.getByRole("button", { name: "Sell" }));
  fireEvent.change(await screen.findByLabelText("Title"), { target: { value: "Brass lamp" } });

  // The first listing is posted now.
  await act(async () => finish());
  await waitFor(() => expect(pushed).toHaveLength(1));
  expect(screen.getByRole("dialog")).toBeDefined();
  expect((screen.getByLabelText("Title") as HTMLInputElement).value).toBe("Brass lamp");
});

test("the browse page leaves no read failure unhandled when both reads fail", async () => {
  const unhandled: unknown[] = [];
  const onUnhandled = (reason: unknown) => void unhandled.push(reason);
  process.on("unhandledRejection", onUnhandled);
  try {
    const serverData = { query: (entity: string) => Promise.reject(new Error(`${entity} read failed`)) };
    const { renderToReadableStream } = await import("react-dom/server");
    const errors: unknown[] = [];
    await renderToReadableStream(<BrowsePage searchParams={{}} params={{}} serverData={serverData as never} />, {
      onError: (err) => void errors.push(err),
    })
      .then((stream) => new Response(stream).text())
      .catch(() => {});
    await new Promise((r) => setTimeout(r, 20));
    expect(errors.length).toBeGreaterThan(0);
    expect(unhandled).toEqual([]);
  } finally {
    process.off("unhandledRejection", onUnhandled);
  }
});

// The dashboard over a fake replica: `replicaRows.listings` and `replicaRows.offers`,
// filtered, sorted newest first and cut to the query's limit, like db.useQuery.
const replicaRows = { listings: [] as Listing[], offers: [] as Offer[] };
const at = (i: number) => new Date(Date.UTC(2026, 0, 1) + i * 60_000).toISOString();
const listingRow = (i: number): Listing => ({
  id: `l${i}`,
  sellerId: "me",
  sellerName: "Pat",
  title: `Item ${i}`,
  slug: `item-${i}`,
  description: "",
  price: 100,
  category: "home",
  condition: "good",
  status: "active",
  seed: "s",
  createdAt: at(i),
});
const offerRow = (i: number): Offer => ({
  id: `o${i}`,
  listingId: "l0",
  listingTitle: "Item 0",
  sellerId: "me",
  buyerId: "b",
  buyerName: "Buyer",
  amount: 50 + i,
  status: "pending",
  createdAt: at(i),
});
const replica = new Set<() => void>();
function useMarketQuery(entity: string, options?: unknown) {
  const [, rerender] = useState(0);
  useEffect(() => {
    const listener = () => rerender((n) => n + 1);
    replica.add(listener);
    return () => void replica.delete(listener);
  }, []);
  const { where = {}, limit } = (options ?? {}) as { where?: Record<string, unknown>; limit?: number };
  const all: Array<Record<string, unknown>> =
    entity === "Listing" ? replicaRows.listings : entity === "Offer" ? replicaRows.offers : [];
  const rows = all
    .filter((row) =>
      Object.entries(where).every(([field, want]) =>
        want && typeof want === "object" ? ((want as { $in: unknown[] }).$in ?? []).includes(row[field]) : row[field] === want,
      ),
    )
    .sort((a, b) => String(b.createdAt).localeCompare(String(a.createdAt)));
  return { data: limit === undefined ? rows : rows.slice(0, limit), loading: false };
}
function useMarketRow(entity: string, id: string) {
  useMarketQuery(entity);
  const all: Array<{ id: string }> = entity === "Offer" ? replicaRows.offers : entity === "Listing" ? replicaRows.listings : [];
  return { data: all.find((row) => row.id === id) ?? null, loading: false };
}
function openMarket() {
  identity = { userId: "me", name: "Pat" };
  fake.useQuery = useMarketQuery;
  fake.useQueryOne = useMarketRow;
  return render(<MyMarket />);
}
const changeReplica = () =>
  act(() => {
    for (const listener of replica) listener();
  });

describe("the market dashboard", () => {
  afterEach(() => {
    replicaRows.listings = [];
    replicaRows.offers = [];
  });

  test("offers Show more for a full page when the counts fail to load", async () => {
    replicaRows.offers = Array.from({ length: 30 }, (_, i) => offerRow(i));
    fake.callFn = async () => {
      throw new Error("the counts failed");
    };
    openMarket();
    expect(await screen.findByRole("button", { name: "Show more" })).toBeDefined();
  });

  test("asks for the offer counts of every listing shown, at most 100 per call", async () => {
    replicaRows.listings = Array.from({ length: 130 }, (_, i) => listingRow(i));
    const asked: string[][] = [];
    fake.callFn = async (name, args) => {
      const ids = ((args as { listingIds?: string[] }).listingIds ?? []);
      if (name === "myMarketCounts") asked.push(ids);
      return {
        listed: 130,
        listings: 130,
        waiting: 0,
        sent: 0,
        watching: 0,
        pendingByListing: Object.fromEntries(ids.map((id) => [id, id === "l5" ? 1 : 0])),
      };
    };
    openMarket();
    fireEvent.mouseDown(await screen.findByRole("tab", { name: /Your listings/ }));
    fireEvent.click(screen.getByRole("tab", { name: /Your listings/ }));
    // Five pages of 24 rows, then the last 10.
    for (let i = 0; i < 5; i++) fireEvent.click(await screen.findByRole("button", { name: "Show more" }));
    await waitFor(() => expect(screen.getAllByRole("link", { name: /Item \d+/ })).toHaveLength(130));
    await waitFor(() => expect(asked.some((ids) => ids.includes("l5"))).toBe(true));
    for (const ids of asked) expect(ids.length).toBeLessThanOrEqual(100);
    // The oldest listing, past the first 100, shows its pending offer.
    const oldest = screen.getByRole("link", { name: /Item 5$/ });
    await waitFor(() => expect(within(oldest).getByText(/1 offer/)).toBeDefined());
  });

  test("the accept dialog follows its offer, not the loaded rows", async () => {
    replicaRows.offers = Array.from({ length: 24 }, (_, i) => offerRow(i));
    fake.callFn = async () => ({ listed: 0, listings: 0, waiting: 24, sent: 0, watching: 0, pendingByListing: {} });
    openMarket();
    // The oldest loaded offer is the last one in the list.
    const accept = await screen.findAllByRole("button", { name: "Accept" });
    fireEvent.click(accept[accept.length - 1]);
    expect(await screen.findByRole("alertdialog")).toBeDefined();
    // A newer offer arrives and moves the open one past the first page.
    replicaRows.offers = [...replicaRows.offers, offerRow(99)];
    changeReplica();
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByRole("alertdialog")).toBeDefined();
    // The buyer withdraws: the offer is declined, and the dialog closes.
    replicaRows.offers = replicaRows.offers.map((o) => (o.id === "o0" ? { ...o, status: "declined" } : o));
    changeReplica();
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  });

  test("older offers loaded with Show more do not animate as new", async () => {
    replicaRows.offers = Array.from({ length: 30 }, (_, i) => offerRow(i));
    fake.callFn = async () => ({ listed: 0, listings: 0, waiting: 30, sent: 0, watching: 0, pendingByListing: {} });
    openMarket();
    fireEvent.click(await screen.findByRole("button", { name: "Show more" }));
    await waitFor(() => expect(document.querySelectorAll("li").length).toBeGreaterThanOrEqual(30));
    expect(document.querySelectorAll("li.market-flash")).toHaveLength(0);
    // An offer that arrives now does.
    replicaRows.offers = [...replicaRows.offers, offerRow(99)];
    changeReplica();
    await waitFor(() => expect(document.querySelectorAll("li.market-flash")).toHaveLength(1));
  });

  test("a failed count refresh brings back Show more for a full page", async () => {
    replicaRows.offers = Array.from({ length: 24 }, (_, i) => offerRow(i));
    let fail = false;
    fake.callFn = async () => {
      if (fail) throw new Error("the counts failed");
      return { listed: 0, listings: 0, waiting: 24, sent: 0, watching: 0, pendingByListing: {} };
    };
    const listeners: Array<(entity?: string) => void> = [];
    fake.subscribe = (listener) => {
      listeners.push(listener);
      return () => {};
    };
    openMarket();
    await screen.findByRole("tab", { name: /Offers waiting\s*24/ });
    expect(screen.queryByRole("button", { name: "Show more" })).toBeNull();
    // A 25th offer arrives, and the count refresh fails.
    fail = true;
    replicaRows.offers = [...replicaRows.offers, offerRow(99)];
    changeReplica();
    for (const listener of listeners) listener("Offer");
    expect(await screen.findByRole("button", { name: "Show more" }, { timeout: 2000 })).toBeDefined();
  });

  test("a slow count refresh still shows its answer while changes keep arriving", async () => {
    replicaRows.offers = Array.from({ length: 30 }, (_, i) => offerRow(i));
    fake.callFn = async () => {
      await new Promise((r) => setTimeout(r, 300));
      return { listed: 0, listings: 0, waiting: 30, sent: 0, watching: 0, pendingByListing: {} };
    };
    const listeners: Array<(entity?: string) => void> = [];
    fake.subscribe = (listener) => {
      listeners.push(listener);
      return () => {};
    };
    openMarket();
    // A replica change every 50 ms for 1.5 s, each shorter than one count load.
    let found = false;
    for (let i = 0; i < 30 && !found; i++) {
      for (const listener of listeners) listener("Offer");
      await act(() => new Promise((r) => setTimeout(r, 50)));
      found = screen.queryByRole("tab", { name: /Offers waiting\s*30/ }) !== null;
    }
    expect(found).toBe(true);
  });

  test("the accept dialog closes when another account signs in", async () => {
    replicaRows.offers = [offerRow(0)];
    fake.callFn = async () => ({ listed: 0, listings: 0, waiting: 1, sent: 0, watching: 0, pendingByListing: {} });
    openMarket();
    fireEvent.click(await screen.findByRole("button", { name: "Accept" }));
    expect(await screen.findByRole("alertdialog")).toBeDefined();
    // The offer is public, but it is not on the new account's listing.
    identity = { userId: "someone-else", name: "Sam" };
    act(() => void window.dispatchEvent(new Event("pylon-auth-changed")));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    // Signing back in does not open it again.
    identity = { userId: "me", name: "Pat" };
    act(() => void window.dispatchEvent(new Event("pylon-auth-changed")));
    await screen.findByRole("button", { name: "Accept" });
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });
});

test("useEntityChanges counts a steady stream of changes while it lasts", async () => {
  const listeners: Array<(entity?: string) => void> = [];
  fake.subscribe = (listener) => {
    listeners.push(listener);
    return () => {};
  };
  const { result } = renderHook(() => useEntityChanges(["Offer"]));
  // A change every 50 ms for 600 ms: the number changes before the stream ends.
  for (let i = 0; i < 12; i++) {
    for (const listener of listeners) listener("Offer");
    await act(() => new Promise((r) => setTimeout(r, 50)));
  }
  expect(result.current).toBeGreaterThan(0);
});
