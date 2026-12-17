import { afterEach, describe, expect, mock, test } from "bun:test";
import type { ReactNode } from "react";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { Listing, Offer } from "../client/market";

// The components take data as props and report changes through callbacks;
// the client/ containers own `db` and `callFn`. The mock only stands in for
// the Link component and the client boot that client/market.ts imports.
mock.module("@pylonsync/react", () => ({
  Link: ({ href, children, seed: _seed, ...rest }: Record<string, unknown>) => (
    <a href={href as string} {...rest}>
      {children as ReactNode}
    </a>
  ),
  db: { useQuery: () => ({ data: [], loading: false }) },
  init: () => {},
  configureClient: () => {},
  callFn: async () => ({}),
  setSessionToken: async () => {},
  storageKey: (key: string) => key,
}));
const { BuyBox } = await import("../components/market/buy-box");
const { SellerOffers } = await import("../components/market/seller-offers");
const { OfferHistory } = await import("../components/market/offer-history");
const { activityEvents } = await import("../lib/activity");
const { browseHref, draftProblem, parsePrice } = await import("../lib/catalog");
const { OfferDialog } = await import("../components/market/offer-dialog");
const { AcceptOfferDialog } = await import("../components/market/accept-offer-dialog");
const { BuyDialog } = await import("../components/market/buy-dialog");
const { SearchForm } = await import("../components/market/search-form");

// Presses Escape on the open dialog and on the document.
function pressEscape(role: "dialog" | "alertdialog") {
  fireEvent.keyDown(screen.getByRole(role), { key: "Escape" });
  fireEvent.keyDown(document, { key: "Escape" });
}

afterEach(cleanup);

const listing: Listing = {
  id: "l1",
  sellerId: "s1",
  sellerName: "Nora Lind",
  title: "Teak chair",
  slug: "teak-chair-a1",
  description: "",
  price: 200,
  category: "furniture",
  condition: "good",
  status: "active",
  seed: "a1",
  createdAt: "2026-09-01T10:00:00.000Z",
};

const offer = (id: string, status: Offer["status"], amount = 180, at = "2026-09-02T10:00:00.000Z"): Offer => ({
  id,
  listingId: "l1",
  listingTitle: "Teak chair",
  sellerId: "s1",
  buyerId: `b-${id}`,
  buyerName: `Buyer ${id}`,
  amount,
  status,
  createdAt: at,
});

describe("BuyBox", () => {
  test("offers Buy now and Make an offer on an open listing", () => {
    const onBuy = mock(() => {});
    const onOffer = mock(() => {});
    render(<BuyBox sellerName="Nora" isSold={false} onBuy={onBuy} onOffer={onOffer} />);
    fireEvent.click(screen.getByRole("button", { name: "Buy now" }));
    fireEvent.click(screen.getByRole("button", { name: "Make an offer" }));
    expect(onBuy).toHaveBeenCalledTimes(1);
    expect(onOffer).toHaveBeenCalledTimes(1);
  });

  test("shows the buyer's pending offer instead of the buttons", () => {
    render(<BuyBox sellerName="Nora" isSold={false} myOffer={offer("a", "pending")} onBuy={() => {}} onOffer={() => {}} />);
    expect(screen.getByText("Your offer")).toBeDefined();
    expect(screen.getByText("$180")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Buy now" })).toBeNull();
  });

  test("a declined offer can be made again", () => {
    const onOffer = mock(() => {});
    render(<BuyBox sellerName="Nora" isSold={false} myOffer={offer("a", "declined")} onBuy={() => {}} onOffer={onOffer} />);
    fireEvent.click(screen.getByRole("button", { name: "Make a new offer" }));
    expect(onOffer).toHaveBeenCalledTimes(1);
  });

  test("a sold listing shows a notice", () => {
    render(<BuyBox sellerName="Nora" isSold onBuy={() => {}} onOffer={() => {}} />);
    expect(screen.getByText("This item sold")).toBeDefined();
  });
});

describe("SellerOffers", () => {
  test("Accept and Decline appear only on pending offers", () => {
    const onAccept = mock((_: Offer) => {});
    const onDecline = mock((_: Offer) => {});
    render(
      <SellerOffers
        offers={[offer("a", "pending"), offer("b", "declined", 150)]}
        price={200}
        busyId={null}
        isNew={() => false}
        onAccept={onAccept}
        onDecline={onDecline}
      />,
    );
    expect(screen.getAllByRole("button", { name: "Accept" })).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Accept" }));
    fireEvent.click(screen.getByRole("button", { name: "Decline $180 offer from Buyer a" }));
    expect(onAccept.mock.calls[0][0].id).toBe("a");
    expect(onDecline.mock.calls[0][0].id).toBe("a");
    expect(screen.getByText("90% of ask")).toBeDefined();
  });
});

describe("OfferHistory", () => {
  test("counts open offers and shows an empty state", () => {
    render(<OfferHistory offers={[offer("a", "pending"), offer("b", "declined")]} price={200} />);
    expect(screen.getByText("1 open · 2 total")).toBeDefined();
    cleanup();
    render(<OfferHistory offers={[]} price={200} />);
    expect(screen.getByText("No offers yet")).toBeDefined();
  });
});

describe("helpers", () => {
  test("activity merges listings and offers, newest first", () => {
    const events = activityEvents([listing], [offer("a", "accepted", 190, "2026-09-03T10:00:00.000Z")], 5);
    expect(events.map((e) => e.kind)).toEqual(["sold", "listed"]);
    expect(events[0].href).toBe("/listing/teak-chair-a1");
  });

  test("browse links leave out the defaults", () => {
    expect(browseHref("all", "", "latest")).toBe("/");
    expect(browseHref("audio", "amp", "price-low")).toBe("/?category=audio&q=amp&sort=price-low");
  });

  test("a draft needs a title, a photo, and a price", () => {
    const draft = { title: "", description: "", imageUrl: "", price: "", category: "audio", condition: "good", location: "" };
    expect(draftProblem(draft)).toBe("Give your item a title.");
    expect(draftProblem({ ...draft, title: "Amp" })).toBe("Upload a photo or add a photo link.");
    expect(draftProblem({ ...draft, title: "Amp", imageUrl: "/api/files/x" })).toBe("Set a price.");
    expect(draftProblem({ ...draft, title: "Amp", imageUrl: "/api/files/x", price: "1,5" })).toBe(
      "Enter the price in dollars, for example 45 or 1,200.50.",
    );
    expect(draftProblem({ ...draft, title: "Amp", imageUrl: "https://x.test/a.jpg", price: "40" })).toBeNull();
  });
});

describe("parsePrice", () => {
  test("reads a dollar amount and refuses anything else", () => {
    expect(parsePrice("1,240.50")).toBe(1240.5);
    expect(parsePrice("$45")).toBe(45);
    expect(parsePrice(" 12.5 ")).toBe(12.5);
    for (const bad of ["", "1,5", "12a", "1e3", "1.234", "-5", "8%5", "1,2345"]) expect(parsePrice(bad)).toBeNull();
  });
});

describe("OfferDialog", () => {
  const props = { title: "Teak chair", price: 200, sellerName: "Nora", buyerName: "Ana", sending: false };

  test("refuses an amount that is not a dollar amount", () => {
    const onSubmit = mock(async () => {});
    render(<OfferDialog open onOpenChange={() => {}} onSubmit={onSubmit} {...props} />);
    fireEvent.change(screen.getByLabelText("Your offer"), { target: { value: "1,5" } });
    fireEvent.click(screen.getByRole("button", { name: "Send offer" }));
    expect(screen.getByText("Enter an offer amount in dollars, for example 45 or 1,200.")).toBeDefined();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  test("stays open when sending fails", async () => {
    const onOpenChange = mock((_: boolean) => {});
    const failing = mock(async () => {
      throw new Error("no");
    });
    render(<OfferDialog open onOpenChange={onOpenChange} onSubmit={failing} {...props} />);
    fireEvent.change(screen.getByLabelText("Your offer"), { target: { value: "150" } });
    fireEvent.click(screen.getByRole("button", { name: "Send offer of $150" }));
    await waitFor(() => expect(failing).toHaveBeenCalledTimes(1));
    expect(failing.mock.calls[0][0]).toEqual({ amount: 150, message: "" });
    expect(onOpenChange).not.toHaveBeenCalled();
  });
});

describe("Escape while a request runs", () => {
  test("does not close the offer dialog while the offer sends", () => {
    const onOpenChange = mock((_: boolean) => {});
    render(
      <OfferDialog
        open
        onOpenChange={onOpenChange}
        onSubmit={async () => {}}
        title="Teak chair"
        price={200}
        sellerName="Nora"
        buyerName="Ana"
        sending
      />,
    );
    pressEscape("dialog");
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  test("does not close the buy dialog while the purchase runs", async () => {
    const onOpenChange = mock((_: boolean) => {});
    let finish: () => void = () => {};
    const onBuy = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    render(<BuyDialog open onOpenChange={onOpenChange} title="Teak chair" price={200} onBuy={onBuy} />);
    fireEvent.click(screen.getByRole("button", { name: "Confirm purchase" }));
    await waitFor(() => expect(onBuy).toHaveBeenCalledTimes(1));
    pressEscape("alertdialog");
    expect(onOpenChange).not.toHaveBeenCalled();
    finish();
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  test("does not close the accept dialog while the sale runs", async () => {
    const onOpenChange = mock((_: boolean) => {});
    let finish: () => void = () => {};
    const onAccept = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    render(<AcceptOfferDialog offer={offer("a", "pending")} onOpenChange={onOpenChange} onAccept={onAccept} />);
    fireEvent.click(screen.getByRole("button", { name: "Sell for $180" }));
    await waitFor(() => expect(onAccept).toHaveBeenCalledTimes(1));
    pressEscape("alertdialog");
    expect(onOpenChange).not.toHaveBeenCalled();
    finish();
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });
});

describe("SearchForm", () => {
  test("starts again from the URL query when it changes", () => {
    const view = render(<SearchForm id="s" defaultValue="chair" placeholder="Search listings" />);
    const input = () => screen.getByLabelText("Search listings") as HTMLInputElement;
    fireEvent.change(input(), { target: { value: "chairs" } });
    // Clear filters moves to / with client navigation: the query is now empty.
    view.rerender(<SearchForm id="s" defaultValue="" placeholder="Search listings" />);
    expect(input().value).toBe("");
  });
});

describe("AcceptOfferDialog", () => {
  test("closes after the sale and stays open when it fails", async () => {
    const closed = mock((_: boolean) => {});
    render(<AcceptOfferDialog offer={offer("a", "pending")} onOpenChange={closed} onAccept={async () => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Sell for $180" }));
    await waitFor(() => expect(closed).toHaveBeenCalledWith(false));
    cleanup();

    const stays = mock((_: boolean) => {});
    const failing = mock(async () => {
      throw new Error("no");
    });
    render(<AcceptOfferDialog offer={offer("a", "pending")} onOpenChange={stays} onAccept={failing} />);
    fireEvent.click(screen.getByRole("button", { name: "Sell for $180" }));
    await waitFor(() => expect(failing).toHaveBeenCalledTimes(1));
    expect(stays).not.toHaveBeenCalled();
  });
});

describe("MarketTabs", async () => {
  const { MarketTabs } = await import("../components/market/market-tabs");
  const props = {
    onValueChange: () => {},
    listings: [],
    sent: [],
    watching: [],
    listingById: new Map(),
    pendingFor: () => 0,
    busyId: null,
    isNew: () => false,
    onAccept: () => {},
    onDecline: () => {},
    sellAction: null,
  };

  test("shows the server counts and Show more while a list has more rows", () => {
    const onShowMore = mock((_: string) => {});
    const counts = { waiting: 30, listings: 0, sent: 0, watching: 0 };
    render(<MarketTabs {...props} value="waiting" counts={counts} onShowMore={onShowMore} waiting={[offer("a", "pending"), offer("b", "pending")]} />);
    expect(screen.getByRole("tab", { name: /Offers waiting\s*30/ })).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Show more" }));
    expect(onShowMore.mock.calls[0][0]).toBe("waiting");
    cleanup();

    render(
      <MarketTabs
        {...props}
        value="waiting"
        counts={{ ...counts, waiting: 2 }}
        onShowMore={onShowMore}
        waiting={[offer("a", "pending"), offer("b", "pending")]}
      />,
    );
    expect(screen.queryByRole("button", { name: "Show more" })).toBeNull();
  });
});
