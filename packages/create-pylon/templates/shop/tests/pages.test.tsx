// The owner dashboard with a fake `@pylonsync/react`: the test answers each
// server call.
import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { OrderRow } from "../lib/shop";

type Call = { name: string; args: Record<string, unknown> };
const calls: Call[] = [];
let answer: (call: Call) => Promise<unknown> = async () => null;

mock.module("@pylonsync/react", () => ({
  db: { useQuery: () => ({ data: [], loading: false, error: null }) },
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
mock.module("@pylonsync/client", () => ({
  useAuth: () => ({ signOut: async () => {} }),
}));

const { DashboardView } = await import("../app/dashboard/dashboard-view");

afterEach(() => {
  cleanup();
  calls.length = 0;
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
