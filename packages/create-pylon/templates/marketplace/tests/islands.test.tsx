// The client islands with a fake `@pylonsync/react` and a fake session: the
// test sets the signed-in user and the live Offer rows.
import { afterEach, expect, mock, test } from "bun:test";
import type { ReactNode } from "react";
import { renderToString } from "react-dom/server";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { Identity, Offer } from "../client/market";

let identity: Identity | null = null;
let offers: Offer[] = [];
const listeners = new Set<() => void>();
const pushed: string[] = [];
const inserts: Record<string, unknown>[] = [];

mock.module("@pylonsync/react", () => {
  const React = require("react") as typeof import("react");
  return {
    Link: ({ href, children, seed: _seed, ...rest }: Record<string, unknown>) => (
      <a href={href as string} {...rest}>
        {children as ReactNode}
      </a>
    ),
    db: {
      useQuery: () => {
        const [, rerender] = React.useState(0);
        React.useEffect(() => {
          const listener = () => rerender((n) => n + 1);
          listeners.add(listener);
          return () => void listeners.delete(listener);
        }, []);
        return { data: offers, loading: false };
      },
      useQueryOne: () => ({ data: null, loading: false }),
      useMutation: () => ({ mutate: async () => ({ id: "x" }), loading: false }),
      insert: async (_entity: string, row: Record<string, unknown>) => {
        inserts.push(row);
        return "new-id";
      },
    },
    useRouter: () => ({ push: (href: string) => pushed.push(href) }),
    init: () => {},
    configureClient: () => {},
    callFn: async () => ({}),
    setSessionToken: async () => {},
    storageKey: (key: string) => key,
  };
});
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

afterEach(() => {
  cleanup();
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
