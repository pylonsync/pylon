// The storefront and the owner dashboard with a fake `@pylonsync/react`:
// `products` is the live Product set, and the test answers each server call.
// Bun shares a module mock between test files, so both pages are tested here.
import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { act } from "react";
import type { OrderRow, ProductRow } from "../lib/shop";

type Call = { name: string; args: Record<string, unknown> };
const calls: Call[] = [];
let answer: (call: Call) => Promise<unknown> = async () => null;
let products: ProductRow[] = [];

mock.module("@pylonsync/react", () => ({
  db: { useQuery: () => ({ data: products, loading: false, error: null }) },
  useRouter: () => ({ push: () => {} }),
  Link: ({ href, children, ...rest }: { href: string; children?: React.ReactNode }) => (
    <a href={href} {...rest}>
      {children}
    </a>
  ),
  callFn: (name: string, args: Record<string, unknown> = {}) => {
    const call = { name, args };
    calls.push(call);
    return answer(call);
  },
}));
// The toast region does not show its text in happy-dom. The fake records the
// title of each toast.
const toasts: string[] = [];
const toast = Object.assign((title: string) => void toasts.push(title), {
  success: (title: string) => void toasts.push(title),
  error: (title: string) => void toasts.push(title),
});
mock.module("@/components/ui/toast", () => ({ toast, Toaster: () => null }));
mock.module("@pylonsync/client", () => ({
  EnsureGuest: ({ children }: { children: unknown }) => children,
  useAuth: () => ({ signOut: async () => {} }),
}));

const { DashboardView } = await import("../app/dashboard/dashboard-view");
const { ShopGrid } = await import("../app/(marketing)/shop-client");
const { cart } = await import("../lib/cart-store");

afterEach(() => {
  cleanup();
  calls.length = 0;
  products = [];
  toasts.length = 0;
  cart.setLines(() => ({}));
  cart.close();
});

const fig: ProductRow = {
  id: "p1",
  slug: "fig",
  name: "Fig Candle",
  priceCents: 3200,
  description: null,
  image: "/fig.jpg",
  stock: 5,
};

test("a change to the cart clears the last checkout error", async () => {
  products = [fig];
  answer = async () => null;
  render(<ShopGrid />);
  fireEvent.click(screen.getByRole("button", { name: /Add to cart/ }));
  act(() => cart.open());
  fireEvent.click(await screen.findByRole("button", { name: /Check out/ }));
  expect(await screen.findByText("Enter your name and email.")).toBeDefined();
  // The shopper removes the product. The error was about the old cart.
  fireEvent.click(screen.getByRole("button", { name: "Remove" }));
  await screen.findByText("Your cart is empty");
  expect(screen.queryByText("Enter your name and email.")).toBeNull();
});

const paid: OrderRow = {
  id: "o1",
  orderGroupId: "g1",
  productSlug: "fig",
  productName: "Fig Candle",
  qty: 2,
  unitPriceCents: 2000,
  customerName: "Customer One",
  customerEmail: "one@example.com",
  status: "paid",
  createdAt: "2099-06-01T12:00:00.000Z",
};

test("closes the order sheet when a reload is refused", async () => {
  let owner = true;
  answer = async ({ name }) => {
    if (name === "orderSummaryForOwner") {
      return owner
        ? {
            authorized: true,
            counts: { open: 1, pending: 0, fulfilled: 0, cancelled: 0 },
            stats: { toFulfill: 1, unitsSold: 2, revenueCents: 4000 },
          }
        : { authorized: false };
    }
    if (name === "ordersForOwner") {
      return owner ? { authorized: true, tab: "open", rows: [paid], next: null } : { authorized: false };
    }
    if (name === "fulfillOrder") throw new Error("The session ended.");
    return null;
  };
  render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  const sheet = await screen.findByRole("dialog");

  // The owner signs out in another tab. The request fails and the reload is refused.
  owner = false;
  fireEvent.click(within(sheet).getByRole("button", { name: "Mark fulfilled" }));
  expect(await screen.findByText("Only the owner can see orders")).toBeDefined();
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

const summary = (unitsSold: number) => ({
  authorized: true,
  counts: { open: 1, pending: 0, fulfilled: 0, cancelled: 0 },
  stats: { toFulfill: 1, unitsSold, revenueCents: 4000 },
});

test("shows only the newest counts when two loads overlap, and loads them again for a tab", async () => {
  const waiting: Array<(value: unknown) => void> = [];
  answer = ({ name }) => {
    if (name === "orderSummaryForOwner") return new Promise((resolve) => waiting.push(resolve));
    if (name === "ordersForOwner") return Promise.resolve({ authorized: true, tab: "open", rows: [paid], next: null });
    return Promise.resolve(null);
  };
  const view = render(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(waiting).toHaveLength(1));
  waiting[0](summary(101));
  expect(await screen.findByText("101")).toBeDefined();

  // Two stock changes start two loads. The older one answers last.
  products = [{ ...fig, stock: 4 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(waiting).toHaveLength(2));
  products = [{ ...fig, stock: 3 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(waiting).toHaveLength(3));
  waiting[2](summary(303));
  expect(await screen.findByText("303")).toBeDefined();
  waiting[1](summary(202));
  await new Promise((r) => setTimeout(r, 20));
  expect(screen.queryByText("202")).toBeNull();

  // A paid cart changes no stock. Opening a tab loads the counts with its rows.
  fireEvent.mouseDown(screen.getByRole("tab", { name: /Awaiting payment/ }));
  fireEvent.click(screen.getByRole("tab", { name: /Awaiting payment/ }));
  await waitFor(() => expect(waiting).toHaveLength(4));
});

test("reads the order in the sheet by id when it leaves the loaded rows", async () => {
  let rows = [paid];
  answer = async ({ name }) => {
    if (name === "orderSummaryForOwner") return summary(2);
    if (name === "ordersForOwner") return { authorized: true, tab: "open", rows, next: null };
    if (name === "orderForOwner") return { authorized: true, order: { ...paid, status: "cancelled" } };
    return null;
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  const sheet = await screen.findByRole("dialog");
  expect(within(sheet).getByRole("button", { name: "Mark fulfilled" })).toBeDefined();

  // Another tab cancels the order. The stock change reloads the list without it.
  rows = [];
  products = [{ ...fig, stock: 7 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.some((c) => c.name === "orderForOwner" && c.args.orderId === "o1")).toBe(true));
  await waitFor(() => expect(within(screen.getByRole("dialog")).queryByRole("button", { name: "Mark fulfilled" })).toBeNull());
});

test("loads the counts and the open tab again on the clock, with no live change", async () => {
  // Keep the dashboard's one-minute timer, so the test runs it by hand.
  const realSetInterval = globalThis.setInterval;
  let tick: () => void = () => {};
  globalThis.setInterval = ((fn: () => void, ms?: number) => {
    if (ms === 60_000) tick = fn;
    return realSetInterval(() => {}, 1 << 30);
  }) as typeof setInterval;
  try {
    answer = async ({ name }) => {
      if (name === "orderSummaryForOwner") return summary(2);
      if (name === "ordersForOwner") return { authorized: true, tab: "open", rows: [paid], next: null };
      return null;
    };
    render(<DashboardView email="owner@example.com" />);
    await screen.findByRole("button", { name: "2× Fig Candle" });
    const count = (name: string) => calls.filter((c) => c.name === name).length;
    const before = { summary: count("orderSummaryForOwner"), list: count("ordersForOwner") };

    // Stripe marks a cart paid, which changes no stock. The next tick shows it.
    act(() => tick());
    await waitFor(() => expect(count("orderSummaryForOwner")).toBeGreaterThan(before.summary));
    await waitFor(() => expect(count("ordersForOwner")).toBeGreaterThan(before.list));
  } finally {
    globalThis.setInterval = realSetInterval;
  }
});

test("list changes during a read of the order in the sheet do not drop its answer", async () => {
  let rows = [paid];
  const reads: Array<(value: unknown) => void> = [];
  answer = ({ name }) => {
    if (name === "orderSummaryForOwner") return Promise.resolve(summary(2));
    if (name === "ordersForOwner") return Promise.resolve({ authorized: true, tab: "open", rows, next: null });
    if (name === "orderForOwner") return new Promise((resolve) => reads.push(resolve));
    return Promise.resolve(null);
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  await screen.findByRole("dialog");
  const lists = () => calls.filter((c) => c.name === "ordersForOwner").length;
  // The order leaves the list, and the sheet reads it by id.
  rows = [];
  products = [{ ...fig, stock: 21 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // Three more list changes arrive while the read runs. They do not start more reads.
  const listsBefore = lists();
  products = [{ ...fig, stock: 22 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(listsBefore + 0));
  products = [{ ...fig, stock: 23 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(listsBefore + 1));
  products = [{ ...fig, stock: 24 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(listsBefore + 2));
  expect(reads).toHaveLength(1);
  // The read answers with the cancelled order. The sheet shows it.
  await act(async () => reads[0]({ authorized: true, order: { ...paid, status: "cancelled" } }));
  const actionGone = () => within(screen.getByRole("dialog")).queryByRole("button", { name: "Mark fulfilled" }) === null;
  await waitFor(() => expect(actionGone()).toBe(true));
  // The changes during the read start one more read, and no other.
  await waitFor(() => expect(reads).toHaveLength(2));
  await act(async () => reads[1]({ authorized: true, order: { ...paid, status: "cancelled" } }));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads).toHaveLength(2);
  expect(actionGone()).toBe(true);
});
test("the sheet and the cancel dialog share one read of the order, and a failed read closes both", async () => {
  let rows = [paid];
  answer = async ({ name }) => {
    if (name === "orderSummaryForOwner") return summary(2);
    if (name === "ordersForOwner") return { authorized: true, tab: "open", rows, next: null };
    if (name === "orderForOwner") throw new Error("The network is down.");
    return null;
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  const sheet = await screen.findByRole("dialog");
  fireEvent.click(within(sheet).getByRole("button", { name: "Cancel order" }));
  await screen.findByRole("alertdialog");
  // The order leaves the list while the sheet and the cancel dialog show it.
  rows = [];
  products = [{ ...fig, stock: 25 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(document.querySelector('[role="alertdialog"]') === null).toBe(true));
  await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
  await new Promise((r) => setTimeout(r, 20));
  expect(calls.filter((c) => c.name === "orderForOwner")).toHaveLength(1);
  expect(toasts).toEqual(["The order did not load"]);
});

test("a refused or failed read of the order in the sheet closes the sheet", async () => {
  for (const [n, outcome] of (["refused", "failed"] as const).entries()) {
    let rows = [paid];
    answer = async ({ name }) => {
      if (name === "orderSummaryForOwner") return summary(2);
      if (name === "ordersForOwner") return { authorized: true, tab: "open", rows, next: null };
      if (name === "orderForOwner") {
        if (outcome === "failed") throw new Error("The network is down.");
        return { authorized: false };
      }
      return null;
    };
    const view = render(<DashboardView email="owner@example.com" />);
    fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
    await screen.findByRole("dialog");
    rows = [];
    products = [{ ...fig, stock: 10 + n }];
    view.rerender(<DashboardView email="owner@example.com" />);
    await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
    expect(toasts).toEqual(outcome === "failed" ? ["The order did not load"] : []);
    cleanup();
    toasts.length = 0;
    products = [];
  }
});

test("a cancelled order leaves the cancel dialog, so later reloads do not read it", async () => {
  let rows = [paid];
  let cancelled = false;
  answer = async ({ name }) => {
    // After the cancel, the summary loads more slowly than the list.
    if (name === "orderSummaryForOwner") {
      if (cancelled) await new Promise((r) => setTimeout(r, 50));
      return summary(2);
    }
    if (name === "ordersForOwner") return { authorized: true, tab: "open", rows, next: null };
    if (name === "cancelOrder") {
      rows = [];
      cancelled = true;
      return null;
    }
    if (name === "orderForOwner") return { authorized: true, order: { ...paid, status: "cancelled" } };
    return null;
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  const sheet = await screen.findByRole("dialog");
  fireEvent.click(within(sheet).getByRole("button", { name: "Cancel order" }));
  const confirm = await screen.findByRole("alertdialog");
  fireEvent.click(within(confirm).getByRole("button", { name: "Cancel order" }));
  await waitFor(() => expect(document.querySelector('[role="alertdialog"]') === null).toBe(true));
  // The owner closes the sheet. Nothing is open now.
  fireEvent.click(within(await screen.findByRole("dialog")).getAllByRole("button", { name: "Close" })[0]);
  await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
  await new Promise((r) => setTimeout(r, 20));
  const reads = () => calls.filter((c) => c.name === "orderForOwner").length;
  const lists = () => calls.filter((c) => c.name === "ordersForOwner").length;
  const before = { reads: reads(), lists: lists() };
  products = [{ ...fig, stock: 9 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(before.lists));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads()).toBe(before.reads);
});

test("the clock does not restart a list load that is still running", async () => {
  const realSetInterval = globalThis.setInterval;
  let tick: () => void = () => {};
  globalThis.setInterval = ((fn: () => void, ms?: number) => {
    if (ms === 60_000) tick = fn;
    return realSetInterval(() => {}, 1 << 30);
  }) as typeof setInterval;
  try {
    let releaseList: () => void = () => {};
    answer = ({ name }) => {
      if (name === "orderSummaryForOwner") return Promise.resolve(summary(2));
      if (name === "ordersForOwner") {
        return new Promise((resolve) => {
          releaseList = () => resolve({ authorized: true, tab: "open", rows: [paid], next: null });
        });
      }
      return Promise.resolve(null);
    };
    render(<DashboardView email="owner@example.com" />);
    const lists = () => calls.filter((c) => c.name === "ordersForOwner").length;
    await waitFor(() => expect(lists()).toBe(1));
    // The first load is slow. Two ticks pass while it runs.
    act(() => tick());
    act(() => tick());
    await new Promise((r) => setTimeout(r, 20));
    expect(lists()).toBe(1);
    await act(async () => releaseList());
    expect(await screen.findByRole("button", { name: "2× Fig Candle" })).toBeDefined();
  } finally {
    globalThis.setInterval = realSetInterval;
  }
});

// Detail reads for the order in the sheet: `reads` holds one settle
// function per bookingForOwner-style read, so the test decides when and how
// each read ends.
function detailFake(rowsRef: { rows: typeof paid[] }) {
  const reads: Array<{ ok: (value: unknown) => void; fail: (err: Error) => void }> = [];
  answer = ({ name }) => {
    const rows = rowsRef.rows;
    if (name === "orderSummaryForOwner") return Promise.resolve(summary(2));
    if (name === "ordersForOwner") return Promise.resolve({ authorized: true, tab: "open", rows, next: null });
    if (name === "orderForOwner") return new Promise((ok, fail) => reads.push({ ok, fail }));
    return Promise.resolve(null);
  };
  return reads;
}

test("a read of the order that started before Mark fulfilled does not undo it", async () => {
  const ref = { rows: [paid] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  await screen.findByRole("dialog");
  // The order leaves the list, and a read of it starts.
  ref.rows = [];
  products = [{ ...fig, stock: 41 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // The owner acts while the read runs. The action succeeds.
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Mark fulfilled" }));
  const actionGone = () => within(screen.getByRole("dialog")).queryByRole("button", { name: "Mark fulfilled" }) === null;
  await waitFor(() => expect(calls.some((x) => x.name === "fulfillOrder")).toBe(true));
  await waitFor(() => expect(actionGone()).toBe(true));
  // The read answers with the status from before the action. The sheet keeps the new status.
  await act(async () => reads[0].ok({ authorized: true, order: paid }));
  await new Promise((r) => setTimeout(r, 20));
  expect(actionGone()).toBe(true);
  // A new read starts, and its answer shows.
  await waitFor(() => expect(reads).toHaveLength(2));
  await act(async () => reads[1].ok({ authorized: true, order: { ...paid, status: "fulfilled" } }));
  expect(actionGone()).toBe(true);
});

test("a failed read of the order is ignored once the list has the order again", async () => {
  const ref = { rows: [paid] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  products = [{ ...fig, stock: 42 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // The next list load has the order again. Then the read fails.
  const lists = calls.filter((x) => x.name === "ordersForOwner").length;
  ref.rows = [paid];
  products = [{ ...fig, stock: 43 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.filter((x) => x.name === "ordersForOwner").length).toBeGreaterThan(lists));
  await new Promise((r) => setTimeout(r, 20));
  await act(async () => reads[0].fail(new Error("The network is down.")));
  await new Promise((r) => setTimeout(r, 20));
  expect(document.querySelector('[role="dialog"]') === null).toBe(false);
  expect(toasts).toEqual([]);
});

test("a failed read of the order ends the reads, with no queued read after it", async () => {
  const ref = { rows: [paid] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  products = [{ ...fig, stock: 44 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // A list change while the read runs queues one more read.
  const lists = calls.filter((x) => x.name === "ordersForOwner").length;
  products = [{ ...fig, stock: 45 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.filter((x) => x.name === "ordersForOwner").length).toBeGreaterThan(lists));
  await act(async () => reads[0].fail(new Error("The network is down.")));
  await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads).toHaveLength(1);
  expect(toasts).toEqual(["The order did not load"]);
});

test("the sheet keeps the newest list status when the order leaves the list again", async () => {
  const ref = { rows: [paid] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  await screen.findByRole("dialog");
  const relist = async (rows: typeof paid[], stock: number) => {
    const lists = calls.filter((x) => x.name === "ordersForOwner").length;
    ref.rows = rows;
    products = [{ ...fig, stock: stock }];
    view.rerender(<DashboardView email="owner@example.com" />);
    await waitFor(() => expect(calls.filter((x) => x.name === "ordersForOwner").length).toBeGreaterThan(lists));
    await new Promise((r) => setTimeout(r, 20));
  };
  const actionShown = () => within(screen.getByRole("dialog")).queryByRole("button", { name: "Mark fulfilled" }) !== null;
  // The order leaves the list, and a read of it starts.
  await relist([], 51);
  await waitFor(() => expect(reads).toHaveLength(1));
  // The list has the order again, fulfilled in another tab.
  await relist([{ ...paid, status: "fulfilled" }], 52);
  expect(actionShown()).toBe(false);
  // The read answers with the status from before. The list status stays.
  await act(async () => reads[0].ok({ authorized: true, order: paid }));
  // The order leaves the list again. The sheet keeps the fulfilled status.
  await relist([], 53);
  expect(actionShown()).toBe(false);
});

test("a refused read of the order loads the dashboard again, also when the list has the order again", async () => {
  const ref = { rows: [paid] };
  let owner = true;
  const reads: Array<(value: unknown) => void> = [];
  answer = ({ name }) => {
    if (name === "orderSummaryForOwner") return Promise.resolve(owner ? summary(2) : { authorized: false });
    if (name === "ordersForOwner")
      return Promise.resolve(owner ? { authorized: true, tab: "open", rows: ref.rows, next: null } : { authorized: false });
    if (name === "orderForOwner") return new Promise((ok) => reads.push(ok));
    return Promise.resolve(null);
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  products = [{ ...fig, stock: 54 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // The list has the order again. Then the owner signs out in another tab, and the read is refused.
  const lists = calls.filter((x) => x.name === "ordersForOwner").length;
  ref.rows = [paid];
  products = [{ ...fig, stock: 55 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.filter((x) => x.name === "ordersForOwner").length).toBeGreaterThan(lists));
  await new Promise((r) => setTimeout(r, 20));
  owner = false;
  await act(async () => reads[0]({ authorized: false }));
  await waitFor(() => expect(screen.queryByText("Only the owner can see orders") !== null).toBe(true));
});

test("a Mark fulfilled request that ends after the dashboard closes starts no more reads of the order", async () => {
  const ref = { rows: [paid] };
  const reads = detailFake(ref);
  const base = answer;
  let confirmed: (value: unknown) => void = () => {};
  answer = (call) => (call.name === "fulfillOrder" ? new Promise((ok) => (confirmed = ok)) : base(call));
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "2× Fig Candle" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  products = [{ ...fig, stock: 56 }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Mark fulfilled" }));
  await waitFor(() => expect(calls.some((x) => x.name === "fulfillOrder")).toBe(true));
  // The owner leaves the dashboard. Then the request succeeds and the read fails.
  view.unmount();
  await act(async () => confirmed(null));
  await act(async () => reads[0].fail(new Error("The network is down.")));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads).toHaveLength(1);
  expect(toasts.includes("The order did not load")).toBe(false);
});
